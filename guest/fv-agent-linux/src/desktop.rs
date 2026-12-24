//! Installation d'un bureau graphique par cloud-init au premier démarrage (étape 16d) :
//! `fv-agent desktop setup <gnome|xfce> --user NOM [--keyboard fr] [--no-autologin]` (appelé par
//! `runcmd`, rend la main aussitôt) puis, dans une unité systemd à part, `fv-agent desktop run`
//! qui fait le travail depuis les dépôts officiels de la distribution :
//!
//! 1. paquets du bureau (apt ou dnf) avec progression lisible ;
//! 2. noyau complet si le noyau « cloud » de Debian/Kali, sans pilote DRM, est en service ;
//! 3. clavier, ouverture de session automatique, extension GNOME Shell, cible graphique ;
//! 4. démarrage du gestionnaire de connexion (ou redémarrage si le noyau a changé).
//!
//! L'état (`none`, `pending`, `installing`, `done`, `failed`) et son détail sont écrits dans
//! [`STATE_FILE`] ; le service les annonce à l'hôte (`SessionInfo`), donc `fvctl agent info` et
//! l'app affichent la progression et la raison d'un échec. Aucun secret n'y figure.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const STATE_FILE: &str = "/var/lib/ferrovisor/desktop.state";
pub const LOG_FILE: &str = "/var/log/ferrovisor-desktop.log";
pub const UNIT_NAME: &str = "ferrovisor-desktop.service";

/// État de l'installation du bureau.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopState {
    pub state: String,
    pub detail: String,
    pub kind: String,
}

impl Default for DesktopState {
    fn default() -> Self {
        Self {
            state: "none".into(),
            detail: String::new(),
            kind: String::new(),
        }
    }
}

pub fn parse_state(text: &str) -> DesktopState {
    let mut s = DesktopState::default();
    for l in text.lines() {
        if let Some((k, v)) = l.split_once('=') {
            match k {
                "state" => s.state = v.trim().to_string(),
                "detail" => s.detail = v.trim().to_string(),
                "kind" => s.kind = v.trim().to_string(),
                _ => {}
            }
        }
    }
    s
}

pub fn render_state(s: &DesktopState) -> String {
    // Une valeur tient sur une ligne (le détail vient de sorties de commandes).
    let one = |v: &str| v.replace(['\n', '\r'], " ");
    format!(
        "state={}\ndetail={}\nkind={}\n",
        one(&s.state),
        one(&s.detail),
        one(&s.kind)
    )
}

pub fn read_state() -> DesktopState {
    fs::read_to_string(STATE_FILE)
        .map(|t| parse_state(&t))
        .unwrap_or_default()
}

fn write_state(s: &DesktopState) {
    if let Some(dir) = Path::new(STATE_FILE).parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(STATE_FILE, render_state(s));
}

fn set(state: &str, detail: &str, kind: &str) {
    write_state(&DesktopState {
        state: state.into(),
        detail: detail.into(),
        kind: kind.into(),
    });
    crate::log::log("INFO", &format!("bureau : {state} : {detail}"));
    crate::session::publish();
}

/// Famille de bureau demandée.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Gnome,
    Xfce,
}

impl Kind {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "gnome" => Some(Self::Gnome),
            "xfce" => Some(Self::Xfce),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Gnome => "gnome",
            Self::Xfce => "xfce",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pkg {
    Apt,
    Dnf,
}

/// Plan d'installation d'une distribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub pkg: Pkg,
    pub packages: Vec<&'static str>,
    /// Groupe dnf (`group install`) plutôt que des paquets.
    pub group: Option<&'static str>,
    /// Gestionnaire de connexion : `gdm3`, `gdm` ou `lightdm`.
    pub dm: &'static str,
    /// Fichier de configuration de GDM.
    pub gdm_conf: &'static str,
}

