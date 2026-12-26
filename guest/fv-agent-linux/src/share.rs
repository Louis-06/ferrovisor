//! Dossier partagé et transferts de fichiers (étape 16e), côté service (root).
//!
//! - **Montage** : le noyau monte CIFS par l'appel système `mount` (sans `mount.cifs`, donc sans
//!   `cifs-utils` : `ip=` évite toute résolution de nom, le mot de passe ne passe jamais sur une
//!   ligne de commande visible dans `ps`). Emplacement : `/media/ferrovisor-<nom>` (voir
//!   `docs/phase-16e.md` : GNOME Fichiers et Thunar listent les montages sous `/media`).
//!   Propriétaire : l'utilisateur principal de l'invité, accès réservé à lui (0700/0600).
//! - **virtio-fs (étape 19e)** : si l'hôte envoie `MountVirtiofs`, le dossier est monté par
//!   `mount -t virtiofs <étiquette>` (appel système, sans réseau ni mot de passe) au même
//!   point. Les transferts utilisent alors les étiquettes `fvtransfer` / `fvoutbox`. Le `Hello`
//!   annonce la fonction `virtiofs` seulement si le noyau la gère (compilée ou module présent) : sans
//!   elle, l'hôte reste en CIFS (réglage `cifs` ou `auto`).
//! - **Persistance** : la demande (dont le mot de passe, fichier root 0600 dans `/etc/ferrovisor`)
//!   est gardée pour remonter le dossier à chaque démarrage sans attendre l'hôte, en tâche de fond
//!   (jamais bloquant pour le démarrage ni l'arrêt). L'hôte la remplace ou l'efface à chaque connexion.
//! - **Transferts** : les partages `FerrovisorTransfer` (lecture) et `FerrovisorOutbox` (écriture)
//!   ne sont montés que le temps d'un transfert, sous `/run/ferrovisor/mnt/<n>`, propriété de
//!   l'utilisateur. La copie se fait dans un fil dont les identifiants de système de fichiers sont
//!   ceux de l'utilisateur (`setfsuid`) : aucune écriture ni lecture avec les droits de root.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use fv_agent_proto::{GuestMessage, HostMessage, Secret};

use crate::log::log;

pub const MEDIA_DIR: &str = "/media";
/// Préfixe du dossier de montage : `/media/ferrovisor-<nom>`. Un seul niveau sous `/media` : GLib
/// (donc GNOME Fichiers, Thunar, Nemo) n'affiche comme volume que les montages `/media/<x>`,
/// pas `/media/<x>/<y>` (vérifié sur Ubuntu 26.04 avec `gio mount -l`).
pub const MOUNT_PREFIX: &str = "ferrovisor-";

/// Point de montage du dossier partagé `name`.
pub fn mount_point(name: &str) -> PathBuf {
    Path::new(MEDIA_DIR).join(format!("{MOUNT_PREFIX}{name}"))
}
const RUN_DIR: &str = "/run/ferrovisor";
const MNT_DIR: &str = "/run/ferrovisor/mnt";
const STATE_FILE: &str = "/etc/ferrovisor/share.conf";
/// Dossier de l'utilisateur où arrivent les fichiers copiés sur le Mac, et ceux qui sont glissés
/// depuis le Mac s'il n'a pas de Bureau.
pub const INBOX_NAME: &str = "Ferrovisor";
const TRANSFER_SHARE: &str = "FerrovisorTransfer";
const OUTBOX_SHARE: &str = "FerrovisorOutbox";

// ---- comptes ------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
}

/// Comptes de `/etc/passwd` (nom:x:uid:gid:gecos:home:shell).
pub fn parse_passwd(text: &str) -> Vec<(Account, String)> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            if f.len() < 7 {
                return None;
            }
            Some((
                Account {
                    name: f[0].to_string(),
                    uid: f[2].parse().ok()?,
                    gid: f[3].parse().ok()?,
                    home: PathBuf::from(f[5]),
                },
                f[6].to_string(),
            ))
        })
        .collect()
}

/// Utilisateur principal : celui de la session graphique active, sinon le premier compte ordinaire
/// (uid 1000 à 59999, interpréteur de connexion réel, dossier personnel absolu) : le compte créé.
pub fn pick_user(passwd: &str, active_uid: Option<u32>) -> Option<Account> {
    let all = parse_passwd(passwd);
    if let Some(uid) = active_uid {
        if let Some((a, _)) = all.iter().find(|(a, _)| a.uid == uid && a.uid != 0) {
            return Some(a.clone());
        }
    }
    all.into_iter()
        .filter(|(a, sh)| {
            (1000..60000).contains(&a.uid)
                && a.home.is_absolute()
                && !sh.ends_with("nologin")
                && !sh.ends_with("/false")
        })
        .map(|(a, _)| a)
        .min_by_key(|a| a.uid)
}

pub fn main_user() -> Option<Account> {
    let text = fs::read_to_string("/etc/passwd").ok()?;
    pick_user(&text, crate::seat::active_user_uid())
}

// ---- noms et chemins ----------------------------------------------------------------------

