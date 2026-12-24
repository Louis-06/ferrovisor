//! Exécution du plan. Tout ce qui sort du processus (launchctl, codesign, exécution du démon)
//! passe par [`Sys`] : les tests y mettent un faux, l'installation réelle utilise [`RealSys`].

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use fv_net_proto::codeid::cdhash_of_macho;
use sha2::{Digest, Sha256};

use crate::fsops::{self, DirFd, Owner};
use crate::macho;
use crate::plan::{plan_install, plan_uninstall, Action, Layout};

/// Taille maximale acceptée pour le binaire à installer.
pub const MAX_BINARY: u64 = 64 << 20;
const STAGE_FILE: &str = "helper";

/// Appels vers l'extérieur du processus.
pub trait Sys {
    /// `/bin/launchctl ARGS` : `Ok(true)` si le code de sortie est 0.
    fn launchctl(&mut self, args: &[&str]) -> std::io::Result<bool>;
    /// `/usr/bin/codesign --force -s - PATH` : `true` si réussi.
    fn codesign_adhoc(&mut self, path: &Path) -> bool;
    /// Exécute `path args` (environnement vide) : (succès, sortie standard + erreur, nettoyée).
    fn exec_capture(&mut self, path: &Path, args: &[&str]) -> std::io::Result<(bool, String)>;
    /// Exécute `path --selftest` avec l'identité (`uid`, `gid`) : (succès, sortie).
    fn selftest(&mut self, path: &Path, uid: u32, gid: u32) -> std::io::Result<(bool, String)>;
    /// Attente (remplaçable en test).
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

pub struct RealSys;

const EXEC_TIMEOUT: Duration = Duration::from_secs(15);

fn run_with_timeout(mut cmd: Command) -> std::io::Result<(bool, String)> {
    cmd.env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let start = Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if start.elapsed() > EXEC_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::other("délai dépassé"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output()?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok((out.status.success(), text.trim().to_string()))
}

impl Sys for RealSys {
    fn launchctl(&mut self, args: &[&str]) -> std::io::Result<bool> {
        let mut c = Command::new("/bin/launchctl");
        c.args(args);
        run_with_timeout(c).map(|(ok, _)| ok)
    }
    fn codesign_adhoc(&mut self, path: &Path) -> bool {
        let mut c = Command::new("/usr/bin/codesign");
        c.args(["--force", "-s", "-"]).arg(path);
        run_with_timeout(c).map(|(ok, _)| ok).unwrap_or(false)
    }
    fn exec_capture(&mut self, path: &Path, args: &[&str]) -> std::io::Result<(bool, String)> {
        let mut c = Command::new(path);
        c.args(args);
        run_with_timeout(c)
    }
    fn selftest(&mut self, path: &Path, uid: u32, gid: u32) -> std::io::Result<(bool, String)> {
        let mut c = Command::new(path);
        c.arg("--selftest");
        // SAFETY: seuls des appels async-signal-safe (setgroups, setgid, setuid) entre fork et exec.
        unsafe {
            c.pre_exec(move || {
                let g = gid as libc::gid_t;
                if libc::setgroups(1, &g) != 0
                    || libc::setgid(g) != 0
                    || libc::setuid(uid as libc::uid_t) != 0
                    || libc::getuid() != uid as libc::uid_t
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        run_with_timeout(c)
    }
}

/// Options de l'installation.
#[derive(Debug, Clone)]
pub struct InstallOpts {
    pub binary: PathBuf,
    /// `fv-netd` autorisé, reconnu ensuite à l'empreinte de sa signature.
    pub client: PathBuf,
    pub uid: u32,
    pub no_sandbox: bool,
    pub dry_run: bool,
}

/// Version attendue : trois nombres séparés par des points.
pub fn valid_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn io_err(what: &str, e: std::io::Error) -> String {
    format!("{what} : {e}")
}

/// Gid principal de l'utilisateur d'uid donné, s'il existe.
pub fn user_primary_gid(uid: u32) -> Option<u32> {
    // SAFETY: `getpwuid` renvoie un pointeur statique (ou nul) ; lu tout de suite.
    let p = unsafe { libc::getpwuid(uid as libc::uid_t) };
    if p.is_null() {
        None
    } else {
        Some(unsafe { (*p).pw_gid } as u32)
    }
}

struct Runner<'a> {
    l: &'a Layout,
    owner: Owner,
    sys: &'a mut dyn Sys,
    out: &'a mut dyn Write,
    uid: u32,
    gid: u32,
    source: Vec<u8>,
    source_sha: String,
    stage: Option<(DirFd, PathBuf)>,
    new_version: String,
    old_version: String,
    selftest_out: String,
}

impl Runner<'_> {
    fn say(&mut self, s: &str) {
        let _ = writeln!(self.out, "{s}");
    }

    fn stage(&self) -> Result<&(DirFd, PathBuf), String> {
        self.stage
            .as_ref()
            .ok_or_else(|| "dossier de travail absent".to_string())
    }

    fn exec(&mut self, a: &Action) -> Result<(), String> {
        match a {
            Action::CreateStage => {
                let parent = DirFd::open(&self.l.stage_parent)
                    .map_err(|e| io_err(&self.l.stage_parent.display().to_string(), e))?;
                for _ in 0..16 {
                    let name = format!(".fv-net-helper.{:016x}", fsops::random_u64());
                    match parent.mkdir_private(&name) {
                        Ok(()) => {
                            let dir = parent
                                .open_dir(&name)
                                .map_err(|e| io_err("dossier de travail", e))?;
                            self.stage = Some((dir, self.l.stage_parent.join(&name)));
                            return Ok(());
                        }
                        Err(e) if e.raw_os_error() == Some(libc::EEXIST) => continue,
                        Err(e) => return Err(io_err("création du dossier de travail", e)),
                    }
                }
                Err("impossible de créer le dossier de travail".into())
            }
            Action::StageBinary => {
                let bytes = std::mem::take(&mut self.source);
                let r = self
                    .stage()?
                    .0
                    .create_new(STAGE_FILE, &bytes, 0o755, self.owner)
                    .map_err(|e| io_err("copie du binaire", e));
                self.source = bytes;
                r
            }
            Action::CheckVersion => {
                let p = self.stage()?.1.join(STAGE_FILE);
                let (ok, v) = self
                    .sys
                    .exec_capture(&p, &["--version"])
                    .map_err(|e| io_err("le binaire ne répond pas à --version", e))?;
                if !ok {
                    return Err("le binaire ne répond pas à --version".into());
                }
                if !valid_version(&v) {
                    return Err(format!("version illisible : {v}"));
                }
                self.new_version = v;
                Ok(())
            }
            Action::SignStage => {
                let p = self.stage()?.1.join(STAGE_FILE);
                // Comme `codesign … || true` : un échec n'arrête pas l'installation.
                let _ = self.sys.codesign_adhoc(&p);
                // Ce qui sera installé est la copie signée : elle est recontrôlée telle quelle.
                let signed = self
                    .stage()?
                    .0
                    .read_file(STAGE_FILE, MAX_BINARY)
                    .map_err(|e| io_err("relecture de la copie signée", e))?;
                macho::verify_helper_binary(&signed)
                    .map_err(|e| format!("copie signée refusée : {e}"))?;
                self.source_sha = sha(&signed);
                Ok(())
            }
            Action::ReadOldVersion => {
                self.old_version.clear();
                let bin = self.l.bin_dst.clone();
                let name = bin.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if let Ok(Some(m)) = DirFd::open(&self.l.tools_dir).and_then(|d| d.lstat_mode(name))
                {
                    if m & libc::S_IFMT as u32 == libc::S_IFREG as u32 && m & 0o111 != 0 {
                        if let Ok((true, v)) = self.sys.exec_capture(&bin, &["--version"]) {
                            self.old_version = v;
                        }
                    }
                }
                Ok(())
            }
            Action::Bootout => {
                let svc = self.l.service();
                let _ = self.sys.launchctl(&["bootout", &svc]);
                Ok(())
            }
            Action::EnsureDir(p) => DirFd::ensure_dir(p, 0o755, self.owner)
                .map(|_| ())
                .map_err(|e| io_err(&format!("dossier {}", p.display()), e)),
            Action::ChmodLogIfPresent(p) => {
                let dir = p.parent().ok_or("journal sans dossier")?;
                let name = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or("nom de journal invalide")?;
                match DirFd::open(dir) {
                    Ok(d) => d
                        .chmod_regular_if_present(name, 0o644)
                        .map(|_| ())
                        .map_err(|e| io_err(&p.display().to_string(), e)),
                    Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(()),
                    Err(e) => Err(io_err(&dir.display().to_string(), e)),
                }
            }
            Action::InstallBinary => {
                let bytes = self
                    .stage()?
                    .0
                    .read_file(STAGE_FILE, MAX_BINARY)
                    .map_err(|e| io_err("relecture de la copie", e))?;
                if sha(&bytes) != self.source_sha {
                    return Err("la copie de travail a changé : installation abandonnée".into());
                }
                macho::verify_helper_binary(&bytes)?;
                let (dir, name) = dst_dir(&self.l.bin_dst)?;
                dir.install_atomic(&name, &bytes, 0o755, self.owner)
                    .map_err(|e| {
                        io_err(&format!("installation de {}", self.l.bin_dst.display()), e)
                    })?;
                let back = dir
                    .read_file(&name, MAX_BINARY)
                    .map_err(|e| io_err("relecture du binaire installé", e))?;
                if sha(&back) != self.source_sha {
                    return Err(
                        "l'empreinte SHA-256 du binaire installé diffère de celle de la copie"
                            .into(),
                    );
                }
                Ok(())
            }
            Action::InstallPlist(text) => {
                let (dir, name) = dst_dir(&self.l.plist_dst)?;
                dir.install_atomic(&name, text.as_bytes(), 0o644, self.owner)
                    .map_err(|e| io_err(&format!("écriture de {}", self.l.plist_dst.display()), e))
            }
            Action::Bootstrap => {
                let plist = self.l.plist_dst.to_string_lossy().into_owned();
                match self.sys.launchctl(&["bootstrap", "system", &plist]) {
                    Ok(true) => Ok(()),
                    _ => Err("launchctl bootstrap a échoué".into()),
                }
            }
            Action::Kickstart => {
                let svc = self.l.service();
                let _ = self.sys.launchctl(&["kickstart", "-k", &svc]);
                Ok(())
            }
            Action::WaitSocket => {
                for _ in 0..50 {
                    if is_socket(&self.l.sock) {
                        return Ok(());
                    }
                    self.sys.sleep(Duration::from_millis(100));
                }
                Err(format!(
                    "le démon n'a pas créé son socket ({}) : voir {}",
                    self.l.sock.display(),
                    self.l.log().display()
                ))
            }
            Action::Selftest => {
                self.sys.sleep(Duration::from_millis(300));
                let (uid, gid) = (self.uid, self.gid);
                let bin = self.l.bin_dst.clone();
                match self.sys.selftest(&bin, uid, gid) {
                    Ok((true, out)) => {
                        self.selftest_out = out;
                        Ok(())
                    }
                    Ok((false, out)) => Err(format!(
                        "le démon ne répond pas correctement : {out} (voir {})",
                        self.l.log().display()
                    )),
                    Err(e) => Err(format!(
                        "le démon ne répond pas correctement : {e} (voir {})",
                        self.l.log().display()
                    )),
                }
            }
            Action::RemoveStage => {
                self.cleanup_stage();
                Ok(())
            }
            Action::RemoveFile(p) => match dst_dir(p) {
                Ok((dir, name)) => dir
                    .unlink(&name)
                    .map_err(|e| io_err(&format!("suppression de {}", p.display()), e)),
                // Dossier absent : `rm -f` ne dit rien.
                Err(_) if !p.parent().is_some_and(Path::exists) => Ok(()),
                Err(e) => Err(e),
            },
            Action::RemoveTree(p) => remove_tree(p),
            Action::RemoveDirIfEmpty(p) => {
                if let (Some(parent), Some(name)) =
                    (p.parent(), p.file_name().and_then(|n| n.to_str()))
                {
                    if let Ok(d) = DirFd::open(parent) {
                        let _ = d.rmdir(name);
                    }
                }
                Ok(())
            }
        }
    }

    fn cleanup_stage(&mut self) {
        if let Some((dir, path)) = self.stage.take() {
            let _ = dir.unlink(STAGE_FILE);
            drop(dir);
            if let (Some(parent), Some(name)) =
                (path.parent(), path.file_name().and_then(|n| n.to_str()))
            {
                if let Ok(p) = DirFd::open(parent) {
                    let _ = p.rmdir(name);
                }
            }
        }
    }
}

/// Dossier (ouvert sans suivre de lien) et nom d'un chemin de destination.
fn dst_dir(p: &Path) -> Result<(DirFd, String), String> {
    let dir = p.parent().ok_or("chemin sans dossier")?;
    let name = p
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("nom invalide")?
        .to_string();
    let d = DirFd::open(dir).map_err(|e| io_err(&dir.display().to_string(), e))?;
    Ok((d, name))
}

fn is_socket(p: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_socket())
}

/// `rm -rf` : un lien est retiré lui-même, jamais suivi ; absent = succès.
fn remove_tree(p: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(p) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(&p.display().to_string(), e)),
        Ok(m) if m.file_type().is_dir() => std::fs::remove_dir_all(p)
            .map_err(|e| io_err(&format!("suppression de {}", p.display()), e)),
        Ok(_) => std::fs::remove_file(p)
            .map_err(|e| io_err(&format!("suppression de {}", p.display()), e)),
    }
}