/// Paquets officiels du bureau pour une distribution (`distro_id` de `/etc/os-release`).
pub fn plan(distro_id: &str, kind: Kind) -> Result<Plan, String> {
    let p = match (distro_id, kind) {
        ("ubuntu", Kind::Gnome) => Plan {
            pkg: Pkg::Apt,
            packages: vec!["ubuntu-desktop-minimal"],
            group: None,
            dm: "gdm3",
            gdm_conf: "/etc/gdm3/custom.conf",
        },
        ("debian", Kind::Gnome) => Plan {
            pkg: Pkg::Apt,
            packages: vec!["task-gnome-desktop"],
            group: None,
            dm: "gdm3",
            gdm_conf: "/etc/gdm3/custom.conf",
        },
        ("fedora", Kind::Gnome) => Plan {
            pkg: Pkg::Dnf,
            packages: vec!["gdm"],
            group: Some("gnome-desktop"),
            dm: "gdm",
            gdm_conf: "/etc/gdm/custom.conf",
        },
        ("kali", Kind::Xfce) => Plan {
            pkg: Pkg::Apt,
            packages: vec!["kali-desktop-xfce"],
            group: None,
            dm: "lightdm",
            gdm_conf: "",
        },
        ("ubuntu" | "debian", Kind::Xfce) => Plan {
            pkg: Pkg::Apt,
            packages: vec!["xfce4", "xfce4-terminal", "lightdm", "dbus-x11"],
            group: None,
            dm: "lightdm",
            gdm_conf: "",
        },
        ("fedora", Kind::Xfce) => Plan {
            pkg: Pkg::Dnf,
            packages: vec!["lightdm"],
            group: Some("xfce-desktop"),
            dm: "lightdm",
            gdm_conf: "",
        },
        (other, k) => {
            return Err(format!(
                "bureau {} non prévu pour la distribution « {other} »",
                k.name()
            ))
        }
    };
    Ok(p)
}

// ----- Fichiers de configuration (fonctions pures, testées) -----

/// `/etc/default/keyboard` avec `XKBLAYOUT` remplacé (le reste est conservé).
pub fn keyboard_default(existing: &str, layout: &str) -> String {
    let mut out = Vec::new();
    let mut done = false;
    for l in existing.lines() {
        if l.trim_start().starts_with("XKBLAYOUT=") {
            out.push(format!("XKBLAYOUT=\"{layout}\""));
            done = true;
        } else {
            out.push(l.to_string());
        }
    }
    if !done {
        out.push(format!("XKBLAYOUT=\"{layout}\""));
    }
    out.join("\n") + "\n"
}

/// Fichier de configuration X11 de la disposition (lu aussi par `systemd-localed`).
pub fn xorg_keyboard(layout: &str) -> String {
    format!(
        "Section \"InputClass\"\n        Identifier \"system-keyboard\"\n        MatchIsKeyboard \"on\"\n        Option \"XkbLayout\" \"{layout}\"\nEndSection\n"
    )
}

/// Disposition valide (lettres, chiffres, `_`, `-`, `,`) : jamais de caractère de contrôle.
pub fn valid_layout(l: &str) -> bool {
    !l.is_empty()
        && l.len() <= 32
        && l.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ','))
}

/// `custom.conf` de GDM avec l'ouverture de session automatique de `user`.
pub fn gdm_autologin(existing: &str, user: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut in_daemon = false;
    let mut inserted = false;
    for l in existing.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            if in_daemon && !inserted {
                out.push("AutomaticLoginEnable=true".into());
                out.push(format!("AutomaticLogin={user}"));
                inserted = true;
            }
            in_daemon = t == "[daemon]";
            out.push(l.to_string());
            continue;
        }
        if in_daemon && (t.starts_with("AutomaticLoginEnable") || t.starts_with("AutomaticLogin="))
        {
            continue;
        }
        out.push(l.to_string());
    }
    if in_daemon && !inserted {
        out.push("AutomaticLoginEnable=true".into());
        out.push(format!("AutomaticLogin={user}"));
        inserted = true;
    }
    if !inserted {
        out.push("[daemon]".into());
        out.push("AutomaticLoginEnable=true".into());
        out.push(format!("AutomaticLogin={user}"));
    }
    out.join("\n") + "\n"
}

pub fn lightdm_autologin(user: &str) -> String {
    format!("[Seat:*]\nautologin-user={user}\nautologin-session=xfce\n")
}