/// Nom de dossier partagé accepté (devient `/media/ferrovisor-<nom>`).
pub fn valid_share_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 32
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Étiquette virtio-fs acceptée (celles de l'hôte : `fvshare`, `fvtransfer`, `fvoutbox`).
pub fn valid_tag(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 36
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Identifiant d'un dépôt ou d'un export (nom d'un sous-dossier du partage).
pub fn valid_id(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Élément de chemin sûr : ni vide, ni `.` ni `..`, ni séparateur ni octet nul.
pub fn valid_component(n: &str) -> bool {
    !n.is_empty() && n != "." && n != ".." && !n.contains(['/', '\\', '\0']) && n.len() <= 255
}

/// `\\10.0.2.4\Partage` -> (adresse IPv4, partage).
pub fn parse_unc(unc: &str) -> Option<(String, String)> {
    let rest = unc.strip_prefix("\\\\")?;
    let (host, share) = rest.split_once('\\')?;
    host.parse::<std::net::Ipv4Addr>().ok()?;
    if share.is_empty() || share.contains('\\') || share.chars().any(char::is_control) {
        return None;
    }
    Some((host.to_string(), share.to_string()))
}

/// `\\10.0.2.4\FerrovisorTransfer\<id>\<nom>` -> (id, nom).
pub fn parse_transfer_path(p: &str, share: &str) -> Option<(String, String)> {
    let rest = p.strip_prefix("\\\\")?;
    let mut it = rest.split('\\');
    let host = it.next()?;
    host.parse::<std::net::Ipv4Addr>().ok()?;
    if !it.next()?.eq_ignore_ascii_case(share) {
        return None;
    }
    let id = it.next()?;
    let name = it.next()?;
    if it.next().is_some() || !valid_id(id) || !valid_component(name) {
        return None;
    }
    Some((id.to_string(), name.to_string()))
}

/// Nom libre dans `dir` : `nom`, puis `stem (1).ext`, `stem (2).ext`…
pub fn unique_name(dir: &Path, name: &str) -> String {
    if fs::symlink_metadata(dir.join(name)).is_err() {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 1.. {
        let cand = format!("{stem} ({n}){ext}");
        if fs::symlink_metadata(dir.join(&cand)).is_err() {
            return cand;
        }
    }
    unreachable!()
}

// ---- table des montages -------------------------------------------------------------------

fn unescape_mountinfo(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(u8::is_ascii_digit) {
            let v = (b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0');
            out.push(v);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Montage de `target` d'après `/proc/self/mountinfo` : `Some(lecture seule ?)`.
pub fn mount_state_in(mountinfo: &str, target: &Path) -> Option<bool> {
    let want = target.to_string_lossy();
    mountinfo.lines().rev().find_map(|l| {
        let f: Vec<&str> = l.split(' ').collect();
        (f.len() > 6 && unescape_mountinfo(f[4]) == want)
            .then(|| f[5].split(',').any(|o| o == "ro"))
    })
}

fn mount_state(target: &Path) -> Option<bool> {
    mount_state_in(
        &fs::read_to_string("/proc/self/mountinfo").unwrap_or_default(),
        target,
    )
}

// ---- appels système -----------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn sys_mount(ip: &str, share: &str, target: &Path, ro: bool, data: &str) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let src = CString::new(format!("//{ip}/{share}"))?;
    let tgt = CString::new(target.as_os_str().as_bytes())?;
    let fs_type = CString::new("cifs")?;
    let data = CString::new(data)?;
    let mut flags = libc::MS_NOSUID | libc::MS_NODEV;
    if ro {
        flags |= libc::MS_RDONLY;
    }
    // SAFETY: chaînes C valides et terminées pendant l'appel.
    let r = unsafe {
        libc::mount(
            src.as_ptr(),
            tgt.as_ptr(),
            fs_type.as_ptr(),
            flags,
            data.as_ptr().cast(),
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn sys_mount(_: &str, _: &str, _: &Path, _: bool, _: &str) -> std::io::Result<()> {
    Err(std::io::Error::from_raw_os_error(libc::ENOSYS))
}

/// Monte le périphérique virtio-fs `tag` sur `target` (appel système `mount`, type `virtiofs`).
#[cfg(target_os = "linux")]
fn sys_mount_virtiofs(tag: &str, target: &Path, ro: bool) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let src = CString::new(tag)?;
    let tgt = CString::new(target.as_os_str().as_bytes())?;
    let fs_type = CString::new("virtiofs")?;
    let mut flags = libc::MS_NOSUID | libc::MS_NODEV;
    if ro {
        flags |= libc::MS_RDONLY;
    }
    // SAFETY: chaînes C valides et terminées pendant l'appel ; pas de données de montage.
    let r = unsafe {
        libc::mount(
            src.as_ptr(),
            tgt.as_ptr(),
            fs_type.as_ptr(),
            flags,
            std::ptr::null(),
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn sys_mount_virtiofs(_: &str, _: &Path, _: bool) -> std::io::Result<()> {
    Err(std::io::Error::from_raw_os_error(libc::ENOSYS))
}

/// Le noyau gère-t-il virtiofs ? Compilé dans le noyau, déjà chargé, ou module présent.
/// `release` : `uname -r`.
pub fn kernel_has_virtiofs(proc_filesystems: &str, release: &str, root: &Path) -> bool {
    if proc_filesystems
        .lines()
        .any(|l| l.split_whitespace().last() == Some("virtiofs"))
    {
        return true;
    }
    if release.is_empty() || release.contains('/') {
        return false;
    }
    for base in ["lib/modules", "usr/lib/modules"] {
        let dir = root.join(base).join(release);
        if fs::read_to_string(dir.join("modules.builtin"))
            .is_ok_and(|t| t.lines().any(|l| l.ends_with("fs/fuse/virtiofs.ko")))
        {
            return true;
        }
        for ext in ["ko", "ko.xz", "ko.zst", "ko.gz"] {
            if dir
                .join("kernel/fs/fuse")
                .join(format!("virtiofs.{ext}"))
                .is_file()
            {
                return true;
            }
        }
    }
    false
}

/// Fonctions annoncées à l'hôte dans le `Hello` : `virtiofs` si le noyau le gère.
pub fn features() -> Vec<String> {
    let release = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let filesystems = fs::read_to_string("/proc/filesystems").unwrap_or_default();
    let mut f = vec![fv_agent_proto::FEATURE_FOLDERS.to_string()];
    if kernel_has_virtiofs(&filesystems, release.trim(), Path::new("/")) {
        f.push(fv_agent_proto::FEATURE_VIRTIOFS.to_string());
    }
    f
}

/// Monte en virtio-fs, avec une seconde chance après `modprobe virtiofs` si le noyau ne connaît
/// pas encore le type.
fn mount_virtiofs_with_modprobe(tag: &str, target: &Path, ro: bool) -> Result<(), String> {
    match sys_mount_virtiofs(tag, target, ro) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::ENODEV) => {
            for dir in ["/usr/sbin", "/sbin", "/usr/bin", "/bin"] {
                let p = Path::new(dir).join("modprobe");
                if p.is_file() {
                    let _ = std::process::Command::new(p)
                        .args(["-q", "virtiofs"])
                        .status();
                    break;
                }
            }
            sys_mount_virtiofs(tag, target, ro).map_err(|e| explain_virtiofs(&e, tag))
        }
        Err(e) => Err(explain_virtiofs(&e, tag)),
    }
}

fn explain_virtiofs(e: &std::io::Error, tag: &str) -> String {
    match e.raw_os_error() {
        Some(libc::ENODEV) => "le noyau n'a pas virtiofs : réglez les dossiers partagés de la VM \
                               sur « cifs » (fvctl share backend)"
            .into(),
        Some(libc::EINVAL) | Some(libc::ENOENT) => format!(
            "périphérique virtio-fs « {tag} » introuvable : redémarrez la VM pour l'activer"
        ),
        _ => e.to_string(),
    }
}

#[cfg(target_os = "linux")]
fn sys_umount(target: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let tgt = CString::new(target.as_os_str().as_bytes())?;
    // SAFETY: chaîne C valide pendant l'appel.
    if unsafe { libc::umount2(tgt.as_ptr(), 0) } == 0 {
        return Ok(());
    }
    let first = std::io::Error::last_os_error();
    if first.raw_os_error() == Some(libc::EBUSY) {
        // Occupé : détaché paresseusement (les fichiers ouverts continuent, le point disparaît).
        // SAFETY: idem.
        if unsafe { libc::umount2(tgt.as_ptr(), libc::MNT_DETACH) } == 0 {
            return Ok(());
        }
    }
    Err(first)
}

#[cfg(not(target_os = "linux"))]
fn sys_umount(_: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from_raw_os_error(libc::ENOSYS))
}

/// Options CIFS (le mot de passe est le dernier, jamais journalisé).
pub fn cifs_data(ip: &str, user: &str, password: &str, acc: &Account, ro: bool) -> String {
    let (fm, dm) = if ro {
        ("0400", "0500")
    } else {
        ("0600", "0700")
    };
    format!(
        "ip={ip},username={user},uid={},gid={},file_mode={fm},dir_mode={dm},nounix,serverino,\
         password={}",
        acc.uid,
        acc.gid,
        password.replace(',', ",,")
    )
}

fn explain(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(libc::ENODEV) => "le noyau n'a pas le module CIFS (paquet noyau « extra » ou \
                               cifs-utils à installer)"
            .into(),
        Some(libc::EACCES) | Some(libc::EPERM) => "identifiants refusés par le serveur SMB".into(),
        Some(libc::ENOENT) => "partage introuvable côté Mac".into(),
        Some(libc::ECONNREFUSED)
        | Some(libc::EHOSTDOWN)
        | Some(libc::EHOSTUNREACH)
        | Some(libc::ENETUNREACH)
        | Some(libc::ETIMEDOUT) => {
            "serveur SMB du Mac injoignable (Samba absent ou réseau non prêt)".into()
        }
        _ => e.to_string(),
    }
}

/// Monte (CIFS) avec une seconde chance après `modprobe cifs` si le noyau ne connaît pas le type.
fn mount_with_modprobe(
    ip: &str,
    share: &str,
    target: &Path,
    ro: bool,
    data: &str,
) -> Result<(), String> {
    match sys_mount(ip, share, target, ro, data) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::ENODEV) => {
            for dir in ["/usr/sbin", "/sbin", "/usr/bin", "/bin"] {
                let p = Path::new(dir).join("modprobe");
                if p.is_file() {
                    let _ = std::process::Command::new(p).args(["-q", "cifs"]).status();
                    break;
                }
            }
            sys_mount(ip, share, target, ro, data).map_err(|e| explain(&e))
        }
        Err(e) => Err(explain(&e)),
    }
}

// ---- dossier partagé monté en permanence --------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
pub struct ShareCfg {
    pub unc: String,
    pub user: String,
    pub password: String,
    pub name: String,
    pub read_only: bool,
    /// Étiquette virtio-fs : si présente, le dossier est monté en virtiofs (unc, user et password
    /// sont alors vides et sans objet).
    pub virtiofs_tag: Option<String>,
}

impl std::fmt::Debug for ShareCfg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShareCfg")
            .field("unc", &self.unc)
            .field("name", &self.name)
            .field("read_only", &self.read_only)
            .field("virtiofs_tag", &self.virtiofs_tag)
            .finish_non_exhaustive()
    }
}

impl ShareCfg {
    fn to_text(&self) -> String {
        let mut t = format!(
            "unc={}\nuser={}\npassword={}\nname={}\nread_only={}\n",
            self.unc, self.user, self.password, self.name, self.read_only
        );
        if let Some(tag) = &self.virtiofs_tag {
            t.push_str(&format!("virtiofs_tag={tag}\n"));
        }
        t
    }

    pub fn from_text(t: &str) -> Option<Self> {
        let get = |k: &str| {
            t.lines()
                .find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
        };
        let c = Self {
            unc: get("unc")?.to_string(),
            user: get("user")?.to_string(),
            password: get("password")?.to_string(),
            name: get("name")?.to_string(),
            read_only: get("read_only")? == "true",
            virtiofs_tag: get("virtiofs_tag").map(str::to_string),
        };
        c.check().ok()?;
        Some(c)
    }

    fn check(&self) -> Result<(), String> {
        if !valid_share_name(&self.name) {
            return Err("nom de dossier invalide".into());
        }
        if let Some(tag) = &self.virtiofs_tag {
            return if valid_tag(tag) {
                Ok(())
            } else {
                Err("étiquette virtio-fs invalide".into())
            };
        }
        parse_unc(&self.unc).ok_or("chemin SMB invalide")?;
        if self.user.is_empty()
            || self.user.chars().any(char::is_control)
            || self.user.contains([',', '='])
        {
            return Err("nom d'utilisateur SMB invalide".into());
        }
        if self.password.is_empty() || self.password.chars().any(char::is_control) {
            return Err("mot de passe SMB invalide".into());
        }
        Ok(())
    }
}

fn state_path() -> PathBuf {
    PathBuf::from(std::env::var("FV_AGENT_STATE_FILE").unwrap_or_else(|_| STATE_FILE.to_string()))
}

fn save_cfgs(all: &[ShareCfg]) {
    let p = state_path();
    match all {
        [] => {
            let _ = fs::remove_file(&p);
        }
        all => {
            let text: Vec<String> = all.iter().map(ShareCfg::to_text).collect();
            if let Some(d) = p.parent() {
                let _ = fs::DirBuilder::new().recursive(true).mode(0o700).create(d);
            }
            let tmp = p.with_extension("tmp");
            let r = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)
                .and_then(|mut f| f.write_all(text.join("\n").as_bytes()))
                .and_then(|()| fs::rename(&tmp, &p));
            if let Err(e) = r {
                log("WARN", &format!("état du partage non enregistré : {e}"));
            }
        }
    }
}

/// Dossiers mémorisés, séparés par une ligne vide.
fn parse_cfgs(text: &str) -> Vec<ShareCfg> {
    text.split("\n\n").filter_map(ShareCfg::from_text).collect()
}

/// Dossiers voulus par l'hôte.
fn current() -> std::sync::MutexGuard<'static, Vec<ShareCfg>> {
    static C: Mutex<Vec<ShareCfg>> = Mutex::new(Vec::new());
    C.lock().unwrap_or_else(|p| p.into_inner())
}

/// Ajoute ou remplace `c` ; renvoie les noms des dossiers qui ne sont ni `c` ni dans `others`.
fn replace_cfg(all: &mut Vec<ShareCfg>, c: &ShareCfg, others: &[String]) -> Vec<String> {
    let mut gone = Vec::new();
    all.retain(|k| {
        let keep = others.contains(&k.name);
        if !keep && k.name != c.name {
            gone.push(k.name.clone());
        }
        keep && k.name != c.name
    });
    all.push(c.clone());
    gone
}

/// Une génération par nom de partage : une nouvelle demande (montage ou démontage) arrête les
/// essais en cours pour ce nom, sans toucher à ceux des autres.
#[derive(Default)]
struct Generations(HashMap<String, u64>);

impl Generations {
    fn bump(&mut self, name: &str) -> u64 {
        let g = self.0.entry(name.to_string()).or_insert(0);
        *g += 1;
        *g
    }

    fn bump_all(&mut self) {
        self.0.values_mut().for_each(|g| *g += 1);
    }

    fn is_current(&self, name: &str, g: u64) -> bool {
        self.0.get(name) == Some(&g)
    }
}

fn generations() -> std::sync::MutexGuard<'static, Generations> {
    static G: OnceLock<Mutex<Generations>> = OnceLock::new();
    G.get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

/// Que faire d'un montage qui aboutit après avoir été remplacé par une autre demande.
#[derive(Debug, PartialEq, Eq)]
enum Late {
    /// Ce qui est monté est ce qui est voulu.
    Keep,
    /// Démonté ou remplacé entre-temps.
    Remove,
    /// Même nom, autres réglages : les reposer.
    Restore,
}

fn late_mount(mounted: &ShareCfg, wanted: Option<&ShareCfg>) -> Late {
    match wanted {
        Some(w) if w == mounted => Late::Keep,
        Some(w) if w.name == mounted.name => Late::Restore,
        _ => Late::Remove,
    }
}

/// Monte (ou remonte) `c` pour `acc`. Idempotent : déjà monté avec le même mode, rien à faire.
pub fn mount_folder(c: &ShareCfg, acc: &Account) -> Result<PathBuf, String> {
    c.check()?;
    let target = mount_point(&c.name);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(&target)
        .map_err(|e| format!("création de {} : {e}", target.display()))?;
    if let Some(ro) = mount_state(&target) {
        if ro == c.read_only && fs::read_dir(&target).is_ok() {
            return Ok(target);
        }
        // Mode différent (lecture seule changée) ou montage périmé : on remonte.
        sys_umount(&target).map_err(|e| format!("démontage de {} : {e}", target.display()))?;
    }
    if let Some(tag) = &c.virtiofs_tag {
        mount_virtiofs_with_modprobe(tag, &target, c.read_only)?;
        return Ok(target);
    }
    let (ip, share) = parse_unc(&c.unc).ok_or("chemin SMB invalide")?;
    let data = cifs_data(&ip, &c.user, &c.password, acc, c.read_only);
    mount_with_modprobe(&ip, &share, &target, c.read_only, &data)?;
    Ok(target)
}

pub fn unmount_folder(name: &str) -> Result<(), String> {
    let target = mount_point(name);
    if mount_state(&target).is_some() {
        sys_umount(&target).map_err(|e| format!("démontage de {} : {e}", target.display()))?;
    }
    // Retire le dossier vide du point de montage (jamais un dossier non vide).
    let _ = fs::remove_dir(&target);
    Ok(())
}

fn mounted_names() -> Vec<String> {
    let mi = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let prefix = format!("{MEDIA_DIR}/{MOUNT_PREFIX}");
    mi.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(' ').collect();
            let mp = unescape_mountinfo(f.get(4)?);
            let n = mp.strip_prefix(&prefix)?;
            (valid_share_name(n)
                && (l.contains(" - cifs ") || l.contains(" - virtiofs "))
                && fs::symlink_metadata(&mp).is_ok())
            .then(|| n.to_string())
        })
        .collect()
}

