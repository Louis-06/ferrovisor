//! Installation hors ligne : `fv-agent install | uninstall | status | version`. Le binaire est
//! son propre installateur (aucun script) : il se copie dans `/usr/local/sbin/fv-agent`
//! (`bin_t` sous SELinux par héritage du répertoire, contrairement à un exécutable resté sur le
//! média `iso9660_t`), écrit l'unité systemd, restaure les contextes SELinux (`restorecon`) et
//! démarre le service. Idempotent ; une version plus récente déjà installée n'est jamais
//! remplacée sans `--force`.

use std::cmp::Ordering;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::AGENT_VERSION;

pub use fv_agent_core::linux::{systemd_unit, BIN_DIR, BIN_NAME, UNIT_DIR, UNIT_NAME};

/// Empreinte SHA-256 d'un fichier.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = fs::File::open(path).map_err(|e| format!("lecture de {} : {e}", path.display()))?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h).map_err(|e| format!("lecture de {} : {e}", path.display()))?;
    Ok(fv_agent_core::hex(&h.finalize()))
}

/// « fv-agent 0.1.0 sha256:<empreinte de l'exécutable en cours> ».
pub fn version_line() -> String {
    let sha = std::env::current_exe()
        .ok()
        .and_then(|p| sha256_file(&p).ok())
        .unwrap_or_default();
    format!("fv-agent {AGENT_VERSION} sha256:{sha}")
}

/// Lit une ligne de [`version_line`] : (composantes numériques de la version, empreinte).
pub fn parse_version_line(line: &str) -> Option<(Vec<u64>, String)> {
    let mut it = line.split_whitespace();
    if it.next()? != "fv-agent" {
        return None;
    }
    let version = parse_version(it.next()?)?;
    let sha = it
        .next()
        .and_then(|s| s.strip_prefix("sha256:"))
        .unwrap_or_default()
        .to_string();
    Some((version, sha))
}

pub fn parse_version(v: &str) -> Option<Vec<u64>> {
    let core = v.split(['-', '+']).next()?;
    let parts: Option<Vec<u64>> = core.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| !p.is_empty())
}

pub fn compare_versions(a: &[u64], b: &[u64]) -> Ordering {
    let n = a.len().max(b.len());
    for i in 0..n {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x.cmp(&y);
        }
    }
    Ordering::Equal
}

/// Ce que l'installation doit faire de l'exécutable déjà en place.
#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    /// Rien n'est installé : copier.
    Fresh,
    /// Même empreinte : rien à copier.
    UpToDate,
    /// Version installée plus ancienne : remplacer.
    Replace,
    /// Même version mais autre construction : conservée (la mise à jour par l'hôte compare les
    /// empreintes ; `--force` pour remplacer quand même).
    SameVersion,
    /// Version installée plus récente : conservée (sauf `--force`).
    KeepNewer,
}

/// `installed` : (version, empreinte) de l'agent en place (`None` : absent ou illisible).
pub fn plan(installed: Option<(Vec<u64>, String)>, ours: &(Vec<u64>, String), force: bool) -> Plan {
    let Some((v, sha)) = installed else {
        return Plan::Fresh;
    };
    if !sha.is_empty() && sha == ours.1 {
        return Plan::UpToDate;
    }
    if force {
        return Plan::Replace;
    }
    match compare_versions(&v, &ours.0) {
        Ordering::Greater => Plan::KeepNewer,
        Ordering::Equal if !v.is_empty() => Plan::SameVersion,
        _ => Plan::Replace,
    }
}

struct Opts {
    force: bool,
    no_start: bool,
    /// Racine alternative (essais) : ni systemctl ni restorecon.
    root: Option<PathBuf>,
}

fn parse_opts(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        force: false,
        no_start: false,
        root: None,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--force" => o.force = true,
            "--no-start" => o.no_start = true,
            "--root" => o.root = Some(PathBuf::from(it.next().ok_or("--root demande un dossier")?)),
            other => return Err(format!("option inconnue : {other}")),
        }
    }
    Ok(o)
}

impl Opts {
    fn path(&self, abs: &str) -> PathBuf {
        match &self.root {
            Some(r) => r.join(abs.trim_start_matches('/')),
            None => PathBuf::from(abs),
        }
    }
    fn bin(&self) -> PathBuf {
        self.path(&format!("{BIN_DIR}/{BIN_NAME}"))
    }
    fn unit(&self) -> PathBuf {
        self.path(&format!("{UNIT_DIR}/{UNIT_NAME}"))
    }
}