// ----- Progression de apt -----

/// Compteurs de progression lus dans la sortie d'apt.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AptProgress {
    pub total: u32,
    pub downloaded: u32,
    pub unpacked: u32,
    pub configured: u32,
}

impl AptProgress {
    /// Met à jour les compteurs avec une ligne de sortie ; `true` si quelque chose a changé.
    pub fn feed(&mut self, line: &str) -> bool {
        if line.starts_with("Get:") {
            self.downloaded += 1;
        } else if line.starts_with("Unpacking ") {
            self.unpacked += 1;
        } else if line.starts_with("Setting up ") {
            self.configured += 1;
        } else {
            return false;
        }
        true
    }

    pub fn detail(&self) -> String {
        let t = self
            .total
            .max(self.downloaded.max(self.unpacked).max(self.configured));
        // Quelques paquets sont configurés très tôt (dépendances) : la phase de configuration
        // ne commence qu'une fois tout décompressé.
        if self.unpacked > 0 && self.unpacked >= t.saturating_sub(1) && self.configured > 0 {
            format!("configuration des paquets : {}/{t}", self.configured)
        } else if self.unpacked > 0 {
            format!("installation des paquets : {}/{t}", self.unpacked)
        } else {
            format!("téléchargement des paquets : {}/{t}", self.downloaded)
        }
    }
}

/// Nombre de paquets à installer d'après une simulation (`apt-get -s`).
pub fn count_simulated(out: &str) -> u32 {
    out.lines().filter(|l| l.starts_with("Inst ")).count() as u32
}

// ----- Exécution -----
/// Lignes d'une sortie de commande ; un octet hors UTF-8 (nom de fichier, langue) n'interrompt
/// pas la lecture, ce qui bloquerait la commande sur un tube plein.
fn lossy_lines(mut r: impl BufRead) -> impl Iterator<Item = String> {
    let mut buf = Vec::new();
    std::iter::from_fn(move || {
        buf.clear();
        match r.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => None,
            Ok(_) => {
                let line = buf.strip_suffix(b"\n").unwrap_or(&buf);
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                Some(String::from_utf8_lossy(line).into_owned())
            }
        }
    })
}

fn log_line(f: &mut Option<fs::File>, s: &str) {
    use std::io::Write;
    if let Some(f) = f {
        let _ = writeln!(f, "{s}");
    }
}