fn result(name: &str, r: Result<String, String>) -> GuestMessage {
    match r {
        Ok(m) => GuestMessage::MountResult {
            ok: true,
            letter: name.to_string(),
            message: m,
        },
        Err(m) => GuestMessage::MountResult {
            ok: false,
            letter: name.to_string(),
            message: m,
        },
    }
}

/// Essais successifs en tâche de fond (réseau pas encore prêt au démarrage, hôte absent) : le
/// démarrage et l'arrêt de l'invité n'attendent jamais.
fn mount_in_background(c: ShareCfg, tx: Option<SyncSender<GuestMessage>>) {
    let generation = generations().bump(&c.name);
    let _ = std::thread::Builder::new()
        .name("fv-mount".into())
        .spawn(move || {
            let delays = [0u64, 2, 4, 8, 15, 30, 60, 120];
            let mut last = String::new();
            for d in delays {
                std::thread::sleep(Duration::from_secs(d));
                if !generations().is_current(&c.name, generation) {
                    return;
                }
                let Some(acc) = main_user() else {
                    last = "aucun utilisateur ordinaire dans l'invité".into();
                    continue;
                };
                let mounted = mount_folder(&c, &acc);
                // Démontage ou nouvelle demande pendant le montage.
                if !generations().is_current(&c.name, generation) {
                    if mounted.is_ok() {
                        let wanted = current().iter().find(|w| w.name == c.name).cloned();
                        let r = match (late_mount(&c, wanted.as_ref()), &wanted) {
                            (Late::Remove, _) => unmount_folder(&c.name),
                            (Late::Restore, Some(w)) => mount_folder(w, &acc).map(drop),
                            _ => Ok(()),
                        };
                        if let Err(e) = r {
                            log("WARN", &format!("montage remplacé de « {} » : {e}", c.name));
                        }
                    }
                    return;
                }
                match mounted {
                    Ok(p) => {
                        log("INFO", &format!("dossier partagé monté : {}", p.display()));
                        if let Some(tx) = &tx {
                            let _ = tx.try_send(result(&c.name, Ok(p.display().to_string())));
                        }
                        return;
                    }
                    Err(e) => {
                        log("WARN", &format!("montage de « {} » : {e}", c.name));
                        last = e;
                    }
                }
            }
            if let Some(tx) = &tx {
                let _ = tx.try_send(result(&c.name, Err(last)));
            }
        });
}

/// Au démarrage du service : remonte les dossiers mémorisés.
pub fn start() {
    let _ = fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(RUN_DIR);
    let saved = parse_cfgs(&fs::read_to_string(state_path()).unwrap_or_default());
    current().clone_from(&saved);
    for c in saved {
        log(
            "INFO",
            &format!("dossier partagé mémorisé : « {} »", c.name),
        );
        mount_in_background(c, None);
    }
}