/// Programme cherché dans PATH puis dans les répertoires système usuels.
fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var("PATH").unwrap_or_default();
    let found = path
        .split(':')
        .chain(["/usr/sbin", "/usr/bin", "/sbin", "/bin"])
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file());
    found
}

/// Lance `prog args` ; renvoie (succès, sortie réunie).
fn run(prog: &Path, args: &[&str]) -> (bool, String) {
    match Command::new(prog).args(args).stdin(Stdio::null()).output() {
        Ok(o) => {
            let mut t = String::from_utf8_lossy(&o.stdout).into_owned();
            t.push_str(&String::from_utf8_lossy(&o.stderr));
            (o.status.success(), t.trim().to_string())
        }
        Err(e) => (false, e.to_string()),
    }
}

fn systemctl(args: &[&str]) -> (bool, String) {
    match which("systemctl") {
        Some(p) => run(&p, args),
        None => (false, "systemctl introuvable".into()),
    }
}

fn is_root() -> bool {
    // SAFETY: geteuid n'échoue pas.
    unsafe { libc::geteuid() == 0 }
}

/// Écrit `data` dans `dest` de façon atomique (fichier voisin puis `rename`), droits `mode`.
fn write_atomic(dest: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    let dir = dest.parent().ok_or("chemin sans dossier")?;
    fs::create_dir_all(dir).map_err(|e| format!("création de {} : {e}", dir.display()))?;
    let mut tmp = dest.file_name().unwrap_or_default().to_os_string();
    tmp.push(".tmp");
    let tmp = dest.with_file_name(tmp);
    let res = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
        fs::rename(&tmp, dest)
    })();
    res.map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("écriture de {} : {e}", dest.display())
    })
}

/// Démarrage XDG de l'assistant de session : lancé par la session graphique de chaque utilisateur
/// (GNOME, Xfce, KDE…), sans unité systemd utilisateur à activer (celle-ci exige que l'environnement
/// graphique soit importé dans systemd, ce que tous les bureaux ne font pas). Sans clé
/// `X-GNOME-Autostart-Phase` : depuis GNOME 50, `gnome-session` ne gère plus ces entrées et les
/// ignore (mesuré sous Ubuntu 26.04) ; sans elle, `systemd-xdg-autostart-generator` s'en charge.
pub const AUTOSTART_PATH: &str = "/etc/xdg/autostart/ferrovisor-session.desktop";
/// Extension GNOME Shell du presse-papiers (dossier système : connue de Shell dès l'ouverture de session).
pub const EXT_UUID: &str = "ferrovisor-clipboard@ferrovisor.github.io";
pub const EXT_DIR: &str =
    "/usr/share/gnome-shell/extensions/ferrovisor-clipboard@ferrovisor.github.io";
const EXT_METADATA: &str = include_str!("../assets/gnome-extension/metadata.json");
const EXT_JS: &str = include_str!("../assets/gnome-extension/extension.js");

pub fn autostart_entry() -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Ferrovisor (session)\nComment=Presse-papiers et affichage partages avec le Mac\nExec={BIN_DIR}/{BIN_NAME} session\nTerminal=false\nNoDisplay=true\n"
    )
}

/// Écrit le démarrage XDG de l'assistant et, si GNOME Shell est installé, son extension.
/// `root` : racine alternative (essais).
pub fn install_session_files(root: Option<&Path>) -> Result<(), String> {
    let at = |abs: &str| match root {
        Some(r) => r.join(abs.trim_start_matches('/')),
        None => PathBuf::from(abs),
    };
    let autostart = at(AUTOSTART_PATH);
    let entry = autostart_entry();
    if fs::read_to_string(&autostart).ok().as_deref() != Some(entry.as_str()) {
        write_atomic(&autostart, entry.as_bytes(), 0o644)?;
    }
    let shell = at("/usr/share/gnome-shell");
    if shell.is_dir() {
        let dir = at(EXT_DIR);
        for (name, data) in [("metadata.json", EXT_METADATA), ("extension.js", EXT_JS)] {
            let f = dir.join(name);
            if fs::read_to_string(&f).ok().as_deref() != Some(data) {
                write_atomic(&f, data.as_bytes(), 0o644)?;
            }
        }
        // Dossier lisible de tous (la session de l'utilisateur lit l'extension).
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o755));
    }
    Ok(())
}