/// Lance `sh -c commande`, avec progression apt ; renvoie le code de sortie.
pub(crate) fn run_apt(cmd: &str, total: u32, kind: &str, step: &str) -> Result<(), String> {
    let mut logf = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(LOG_FILE)
        .ok();
    log_line(&mut logf, &format!("$ {cmd}"));
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(format!("{cmd} 2>&1"))
        .env("DEBIAN_FRONTEND", "noninteractive")
        .env("NEEDRESTART_MODE", "a")
        .env("APT_LISTCHANGES_FRONTEND", "none")
        .env("HOME", "/root")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{cmd} : {e}"))?;
    let stdout = child.stdout.take().ok_or("sortie illisible")?;
    let mut prog = AptProgress {
        total,
        ..Default::default()
    };
    let mut last = Instant::now() - Duration::from_secs(5);
    let mut tail: Vec<String> = Vec::new();
    for line in lossy_lines(BufReader::new(stdout)) {
        log_line(&mut logf, &line);
        if tail.len() >= 8 {
            tail.remove(0);
        }
        tail.push(line.clone());
        if prog.feed(&line) && last.elapsed() > Duration::from_millis(800) {
            last = Instant::now();
            let detail = format!("{step} : {}", prog.detail());
            if kind == crate::regional::KIND {
                // Paquets de langue : leur avancement n'est pas celui du bureau.
                crate::regional::progress(&detail);
            } else {
                set("installing", &detail, kind);
            }
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        let why = tail
            .iter()
            .rev()
            .find(|l| l.starts_with("E:") || l.to_lowercase().contains("error"))
            .or(tail.last())
            .cloned()
            .unwrap_or_default();
        Err(format!("{step} : {status} ({why})"))
    }
}

pub(crate) fn run_quiet(prog: &str, args: &[&str]) -> bool {
    Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub(crate) fn output(prog: &str, args: &[&str]) -> String {
    Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Le noyau `release` a-t-il le pilote `virtio-gpu` (module ou intégré) ?
pub fn kernel_has_virtio_gpu(modules_root: &Path, release: &str) -> bool {
    let dir = modules_root.join(release);
    for f in ["modules.builtin", "modules.dep"] {
        if let Ok(t) = fs::read_to_string(dir.join(f)) {
            if t.contains("virtio-gpu") || t.contains("virtio_gpu") {
                return true;
            }
        }
    }
    false
}

pub fn is_cloud_kernel(release: &str) -> bool {
    release.contains("-cloud-")
}

/// Sous-commande `fv-agent desktop <setup|run|status>`.
pub fn cmd(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("setup") => cmd_setup(&args[1..]),
        Some("run") => cmd_run(&args[1..]),
        Some("status") => {
            let s = read_state();
            println!("{} {} ({})", s.state, s.detail, s.kind);
            0
        }
        _ => {
            eprintln!("usage : fv-agent desktop <setup|run|status> <gnome|xfce> --user NOM [--keyboard fr] [--no-autologin]");
            2
        }
    }
}

struct Opts {
    kind: Kind,
    user: String,
    keyboard: String,
    autologin: bool,
}

fn parse_opts(args: &[String]) -> Result<Opts, String> {
    let kind = args
        .first()
        .and_then(|k| Kind::parse(k))
        .ok_or("bureau attendu : gnome ou xfce")?;
    let mut user = String::new();
    let mut keyboard = "fr".to_string();
    let mut autologin = true;
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--user" => user = it.next().cloned().ok_or("--user demande un nom")?,
            "--keyboard" => {
                keyboard = it
                    .next()
                    .cloned()
                    .ok_or("--keyboard demande une disposition")?
            }
            "--no-autologin" => autologin = false,
            o => return Err(format!("option inconnue : {o}")),
        }
    }
    if user.is_empty() {
        return Err("--user est obligatoire".into());
    }
    fv_image_user_ok(&user)?;
    if !valid_layout(&keyboard) {
        return Err(format!("disposition de clavier invalide : {keyboard}"));
    }
    Ok(Opts {
        kind,
        user,
        keyboard,
        autologin,
    })
}

/// Nom d'utilisateur Linux acceptable (mêmes règles que la création côté hôte).
fn fv_image_user_ok(u: &str) -> Result<(), String> {
    let ok = !u.is_empty()
        && u.len() <= 32
        && u != "root"
        && u.chars().enumerate().all(|(i, c)| {
            c.is_ascii_lowercase() || c == '_' || (i > 0 && (c.is_ascii_digit() || c == '-'))
        });
    if ok {
        Ok(())
    } else {
        Err(format!("nom d'utilisateur invalide : {u}"))
    }
}

/// `desktop setup` : état « pending », unité systemd, démarrage sans attendre.
fn cmd_setup(args: &[String]) -> i32 {
    let o = match parse_opts(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("fv-agent desktop setup : {e}");
            return 2;
        }
    };
    set(
        "pending",
        "installation du bureau en attente du réseau",
        o.kind.name(),
    );
    let exe = format!("{}/{}", crate::install::BIN_DIR, crate::install::BIN_NAME);
    let unit = format!(
        "[Unit]\nDescription=Installation du bureau graphique (Ferrovisor)\nAfter=network-online.target cloud-init.target\nWants=network-online.target\n\n[Service]\nType=oneshot\nExecStart={exe} desktop run {kind} --user {user} --keyboard {kb}{al}\nTimeoutStartSec=infinity\nStandardOutput=journal\nStandardError=journal\n",
        kind = o.kind.name(),
        user = o.user,
        kb = o.keyboard,
        al = if o.autologin { "" } else { " --no-autologin" },
    );
    let unit_path = format!("{}/{}", crate::install::UNIT_DIR, UNIT_NAME);
    if let Err(e) = fs::write(&unit_path, unit) {
        set(
            "failed",
            &format!("écriture de l'unité : {e}"),
            o.kind.name(),
        );
        return 1;
    }
    let _ = run_quiet("systemctl", &["daemon-reload"]);
    if !run_quiet("systemctl", &["start", "--no-block", UNIT_NAME]) {
        set(
            "failed",
            "démarrage de l'unité d'installation impossible",
            o.kind.name(),
        );
        return 1;
    }
    0
}