/// `MountFolder` : mémorise, puis monte (essais en tâche de fond ; le premier résultat est
/// renvoyé à l'hôte).
pub fn handle_mount(
    unc: &str,
    user: &str,
    password: &Secret,
    name: &str,
    read_only: bool,
    others: &[String],
    tx: &SyncSender<GuestMessage>,
) {
    let c = ShareCfg {
        unc: unc.to_string(),
        user: user.to_string(),
        password: password.expose().to_string(),
        name: name.to_string(),
        read_only,
        virtiofs_tag: None,
    };
    install_cfg(c, others, tx);
}

/// `MountVirtiofs` : même chose, par virtio-fs.
pub fn handle_mount_virtiofs(
    tag: &str,
    name: &str,
    read_only: bool,
    others: &[String],
    tx: &SyncSender<GuestMessage>,
) {
    let c = ShareCfg {
        unc: String::new(),
        user: String::new(),
        password: String::new(),
        name: name.to_string(),
        read_only,
        virtiofs_tag: Some(tag.to_string()),
    };
    install_cfg(c, others, tx);
}

fn install_cfg(c: ShareCfg, others: &[String], tx: &SyncSender<GuestMessage>) {
    let name = c.name.clone();
    if let Err(e) = c.check() {
        let _ = tx.try_send(result(&name, Err(e)));
        return;
    }
    let gone = {
        let mut all = current();
        let gone = replace_cfg(&mut all, &c, others);
        save_cfgs(&all);
        gone
    };
    for n in gone {
        generations().bump(&n);
        let _ = unmount_folder(&n);
    }
    // Réponse rapide : un premier essai tout de suite dans un fil, les suivants en retrait.
    mount_in_background(c, Some(tx.clone()));
}

/// `UnmountFolder`.
pub fn handle_unmount(name: &str, tx: &SyncSender<GuestMessage>) {
    if name.is_empty() {
        generations().bump_all();
    } else {
        generations().bump(name);
    }
    let tx = tx.clone();
    let name = name.to_string();
    let _ = std::thread::Builder::new()
        .name("fv-umount".into())
        .spawn(move || {
            let mut names = Vec::new();
            if name.is_empty() {
                names.extend(current().drain(..).map(|c| c.name));
                for n in mounted_names() {
                    if !names.contains(&n) {
                        names.push(n);
                    }
                }
                save_cfgs(&[]);
            } else if valid_share_name(&name) {
                let mut all = current();
                all.retain(|c| c.name != name);
                save_cfgs(&all);
                names.push(name.clone());
            } else {
                let _ = tx.try_send(result(&name, Err("nom de dossier invalide".into())));
                return;
            }
            let mut err = None;
            for n in &names {
                if let Err(e) = unmount_folder(n) {
                    err = Some(e);
                }
            }
            let _ = tx.try_send(result(
                &name,
                match err {
                    None => Ok("démonté".into()),
                    Some(e) => Err(e),
                },
            ));
        });
}

// ---- identifiants de transfert ------------------------------------------------------------

#[derive(Clone)]
enum TransferCreds {
    Cifs {
        ip: String,
        user: String,
        password: String,
    },
    /// virtio-fs : étiquettes du partage de transfert (lecture) et de la boîte d'envoi.
    Virtiofs {
        transfer_tag: String,
        outbox_tag: String,
    },
}

fn transfer_creds() -> &'static Mutex<Option<TransferCreds>> {
    static C: OnceLock<Mutex<Option<TransferCreds>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

/// `MountTransfer` : mémorise les identifiants (en mémoire seulement) ; les partages sont montés
/// à la demande.
pub fn handle_transfer(unc: &str, user: &str, password: &Secret, tx: &SyncSender<GuestMessage>) {
    let ok = parse_unc(unc).filter(|_| {
        !user.is_empty()
            && !user.contains([',', '=', '\n'])
            && !password.expose().is_empty()
            && !password.expose().chars().any(char::is_control)
    });
    let msg = match ok {
        Some((ip, _)) => {
            *transfer_creds().lock().unwrap_or_else(|p| p.into_inner()) =
                Some(TransferCreds::Cifs {
                    ip,
                    user: user.to_string(),
                    password: password.expose().to_string(),
                });
            GuestMessage::TransferResult {
                ok: true,
                message: "transferts prêts".into(),
            }
        }
        None => GuestMessage::TransferResult {
            ok: false,
            message: "demande de connexion invalide".into(),
        },
    };
    let _ = tx.try_send(msg);
}

/// `MountTransferVirtiofs` : mémorise les étiquettes ; montées à la demande, le temps d'un transfert.
pub fn handle_transfer_virtiofs(
    transfer_tag: &str,
    outbox_tag: &str,
    tx: &SyncSender<GuestMessage>,
) {
    let msg = if valid_tag(transfer_tag) && valid_tag(outbox_tag) {
        *transfer_creds().lock().unwrap_or_else(|p| p.into_inner()) =
            Some(TransferCreds::Virtiofs {
                transfer_tag: transfer_tag.to_string(),
                outbox_tag: outbox_tag.to_string(),
            });
        GuestMessage::TransferResult {
            ok: true,
            message: "transferts prêts (virtio-fs)".into(),
        }
    } else {
        GuestMessage::TransferResult {
            ok: false,
            message: "étiquettes virtio-fs invalides".into(),
        }
    };
    let _ = tx.try_send(msg);
}

// ---- identité du fil de copie -------------------------------------------------------------

/// Donne au fil courant les droits de système de fichiers de `acc` (groupes compris). Irréversible
/// pour ce fil, qui ne sert qu'à un transfert.
#[cfg(target_os = "linux")]
pub(crate) fn become_user(acc: &Account) -> std::io::Result<()> {
    use std::ffi::CString;
    let cname = CString::new(acc.name.clone())?;
    let mut groups = vec![0 as libc::gid_t; 64];
    let mut n: libc::c_int = groups.len() as libc::c_int;
    // SAFETY: tampon de `n` entrées, `n` mis à jour par l'appel.
    let r = unsafe { libc::getgrouplist(cname.as_ptr(), acc.gid, groups.as_mut_ptr(), &mut n) };
    if r < 0 {
        groups = vec![acc.gid];
        n = 1;
    }
    groups.truncate(n.max(1) as usize);
    // SAFETY: appels système bruts : ils ne concernent que le fil appelant (pas de diffusion).
    unsafe {
        if libc::syscall(libc::SYS_setgroups, groups.len(), groups.as_ptr()) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        libc::setfsgid(acc.gid);
        libc::setfsuid(acc.uid);
        if libc::setfsuid(u32::MAX) as u32 != acc.uid {
            return Err(std::io::Error::other("changement d'identité refusé"));
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn become_user(_: &Account) -> std::io::Result<()> {
    Ok(())
}

// ---- copie --------------------------------------------------------------------------------

#[derive(Debug)]
pub enum CopyError {
    Cancelled,
    Io(String),
}

impl std::fmt::Display for CopyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("annulé"),
            Self::Io(s) => f.write_str(s),
        }
    }
}

fn io_err(ctx: &str, e: std::io::Error) -> CopyError {
    CopyError::Io(format!("{ctx} : {e}"))
}

pub struct Ctl<'a> {
    pub cancel: &'a AtomicBool,
    pub done: u64,
    pub total: u64,
    pub report: &'a dyn Fn(u64, u64),
    last: Instant,
    /// Éléments créés (pour tout défaire en cas d'échec ou d'annulation).
    pub created: Vec<PathBuf>,
}

impl<'a> Ctl<'a> {
    pub fn new(cancel: &'a AtomicBool, total: u64, report: &'a dyn Fn(u64, u64)) -> Self {
        Self {
            cancel,
            done: 0,
            total,
            report,
            last: Instant::now() - Duration::from_secs(1),
            created: Vec::new(),
        }
    }

    fn tick(&mut self, force: bool) -> Result<(), CopyError> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(CopyError::Cancelled);
        }
        if force || self.last.elapsed() >= Duration::from_millis(250) {
            self.last = Instant::now();
            (self.report)(self.done, self.total);
        }
        Ok(())
    }
}

const MAX_DEPTH: usize = 64;

/// Taille totale d'un arbre (liens symboliques et fichiers spéciaux ignorés).
pub fn tree_size(p: &Path, depth: usize) -> u64 {
    let Ok(m) = fs::symlink_metadata(p) else {
        return 0;
    };
    if m.is_file() {
        m.len()
    } else if m.is_dir() && depth < MAX_DEPTH {
        fs::read_dir(p)
            .map(|rd| rd.flatten().map(|e| tree_size(&e.path(), depth + 1)).sum())
            .unwrap_or(0)
    } else {
        0
    }
}