pub fn remove_session_files(root: Option<&Path>) {
    let at = |abs: &str| match root {
        Some(r) => r.join(abs.trim_start_matches('/')),
        None => PathBuf::from(abs),
    };
    let _ = fs::remove_file(at(AUTOSTART_PATH));
    let _ = fs::remove_dir_all(at(EXT_DIR));
}

pub fn cmd_install(args: &[String]) -> i32 {
    match install(args) {
        Ok(()) => 0,
        Err(m) => {
            eprintln!("fv-agent install : {m}");
            1
        }
    }
}

fn install(args: &[String]) -> Result<(), String> {
    let o = parse_opts(args)?;
    if o.root.is_none() && !is_root() {
        return Err("doit être lancé en root (sudo)".into());
    }
    if o.root.is_none() && !Path::new("/run/systemd/system").is_dir() {
        return Err(
            "systemd n'est pas le gestionnaire de services de cette machine : lancez \
             « fv-agent run » depuis votre propre service"
                .into(),
        );
    }
    let src =
        std::env::current_exe().map_err(|e| format!("exécutable en cours illisible : {e}"))?;
    let (bin, unit) = (o.bin(), o.unit());
    let ours = (
        parse_version(AGENT_VERSION).unwrap_or_default(),
        sha256_file(&src)?,
    );
    let same_file = fs::canonicalize(&src).ok() == fs::canonicalize(&bin).ok();
    let installed = if bin.is_file() {
        if same_file {
            Some((ours.0.clone(), ours.1.clone()))
        } else if o.root.is_none() {
            let (ok, text) = run(&bin, &["version"]);
            ok.then(|| parse_version_line(&text)).flatten().or_else(|| {
                // Exécutable illisible par `version` : on ne compare que l'empreinte.
                sha256_file(&bin).ok().map(|s| (Vec::new(), s))
            })
        } else {
            sha256_file(&bin).ok().map(|s| (Vec::new(), s))
        }
    } else {
        None
    };
    let action = plan(installed, &ours, o.force);
    let mut replaced = false;
    match action {
        Plan::Fresh | Plan::Replace => {
            let data = fs::read(&src).map_err(|e| format!("lecture de {} : {e}", src.display()))?;
            write_atomic(&bin, &data, 0o755)?;
            replaced = true;
            println!(
                "Agent {} dans {}",
                if action == Plan::Fresh {
                    "installé"
                } else {
                    "mis à jour"
                },
                bin.display()
            );
        }
        Plan::UpToDate => println!("Agent déjà à jour dans {}", bin.display()),
        Plan::SameVersion => println!(
            "Même version déjà installée dans {} (autre construction) : conservée (--force pour \
             la remplacer)",
            bin.display()
        ),
        Plan::KeepNewer => println!(
            "Une version plus récente est déjà installée dans {} : conservée (--force pour la \
             remplacer)",
            bin.display()
        ),
    }
    let unit_new = systemd_unit();
    let unit_changed = fs::read_to_string(&unit).ok().as_deref() != Some(unit_new.as_str());
    if unit_changed {
        write_atomic(&unit, unit_new.as_bytes(), 0o644)?;
        println!("Unité systemd écrite : {}", unit.display());
    }
    install_session_files(o.root.as_deref())?;
    if o.root.is_some() {
        println!("(racine alternative : pas de systemctl ni de restorecon)");
        return Ok(());
    }
    // SELinux : le contexte hérité du dossier est le bon ; restorecon le garantit (sans effet si
    // SELinux est absent).
    if let Some(rc) = which("restorecon") {
        let (ok, text) = run(
            &rc,
            &["-F", &bin.to_string_lossy(), &unit.to_string_lossy()],
        );
        if !ok {
            eprintln!("avertissement : restorecon : {text}");
        }
    }
    if unit_changed {
        let (ok, text) = systemctl(&["daemon-reload"]);
        if !ok {
            return Err(format!("systemctl daemon-reload : {text}"));
        }
    }
    let (ok, text) = systemctl(&["enable", UNIT_NAME]);
    if !ok {
        return Err(format!("systemctl enable : {text}"));
    }
    if o.no_start {
        println!("Service activé au démarrage (non lancé : --no-start).");
        return Ok(());
    }
    let (active, _) = systemctl(&["is-active", "--quiet", UNIT_NAME]);
    let verb = if active && replaced {
        "restart"
    } else {
        "start"
    };
    if !(active && !replaced) {
        let (ok, text) = systemctl(&[verb, UNIT_NAME]);
        if !ok {
            return Err(format!("systemctl {verb} : {text}"));
        }
    }
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        let (active, _) = systemctl(&["is-active", "--quiet", UNIT_NAME]);
        if active {
            println!("Service {UNIT_NAME} actif.");
            return Ok(());
        }
        if Instant::now() >= end {
            let (_, st) = systemctl(&["status", "--no-pager", "-n", "10", UNIT_NAME]);
            return Err(format!("le service ne démarre pas :\n{st}"));
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

pub fn cmd_uninstall(args: &[String]) -> i32 {
    match uninstall(args) {
        Ok(()) => 0,
        Err(m) => {
            eprintln!("fv-agent uninstall : {m}");
            1
        }
    }
}

fn uninstall(args: &[String]) -> Result<(), String> {
    let o = parse_opts(args)?;
    if o.root.is_none() && !is_root() {
        return Err("doit être lancé en root (sudo)".into());
    }
    let (bin, unit) = (o.bin(), o.unit());
    if o.root.is_none() {
        // Échecs ignorés : le service peut ne pas exister ou ne pas tourner.
        let _ = systemctl(&["disable", "--now", UNIT_NAME]);
    }
    let mut removed = Vec::new();
    for p in [&unit, &bin] {
        match fs::remove_file(p) {
            Ok(()) => removed.push(p.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("suppression de {} : {e}", p.display())),
        }
    }
    remove_session_files(o.root.as_deref());
    if o.root.is_none() {
        let _ = systemctl(&["daemon-reload"]);
        let _ = systemctl(&["reset-failed", UNIT_NAME]);
    }
    if removed.is_empty() {
        println!("Rien à désinstaller.");
    } else {
        println!("Désinstallé : {}", removed.join(", "));
    }
    Ok(())
}

pub fn cmd_status(args: &[String]) -> i32 {
    let o = match parse_opts(args) {
        Ok(o) => o,
        Err(m) => {
            eprintln!("fv-agent status : {m}");
            return 2;
        }
    };
    let bin = o.bin();
    let mut ok = true;
    if bin.is_file() {
        let (good, text) = run(&bin, &["version"]);
        println!(
            "Agent : {} ({})",
            bin.display(),
            if good {
                text
            } else {
                "version illisible".into()
            }
        );
    } else {
        println!("Agent : non installé ({})", bin.display());
        ok = false;
    }
    if o.root.is_none() {
        let (_, enabled) = systemctl(&["is-enabled", UNIT_NAME]);
        let (active, state) = systemctl(&["is-active", UNIT_NAME]);
        println!("Service {UNIT_NAME} : {enabled} / {state}");
        ok &= active;
    }
    match crate::port::find() {
        Some(p) => println!("Port virtio-série : {}", p.display()),
        None => {
            println!("Port virtio-série : absent (VM sans canal d'agent ?)");
            ok = false;
        }
    }
    if let Some(g) = which("getenforce") {
        let (_, mode) = run(&g, &[]);
        println!("SELinux : {mode}");
    }
    i32::from(!ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Vec<u64> {
        parse_version(s).unwrap()
    }

    #[test]
    fn versions_comparees_numeriquement() {
        assert_eq!(
            compare_versions(&v("0.10.0"), &v("0.9.5")),
            Ordering::Greater
        );
        assert_eq!(compare_versions(&v("1.0"), &v("1.0.0")), Ordering::Equal);
        assert_eq!(compare_versions(&v("0.1.0"), &v("0.1.1")), Ordering::Less);
        assert_eq!(parse_version("0.2.0-dev"), Some(vec![0, 2, 0]));
        assert_eq!(parse_version("x"), None);
    }

    #[test]
    fn ligne_de_version() {
        let (ver, sha) = parse_version_line("fv-agent 0.1.0 sha256:abcd").unwrap();
        assert_eq!((ver, sha.as_str()), (vec![0, 1, 0], "abcd"));
        assert!(parse_version_line("autre chose").is_none());
        assert!(parse_version_line("fv-agent").is_none());
    }

    #[test]
    fn plan_d_installation() {
        let ours = (v("0.2.0"), "aa".to_string());
        assert_eq!(plan(None, &ours, false), Plan::Fresh);
        assert_eq!(
            plan(Some((v("0.1.0"), "bb".into())), &ours, false),
            Plan::Replace
        );
        assert_eq!(
            plan(Some((v("0.2.0"), "aa".into())), &ours, false),
            Plan::UpToDate
        );
        // Même version, autre construction : conservée, sauf --force.
        assert_eq!(
            plan(Some((v("0.2.0"), "cc".into())), &ours, false),
            Plan::SameVersion
        );
        assert_eq!(
            plan(Some((v("0.2.0"), "cc".into())), &ours, true),
            Plan::Replace
        );
        // Version installée plus récente : conservée, sauf --force.
        assert_eq!(
            plan(Some((v("0.3.0"), "dd".into())), &ours, false),
            Plan::KeepNewer
        );
        assert_eq!(
            plan(Some((v("0.3.0"), "dd".into())), &ours, true),
            Plan::Replace
        );
        // Version illisible (vide) : remplacée.
        assert_eq!(
            plan(Some((vec![], "ee".into())), &ours, false),
            Plan::Replace
        );
    }

    #[test]
    fn extension_gnome_shell_installee_seulement_avec_gnome_shell() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("usr/share/gnome-shell")).unwrap();
        install_session_files(Some(d.path())).unwrap();
        let dir = d.path().join(EXT_DIR.trim_start_matches('/'));
        let meta = fs::read_to_string(dir.join("metadata.json")).unwrap();
        assert!(meta.contains(EXT_UUID) && meta.contains("\"50\""));
        let js = fs::read_to_string(dir.join("extension.js")).unwrap();
        assert!(js.contains("io.github.ferrovisor.Clipboard") && js.contains("SetText"));
        // Exposition minimale : abonnement réservé à l'agent installé, signal envoyé en direct
        // (jamais diffusé par l'objet exporté), SetText réservé à l'abonné.
        assert!(js.contains("SubscribeAsync") && js.contains("/usr/local/sbin/fv-agent"));
        assert!(js.contains("emit_signal(this._subscriber"));
        assert!(!js.contains("_exported.emit_signal") && !js.contains("_exported?.emit_signal"));
        assert!(js.contains("sender !== this._subscriber"));
        assert!(!js.contains("log("), "aucun journal dans l'extension");
        // Le nom du dossier est l'UUID du fichier de métadonnées.
        assert!(dir.ends_with(EXT_UUID));
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o755
        );
        // Idempotent, puis retiré.
        install_session_files(Some(d.path())).unwrap();
        remove_session_files(Some(d.path()));
        assert!(!dir.exists());
    }

    #[test]
    fn installation_et_desinstallation_dans_une_racine_alternative() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().to_string_lossy().into_owned();
        let args = vec!["--root".to_string(), root.clone()];
        assert_eq!(cmd_install(&args), 0);
        let bin = d.path().join("usr/local/sbin/fv-agent");
        let unit = d.path().join("etc/systemd/system/ferrovisor-agent.service");
        assert!(bin.is_file() && unit.is_file());
        assert_eq!(
            fs::metadata(&bin).unwrap().permissions().mode() & 0o777,
            0o755
        );
        // Démarrage XDG de l'assistant de session ; pas d'extension sans GNOME Shell.
        let auto = d
            .path()
            .join("etc/xdg/autostart/ferrovisor-session.desktop");
        let text = fs::read_to_string(&auto).unwrap();
        assert!(text.contains("Exec=/usr/local/sbin/fv-agent session"));
        assert!(!text.contains("X-GNOME-Autostart-Phase"));
        assert!(!d.path().join(EXT_DIR.trim_start_matches('/')).exists());
        // Idempotent.
        assert_eq!(cmd_install(&args), 0);
        assert_eq!(cmd_uninstall(&args), 0);
        assert!(!bin.exists() && !unit.exists() && !auto.exists());
        assert_eq!(cmd_uninstall(&args), 0);
        assert_eq!(cmd_install(&["--bidule".to_string()]), 1);
    }
}