fn cmd_run(args: &[String]) -> i32 {
    let o = match parse_opts(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("fv-agent desktop run : {e}");
            return 2;
        }
    };
    match install(&o) {
        Ok(reboot) => {
            if reboot {
                set(
                    "done",
                    "installé ; redémarrage pour le nouveau noyau",
                    o.kind.name(),
                );
                std::thread::sleep(Duration::from_secs(3));
                let _ = run_quiet("systemctl", &["reboot"]);
            } else {
                set("done", "installé", o.kind.name());
            }
            0
        }
        Err(e) => {
            set("failed", &e, o.kind.name());
            1
        }
    }
}

/// Installe le bureau ; `Ok(true)` : un redémarrage est nécessaire (nouveau noyau).
fn install(o: &Opts) -> Result<bool, String> {
    let kind = o.kind.name();
    let os = crate::sysinfo::os_release();
    let plan = plan(&os.id, o.kind)?;
    set("installing", "préparation", kind);
    let running = output("uname", &["-r"]).trim().to_string();
    let mut reboot = false;

    match plan.pkg {
        Pkg::Apt => {
            // Réseau et listes de paquets (le premier démarrage peut précéder le réseau).
            let mut tries = 0;
            loop {
                match run_apt("apt-get update", 0, kind, "mise à jour des listes") {
                    Ok(()) => break,
                    Err(e) if tries >= 5 => {
                        return Err(format!("réseau ou dépôts inaccessibles : {e}"))
                    }
                    Err(_) => {
                        tries += 1;
                        set(
                            "installing",
                            &format!("attente du réseau (essai {tries}/5)"),
                            kind,
                        );
                        std::thread::sleep(Duration::from_secs(10));
                    }
                }
            }
            let opts = "-y -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold";
            // Noyau avec pilote DRM : les noyaux « cloud » de Debian/Kali n'ont pas virtio-gpu.
            let need_kernel = (os.id == "debian" || os.id == "kali")
                && !kernel_has_virtio_gpu(Path::new("/lib/modules"), &running)
                && is_cloud_kernel(&running);
            if need_kernel {
                run_apt(
                    &format!("apt-get install {opts} linux-image-arm64"),
                    0,
                    kind,
                    "noyau complet (le noyau cloud n'a pas de pilote d'affichage)",
                )?;
                // Le noyau cloud, plus récent dans l'ordre de GRUB, serait choisi au démarrage.
                let _ = run_quiet(
                    "sh",
                    &["-c", "echo 'linux-base linux-base/removing-running-kernel boolean false' | debconf-set-selections"],
                );
                let _ = run_apt(
                    &format!(
                        "apt-get purge {opts} linux-image-cloud-arm64 'linux-image-*-cloud-arm64'"
                    ),
                    0,
                    kind,
                    "retrait du noyau cloud",
                );
                reboot = true;
            }
            let pk = plan.packages.join(" ");
            let sim = output(
                "sh",
                &["-c", &format!("apt-get -s install {opts} {pk} 2>/dev/null")],
            );
            let total = count_simulated(&sim);
            run_apt(
                &format!("apt-get install {opts} {pk}"),
                total,
                kind,
                "paquets du bureau",
            )?;
        }
        Pkg::Dnf => {
            let mut cmd = String::from("dnf -y install ");
            if let Some(g) = plan.group {
                cmd = format!("dnf -y group install {g} && dnf -y install ");
            }
            cmd.push_str(&plan.packages.join(" "));
            run_apt(&cmd, 0, kind, "paquets du bureau (dnf)")?;
            // Le noyau de Fedora Cloud porte virtio-gpu dans un paquet de modules supplémentaires.
            if !kernel_has_virtio_gpu(Path::new("/lib/modules"), &running) {
                let _ = run_apt("dnf -y install kernel-modules", 0, kind, "modules du noyau");
                reboot = true;
            }
        }
    }

    set(
        "installing",
        "configuration (clavier, session, extension)",
        kind,
    );
    configure(o, &plan)?;
    set("installing", "démarrage du bureau", kind);
    if !run_quiet("systemctl", &["set-default", "graphical.target"]) {
        return Err("systemctl set-default graphical.target a échoué".into());
    }
    if !reboot {
        // Pas de nouveau noyau : le gestionnaire de connexion démarre tout de suite.
        let _ = run_quiet("systemctl", &["enable", plan.dm]);
        let _ = run_quiet("systemctl", &["start", "--no-block", plan.dm]);
    }
    Ok(reboot)
}