fn copy_file(src: &Path, dst: &Path, ctl: &mut Ctl<'_>) -> Result<(), CopyError> {
    let mut input =
        fs::File::open(src).map_err(|e| io_err(&format!("lecture de {}", src.display()), e))?;
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o644)
        .open(dst)
        .map_err(|e| io_err(&format!("création de {}", dst.display()), e))?;
    ctl.created.push(dst.to_path_buf());
    let mut buf = vec![0u8; 1 << 20];
    loop {
        ctl.tick(false)?;
        let n = input
            .read(&mut buf)
            .map_err(|e| io_err(&format!("lecture de {}", src.display()), e))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])
            .map_err(|e| io_err(&format!("écriture de {}", dst.display()), e))?;
        ctl.done += n as u64;
    }
    out.flush().map_err(|e| io_err("écriture", e))?;
    Ok(())
}

/// Nom sous lequel copier `real`, et s'il a fallu le changer : le Mac n'accepte que de l'UTF-8,
/// les octets qui n'en sont pas deviennent « \u{fffd} » plutôt que de perdre le fichier.
fn copy_name(real: &std::ffi::OsStr) -> (String, bool) {
    match real.to_str() {
        Some(n) => (n.to_string(), false),
        None => {
            let mut n = real.to_string_lossy().into_owned();
            // Marge sous les 255 octets pour le suffixe d'un doublon.
            while n.len() > 240 {
                n.pop();
            }
            (n, true)
        }
    }
}

fn copy_node(src: &Path, dst: &Path, ctl: &mut Ctl<'_>, depth: usize) -> Result<(), CopyError> {
    ctl.tick(false)?;
    let m = fs::symlink_metadata(src).map_err(|e| io_err(&format!("{}", src.display()), e))?;
    if m.is_file() {
        copy_file(src, dst, ctl)
    } else if m.is_dir() {
        if depth >= MAX_DEPTH {
            return Err(CopyError::Io("dossiers trop imbriqués".into()));
        }
        fs::DirBuilder::new()
            .mode(0o755)
            .create(dst)
            .map_err(|e| io_err(&format!("création de {}", dst.display()), e))?;
        ctl.created.push(dst.to_path_buf());
        let mut names: Vec<(bool, String, std::ffi::OsString)> = fs::read_dir(src)
            .map_err(|e| io_err(&format!("lecture de {}", src.display()), e))?
            .flatten()
            .map(|e| {
                let real = e.file_name();
                let (name, renamed) = copy_name(&real);
                (renamed, name, real)
            })
            .collect();
        // Les noms intacts d'abord : un nom remplacé ne doit pas prendre leur place.
        names.sort();
        for (renamed, mut n, real) in names {
            if !valid_component(&n) {
                log("WARN", &format!("nom ignoré : {n:?}"));
                continue;
            }
            if renamed {
                n = unique_name(dst, &n);
                log(
                    "WARN",
                    &format!("nom non UTF-8 {real:?} copié sous « {n} »"),
                );
            }
            copy_node(&src.join(&real), &dst.join(&n), ctl, depth + 1)?;
        }
        Ok(())
    } else {
        // Lien symbolique, périphérique, tube… : jamais copiés ni suivis.
        log(
            "WARN",
            &format!("élément spécial ignoré : {}", src.display()),
        );
        Ok(())
    }
}

/// Copie `src` (fichier ou dossier) dans `dst_dir` sous un nom libre dérivé de `name`. Renvoie le
/// nom final. Tout ce qui a été créé est retiré en cas d'échec ou d'annulation. Jamais d'écrasement
/// (création exclusive), jamais de lien suivi.
pub fn copy_item(
    src: &Path,
    dst_dir: &Path,
    name: &str,
    ctl: &mut Ctl<'_>,
) -> Result<String, CopyError> {
    if !valid_component(name) {
        return Err(CopyError::Io(format!("nom refusé : {name:?}")));
    }
    let before = ctl.created.len();
    let mut attempt = unique_name(dst_dir, name);
    let mut tries = 0;
    loop {
        let dst = dst_dir.join(&attempt);
        match copy_node(src, &dst, ctl, 0) {
            Ok(()) => return Ok(attempt),
            Err(CopyError::Io(m))
                if tries < 5 && ctl.created.len() == before && m.contains("File exists") =>
            {
                // Course avec un autre créateur : nom suivant.
                tries += 1;
                attempt = unique_name(dst_dir, &format!("{attempt}x"));
            }
            Err(e) => {
                for p in ctl.created.drain(before..).rev() {
                    let _ = match fs::symlink_metadata(&p) {
                        Ok(m) if m.is_dir() => fs::remove_dir(&p),
                        Ok(_) => fs::remove_file(&p),
                        Err(_) => Ok(()),
                    };
                }
                return Err(e);
            }
        }
    }
}

// ---- tâches : glisser-déposer, presse-papiers de fichiers, récupération -------------------

fn cancels() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
    static C: OnceLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `ExportCancel` : annule le transfert `id` en cours.
pub fn cancel(id: &str) {
    if let Some(f) = cancels().lock().unwrap_or_else(|p| p.into_inner()).get(id) {
        f.store(true, Ordering::SeqCst);
    }
}

struct TempMount {
    target: PathBuf,
}

impl Drop for TempMount {
    fn drop(&mut self) {
        let _ = sys_umount(&self.target);
        let _ = fs::remove_dir(&self.target);
    }
}

fn temp_mount(share: &str, ro: bool, acc: &Account) -> Result<TempMount, String> {
    let c = transfer_creds()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .ok_or("partage de transfert non connecté (identifiants non reçus)")?;
    static N: AtomicU64 = AtomicU64::new(0);
    let _ = fs::DirBuilder::new()
        .recursive(true)
        .mode(0o711)
        .create(MNT_DIR);
    let _ = fs::set_permissions(MNT_DIR, fs::Permissions::from_mode(0o711));
    let target = Path::new(MNT_DIR).join(format!(
        "{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&target)
        .map_err(|e| format!("création de {} : {e}", target.display()))?;
    let m = TempMount {
        target: target.clone(),
    };
    match &c {
        TransferCreds::Cifs { ip, user, password } => {
            let data = cifs_data(ip, user, password, acc, ro);
            mount_with_modprobe(ip, share, &target, ro, &data)?;
        }
        TransferCreds::Virtiofs {
            transfer_tag,
            outbox_tag,
        } => {
            let tag = if share == TRANSFER_SHARE {
                transfer_tag
            } else {
                outbox_tag
            };
            mount_virtiofs_with_modprobe(tag, &target, ro)?;
        }
    }
    Ok(m)
}

fn spawn_job(id: &str, f: impl FnOnce(Arc<AtomicBool>) + Send + 'static) {
    let flag = Arc::new(AtomicBool::new(false));
    cancels()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(id.to_string(), flag.clone());
    let id = id.to_string();
    let r = std::thread::Builder::new()
        .name("fv-transfer".into())
        .spawn(move || {
            f(flag);
            cancels()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&id);
        });
    if r.is_err() {
        log("ERROR", "fil de transfert impossible");
    }
}

fn progress_sender(tx: &SyncSender<GuestMessage>, id: &str) -> impl Fn(u64, u64) {
    let (tx, id) = (tx.clone(), id.to_string());
    move |done, total| {
        let _ = tx.try_send(GuestMessage::ExportProgress {
            id: id.clone(),
            done_bytes: done,
            total_bytes: total,
        });
    }
}

/// Résultat d'une arrivée de fichiers dans l'invité.
pub struct Arrived {
    pub dir: PathBuf,
    /// `dir` est le Bureau de l'utilisateur.
    pub desktop: bool,
    pub paths: Vec<PathBuf>,
}

/// Nom du dossier Bureau dans `~/.config/user-dirs.dirs` (`XDG_DESKTOP_DIR="$HOME/Bureau"`),
/// relatif au dossier personnel. Le Bureau désactivé (`"$HOME/"`) ou placé ailleurs est ignoré.
fn parse_desktop_dir(text: &str) -> Option<PathBuf> {
    let v = text
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix("XDG_DESKTOP_DIR="))?;
    let rel = Path::new(v.trim().trim_matches('"').strip_prefix("$HOME/")?);
    let plain = rel
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)));
    (plain && rel.components().next().is_some()).then(|| rel.to_path_buf())
}

/// Petit fichier texte de l'utilisateur : ni périphérique, ni tube (la lecture ne finirait jamais), 64 Kio au plus.
fn read_small(p: &Path) -> Option<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(p)
        .ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let mut s = String::new();
    f.take(64 * 1024).read_to_string(&mut s).ok()?;
    Some(s)
}