/// Droits requis : root, sauf en `--dry-run` et dans les tests.
fn require_root(dry: bool, name: &str) -> Result<(), String> {
    // SAFETY: sans effet de bord.
    if dry || unsafe { libc::geteuid() } == 0 {
        Ok(())
    } else {
        Err(format!(
            "à lancer avec les droits administrateur : sudo {name}"
        ))
    }
}

/// Installation (ou mise à jour). Les messages vont dans `out` ; l'erreur est le texte à afficher
/// après `install-net-helper : `. `check_root` est vrai en production (faux dans les tests, qui
/// travaillent dans un dossier temporaire avec l'identité de l'utilisateur courant).
pub fn install(
    l: &Layout,
    owner: Owner,
    opts: &InstallOpts,
    sys: &mut dyn Sys,
    out: &mut dyn Write,
    check_root: bool,
) -> Result<(), String> {
    if check_root {
        require_root(
            opts.dry_run,
            "fv-net-helper-setup install --uid N --binary CHEMIN",
        )?;
    }
    if opts.uid == 0 {
        return Err("l'utilisateur autorisé ne peut pas être root".into());
    }
    let gid = user_primary_gid(opts.uid)
        .ok_or_else(|| format!("aucun utilisateur d'uid {}", opts.uid))?;
    // Une seule lecture du binaire, contrôlée puis écrite telle quelle.
    let bytes = fsops::read_regular_file(&opts.binary, MAX_BINARY)
        .map_err(|e| format!("binaire illisible ({}) : {e}", opts.binary.display()))?;
    macho::verify_helper_binary(&bytes).map_err(|e| format!("{} : {e}", opts.binary.display()))?;
    let client = fsops::read_regular_file(&opts.client, MAX_BINARY)
        .map_err(|e| e.to_string())
        .and_then(|b| cdhash_of_macho(&b))
        .map_err(|e| format!("fv-netd inutilisable ({}) : {e}", opts.client.display()))?;
    let actions = plan_install(l, opts.uid, &client, opts.no_sandbox)?;

    if opts.dry_run {
        let _ = writeln!(
            out,
            "[essai à blanc] rien n'est modifié. Binaire contrôlé : {} (SHA-256 {})",
            opts.binary.display(),
            sha(&bytes)
        );
        let _ = writeln!(
            out,
            "[essai à blanc] utilisateur autorisé : uid {} (gid {gid})",
            opts.uid
        );
        for (i, a) in actions.iter().enumerate() {
            let _ = writeln!(out, "{:>2}. {}", i + 1, a.describe(l, Some(opts.uid)));
        }
        if let Some(Action::InstallPlist(t)) = actions
            .iter()
            .find(|a| matches!(a, Action::InstallPlist(_)))
        {
            let _ = writeln!(out, "--- contenu du plist ---\n{t}--- fin du plist ---");
        }
        return Ok(());
    }

    let mut r = Runner {
        l,
        owner,
        sys,
        out,
        uid: opts.uid,
        gid,
        source_sha: sha(&bytes),
        source: bytes,
        stage: None,
        new_version: String::new(),
        old_version: String::new(),
        selftest_out: String::new(),
    };
    let mut result = Ok(());
    for a in &actions {
        if let Err(e) = r.exec(a) {
            result = Err(e);
            break;
        }
    }
    // Équivalent du `trap … EXIT` : la copie de travail disparaît dans tous les cas.
    r.cleanup_stage();
    result?;
    let uid = opts.uid;
    if !r.old_version.is_empty() && r.old_version != r.new_version {
        let (o, n) = (r.old_version.clone(), r.new_version.clone());
        r.say(&format!(
            "Assistant réseau mis à jour : {o} -> {n} (utilisateur autorisé : uid {uid})."
        ));
    } else {
        let n = r.new_version.clone();
        r.say(&format!(
            "Assistant réseau installé : version {n} (utilisateur autorisé : uid {uid})."
        ));
    }
    let so = r.selftest_out.clone();
    r.say(&so);
    if opts.no_sandbox {
        r.say("ATTENTION : démon lancé SANS bac à sable (--no-sandbox, diagnostic) ; relancer sans l'option pour le rétablir.");
    }
    let log = l.log().display().to_string();
    r.say(&format!(
        "Journal : {log} ; état : fvctl net-helper status ; retrait : fv-net-helper-setup uninstall"
    ));
    Ok(())
}

/// Retrait de l'assistant.
pub fn uninstall(
    l: &Layout,
    owner: Owner,
    purge_logs: bool,
    dry_run: bool,
    sys: &mut dyn Sys,
    out: &mut dyn Write,
    check_root: bool,
) -> Result<(), String> {
    if check_root {
        require_root(dry_run, "fv-net-helper-setup uninstall")?;
    }
    let actions = plan_uninstall(l, purge_logs);
    if dry_run {
        let _ = writeln!(out, "[essai à blanc] rien n'est modifié.");
        for (i, a) in actions.iter().enumerate() {
            let _ = writeln!(out, "{:>2}. {}", i + 1, a.describe(l, None));
        }
        return Ok(());
    }
    let mut r = Runner {
        l,
        owner,
        sys,
        out,
        uid: 0,
        gid: 0,
        source: Vec::new(),
        source_sha: String::new(),
        stage: None,
        new_version: String::new(),
        old_version: String::new(),
        selftest_out: String::new(),
    };
    for a in &actions {
        r.exec(a)?;
    }
    r.say("Assistant réseau retiré. Les réseaux en pont ou hôte seul ne fonctionneront plus tant qu'il n'est pas réinstallé.");
    Ok(())
}