fn write_file(path: &str, content: &str) -> Result<(), String> {
    if let Some(d) = Path::new(path).parent() {
        fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    fs::write(path, content).map_err(|e| format!("{path} : {e}"))
}

fn configure(o: &Opts, plan: &Plan) -> Result<(), String> {
    // Clavier : Debian/Ubuntu/Kali lisent /etc/default/keyboard, Fedora /etc/vconsole.conf et le
    // fichier xorg.conf.d ; GNOME prend la disposition de `systemd-localed`.
    if Path::new("/etc/default/keyboard").exists() {
        let cur = fs::read_to_string("/etc/default/keyboard").unwrap_or_default();
        write_file(
            "/etc/default/keyboard",
            &keyboard_default(&cur, &o.keyboard),
        )?;
    }
    write_file(
        "/etc/X11/xorg.conf.d/00-keyboard.conf",
        &xorg_keyboard(&o.keyboard),
    )?;
    if Path::new("/etc/vconsole.conf").exists() || plan.pkg == Pkg::Dnf {
        write_file(
            "/etc/vconsole.conf",
            &format!("KEYMAP={}\n", o.keyboard.split(',').next().unwrap_or("fr")),
        )?;
    }
    if o.autologin {
        match plan.dm {
            "lightdm" => write_file(
                "/etc/lightdm/lightdm.conf.d/50-ferrovisor.conf",
                &lightdm_autologin(&o.user),
            )?,
            _ => {
                let cur = fs::read_to_string(plan.gdm_conf).unwrap_or_default();
                write_file(plan.gdm_conf, &gdm_autologin(&cur, &o.user))?;
            }
        }
    }
    // Session graphique de l'assistant et extension GNOME Shell.
    crate::install::install_session_files(None)?;
    if o.kind == Kind::Gnome {
        skip_initial_setup(&o.user);
    }
    Ok(())
}

/// Évite l'assistant de première connexion de GNOME (`gnome-initial-setup`).
fn skip_initial_setup(user: &str) {
    let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
    let Some(line) = passwd.lines().find(|l| l.split(':').next() == Some(user)) else {
        return;
    };
    let f: Vec<&str> = line.split(':').collect();
    let (Some(uid), Some(gid), Some(&home)) = (
        f.get(2).and_then(|v| v.parse::<u32>().ok()),
        f.get(3).and_then(|v| v.parse::<u32>().ok()),
        f.get(5),
    ) else {
        return;
    };
    let acc = crate::share::Account {
        name: user.to_string(),
        uid,
        gid,
        home: home.into(),
    };
    mark_initial_setup_done(acc);
}

/// Écrit le marqueur sous l'identité de l'utilisateur : un lien placé dans son dossier personnel
/// ne donne aucun droit de plus que les siens, et aucun `chown` n'est nécessaire.
fn mark_initial_setup_done(acc: crate::share::Account) {
    // Fil jetable : le changement d'identité est irréversible.
    let _ = std::thread::spawn(move || -> std::io::Result<()> {
        crate::share::become_user(&acc)?;
        let dir = acc.home.join(".config");
        fs::create_dir_all(&dir)?;
        // `create_new` : ni lien suivi, ni fichier existant réécrit.
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join("gnome-initial-setup-done"))?;
        std::io::Write::write_all(&mut f, b"yes\n")
    })
    .join();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sortie_non_utf8_lue_jusqu_au_bout() {
        let out: &[u8] = b"un\r\nd\xe9j\xe0\ntrois";
        let lines: Vec<String> = lossy_lines(out).collect();
        assert_eq!(lines, ["un", "d\u{fffd}j\u{fffd}", "trois"]);
    }

    #[test]
    fn marqueur_gnome_sans_suivre_de_lien() {
        let home = tempfile::tempdir().unwrap();
        let acc = crate::share::Account {
            name: "moi".into(),
            // SAFETY: appels sans argument.
            uid: unsafe { libc::getuid() },
            gid: unsafe { libc::getgid() },
            home: home.path().into(),
        };
        // Sous Linux sans root, `setgroups` est refusé : le test se limite alors à l'absence
        // d'écriture. Sur le Mac, le changement d'identité est sans effet.
        let marker = home.path().join(".config/gnome-initial-setup-done");
        if cfg!(not(target_os = "linux")) {
            mark_initial_setup_done(acc.clone());
            assert_eq!(fs::read_to_string(&marker).unwrap(), "yes\n");
            fs::remove_file(&marker).unwrap();
        } else {
            fs::create_dir_all(home.path().join(".config")).unwrap();
        }
        let target = home.path().join("cible");
        std::os::unix::fs::symlink(&target, &marker).unwrap();
        mark_initial_setup_done(acc);
        assert!(!target.exists(), "le lien ne doit pas être suivi");
    }

    #[test]
    fn etat_aller_retour_et_defaut() {
        assert_eq!(parse_state("").state, "none");
        let s = DesktopState {
            state: "installing".into(),
            detail: "téléchargement : 3/10\nligne".into(),
            kind: "gnome".into(),
        };
        let back = parse_state(&render_state(&s));
        assert_eq!(back.state, "installing");
        assert_eq!(back.kind, "gnome");
        assert!(!back.detail.contains('\n') && back.detail.starts_with("téléchargement"));
    }

    #[test]
    fn plans_par_distribution() {
        let u = plan("ubuntu", Kind::Gnome).unwrap();
        assert_eq!((u.pkg, u.dm), (Pkg::Apt, "gdm3"));
        assert_eq!(u.packages, vec!["ubuntu-desktop-minimal"]);
        let k = plan("kali", Kind::Xfce).unwrap();
        assert_eq!((k.packages[0], k.dm), ("kali-desktop-xfce", "lightdm"));
        let f = plan("fedora", Kind::Gnome).unwrap();
        assert_eq!(
            (f.pkg, f.group, f.gdm_conf),
            (Pkg::Dnf, Some("gnome-desktop"), "/etc/gdm/custom.conf")
        );
        assert!(plan("debian", Kind::Gnome).is_ok());
        assert!(plan("alpine", Kind::Gnome).unwrap_err().contains("alpine"));
        assert!(plan("kali", Kind::Gnome).is_err());
    }

    #[test]
    fn clavier_conserve_le_reste() {
        let cur = "# KEYBOARD CONFIGURATION FILE\nXKBMODEL=\"pc105\"\nXKBLAYOUT=\"us\"\nXKBVARIANT=\"\"\n";
        let out = keyboard_default(cur, "fr");
        assert!(out.contains("XKBLAYOUT=\"fr\"") && !out.contains("\"us\""));
        assert!(out.contains("XKBMODEL=\"pc105\"") && out.contains("# KEYBOARD"));
        assert!(keyboard_default("", "fr").contains("XKBLAYOUT=\"fr\""));
        assert!(xorg_keyboard("fr").contains("\"XkbLayout\" \"fr\""));
        assert!(valid_layout("fr") && valid_layout("fr,us") && valid_layout("ca-fr"));
        assert!(!valid_layout("") && !valid_layout("fr\"; rm") && !valid_layout("a b"));
    }

    #[test]
    fn autologin_gdm_sur_le_fichier_d_ubuntu() {
        let ubuntu = "# GDM configuration storage\n#\n[daemon]\n\n# Enabling automatic login\n#  AutomaticLoginEnable = true\n#  AutomaticLogin = user1\n\n[security]\n\n[debug]\n#Enable=true\n";
        let out = gdm_autologin(ubuntu, "louis");
        let daemon = out.split("[security]").next().unwrap();
        assert!(daemon.contains("AutomaticLoginEnable=true\nAutomaticLogin=louis"));
        assert!(out.contains("[security]") && out.contains("[debug]"));
        // Idempotent : un second passage ne duplique rien et change d'utilisateur.
        let again = gdm_autologin(&out, "autre");
        assert_eq!(again.matches("AutomaticLoginEnable=true").count(), 1);
        assert!(again.contains("AutomaticLogin=autre") && !again.contains("AutomaticLogin=louis"));
        // Sans section [daemon] : ajoutée ; section en dernier : complétée.
        assert!(gdm_autologin("[security]\n", "u").contains("[daemon]\nAutomaticLoginEnable=true"));
        assert!(gdm_autologin("[daemon]\n", "u").ends_with("AutomaticLogin=u\n"));
        assert!(lightdm_autologin("louis").contains("autologin-user=louis"));
    }

    #[test]
    fn progression_d_apt() {
        let mut p = AptProgress {
            total: 100,
            ..Default::default()
        };
        assert!(p.feed("Get:1 http://archive.ubuntu.com/ubuntu resolute/main arm64 x [1 kB]"));
        assert!(!p.feed("Fetched 1 MB in 2s"));
        assert_eq!(p.detail(), "téléchargement des paquets : 1/100");
        p.feed("Unpacking libfoo (1.0) ...");
        assert_eq!(p.detail(), "installation des paquets : 1/100");
        p.feed("Setting up libfoo (1.0) ...");
        assert_eq!(
            p.detail(),
            "installation des paquets : 1/100",
            "configuration précoce"
        );
        p.unpacked = 100;
        assert_eq!(p.detail(), "configuration des paquets : 1/100");
        let sim = "Reading package lists...\nInst a (1 x [arm64])\nInst b (2 x [arm64])\nConf a\n";
        assert_eq!(count_simulated(sim), 2);
    }

    #[test]
    fn noyau_cloud_sans_pilote_d_affichage() {
        let d = tempfile::tempdir().unwrap();
        let cloud = d.path().join("7.1.5+kali-cloud-arm64");
        let full = d.path().join("7.2.15+kali-arm64");
        fs::create_dir_all(&cloud).unwrap();
        fs::create_dir_all(&full).unwrap();
        fs::write(cloud.join("modules.dep"), "kernel/net/x.ko:\n").unwrap();
        fs::write(
            full.join("modules.dep"),
            "kernel/drivers/gpu/drm/virtio/virtio-gpu.ko.xz: kernel/drivers/gpu/drm/drm.ko.xz\n",
        )
        .unwrap();
        assert!(!kernel_has_virtio_gpu(d.path(), "7.1.5+kali-cloud-arm64"));
        assert!(kernel_has_virtio_gpu(d.path(), "7.2.15+kali-arm64"));
        assert!(!kernel_has_virtio_gpu(d.path(), "inconnu"));
        assert!(is_cloud_kernel("7.1.5+kali-cloud-arm64"));
        assert!(!is_cloud_kernel("7.0.0-48-generic"));
    }

    #[test]
    fn options_de_la_ligne_de_commande() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let o = parse_opts(&a(&["gnome", "--user", "louis"])).unwrap();
        assert_eq!(
            (o.kind, o.keyboard.as_str(), o.autologin),
            (Kind::Gnome, "fr", true)
        );
        let o = parse_opts(&a(&[
            "xfce",
            "--user",
            "u",
            "--keyboard",
            "be",
            "--no-autologin",
        ]))
        .unwrap();
        assert_eq!((o.keyboard.as_str(), o.autologin), ("be", false));
        assert!(parse_opts(&a(&["gnome"])).is_err());
        assert!(parse_opts(&a(&["kde", "--user", "u"])).is_err());
        assert!(parse_opts(&a(&["gnome", "--user", "root"])).is_err());
        assert!(parse_opts(&a(&["gnome", "--user", "u", "--keyboard", "f r"])).is_err());
    }
}