/// Bureau de l'utilisateur, s'il existe : vrai dossier (pas un lien) qui lui appartient.
fn desktop_dir(acc: &Account) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let configured = read_small(&acc.home.join(".config/user-dirs.dirs"));
    let names = match &configured {
        Some(t) => vec![parse_desktop_dir(t)?],
        None => vec!["Desktop".into(), "Bureau".into()],
    };
    names
        .into_iter()
        .map(|n| acc.home.join(n))
        .find(|d| fs::symlink_metadata(d).is_ok_and(|m| m.is_dir() && m.uid() == acc.uid))
}

/// Phrase affichée par l'app à la fin d'un dépôt.
fn arrival_message(a: &Arrived) -> String {
    let place = if a.desktop {
        "sur le Bureau".to_string()
    } else {
        format!("dans {}", a.dir.display())
    };
    match a.paths.as_slice() {
        [one] => format!(
            "{} copié {place}",
            one.file_name().unwrap_or_default().to_string_lossy()
        ),
        many => format!("{} éléments copiés {place}", many.len()),
    }
}

/// Copie les éléments `paths` (UNC du partage de transfert) sur le Bureau de l'utilisateur
/// (`to_desktop`, s'il en a un) ou dans `~/Ferrovisor`.
pub fn receive(
    paths: &[String],
    to_desktop: bool,
    acc: &Account,
    cancel: &AtomicBool,
    report: &(dyn Fn(u64, u64) + Sync),
) -> Result<Arrived, String> {
    let mut items = Vec::new();
    for p in paths {
        items.push(
            parse_transfer_path(p, TRANSFER_SHARE)
                .ok_or_else(|| format!("chemin de transfert refusé : {p}"))?,
        );
    }
    if items.is_empty() {
        return Err("aucun fichier".into());
    }
    let mnt = temp_mount(TRANSFER_SHARE, true, acc)?;
    let acc2 = acc.clone();
    let root = mnt.target.clone();
    let cancel_flag = cancel;
    // Fil dédié aux droits de l'utilisateur ; `scope` pour emprunter les références.
    std::thread::scope(|s| {
        s.spawn(|| -> Result<Arrived, String> {
            become_user(&acc2).map_err(|e| format!("identité de l'utilisateur : {e}"))?;
            let desktop = to_desktop.then(|| desktop_dir(&acc2)).flatten();
            let on_desktop = desktop.is_some();
            let inbox = desktop.unwrap_or_else(|| acc2.home.join(INBOX_NAME));
            match fs::DirBuilder::new().mode(0o755).create(&inbox) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("création de {} : {e}", inbox.display())),
            }
            // Le dossier doit appartenir à l'utilisateur et ne pas être un lien : sinon refus.
            let meta = fs::symlink_metadata(&inbox).map_err(|e| e.to_string())?;
            if !meta.is_dir() {
                return Err(format!("{} n'est pas un dossier", inbox.display()));
            }
            let total: u64 = items
                .iter()
                .map(|(id, n)| tree_size(&root.join(id).join(n), 0))
                .sum();
            let mut ctl = Ctl::new(cancel_flag, total, report);
            let mut out = Vec::new();
            for (id, name) in &items {
                let src = root.join(id).join(name);
                match copy_item(&src, &inbox, name, &mut ctl) {
                    Ok(final_name) => out.push(inbox.join(final_name)),
                    Err(e) => {
                        // Tout ce qui a déjà été livré par ce dépôt est retiré aussi.
                        for p in out.drain(..) {
                            let _ = remove_tree(&p);
                        }
                        return Err(e.to_string());
                    }
                }
            }
            ctl.tick(true).ok();
            Ok(Arrived {
                dir: inbox,
                desktop: on_desktop,
                paths: out,
            })
        })
        .join()
        .unwrap_or_else(|_| Err("panique du fil de copie".into()))
    })
}

fn remove_tree(p: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(p),
        Ok(_) => fs::remove_file(p),
        Err(_) => Ok(()),
    }
}

/// Crée un transfert pour `DropFiles` ou `ClipboardPutFiles` : copie, puis annonce le résultat.
/// `after` reçoit les chemins arrivés (URI du presse-papiers) et renvoie une remarque.
pub fn handle_receive(
    id: &str,
    paths: Vec<String>,
    to_desktop: bool,
    tx: &SyncSender<GuestMessage>,
    done: impl FnOnce(Result<Arrived, String>, &SyncSender<GuestMessage>) + Send + 'static,
) {
    let (tx, id2) = (tx.clone(), id.to_string());
    spawn_job(id, move |cancel| {
        let r = match main_user() {
            None => Err("aucun utilisateur ordinaire dans l'invité".to_string()),
            Some(acc) => {
                let report = progress_sender(&tx, &id2);
                receive(&paths, to_desktop, &acc, &cancel, &report)
            }
        };
        done(r, &tx);
    });
}

/// `FetchFiles` : copie des chemins de l'invité vers la boîte d'envoi (lus avec les droits de
/// l'utilisateur principal).
pub fn handle_fetch(id: &str, paths: Vec<String>, tx: &SyncSender<GuestMessage>) {
    let (tx, id2) = (tx.clone(), id.to_string());
    spawn_job(id, move |cancel| {
        let fail = |m: String| {
            let _ = tx.send(GuestMessage::ExportResult {
                id: id2.clone(),
                ok: false,
                message: m,
                items: Vec::new(),
            });
        };
        if !valid_id(&id2) {
            return fail("identifiant d'export invalide".into());
        }
        let Some(acc) = main_user() else {
            return fail("aucun utilisateur ordinaire dans l'invité".into());
        };
        let mnt = match temp_mount(OUTBOX_SHARE, false, &acc) {
            Ok(m) => m,
            Err(e) => return fail(e),
        };
        let report = progress_sender(&tx, &id2);
        let root = mnt.target.clone();
        let acc2 = acc.clone();
        let r: Result<Vec<String>, String> = std::thread::scope(|s| {
            s.spawn(|| {
                become_user(&acc2).map_err(|e| format!("identité de l'utilisateur : {e}"))?;
                let mut srcs = Vec::new();
                for p in &paths {
                    let path = Path::new(p);
                    if !path.is_absolute() || p.contains('\0') {
                        return Err(format!("chemin non absolu : {p}"));
                    }
                    // Un lien donné explicitement est suivi (droits de l'utilisateur) : le
                    // contenu des dossiers, lui, n'est jamais suivi.
                    let real = fs::canonicalize(path).map_err(|e| format!("{p} : {e}"))?;
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .or_else(|| real.file_name().and_then(|n| n.to_str()))
                        .ok_or_else(|| format!("nom illisible : {p}"))?
                        .to_string();
                    srcs.push((real, name));
                }
                let dir = root.join(&id2);
                match fs::DirBuilder::new().mode(0o700).create(&dir) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(format!("boîte d'envoi : {e}")),
                }
                let total: u64 = srcs.iter().map(|(p, _)| tree_size(p, 0)).sum();
                let mut ctl = Ctl::new(&cancel, total, &report);
                let mut names = Vec::new();
                for (src, name) in &srcs {
                    match copy_item(src, &dir, name, &mut ctl) {
                        Ok(n) => names.push(n),
                        Err(e) => return Err(e.to_string()),
                    }
                }
                ctl.tick(true).ok();
                Ok(names)
            })
            .join()
            .unwrap_or_else(|_| Err("panique du fil de copie".into()))
        });
        drop(mnt);
        match r {
            Ok(items) => {
                let _ = tx.send(GuestMessage::ExportResult {
                    id: id2,
                    ok: true,
                    message: format!("{} élément(s) copié(s)", items.len()),
                    items,
                });
            }
            Err(e) => fail(e),
        }
    });
}

/// Le service traite-t-il ce message ? Renvoie `true` s'il l'a pris en charge.
pub fn handle(msg: &HostMessage, tx: &SyncSender<GuestMessage>) -> bool {
    match msg {
        HostMessage::MountFolder {
            unc,
            user,
            password,
            name,
            read_only,
            others,
        } => handle_mount(unc, user, password, name, *read_only, others, tx),
        HostMessage::MountVirtiofs {
            tag,
            name,
            read_only,
            others,
        } => handle_mount_virtiofs(tag, name, *read_only, others, tx),
        HostMessage::MountTransferVirtiofs {
            transfer_tag,
            outbox_tag,
        } => handle_transfer_virtiofs(transfer_tag, outbox_tag, tx),
        HostMessage::UnmountFolder { name } => handle_unmount(name, tx),
        HostMessage::MountTransfer {
            unc,
            user,
            password,
        } => handle_transfer(unc, user, password, tx),
        HostMessage::ExportCancel { id } => cancel(id),
        HostMessage::FetchFiles { id, paths } => handle_fetch(id, paths.clone(), tx),
        HostMessage::DropFiles { id, paths, .. } => {
            let id2 = id.clone();
            handle_receive(id, paths.clone(), true, tx, move |r, tx| {
                let (ok, message) = match &r {
                    Ok(a) => (true, arrival_message(a)),
                    Err(e) => (false, e.clone()),
                };
                if let Ok(a) = &r {
                    crate::session::put_file_uris(&id2, &a.paths);
                }
                let _ = tx.send(GuestMessage::DropResult {
                    id: id2,
                    ok,
                    effect: u32::from(ok),
                    message,
                });
            });
        }
        HostMessage::ClipboardPutFiles { id, paths } => {
            let id2 = id.clone();
            handle_receive(id, paths.clone(), false, tx, move |r, tx| {
                let (ok, message) = match r {
                    Ok(a) => {
                        let sent = crate::session::put_file_uris(&id2, &a.paths);
                        (
                            true,
                            format!(
                                "copiés dans {}{}",
                                a.dir.display(),
                                if sent {
                                    " et dans le presse-papiers"
                                } else {
                                    " (aucun bureau ouvert : presse-papiers non modifié)"
                                }
                            ),
                        )
                    }
                    Err(e) => (false, e),
                };
                let _ = tx.send(GuestMessage::ClipboardPutResult {
                    id: id2,
                    ok,
                    message,
                });
            });
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nom_non_utf8_conserve() {
        use std::os::unix::ffi::OsStrExt;
        let odd = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
        assert_eq!(copy_name(odd), ("caf\u{fffd}.txt".to_string(), true));
        assert_eq!(copy_name("a.txt".as_ref()), ("a.txt".to_string(), false));
        let long = copy_name(std::ffi::OsStr::from_bytes(&[0xff; 250])).0;
        assert!(valid_component(&long));
    }

    #[test]
    fn generation_par_partage() {
        let mut g = Generations::default();
        let (a, b) = (g.bump("a"), g.bump("b"));
        g.bump("b");
        assert!(g.is_current("a", a) && !g.is_current("b", b));
        g.bump_all();
        assert!(!g.is_current("a", a));

        let cfg = |name: &str, read_only| ShareCfg {
            unc: String::new(),
            user: String::new(),
            password: String::new(),
            name: name.into(),
            read_only,
            virtiofs_tag: Some("t".into()),
        };
        let mounted = cfg("a", false);
        assert!(late_mount(&mounted, None) == Late::Remove);
        assert!(late_mount(&mounted, Some(&cfg("b", false))) == Late::Remove);
        assert!(late_mount(&mounted, Some(&cfg("a", true))) == Late::Restore);
        assert!(late_mount(&mounted, Some(&mounted.clone())) == Late::Keep);

        // Plusieurs dossiers : gardés, remplacés, puis oubliés quand l'hôte ne les cite plus.
        let names = |all: &[ShareCfg]| -> String { all.iter().map(|c| c.name.as_str()).collect() };
        let mut all = Vec::new();
        assert!(replace_cfg(&mut all, &cfg("a", false), &["b".into()]).is_empty());
        assert!(replace_cfg(&mut all, &cfg("b", false), &["a".into()]).is_empty());
        assert!(replace_cfg(&mut all, &cfg("a", true), &["b".into()]).is_empty());
        assert_eq!(names(&all), "ba");
        let text: Vec<String> = all.iter().map(ShareCfg::to_text).collect();
        assert_eq!(parse_cfgs(&text.join("\n")), all);
        assert!(parse_cfgs("").is_empty());
        assert_eq!(replace_cfg(&mut all, &cfg("c", true), &["a".into()]), ["b"]);
        assert_eq!(names(&all), "ac");
    }

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\n\
        daemon:x:1:1::/usr/sbin:/usr/sbin/nologin\n\
        camille:x:1000:1000:Camille,,,:/home/camille:/bin/bash\n\
        bob:x:1001:1001::/home/bob:/bin/bash\n\
        svc:x:1002:1002::/var/svc:/usr/sbin/nologin\n\
        nobody:x:65534:65534::/nonexistent:/usr/sbin/nologin\n";

    #[test]
    fn utilisateur_principal() {
        assert_eq!(pick_user(PASSWD, None).unwrap().name, "camille");
        assert_eq!(pick_user(PASSWD, Some(1001)).unwrap().name, "bob");
        // Root n'est jamais « l'utilisateur » d'une session, même active.
        assert_eq!(pick_user(PASSWD, Some(0)).unwrap().name, "camille");
        assert_eq!(pick_user("root:x:0:0::/root:/bin/sh\n", None), None);
        let a = pick_user(PASSWD, None).unwrap();
        assert_eq!(
            (a.uid, a.gid, a.home),
            (1000, 1000, PathBuf::from("/home/camille"))
        );
    }

    #[test]
    fn noms_et_chemins() {
        assert!(valid_share_name("Mac") && valid_share_name("Mes-Docs_2"));
        for bad in ["", "a b", "../x", "é", "a/b", &"x".repeat(33)] {
            assert!(!valid_share_name(bad), "{bad}");
        }
        for bad in ["", ".", "..", "a/b", "a\\b", "a\0b"] {
            assert!(!valid_component(bad), "{bad:?}");
        }
        assert!(valid_component("é à ç.txt"));
        assert_eq!(
            parse_unc(r"\\10.0.2.4\Mac"),
            Some(("10.0.2.4".into(), "Mac".into()))
        );
        for bad in [
            r"\\evil.example\Mac",
            r"\\10.0.2.4\",
            r"\\10.0.2.4\a\b",
            "//10.0.2.4/Mac",
            "",
        ] {
            assert_eq!(parse_unc(bad), None, "{bad}");
        }
    }

    #[test]
    fn chemins_de_transfert_hostiles_refuses() {
        let ok = r"\\10.0.2.4\FerrovisorTransfer\abc123\photo é.jpg";
        assert_eq!(
            parse_transfer_path(ok, TRANSFER_SHARE),
            Some(("abc123".into(), "photo é.jpg".into()))
        );
        for bad in [
            r"\\10.0.2.4\FerrovisorTransfer\..\x",
            r"\\10.0.2.4\FerrovisorTransfer\abc\..",
            r"\\10.0.2.4\FerrovisorTransfer\abc\a\b",
            r"\\10.0.2.4\FerrovisorTransfer\a/b\x",
            r"\\10.0.2.4\Mac\abc\x",
            r"\\10.0.2.4\FerrovisorTransfer\abc",
            r"\\h\FerrovisorTransfer\abc\x",
            r"/etc/passwd",
        ] {
            assert_eq!(parse_transfer_path(bad, TRANSFER_SHARE), None, "{bad}");
        }
    }

    #[test]
    fn table_des_montages() {
        let mi = "36 1 0:32 / /media/ferrovisor-Mac rw,nosuid,nodev - cifs //10.0.2.4/Mac rw\n\
                  37 1 0:33 / /media/ferrovisor-Mes\\040Docs ro,nosuid - cifs //x/y ro\n";
        assert_eq!(
            mount_state_in(mi, Path::new("/media/ferrovisor-Mac")),
            Some(false)
        );
        assert_eq!(
            mount_state_in(mi, Path::new("/media/ferrovisor-Mes Docs")),
            Some(true)
        );
        assert_eq!(
            mount_state_in(mi, Path::new("/media/ferrovisor-Autre")),
            None
        );
    }

    #[test]
    fn options_cifs_sans_surprise() {
        let acc = Account {
            name: "l".into(),
            uid: 1000,
            gid: 1000,
            home: "/home/l".into(),
        };
        let d = cifs_data("10.0.2.4", "camille", "pa,ss", &acc, true);
        assert!(d.contains("uid=1000,gid=1000") && d.contains("dir_mode=0500"));
        assert!(d.ends_with("password=pa,,ss"));
        let rw = cifs_data("10.0.2.4", "camille", "x", &acc, false);
        assert!(rw.contains("dir_mode=0700") && rw.contains("file_mode=0600"));
    }

    #[test]
    fn configuration_memorisee() {
        let c = ShareCfg {
            unc: r"\\10.0.2.4\Mac".into(),
            user: "camille".into(),
            password: "Abc123".into(),
            name: "Mac".into(),
            read_only: true,
            virtiofs_tag: None,
        };
        assert_eq!(ShareCfg::from_text(&c.to_text()), Some(c.clone()));
        assert!(!format!("{c:?}").contains("Abc123"));
        assert_eq!(ShareCfg::from_text("unc=\\\\evil\\x\n"), None);
        let bad = c.to_text().replace("name=Mac", "name=../..");
        assert_eq!(ShareCfg::from_text(&bad), None);
    }

    #[test]
    fn configuration_virtiofs_memorisee_et_compatible() {
        let c = ShareCfg {
            unc: String::new(),
            user: String::new(),
            password: String::new(),
            name: "Mac".into(),
            read_only: false,
            virtiofs_tag: Some("fvshare".into()),
        };
        assert!(c.check().is_ok());
        assert_eq!(ShareCfg::from_text(&c.to_text()), Some(c.clone()));
        // Une configuration CIFS d'avant 19e (sans étiquette) se relit comme avant.
        let old = "unc=\\\\10.0.2.4\\Mac\nuser=camille\npassword=x\nname=Mac\nread_only=false\n";
        let o = ShareCfg::from_text(old).unwrap();
        assert_eq!(o.virtiofs_tag, None);
        // Étiquette hostile refusée.
        let bad = c.to_text().replace("fvshare", "../x");
        assert_eq!(ShareCfg::from_text(&bad), None);
        assert!(valid_tag("fvtransfer") && valid_tag("a-b_2"));
        for t in ["", "a b", "a/b", "a=b", &"x".repeat(37)] {
            assert!(!valid_tag(t), "{t:?}");
        }
    }

    #[test]
    fn noyau_avec_ou_sans_virtiofs() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        // Ni liste de systèmes de fichiers, ni module.
        assert!(!kernel_has_virtiofs("nodev\tproc\n\text4\n", "6.8.0", root));
        // Déjà chargé / compilé : visible dans /proc/filesystems.
        assert!(kernel_has_virtiofs("nodev\tvirtiofs\n", "6.8.0", root));
        assert!(!kernel_has_virtiofs("nodev\tvirtiofs-not\n", "6.8.0", root));
        // Module sur disque, quelle que soit la compression.
        for ext in ["ko", "ko.xz", "ko.zst"] {
            let d = root.join("lib/modules/6.8.0/kernel/fs/fuse");
            fs::create_dir_all(&d).unwrap();
            assert!(!kernel_has_virtiofs("", "6.8.0", root));
            fs::write(d.join(format!("virtiofs.{ext}")), "").unwrap();
            assert!(kernel_has_virtiofs("", "6.8.0", root), "{ext}");
            fs::remove_file(d.join(format!("virtiofs.{ext}"))).unwrap();
        }
        // Compilé dans le noyau : modules.builtin.
        let d = root.join("usr/lib/modules/6.9.0");
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join("modules.builtin"),
            "kernel/fs/fuse/fuse.ko\nkernel/fs/fuse/virtiofs.ko\n",
        )
        .unwrap();
        assert!(kernel_has_virtiofs("", "6.9.0", root));
        // Version hostile : jamais de chemin hors de /lib/modules.
        assert!(!kernel_has_virtiofs("", "../../x", root));
        assert!(!kernel_has_virtiofs("", "", root));
    }

    #[test]
    fn bureau_lu_de_la_configuration() {
        let p = |t: &str| parse_desktop_dir(t);
        let fr =
            "# commentaire\nXDG_DESKTOP_DIR=\"$HOME/Bureau\"\nXDG_MUSIC_DIR=\"$HOME/Musique\"\n";
        assert_eq!(p(fr), Some("Bureau".into()));
        for refuse in [
            "",
            "XDG_DESKTOP_DIR=\"$HOME/\"",
            "XDG_DESKTOP_DIR=\"/etc\"",
            "XDG_DESKTOP_DIR=\"$HOME/../bob\"",
        ] {
            assert_eq!(p(refuse), None, "{refuse}");
        }
    }

    #[test]
    fn bureau_vrai_dossier_de_l_utilisateur() {
        use std::os::unix::fs::MetadataExt;
        let home = tempfile::tempdir().unwrap();
        let m = fs::metadata(home.path()).unwrap();
        let mut acc = Account {
            name: "camille".into(),
            uid: m.uid(),
            gid: m.gid(),
            home: home.path().into(),
        };
        assert_eq!(desktop_dir(&acc), None, "sans bureau");
        let vrai = home.path().join("Desktop");
        fs::create_dir(&vrai).unwrap();
        assert_eq!(desktop_dir(&acc), Some(vrai.clone()));
        // La configuration l'emporte ; un lien est refusé.
        fs::create_dir(home.path().join(".config")).unwrap();
        let conf = home.path().join(".config/user-dirs.dirs");
        fs::write(&conf, "XDG_DESKTOP_DIR=\"$HOME/Bureau\"\n").unwrap();
        assert_eq!(desktop_dir(&acc), None);
        std::os::unix::fs::symlink(&vrai, home.path().join("Bureau")).unwrap();
        assert_eq!(desktop_dir(&acc), None);
        fs::remove_file(&conf).unwrap();
        acc.uid += 1;
        assert_eq!(desktop_dir(&acc), None, "dossier d'un autre");
    }

    #[test]
    fn phrase_d_arrivee() {
        let a = |desktop, n: &[&str]| Arrived {
            dir: "/home/x/Ferrovisor".into(),
            desktop,
            paths: n.iter().map(PathBuf::from).collect(),
        };
        assert_eq!(
            arrival_message(&a(true, &["/b/a.txt"])),
            "a.txt copié sur le Bureau"
        );
        assert_eq!(
            arrival_message(&a(false, &["/b/a", "/b/c"])),
            "2 éléments copiés dans /home/x/Ferrovisor"
        );
    }

    #[test]
    fn noms_uniques() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(unique_name(d.path(), "a.txt"), "a.txt");
        fs::write(d.path().join("a.txt"), "").unwrap();
        assert_eq!(unique_name(d.path(), "a.txt"), "a (1).txt");
        fs::write(d.path().join("a (1).txt"), "").unwrap();
        assert_eq!(unique_name(d.path(), "a.txt"), "a (2).txt");
        fs::write(d.path().join(".bashrc"), "").unwrap();
        assert_eq!(unique_name(d.path(), ".bashrc"), ".bashrc (1)");
    }

    fn noop(_: u64, _: u64) {}

    #[test]
    fn copie_imbriquee_sans_ecrasement_ni_liens() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let t = src.path().join("projet é");
        fs::create_dir_all(t.join("a/b")).unwrap();
        fs::write(t.join("a/b/f.txt"), "bonjour").unwrap();
        fs::write(t.join("g.bin"), vec![7u8; 3 * (1 << 20) + 5]).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", t.join("lien")).unwrap();
        // Un fichier existant n'est jamais écrasé.
        fs::write(dst.path().join("projet é"), "ancien").unwrap();
        let cancel = AtomicBool::new(false);
        let total = tree_size(&t, 0);
        assert_eq!(total, 7 + 3 * (1 << 20) + 5);
        let mut ctl = Ctl::new(&cancel, total, &noop);
        let n = copy_item(&t, dst.path(), "projet é", &mut ctl).unwrap();
        assert_eq!(n, "projet é (1)");
        assert_eq!(
            fs::read_to_string(dst.path().join("projet é")).unwrap(),
            "ancien"
        );
        let out = dst.path().join(&n);
        assert_eq!(
            fs::read_to_string(out.join("a/b/f.txt")).unwrap(),
            "bonjour"
        );
        assert_eq!(
            fs::metadata(out.join("g.bin")).unwrap().len(),
            3 * (1 << 20) + 5
        );
        assert!(
            fs::symlink_metadata(out.join("lien")).is_err(),
            "lien copié"
        );
        assert_eq!(ctl.done, total);
    }

    #[test]
    fn annulation_defait_tout() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        fs::write(src.path().join("gros"), vec![1u8; 4 << 20]).unwrap();
        let cancel = AtomicBool::new(true);
        let mut ctl = Ctl::new(&cancel, 4 << 20, &noop);
        let r = copy_item(&src.path().join("gros"), dst.path(), "gros", &mut ctl);
        assert!(matches!(r, Err(CopyError::Cancelled)));
        assert_eq!(fs::read_dir(dst.path()).unwrap().count(), 0);
    }

    #[test]
    fn nom_hostile_refuse_a_la_copie() {
        let src = tempfile::tempdir().unwrap();
        fs::write(src.path().join("x"), "x").unwrap();
        let dst = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let mut ctl = Ctl::new(&cancel, 1, &noop);
        for bad in ["../evasion", "..", "a/b", "/etc/x"] {
            assert!(copy_item(&src.path().join("x"), dst.path(), bad, &mut ctl).is_err());
        }
        assert_eq!(fs::read_dir(dst.path()).unwrap().count(), 0);
    }
}
