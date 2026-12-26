//! Dossiers partagés (phase 3a) : un serveur SMB relayé vers l'invité par le `guestfwd` du réseau
//! (NAT du moteur). Deux serveurs au choix pour Windows (réglage `sharing.windows_backend`, étape
//! 19k) : `fv-smbd`, notre serveur SMB 3 en Rust (aucun Samba à installer), ou `smbd` de Samba
//! (Homebrew), gardé comme repli explicite.
//!
//! Le réseau utilisateur de référence (SLIRP) sait faire la même chose avec `smb=<dossier>` : il génère un `smb.conf` en
//! accès invité dans un répertoire temporaire et enregistre
//! `guestfwd=tcp:10.0.2.4:{139,445}-cmd:<smbd> -l <répertoire> -s <smb.conf>` (`slirp_smb`,
//! `net/slirp.c`) ; libslirp lance alors `smbd` avec la connexion de l'invité sur stdin/stdout
//! (mode inetd implicite : stdin est une socket). Windows 11 24H2 refuse les connexions invité
//! et exige la signature SMB : on garde le même mécanisme mais avec notre `smb.conf`
//! (compte réel, mot de passe aléatoire, signature obligatoire) et seulement le port 445.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use fv_config::{SharedFolder, VmBundle, VmConfig};

use crate::common::shell_quote;
use crate::BackendError;

/// Adresse de l'hôte vue de l'invité pour SMB (la même que celle de `smb=` du réseau utilisateur de référence).
pub const SMB_GUEST_ADDR: &str = "10.0.2.4";
/// Port SMB.
pub const SMB_PORT: u16 = 445;
/// Nom du partage « transfert » (glisser-déposer, phase 4a) : lecture seule, invisible, toujours
/// présent dans le `smb.conf` quand Samba est installé.
pub const TRANSFER_SHARE: &str = "FerrovisorTransfer";
/// Nom du partage « boîte d'envoi » (fichiers de Windows vers le Mac, phase 4b) : en écriture
/// pour l'utilisateur Samba de la VM, invisible, toujours présent avec le partage de transfert.
pub const OUTBOX_SHARE: &str = "FerrovisorOutbox";
/// Longueur du mot de passe généré.
pub const PASSWORD_LEN: usize = 24;

/// Message d'aide quand Samba est absent.
pub const SAMBA_MISSING: &str = "Samba est introuvable : installez-le avec « brew install samba » \
    (le dossier partagé est indisponible, la VM démarre quand même).";

const SMBD: &str = "/opt/homebrew/sbin/samba-dot-org-smbd";
const PDBEDIT: &str = "/opt/homebrew/bin/pdbedit";

/// Exécutables de Samba.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SambaTools {
    pub smbd: PathBuf,
    pub pdbedit: PathBuf,
}

impl SambaTools {
    /// Samba de Homebrew (Apple Silicon), s'il est installé.
    pub fn locate() -> Option<Self> {
        Self::at(SMBD, PDBEDIT)
    }

    /// Outils situés à des chemins explicites (tests), s'ils existent.
    pub fn at(smbd: impl Into<PathBuf>, pdbedit: impl Into<PathBuf>) -> Option<Self> {
        let t = Self {
            smbd: smbd.into(),
            pdbedit: pdbedit.into(),
        };
        (t.smbd.is_file() && t.pdbedit.is_file()).then_some(t)
    }
}

/// Longueur maximale de la racine des sockets de Samba (voir [`ShareLayout::sock_root`]).
pub const SOCK_ROOT_MAX: usize = 62;

fn home_dir() -> PathBuf {
    // Les tests n'écrivent jamais dans le dossier personnel.
    #[cfg(test)]
    return PathBuf::from("/private/tmp/fv-sock-tests");
    #[cfg(not(test))]
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// Disposition des fichiers Samba d'une VM (`<bundle>/shares/`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareLayout {
    root: PathBuf,
}

impl ShareLayout {
    pub fn new(bundle: &VmBundle) -> Self {
        Self {
            root: bundle.shares_dir(),
        }
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn conf(&self) -> PathBuf {
        self.root.join("smb.conf")
    }
    pub fn private(&self) -> PathBuf {
        self.root.join("private")
    }
    pub fn state(&self) -> PathBuf {
        self.root.join("state")
    }
    pub fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }
    pub fn lock(&self) -> PathBuf {
        self.root.join("lock")
    }
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }
    pub fn ncalrpc(&self) -> PathBuf {
        self.root.join("ncalrpc")
    }
    pub fn password_file(&self) -> PathBuf {
        self.root.join("password")
    }
    /// Configuration de `fv-smbd` (JSON), relue à chaque connexion.
    pub fn rust_conf(&self) -> PathBuf {
        self.root.join("fv-smbd.json")
    }
    /// Racine du partage de transfert : un sous-dossier `<id>` par glisser-déposer.
    pub fn transfer_dir(&self) -> PathBuf {
        self.root.join("transfer")
    }
    /// Racine de la boîte d'envoi : un sous-dossier `<id>` par export (Windows → Mac).
    pub fn outbox_dir(&self) -> PathBuf {
        self.root.join("outbox")
    }
    /// Racine des dossiers qui reçoivent des sockets Unix de Samba (`lock`, `ncalrpc`, `state`,
    /// `cache`) : une socket Unix ne peut pas avoir un chemin de plus de 103 octets sous macOS
    /// (« File name too long » : `messaging_dgm_ref failed`), ce qui arrive dès que le dossier de
    /// données ou le nom de la VM sont un peu longs. Au-delà de [`SOCK_ROOT_MAX`], un lien court
    /// `~/.ferrovisor/sock/<empreinte>/` accueille ces dossiers (créés par [`write_conf`]).
    pub fn sock_root(&self) -> PathBuf {
        if self.root.as_os_str().len() <= SOCK_ROOT_MAX {
            return self.root.clone();
        }
        // FNV-1a 64 bits du chemin : stable, sans dépendance.
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in self.root.as_os_str().as_encoded_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        sock_base().join(format!("{h:016x}"))
    }
    /// Dossier `<sock_root>/<nom>`.
    pub fn sock_dir(&self, name: &str) -> PathBuf {
        self.sock_root().join(name)
    }
    /// Lien symbolique vers le dossier partagé (quand son chemin contient `%`).
    pub fn folder_link(&self) -> PathBuf {
        self.root.join("folder")
    }
}

/// Parent des dossiers courts. Construction de développement (tests) : dossier temporaire de
/// l'utilisateur, vidé par macOS ; sinon chaque passage laisserait des restes dans `~/.ferrovisor`.
fn sock_base() -> PathBuf {
    if cfg!(debug_assertions) {
        std::env::temp_dir().join("fv-sock")
    } else {
        home_dir().join(".ferrovisor/sock")
    }
}

fn share_err(msg: impl Into<String>) -> BackendError {
    BackendError::Share(msg.into())
}

/// Nom du compte Unix courant (le compte Samba doit correspondre à un compte Unix).
pub fn current_user() -> Result<String, BackendError> {
    // SAFETY: getpwuid renvoie un pointeur vers un tampon statique ; copié aussitôt.
    let name = unsafe {
        let pw = libc::getpwuid(libc::geteuid());
        if pw.is_null() {
            return Err(share_err("impossible de déterminer l'utilisateur courant"));
        }
        std::ffi::CStr::from_ptr((*pw).pw_name)
            .to_string_lossy()
            .into_owned()
    };
    validate_user(&name)?;
    Ok(name)
}

fn validate_user(name: &str) -> Result<(), BackendError> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        && !name.starts_with(['-', '.']);
    if ok {
        Ok(())
    } else {
        Err(share_err(format!(
            "nom d'utilisateur Unix non pris en charge pour Samba : « {name} »"
        )))
    }
}

/// Vérifie qu'un chemin peut figurer dans `smb.conf` : une seule ligne, pas de `%` (Samba y
/// substitue des variables comme `%U`, sans séquence d'échappement), pas de `\` final
/// (continuation de ligne).
fn conf_value(p: &Path) -> Result<String, BackendError> {
    let s = p
        .to_str()
        .ok_or_else(|| share_err(format!("chemin non UTF-8 : {}", p.display())))?;
    if s.chars().any(char::is_control) {
        return Err(share_err(format!(
            "caractère de contrôle dans le chemin : {s:?}"
        )));
    }
    if s.contains('%') {
        return Err(share_err(format!("« % » non pris en charge dans {s}")));
    }
    if s.ends_with('\\') || s != s.trim() {
        return Err(share_err(format!(
            "espace ou « \\ » en bordure du chemin : {s:?}"
        )));
    }
    Ok(s.to_string())
}

/// Dossier partagé par l'utilisateur et chemin écrit dans `path =` (le dossier lui-même, ou le
/// lien symbolique qui y mène si le chemin contient `%`).
pub type SharedEntry<'a> = (&'a SharedFolder, &'a Path);

/// Génère le `smb.conf` d'une VM : partage `[Mac]` si `shared` est donné, et toujours le partage
/// de transfert `[FerrovisorTransfer]` (lecture seule, non listé) et la boîte d'envoi
/// `[FerrovisorOutbox]` (écriture, non listée).
pub fn smb_conf(
    layout: &ShareLayout,
    shared: &[SharedEntry<'_>],
    user: &str,
) -> Result<String, BackendError> {
    validate_user(user)?;
    // Les comptes (passdb.tdb) restent dans le bundle ; le dossier « private » de Samba, où il pose
    // ses sockets de messagerie, suit la racine courte (voir `sock_root`).
    let private = conf_value(&layout.private())?;
    let private_dir = conf_value(&layout.sock_dir("private"))?;
    let state = conf_value(&layout.sock_dir("state"))?;
    let cache = conf_value(&layout.sock_dir("cache"))?;
    let lock = conf_value(&layout.sock_dir("lock"))?;
    let ncalrpc = conf_value(&layout.sock_dir("ncalrpc"))?;
    let logs = conf_value(&layout.logs())?;
    let transfer = conf_value(&layout.transfer_dir())?;
    let outbox = conf_value(&layout.outbox_dir())?;
    let mut mac_section = String::new();
    for (folder, share_path) in shared {
        let share_name = validate_share_name(&folder.name)?;
        let path = conf_value(share_path)?;
        let read_only = if folder.read_only { "yes" } else { "no" };
        mac_section.push_str(&format!(
            "\n[{share_name}]\n\
path = {path}\n\
read only = {read_only}\n\
guest ok = no\n\
valid users = {user}\n\
force user = {user}\n\
create mask = 0644\n\
directory mask = 0755\n"
        ));
    }
    Ok(format!(
        "# Généré par Ferrovisor : ne pas modifier (réécrit à chaque démarrage).\n\
[global]\n\
server role = standalone server\n\
workgroup = WORKGROUP\n\
netbios name = FERROVISOR\n\
server min protocol = SMB2_10\n\
server signing = mandatory\n\
map to guest = Never\n\
security = user\n\
passdb backend = tdbsam:{private}/passdb.tdb\n\
private dir = {private_dir}\n\
pid directory = {state}\n\
state directory = {state}\n\
cache directory = {cache}\n\
lock directory = {lock}\n\
ncalrpc dir = {ncalrpc}\n\
log file = {logs}/log.smbd\n\
max log size = 1000\n\
smb ports = {SMB_PORT}\n\
interfaces = 127.0.0.1\n\
bind interfaces only = yes\n\
load printers = no\n\
printing = bsd\n\
printcap name = /dev/null\n\
disable spoolss = yes\n\
usershare max shares = 0\n\
unix extensions = no\n\
wide links = no\n\
follow symlinks = yes\n\
ea support = yes\n\
# Samba 4.25 crée les dossiers sous un nom temporaire de mode 000 puis les renomme, ce que\n\
# macOS refuse (mkdir SMB en « accès refusé ») : pas d'attributs DOS dans les xattr.\n\
store dos attributes = no\n\
vfs objects = fruit streams_xattr\n\
fruit:metadata = stream\n\
\n\
# Glisser-déposer Mac → Windows : l'hôte y clone les éléments déposés, Windows ne fait que lire.\n\
[{TRANSFER_SHARE}]\n\
path = {transfer}\n\
read only = yes\n\
browseable = no\n\
guest ok = no\n\
valid users = {user}\n\
force user = {user}\n\
\n\
# Fichiers de Windows vers le Mac : l'agent y copie les éléments copiés ou glissés, l'hôte les\n\
# déplace ensuite vers leur destination (rename, même volume).\n\
[{OUTBOX_SHARE}]\n\
path = {outbox}\n\
read only = no\n\
browseable = no\n\
guest ok = no\n\
valid users = {user}\n\
force user = {user}\n\
create mask = 0644\n\
directory mask = 0755\n\
{mac_section}"
    ))
}

fn validate_share_name(name: &str) -> Result<&str, BackendError> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !name.eq_ignore_ascii_case(TRANSFER_SHARE)
        && !name.eq_ignore_ascii_case(OUTBOX_SHARE)
        && !name.eq_ignore_ascii_case("global");
    if ok {
        Ok(name)
    } else {
        Err(share_err(format!("nom de partage invalide : « {name} »")))
    }
}

/// Ligne de commande de `smbd` lancée par libslirp (analysée avec `g_shell_parse_argv` : les
/// guillemets simples de [`shell_quote`] conviennent). Même forme que `slirp_smb` de SLIRP :
/// `<smbd> -l <répertoire des journaux> -s <smb.conf>`.
pub fn smbd_command(tools: &SambaTools, layout: &ShareLayout) -> String {
    format!(
        "{} -l {} -s {}",
        shell_quote(&tools.smbd.to_string_lossy()),
        shell_quote(&layout.logs().to_string_lossy()),
        shell_quote(&layout.conf().to_string_lossy()),
    )
}

/// Valeur de l'option `guestfwd=` du réseau « user » (virgules doublées).
pub fn guestfwd_option(smbd_cmd: &str) -> String {
    format!("guestfwd=tcp:{SMB_GUEST_ADDR}:{SMB_PORT}-cmd:{smbd_cmd}").replace(',', ",,")
}

/// Ce qu'il faut pour lancer le moteur avec le partage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareLaunch {
    /// Ligne de commande de `smbd` (voir [`smbd_command`]).
    pub smbd_command: String,
}

/// Mot de passe du partage : lu dans `shares/password`, ou généré (aléatoire, 24 caractères
/// alphanumériques, mode 0600) à la première utilisation.
pub fn ensure_password(layout: &ShareLayout) -> Result<String, BackendError> {
    let path = layout.password_file();
    if let Ok(s) = fs::read_to_string(&path) {
        let s = s.trim();
        if s.len() == PASSWORD_LEN && s.chars().all(|c| c.is_ascii_alphanumeric()) {
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
            return Ok(s.to_string());
        }
    }
    let pw = random_password()?;
    // Remplace un éventuel fichier invalide ; créé directement en 0600.
    let _ = fs::remove_file(&path);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| BackendError::io(format!("création de {}", path.display()), e))?;
    f.write_all(pw.as_bytes())
        .map_err(|e| BackendError::io(format!("écriture de {}", path.display()), e))?;
    Ok(pw)
}

fn random_password() -> Result<String, BackendError> {
    use std::io::Read;
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut urandom = fs::File::open("/dev/urandom")
        .map_err(|e| BackendError::io("ouverture de /dev/urandom", e))?;
    let mut out = String::with_capacity(PASSWORD_LEN);
    let mut buf = [0u8; 64];
    while out.len() < PASSWORD_LEN {
        urandom
            .read_exact(&mut buf)
            .map_err(|e| BackendError::io("lecture de /dev/urandom", e))?;
        // Rejet des octets >= 248 (62 × 4) : pas de biais modulo.
        for b in buf.iter().filter(|b| **b < 248) {
            if out.len() < PASSWORD_LEN {
                out.push(ALPHABET[usize::from(*b) % ALPHABET.len()] as char);
            }
        }
    }
    Ok(out)
}

fn mkdir_private(p: &Path, mode: u32) -> Result<(), BackendError> {
    fs::create_dir_all(p)
        .map_err(|e| BackendError::io(format!("création de {}", p.display()), e))?;
    fs::set_permissions(p, fs::Permissions::from_mode(mode))
        .map_err(|e| BackendError::io(format!("droits de {}", p.display()), e))
}

/// Chemin à écrire dans `path =` : le dossier lui-même, ou un lien symbolique si son chemin
/// contient `%` (voir [`conf_value`]).
fn share_path(layout: &ShareLayout, folder: &SharedFolder) -> Result<PathBuf, BackendError> {
    if !folder.path.to_string_lossy().contains('%') {
        return Ok(folder.path.clone());
    }
    let mut link = layout.folder_link().into_os_string();
    link.push(format!("-{}", validate_share_name(&folder.name)?));
    let link = PathBuf::from(link);
    let _ = fs::remove_file(&link);
    std::os::unix::fs::symlink(&folder.path, &link)
        .map_err(|e| BackendError::io(format!("lien {}", link.display()), e))?;
    Ok(link)
}

/// Résultat de [`prepare`] : identifiants du partage.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub user: String,
    pub password: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("user", &self.user)
            .field("password", &"***")
            .finish()
    }
}

/// Un des dossiers protégés `roots` (chemins réels) est-il dans `folder`, ou l'inverse ?
fn holds_protected(folder: &Path, roots: &[PathBuf]) -> bool {
    let real = folder
        .canonicalize()
        .unwrap_or_else(|_| folder.to_path_buf());
    roots
        .iter()
        .any(|p| p.starts_with(&real) || real.starts_with(p))
}

/// Écrit `smb.conf` pour le dossier configuré (rapide, sans toucher à la base de comptes).
/// `smbd` relit sa configuration à chaque connexion (mode inetd) : suffit quand seul le dossier
/// ou « lecture seule » change, même VM en marche.
pub fn write_conf(
    bundle: &VmBundle,
    folders: &[SharedFolder],
    user: &str,
) -> Result<ShareLayout, BackendError> {
    let layout = ShareLayout::new(bundle);
    for folder in folders {
        if !folder.path.is_absolute() {
            return Err(share_err(format!(
                "le dossier partagé doit être un chemin absolu : {}",
                folder.path.display()
            )));
        }
        if !folder.path.is_dir() {
            return Err(share_err(format!(
                "le dossier partagé n'existe pas : {}",
                folder.path.display()
            )));
        }
        // Une VM Linux peut provoquer ce repli elle-même (agent qui annonce ne pas gérer virtio-fs).
        if holds_protected(&folder.path, &fv_config::protected_roots()) {
            return Err(share_err(
                "ce dossier contient les données de Ferrovisor, que Samba ne sait pas cacher à la VM : choisissez un \
                 dossier plus précis",
            ));
        }
    }
    mkdir_private(layout.root(), 0o700)?;
    for d in [
        layout.state(),
        layout.cache(),
        layout.lock(),
        layout.logs(),
        layout.ncalrpc(),
        layout.transfer_dir(),
        layout.outbox_dir(),
    ] {
        mkdir_private(&d, 0o700)?;
    }
    mkdir_private(&layout.private(), 0o700)?;
    ensure_sock_dirs(&layout)?;
    let paths = folders
        .iter()
        .map(|f| share_path(&layout, f))
        .collect::<Result<Vec<_>, _>>()?;
    let shared: Vec<SharedEntry<'_>> = folders.iter().zip(paths.iter().map(|p| &**p)).collect();
    let conf = smb_conf(&layout, &shared, user)?;
    let path = layout.conf();
    fs::write(&path, conf)
        .map_err(|e| BackendError::io(format!("écriture de {}", path.display()), e))?;
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    Ok(layout)
}

/// Quand [`ShareLayout::sock_root`] n'est pas le dossier du bundle : y crée les dossiers
/// d'exécution de Samba (verrous, sockets, pid, cache), de vrais dossiers et non un lien (Samba
/// résout les liens et retomberait sur le chemin long). Ils ne contiennent que de l'état transitoire.
fn ensure_sock_dirs(layout: &ShareLayout) -> Result<(), BackendError> {
    let root = layout.sock_root();
    if root == layout.root() {
        return Ok(());
    }
    if fs::symlink_metadata(&root).is_ok_and(|m| m.file_type().is_symlink()) {
        let _ = fs::remove_file(&root);
    }
    if let Some(parent) = root.parent() {
        mkdir_private(parent, 0o700)?;
    }
    mkdir_private(&root, 0o700)?;
    for d in ["lock", "ncalrpc", "state", "cache", "private"] {
        mkdir_private(&root.join(d), 0o700)?;
    }
    Ok(())
}

/// Arrête les processus Samba de cette VM (`smbd`, `samba-dcerpcd`, `rpcd_*`) dont le
/// `--configfile` est exactement son `smb.conf`. `smbd` lance à la demande `samba-dcerpcd` et les
/// `rpcd_*` (nécessaires à la liste des partages côté Windows) ; ils se détachent (parent 1) et
/// survivent à l'arrêt de la VM : à appeler à l'arrêt, au démarrage (restes d'un arrêt brutal) et à
/// la suppression. Aucun autre processus n'est touché (voir `fv_net::smbreap`).
pub fn stop_share_processes(bundle: &VmBundle) -> fv_net::smbreap::Reaped {
    let layout = ShareLayout::new(bundle);
    let mut r = fv_net::smbreap::reap_share_processes(&layout.conf(), Duration::from_secs(3));
    // `fv-smbd` (Rust) : même règle, d'après son fichier de configuration.
    let r2 = fv_net::smbreap::reap_share_processes(&layout.rust_conf(), Duration::from_secs(3));
    r.terminated += r2.terminated;
    r.killed += r2.killed;
    if r != Default::default() {
        tracing::info!(
            terminated = r.terminated,
            killed = r.killed,
            "processus Samba de la VM arrêtés"
        );
    }
    r
}

/// Retire les dossiers d'exécution courts d'une VM supprimée (voir [`ensure_sock_dirs`]).
pub fn remove_sock_dirs(bundle: &VmBundle) {
    let layout = ShareLayout::new(bundle);
    let root = layout.sock_root();
    if root != layout.root() && root.starts_with(sock_base()) {
        let _ = fs::remove_dir_all(root);
    }
}

fn run_pdbedit(
    tools: &SambaTools,
    layout: &ShareLayout,
    args: &[&str],
    stdin: Option<&str>,
) -> Result<std::process::Output, BackendError> {
    let mut cmd = Command::new(&tools.pdbedit);
    cmd.arg("-s").arg(layout.conf()).args(args);
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| BackendError::io("lancement de pdbedit", e))?;
    if let Some(input) = stdin {
        if let Some(mut si) = child.stdin.take() {
            si.write_all(input.as_bytes())
                .map_err(|e| BackendError::io("envoi du mot de passe à pdbedit", e))?;
        }
    }
    child
        .wait_with_output()
        .map_err(|e| BackendError::io("attente de pdbedit", e))
}

/// Crée ou met à jour le compte Samba `user` avec `password` (base tdbsam du bundle).
/// `pdbedit -a/-r -t` lit le mot de passe deux fois sur stdin (il ne passe jamais sur la ligne
/// de commande). `smbpasswd -L` est réservé à root ; `pdbedit` fonctionne sans privilège.
pub fn set_account(
    tools: &SambaTools,
    layout: &ShareLayout,
    user: &str,
    password: &str,
) -> Result<(), BackendError> {
    validate_user(user)?;
    let exists = run_pdbedit(tools, layout, &["-L", "-u", user], None)?
        .status
        .success();
    let mode = if exists { "-r" } else { "-a" };
    let input = format!("{password}\n{password}\n");
    let out = run_pdbedit(tools, layout, &[mode, "-u", user, "-t"], Some(&input))?;
    if out.status.success() {
        Ok(())
    } else {
        // La sortie d'erreur de pdbedit ne contient pas le mot de passe ; on la filtre quand même.
        let stderr = String::from_utf8_lossy(&out.stderr).replace(password, "***");
        Err(share_err(format!(
            "pdbedit a échoué ({}) : {}",
            out.status,
            stderr.trim()
        )))
    }
}

/// Prépare tout avant le démarrage du moteur : `smb.conf`, mot de passe, compte Samba.
pub fn prepare(
    bundle: &VmBundle,
    folders: &[SharedFolder],
    tools: &SambaTools,
) -> Result<(ShareLaunch, Credentials), BackendError> {
    let user = current_user()?;
    let layout = write_conf(bundle, folders, &user)?;
    let password = ensure_password(&layout)?;
    set_account(tools, &layout, &user, &password)?;
    Ok((
        ShareLaunch {
            smbd_command: smbd_command(tools, &layout),
        },
        Credentials { user, password },
    ))
}

/// Prépare le partage Samba (smb.conf, mot de passe, compte Samba) : le dossier partagé par
/// l'utilisateur s'il y en a un et, toujours, le partage de transfert du glisser-déposer.
/// Toute indisponibilité (Samba absent, dossier disparu…) est journalisée et la VM démarre
/// sans partage ; un dossier partagé invalide ne prive pas du transfert.
pub fn prepare_for_vm(bundle: &VmBundle, config: &VmConfig) -> Option<ShareLaunch> {
    // VM Linux en virtio-fs : pas de Samba du tout (aucun `smbd`, aucun mot de passe).
    if linux_uses_virtiofs(bundle, config) {
        return None;
    }
    // Windows avec notre serveur SMB en Rust : ni Samba ni `pdbedit`.
    if windows_uses_rust(config) {
        return prepare_rust_for_vm(bundle, config);
    }
    let Some(tools) = SambaTools::locate() else {
        tracing::warn!("{}", SAMBA_MISSING);
        return None;
    };
    let mut folders = usable_folders(config);
    let roots = fv_config::protected_roots();
    folders.retain(|f| {
        let hidden = holds_protected(&f.path, &roots);
        if hidden {
            tracing::warn!(
                "dossier partagé ignoré (contient les données de Ferrovisor) : {}",
                f.path.display()
            );
        }
        !hidden
    });
    with_fallback(&folders, |f| prepare(bundle, f, &tools))
}

/// Dossiers configurés qui existent encore : un disque débranché ne prive pas des autres.
pub fn usable_folders(config: &VmConfig) -> Vec<SharedFolder> {
    let ok = |f: &&SharedFolder| match validate_folder(&f.path) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("dossier partagé indisponible : {e}");
            false
        }
    };
    config.sharing.folders.iter().filter(ok).cloned().collect()
}

/// Prépare le partage ; si les dossiers sont refusés, au moins celui de transfert.
fn with_fallback(
    folders: &[SharedFolder],
    prepare: impl Fn(&[SharedFolder]) -> Result<(ShareLaunch, Credentials), BackendError>,
) -> Option<ShareLaunch> {
    let first = prepare(folders);
    let last = match first {
        Err(e) if !folders.is_empty() => {
            tracing::warn!("dossiers partagés indisponibles : {e}");
            prepare(&[])
        }
        r => r,
    };
    last.map(|(launch, _)| launch)
        .inspect_err(|e| tracing::warn!("partage de transfert indisponible : {e}"))
        .ok()
}

// ---- serveur SMB en Rust (`fv-smbd`, étape 19k) -----------------------------------------------

/// Cette VM utilise-t-elle `fv-smbd` (Rust) pour ses dossiers partagés ? Seuls les invités
/// Windows et autres non-Linux (Linux : virtio-fs ou CIFS par Samba).
pub fn windows_uses_rust(config: &VmConfig) -> bool {
    !config.is_linux() && config.sharing.windows_backend == fv_config::WindowsShareBackend::Rust
}

/// Message d'aide quand `fv-smbd` est absent.
pub const SMBD_RUST_MISSING: &str = "fv-smbd (serveur SMB de Ferrovisor) est introuvable : \
    cargo build --release -p fv-smbd (ou cargo xtask app) ; le dossier partagé est indisponible, \
    la VM démarre quand même.";

/// Binaire `fv-smbd` : `FV_SMBD`, sinon à côté de l'exécutable courant (app, fvctl), un cran
/// au-dessus (binaires de test), puis `~/.ferrovisor/bin`.
pub fn smbd_rust_binary() -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let is_exe = |p: &Path| {
        p.metadata()
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    };
    if let Some(p) = std::env::var_os("FV_SMBD").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let mut cands = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            cands.push(dir.join("fv-smbd"));
            if let Some(up) = dir.parent() {
                cands.push(up.join("fv-smbd"));
            }
        }
    }
    if let Some(d) = fv_net::dev_dir() {
        cands.push(d.join("bin/fv-smbd"));
    }
    cands.into_iter().find(|p| is_exe(p))
}

/// Contenu du fichier de configuration de `fv-smbd` : le dossier de l'utilisateur (s'il y en a un),
/// le partage de transfert (lecture seule, caché) et la boîte d'envoi (écriture, cachée). Le mot de
/// passe n'y figure pas : seul le chemin de son fichier (droits 0600).
pub fn rust_conf_json(
    layout: &ShareLayout,
    folders: &[SharedFolder],
    user: &str,
) -> Result<String, BackendError> {
    validate_user(user)?;
    let path_str = |p: &Path| -> Result<String, BackendError> {
        p.to_str()
            .map(str::to_string)
            .ok_or_else(|| share_err(format!("chemin non UTF-8 : {}", p.display())))
    };
    let mut shares = Vec::new();
    for f in folders {
        let name = validate_share_name(&f.name)?;
        shares.push(serde_json::json!({
            "name": name,
            "path": path_str(&f.path)?,
            "read_only": f.read_only,
            "hidden": false,
        }));
    }
    shares.push(serde_json::json!({
        "name": TRANSFER_SHARE,
        "path": path_str(&layout.transfer_dir())?,
        "read_only": true,
        "hidden": true,
    }));
    shares.push(serde_json::json!({
        "name": OUTBOX_SHARE,
        "path": path_str(&layout.outbox_dir())?,
        "read_only": false,
        "hidden": true,
    }));
    let v = serde_json::json!({
        "user": user,
        "password_file": path_str(&layout.password_file())?,
        "shares": shares,
        "protected": fv_config::protected_roots(),
        "log_dir": path_str(&layout.logs())?,
    });
    serde_json::to_string_pretty(&v).map_err(|e| share_err(format!("configuration fv-smbd : {e}")))
}

/// Écrit la configuration de `fv-smbd` pour le dossier configuré (rapide ; `fv-smbd` la relit à
/// chaque connexion, comme `smbd` relit `smb.conf` : un changement de dossier ou de « lecture
/// seule » s'applique même VM en marche).
pub fn write_rust_conf(
    bundle: &VmBundle,
    folders: &[SharedFolder],
    user: &str,
) -> Result<ShareLayout, BackendError> {
    let layout = ShareLayout::new(bundle);
    for folder in folders {
        validate_folder(&folder.path)?;
    }
    mkdir_private(layout.root(), 0o700)?;
    for d in [layout.transfer_dir(), layout.outbox_dir(), layout.logs()] {
        mkdir_private(&d, 0o700)?;
    }
    let json = rust_conf_json(&layout, folders, user)?;
    let path = layout.rust_conf();
    fs::write(&path, json)
        .map_err(|e| BackendError::io(format!("écriture de {}", path.display()), e))?;
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    Ok(layout)
}

/// Ligne de commande de `fv-smbd` lancée par le relais `guestfwd` (même forme que `smbd`, analysée
/// par `split_command` : guillemets simples).
pub fn smbd_rust_command(exe: &Path, layout: &ShareLayout) -> String {
    format!(
        "{} --config {}",
        shell_quote(&exe.to_string_lossy()),
        shell_quote(&layout.rust_conf().to_string_lossy()),
    )
}

/// Prépare le partage `fv-smbd` : configuration, mot de passe (aucun compte à créer : le serveur
/// l'utilise directement). Le dossier de l'utilisateur d'abord, puis, s'il est invalide, seulement
/// le transfert.
fn prepare_rust(
    bundle: &VmBundle,
    folders: &[SharedFolder],
    exe: &Path,
) -> Result<(ShareLaunch, Credentials), BackendError> {
    let user = current_user()?;
    let layout = write_rust_conf(bundle, folders, &user)?;
    let password = ensure_password(&layout)?;
    Ok((
        ShareLaunch {
            smbd_command: smbd_rust_command(exe, &layout),
        },
        Credentials { user, password },
    ))
}

fn prepare_rust_for_vm(bundle: &VmBundle, config: &VmConfig) -> Option<ShareLaunch> {
    let Some(exe) = smbd_rust_binary() else {
        tracing::warn!("{}", SMBD_RUST_MISSING);
        return None;
    };
    with_fallback(&usable_folders(config), |f| prepare_rust(bundle, f, &exe))
}

/// Un serveur SMB est-il disponible pour cette VM ? (`fv-smbd` pour Rust, Samba sinon.)
pub fn server_available(config: &VmConfig) -> bool {
    if windows_uses_rust(config) {
        smbd_rust_binary().is_some()
    } else {
        SambaTools::locate().is_some()
    }
}

// ---- virtio-fs (VM Linux natives, étape 19e) ------------------------------------------------

/// Étiquette virtio-fs du premier dossier partagé de l'utilisateur ; les suivants : `fvshare2`…
pub const FS_TAG_FOLDER: &str = "fvshare";
/// Étiquette virtio-fs du partage de transfert (glisser-déposer : Mac vers invité, lecture seule).
pub const FS_TAG_TRANSFER: &str = "fvtransfer";
/// Étiquette virtio-fs de la boîte d'envoi (fichiers de l'invité vers le Mac).
pub const FS_TAG_OUTBOX: &str = "fvoutbox";

/// Un périphérique virtio-fs à brancher à une VM Linux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsShare {
    pub tag: String,
    pub path: PathBuf,
    pub read_only: bool,
}

impl FsShare {
    /// Dossier de l'utilisateur (et non de transfert).
    pub fn is_folder(&self) -> bool {
        self.tag.starts_with(FS_TAG_FOLDER)
    }

    /// Argument `--share` de `fv-vmm`.
    pub fn vmm_arg(&self, uid: u32, gid: u32) -> String {
        format!(
            "{}={}{},uid={uid},gid={gid}",
            self.tag,
            self.path.display(),
            if self.read_only { ",ro" } else { "" }
        )
    }
}

/// Cette VM Linux utilise-t-elle virtio-fs (et non Samba) pour ses dossiers partagés ?
///
/// `virtiofs` et `cifs` sont impératifs ; `auto` (défaut) choisit virtio-fs seulement si le dernier
/// `Hello` de l'agent annonçait la fonction (agent à jour, noyau capable) : une VM existante dont
/// l'agent est ancien continue donc en CIFS sans rien changer.
pub fn linux_uses_virtiofs(bundle: &VmBundle, config: &VmConfig) -> bool {
    use fv_config::LinuxShareBackend as B;
    if !config.is_linux() {
        return false;
    }
    if let Some(shares) = read_shares(&bundle.virtiofs_resume()) {
        return !shares.is_empty();
    }
    match config.sharing.linux_backend {
        B::Virtiofs => true,
        B::Cifs => false,
        B::Auto => bundle.virtiofs_support_marker().exists(),
    }
}

/// Mémorise (ou oublie) que l'agent Linux de la VM gère virtio-fs. Appelé à chaque `Hello`.
pub fn record_virtiofs_support(bundle: &VmBundle, supported: bool) {
    let p = bundle.virtiofs_support_marker();
    if supported {
        if !p.exists() {
            let _ = fs::write(&p, "");
        }
    } else {
        let _ = fs::remove_file(&p);
    }
}

/// Dossiers d'une séance enregistrée (`saved`, instantané ou suspension) à rebrancher. L'invité doit
/// retrouver le même périphérique, mais les réglages actuels décident de ce qu'il montre : un
/// dossier retiré ou remplacé devient un dossier vide, un accès réduit à la lecture le reste.
pub fn write_virtiofs_resume(
    bundle: &VmBundle,
    saved: &Path,
    current: &VmConfig,
) -> Result<(), BackendError> {
    let empty = bundle.shares_dir().join("retire");
    let mut shares = read_shares(saved).unwrap_or_default();
    for s in shares.iter_mut().filter(|s| s.is_folder()) {
        match current.sharing.folders.iter().find(|f| f.path == s.path) {
            Some(f) if validate_folder(&f.path).is_ok() => {
                s.read_only |= f.read_only;
            }
            _ => {
                mkdir_private(&bundle.shares_dir(), 0o700)?;
                mkdir_private(&empty, 0o700)?;
                s.path = empty.clone();
                s.read_only = true;
            }
        }
    }
    write_shares(&bundle.virtiofs_resume(), &shares);
    Ok(())
}

/// Dossiers à brancher en virtio-fs au démarrage d'une VM Linux : le dossier de l'utilisateur (s'il
/// existe et est valide) puis les deux dossiers de transfert. Fonction pure : voir
/// [`ensure_virtiofs_dirs`] pour créer ces derniers.
pub fn virtiofs_shares(bundle: &VmBundle, config: &VmConfig) -> Vec<FsShare> {
    let layout = ShareLayout::new(bundle);
    let mut v = Vec::new();
    if let Some(shares) = read_shares(&bundle.virtiofs_resume()) {
        // Les dossiers de transfert suivent le bundle : seul celui de l'utilisateur est repris.
        v.extend(shares.into_iter().filter(FsShare::is_folder));
    } else {
        for (i, f) in usable_folders(config).into_iter().enumerate() {
            v.push(FsShare {
                tag: match i {
                    0 => FS_TAG_FOLDER.into(),
                    i => format!("{FS_TAG_FOLDER}{}", i + 1),
                },
                path: f.path,
                read_only: f.read_only,
            });
        }
    }
    v.push(FsShare {
        tag: FS_TAG_TRANSFER.into(),
        path: layout.transfer_dir(),
        read_only: true,
    });
    v.push(FsShare {
        tag: FS_TAG_OUTBOX.into(),
        path: layout.outbox_dir(),
        read_only: false,
    });
    v
}

/// Crée (droits 0700) les dossiers de transfert et de boîte d'envoi avant le démarrage du moteur.
pub fn ensure_virtiofs_dirs(bundle: &VmBundle) -> Result<(), BackendError> {
    let layout = ShareLayout::new(bundle);
    mkdir_private(layout.root(), 0o700)?;
    mkdir_private(&layout.transfer_dir(), 0o700)?;
    mkdir_private(&layout.outbox_dir(), 0o700)
}

/// Écrit le marqueur « virtio-fs actif » : ce avec quoi le moteur a réellement été lancé.
pub fn write_virtiofs_marker(bundle: &VmBundle, shares: &[FsShare]) {
    write_shares(&bundle.virtiofs_active_marker(), shares);
}

fn write_shares(path: &Path, shares: &[FsShare]) {
    let text: String = shares
        .iter()
        .map(|s| {
            format!(
                "{}\t{}\t{}\n",
                s.tag,
                if s.read_only { "ro" } else { "rw" },
                s.path.display()
            )
        })
        .collect();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(path, text);
}

/// Dossiers virtio-fs avec lesquels la VM en marche a été lancée (`None` : pas en mode virtio-fs).
pub fn virtiofs_active(bundle: &VmBundle) -> Option<Vec<FsShare>> {
    read_shares(&bundle.virtiofs_active_marker())
}

fn read_shares(path: &Path) -> Option<Vec<FsShare>> {
    let text = fs::read_to_string(path).ok()?;
    Some(
        text.lines()
            .filter_map(|l| {
                let mut f = l.splitn(3, '\t');
                let (tag, mode, path) = (f.next()?, f.next()?, f.next()?);
                Some(FsShare {
                    tag: tag.to_string(),
                    path: PathBuf::from(path),
                    read_only: mode == "ro",
                })
            })
            .collect(),
    )
}

/// Les dossiers partagés configurés sont-ils ceux avec lesquels la VM en marche a été lancée ? (virtio-fs :
/// le chemin et le mode sont figés au démarrage.)
pub fn virtiofs_folders_current(bundle: &VmBundle, config: &VmConfig) -> bool {
    let Some(active) = virtiofs_active(bundle) else {
        return false;
    };
    let same = |s: &FsShare, f: &SharedFolder| s.path == f.path && s.read_only == f.read_only;
    let folders = &config.sharing.folders;
    let mut started = active.iter().filter(|s| s.is_folder());
    // Un dossier retiré reste accessible à l'invité jusqu'à son arrêt.
    started.clone().count() == folders.len() && started.all(|s| folders.iter().any(|f| same(s, f)))
}

/// Demande de montage pour l'agent invité.
#[derive(Clone, PartialEq, Eq)]
pub struct MountRequest {
    pub unc: String,
    pub user: String,
    pub password: String,
    pub letter: char,
    pub label: String,
    /// Dossier en lecture seule (utilisé par l'agent Linux : monté `ro`).
    pub read_only: bool,
}

impl std::fmt::Debug for MountRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MountRequest")
            .field("unc", &self.unc)
            .field("user", &self.user)
            .field("password", &"***")
            .field("letter", &self.letter)
            .field("label", &self.label)
            .field("read_only", &self.read_only)
            .finish()
    }
}

/// Chemin UNC du partage tel que vu par l'invité.
pub fn unc(share_name: &str) -> String {
    format!(r"\\{SMB_GUEST_ADDR}\{share_name}")
}

/// Demandes de montage d'après la configuration et les fichiers du bundle. Vide si aucun dossier
/// n'est partagé, si le moteur n'a pas été lancé avec la redirection SMB (marqueur absent : la VM
/// tourne depuis avant le réglage) ou si le mot de passe n'existe pas encore.
pub fn mount_requests(bundle: &VmBundle, config: &VmConfig) -> Vec<MountRequest> {
    if config.sharing.folders.is_empty() || !bundle.share_active_marker().exists() {
        return Vec::new();
    }
    let layout = ShareLayout::new(bundle);
    let (Ok(password), Ok(user)) = (fs::read_to_string(layout.password_file()), current_user())
    else {
        return Vec::new();
    };
    config
        .sharing
        .folders
        .iter()
        .map(|f| MountRequest {
            unc: unc(&f.name),
            user: user.clone(),
            password: password.trim().to_string(),
            letter: config.sharing.letter(f),
            label: f.name.clone(),
            read_only: f.read_only,
        })
        .collect()
}

/// Demande de connexion au partage de transfert pour l'agent invité.
#[derive(Clone, PartialEq, Eq)]
pub struct TransferRequest {
    pub unc: String,
    pub user: String,
    pub password: String,
}

impl std::fmt::Debug for TransferRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferRequest")
            .field("unc", &self.unc)
            .field("user", &self.user)
            .field("password", &"***")
            .finish()
    }
}

/// Le partage de transfert est-il utilisable ? `Ok` si le moteur a été lancé avec la redirection SMB
/// (marqueur présent) et que le mot de passe existe ; sinon la raison, lisible.
pub fn transfer_request(bundle: &VmBundle) -> Result<TransferRequest, String> {
    if !bundle.share_active_marker().exists() {
        let rust = bundle
            .load()
            .map(|c| windows_uses_rust(&c))
            .unwrap_or(false);
        return Err(if rust && smbd_rust_binary().is_none() {
            SMBD_RUST_MISSING.to_string()
        } else if !rust && SambaTools::locate().is_none() {
            SAMBA_MISSING.to_string()
        } else {
            "la VM a été démarrée sans le partage de transfert : redémarrez-la \
             pour activer le glisser-déposer"
                .to_string()
        });
    }
    let layout = ShareLayout::new(bundle);
    let password = fs::read_to_string(layout.password_file())
        .map_err(|_| "mot de passe du partage de transfert introuvable".to_string())?;
    let user = current_user().map_err(|e| e.to_string())?;
    Ok(TransferRequest {
        unc: unc(TRANSFER_SHARE),
        user,
        password: password.trim().to_string(),
    })
}

/// État du partage d'une VM (affichage).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareStatus {
    /// Un serveur SMB est disponible pour cette VM (`fv-smbd` ou Samba selon le réglage).
    pub samba_installed: bool,
    /// Serveur SMB de la VM : `rust` ou `samba` (Windows) ; `none` pour virtio-fs.
    pub server: &'static str,
    pub folders: Vec<SharedFolder>,
    pub drive_letter: char,
    /// Moteur en marche avec la redirection SMB (marqueur présent).
    pub forwarded: bool,
    /// Le moteur tourne avec des périphériques virtio-fs (VM Linux, étape 19e) et non avec Samba.
    pub virtiofs: bool,
}

pub fn status(bundle: &VmBundle, config: &VmConfig) -> ShareStatus {
    let server = if linux_uses_virtiofs(bundle, config) {
        "none"
    } else if windows_uses_rust(config) {
        "rust"
    } else {
        "samba"
    };
    ShareStatus {
        samba_installed: server_available(config),
        server,
        folders: config.sharing.folders.clone(),
        drive_letter: config.sharing.drive_letter,
        forwarded: bundle.virtiofs_active_marker().exists()
            || bundle.share_active_marker().exists(),
        virtiofs: bundle.virtiofs_active_marker().exists(),
    }
}

/// Valide un dossier à partager choisi par l'utilisateur.
pub fn validate_folder(path: &Path) -> Result<(), BackendError> {
    if !path.is_absolute() {
        return Err(share_err("le chemin du dossier doit être absolu"));
    }
    if !path.is_dir() {
        return Err(share_err(format!(
            "« {} » n'est pas un dossier",
            path.display()
        )));
    }
    if path == Path::new("/") {
        return Err(share_err("partager la racine du disque n'est pas permis"));
    }
    let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if fv_config::protected_roots()
        .iter()
        .any(|p| real.starts_with(p))
    {
        return Err(share_err(
            "ce dossier contient les VM et les réglages de Ferrovisor : il ne peut pas être partagé",
        ));
    }
    if !path
        .to_str()
        .is_some_and(|s| !s.chars().any(char::is_control))
    {
        return Err(share_err("chemin de dossier non pris en charge"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle() -> VmBundle {
        VmBundle::at("/v/Mes VM, test/win11.fvm")
    }

    fn folder(p: &str, ro: bool) -> SharedFolder {
        SharedFolder {
            name: "Mac".into(),
            path: PathBuf::from(p),
            read_only: ro,
            letter: None,
        }
    }

    #[test]
    fn racine_des_sockets_courte_si_le_chemin_est_long() {
        // Chemin court : inchangé.
        let l = ShareLayout::new(&bundle());
        assert_eq!(l.sock_root(), l.root());
        // Chemin long (nom de VM long, dossier « Application Support ») : lien court stable.
        let long = VmBundle::at(
            "/Users/louis/Library/Application Support/Ferrovisor-tests/VMs/t16e-ubuntu-long.fvm",
        );
        let l = ShareLayout::new(&long);
        let r = l.sock_root();
        assert_ne!(r, l.root());
        assert_eq!(r, ShareLayout::new(&long).sock_root());
        // La plus longue socket de Samba (`lock/msg.sock/<pid>`) tient dans sun_path (103 octets).
        let sock = r.join("private/msg.sock/1234567");
        assert!(sock.as_os_str().len() < 104, "{}", sock.display());
        let c = smb_conf(&l, &[], "louis").unwrap();
        assert!(c.contains(&format!("lock directory = {}", r.join("lock").display())));
    }

    #[test]
    fn smb_conf_contenu_essentiel() {
        let b = bundle();
        let l = ShareLayout::new(&b);
        let f = folder("/Users/louis/Mon dossier, ok", false);
        let c = smb_conf(&l, &[(&f, &f.path)], "louis").unwrap();
        for attendu in [
            "server signing = mandatory",
            "server min protocol = SMB2_10",
            "map to guest = Never",
            "security = user",
            "passdb backend = tdbsam:/v/Mes VM, test/win11.fvm/shares/private/passdb.tdb",
            "pid directory = /v/Mes VM, test/win11.fvm/shares/state",
            "lock directory = /v/Mes VM, test/win11.fvm/shares/lock",
            "state directory = /v/Mes VM, test/win11.fvm/shares/state",
            "cache directory = /v/Mes VM, test/win11.fvm/shares/cache",
            "private dir = /v/Mes VM, test/win11.fvm/shares/private",
            "smb ports = 445",
            "load printers = no",
            "disable spoolss = yes",
            "unix extensions = no",
            "vfs objects = fruit streams_xattr",
            "ea support = yes",
            "wide links = no",
            "follow symlinks = yes",
            "[Mac]",
            "path = /Users/louis/Mon dossier, ok",
            "read only = no",
            "guest ok = no",
            "valid users = louis",
            "force user = louis",
            "create mask = 0644",
            "directory mask = 0755",
            "[FerrovisorTransfer]",
            "path = /v/Mes VM, test/win11.fvm/shares/transfer",
            "browseable = no",
        ] {
            assert!(c.lines().any(|l| l == attendu), "manque « {attendu} »\n{c}");
        }
        let ro = smb_conf(&l, &[(&folder("/x", true), Path::new("/x"))], "louis").unwrap();
        assert!(ro.contains("read only = yes"));
    }

    #[test]
    fn smb_conf_partage_de_transfert_en_lecture_seule() {
        let b = bundle();
        let l = ShareLayout::new(&b);
        // Sans dossier partagé : seul le transfert existe.
        let c = smb_conf(&l, &[], "louis").unwrap();
        assert!(!c.contains("[Mac]"), "{c}");
        let sect: Vec<&str> = c
            .lines()
            .skip_while(|l| *l != "[FerrovisorTransfer]")
            .skip(1)
            .take_while(|l| !l.starts_with('['))
            .collect();
        for attendu in [
            "path = /v/Mes VM, test/win11.fvm/shares/transfer",
            "read only = yes",
            "browseable = no",
            "guest ok = no",
            "valid users = louis",
            "force user = louis",
        ] {
            assert!(sect.contains(&attendu), "manque « {attendu} » : {sect:?}");
        }
        // Avec un dossier : les trois, le transfert reste en lecture seule même si [Mac] ne l'est pas.
        let f = folder("/x", false);
        let c = smb_conf(&l, &[(&f, &f.path)], "louis").unwrap();
        assert!(c.contains("[Mac]") && c.contains("[FerrovisorTransfer]"));
        assert!(c.contains("[FerrovisorOutbox]"));
        assert_eq!(c.matches("read only = yes").count(), 1);
        assert_eq!(c.matches("browseable = no").count(), 2);
        // Un dossier ne peut pas usurper le nom du partage de transfert.
        let mut f = folder("/x", false);
        f.name = "ferrovisortransfer".into();
        assert!(smb_conf(&l, &[(&f, &f.path)], "louis").is_err());
    }

    #[test]
    fn smb_conf_boite_d_envoi_en_ecriture() {
        let b = bundle();
        let l = ShareLayout::new(&b);
        let c = smb_conf(&l, &[], "louis").unwrap();
        let sect: Vec<&str> = c
            .lines()
            .skip_while(|l| *l != "[FerrovisorOutbox]")
            .skip(1)
            .take_while(|l| !l.starts_with('['))
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .collect();
        assert_eq!(
            sect,
            [
                "path = /v/Mes VM, test/win11.fvm/shares/outbox",
                "read only = no",
                "browseable = no",
                "guest ok = no",
                "valid users = louis",
                "force user = louis",
                "create mask = 0644",
                "directory mask = 0755",
            ]
        );
        // Le partage de transfert reste en lecture seule, sans toucher à la boîte d'envoi.
        assert_eq!(c.matches("read only = yes").count(), 1);
        // Un dossier ne peut pas usurper le nom de la boîte d'envoi.
        let mut f = folder("/x", false);
        f.name = "FerrovisorOutbox".into();
        assert!(smb_conf(&l, &[(&f, &f.path)], "louis").is_err());
    }

    #[test]
    fn write_conf_sans_dossier_cree_le_transfert() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("v.fvm"));
        let l = write_conf(&b, &[], "louis").unwrap();
        let conf = fs::read_to_string(l.conf()).unwrap();
        assert!(conf.contains("[FerrovisorTransfer]") && !conf.contains("[Mac]"));
        assert!(conf.contains("[FerrovisorOutbox]"));
        for dir in [l.transfer_dir(), l.outbox_dir()] {
            assert_eq!(
                fs::metadata(dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }

    #[test]
    fn conf_rust_ne_contient_jamais_le_mot_de_passe() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("v.fvm"));
        let dossier = d.path().join("partage");
        fs::create_dir_all(&dossier).unwrap();
        let f = SharedFolder {
            name: "Mac".into(),
            path: dossier,
            read_only: true,
            letter: None,
        };
        let l = write_rust_conf(&b, std::slice::from_ref(&f), "louis").unwrap();
        let pw = ensure_password(&l).unwrap();
        let json = fs::read_to_string(l.rust_conf()).unwrap();
        assert!(!json.contains(&pw));
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["user"], "louis");
        assert_eq!(v["password_file"], l.password_file().to_str().unwrap());
        let shares = v["shares"].as_array().unwrap();
        let names: Vec<_> = shares.iter().map(|s| s["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["Mac", "FerrovisorTransfer", "FerrovisorOutbox"]);
        assert_eq!(shares[0]["read_only"], true);
        assert_eq!(shares[1]["read_only"], true);
        assert_eq!(shares[2]["read_only"], false);
        assert_eq!(
            fs::metadata(l.rust_conf()).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // Sans dossier : seulement transfert et boîte d'envoi.
        let l = write_rust_conf(&b, &[], "louis").unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(l.rust_conf()).unwrap()).unwrap();
        assert_eq!(v["shares"].as_array().unwrap().len(), 2);
        // Ligne guestfwd : analysable, sans mot de passe.
        let cmd = smbd_rust_command(Path::new("/x y/fv-smbd"), &l);
        assert!(cmd.contains("--config") && !cmd.contains(&pw));
    }

    #[test]
    fn reglage_windows_backend() {
        assert_eq!(
            "rust".parse::<fv_config::WindowsShareBackend>().unwrap(),
            fv_config::WindowsShareBackend::Rust
        );
        assert!("smb".parse::<fv_config::WindowsShareBackend>().is_err());
    }

    #[test]
    fn demande_de_transfert_selon_le_marqueur() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("v.fvm"));
        fs::create_dir_all(b.run_dir()).unwrap();
        assert!(transfer_request(&b).is_err(), "pas de marqueur");
        fs::write(b.share_active_marker(), "").unwrap();
        assert!(transfer_request(&b).unwrap_err().contains("mot de passe"));
        let l = ShareLayout::new(&b);
        fs::create_dir_all(l.root()).unwrap();
        fs::write(l.password_file(), "abcdefghijklmnopqrstuvwx\n").unwrap();
        let t = transfer_request(&b).unwrap();
        assert_eq!(t.unc, r"\\10.0.2.4\FerrovisorTransfer");
        assert_eq!(t.password, "abcdefghijklmnopqrstuvwx");
        assert!(!format!("{t:?}").contains("abcdefgh"));
    }

    #[test]
    fn smb_conf_refuse_les_chemins_dangereux() {
        let b = bundle();
        let l = ShareLayout::new(&b);
        for mauvais in ["/a\n[evil]", "/a%U", "/a\\", "/a/ "] {
            let f = folder(mauvais, false);
            assert!(
                smb_conf(&l, &[(&f, &f.path)], "louis").is_err(),
                "{mauvais:?}"
            );
        }
        let f = folder("/ok", false);
        for u in ["", "a b", "a\nb", "-x", "a%U"] {
            assert!(smb_conf(&l, &[(&f, &f.path)], u).is_err(), "{u:?}");
        }
        let mut f = folder("/ok", false);
        f.name = "a]\npath=/".into();
        assert!(smb_conf(&l, &[(&f, &f.path)], "louis").is_err());
    }

    #[test]
    fn ligne_smbd_et_guestfwd() {
        let b = VmBundle::at("/Users/x/Library/Application Support/Ferrovisor/VMs/win11.fvm");
        let l = ShareLayout::new(&b);
        let t = SambaTools {
            smbd: PathBuf::from("/opt/homebrew/sbin/samba-dot-org-smbd"),
            pdbedit: PathBuf::from("/opt/homebrew/bin/pdbedit"),
        };
        let cmd = smbd_command(&t, &l);
        assert_eq!(
            cmd,
            "/opt/homebrew/sbin/samba-dot-org-smbd -l '/Users/x/Library/Application Support/Ferrovisor/VMs/win11.fvm/shares/logs' -s '/Users/x/Library/Application Support/Ferrovisor/VMs/win11.fvm/shares/smb.conf'"
        );
        assert_eq!(
            guestfwd_option(&cmd),
            format!("guestfwd=tcp:10.0.2.4:445-cmd:{cmd}")
        );
        // Virgules doublées dans la ligne de commande.
        let b = VmBundle::at("/v/a, b/x.fvm");
        let cmd = smbd_command(&t, &ShareLayout::new(&b));
        assert!(guestfwd_option(&cmd).contains("/v/a,, b/x.fvm/shares/logs"));
        assert!(!guestfwd_option(&cmd).replace(",,", "").contains(','));
        // Apostrophe dans un chemin.
        let b = VmBundle::at("/v/l'a/x.fvm");
        assert!(smbd_command(&t, &ShareLayout::new(&b)).contains(r"'/v/l'\''a/x.fvm/shares/logs'"));
    }

    #[test]
    fn mot_de_passe_genere_une_fois_en_0600() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("v.fvm"));
        let l = ShareLayout::new(&b);
        fs::create_dir_all(l.root()).unwrap();
        let p1 = ensure_password(&l).unwrap();
        assert_eq!(p1.len(), 24);
        assert!(p1.chars().all(|c| c.is_ascii_alphanumeric()));
        let mode = fs::metadata(l.password_file())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(ensure_password(&l).unwrap(), p1, "stable");
        // Fichier invalide : régénéré.
        fs::write(l.password_file(), "court").unwrap();
        let p2 = ensure_password(&l).unwrap();
        assert_eq!(p2.len(), 24);
        assert_ne!(p1, p2);
        assert_eq!(
            fs::metadata(l.password_file())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn write_conf_cree_l_arborescence_et_le_lien() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("v.fvm"));
        let share = d.path().join("50% fini, ok");
        fs::create_dir_all(&share).unwrap();
        let l = write_conf(&b, &[folder(share.to_str().unwrap(), false)], "louis").unwrap();
        let conf = fs::read_to_string(l.conf()).unwrap();
        let link = format!("{}-Mac", l.folder_link().display());
        assert!(conf.contains(&format!("path = {link}\n")));
        assert_eq!(fs::read_link(link).unwrap(), share);
        for dir in [l.root().to_path_buf(), l.private()] {
            assert_eq!(
                fs::metadata(dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        // Dossier absent ou chemin relatif : refusé.
        assert!(write_conf(&b, &[folder("/n/existe/pas", false)], "louis").is_err());
        assert!(write_conf(&b, &[folder("relatif", false)], "louis").is_err());
        // Samba ne cache pas les données de Ferrovisor : ni elles, ni un dossier qui les contient.
        let root = d.path().canonicalize().unwrap();
        let data = root.join("donnees");
        let roots = [data.clone()];
        for (p, held) in [(&root, true), (&data, true), (&share, false)] {
            assert_eq!(holds_protected(p, &roots), held, "{p:?}");
        }
    }

    #[test]
    fn debug_masque_le_mot_de_passe() {
        let m = MountRequest {
            unc: unc("Mac"),
            user: "louis".into(),
            password: "TopSecret123".into(),
            letter: 'Z',
            label: "Mac".into(),
            read_only: false,
        };
        assert_eq!(m.unc, r"\\10.0.2.4\Mac");
        let c = Credentials {
            user: "louis".into(),
            password: "TopSecret123".into(),
        };
        let d = format!("{m:?} {c:?} {:#?}", m);
        assert!(!d.contains("TopSecret123"), "{d}");
    }

    #[test]
    fn demande_de_montage_selon_le_marqueur() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("v.fvm"));
        fs::create_dir_all(b.run_dir()).unwrap();
        let mut c = VmConfig::new("v");
        assert!(mount_requests(&b, &c).is_empty(), "pas de dossier");
        c.sharing.folders.push(folder("/x", false));
        assert!(mount_requests(&b, &c).is_empty(), "pas de marqueur");
        fs::write(b.share_active_marker(), "").unwrap();
        assert!(mount_requests(&b, &c).is_empty(), "pas de mot de passe");
        let l = ShareLayout::new(&b);
        fs::create_dir_all(l.root()).unwrap();
        fs::write(l.password_file(), "abcdefghijklmnopqrstuvwx\n").unwrap();
        let m = mount_requests(&b, &c).remove(0);
        assert_eq!((m.letter, m.label.as_str()), ('Z', "Mac"));
        assert_eq!(m.password, "abcdefghijklmnopqrstuvwx");
    }

    #[test]
    fn dossier_invalide() {
        assert!(validate_folder(Path::new("relatif")).is_err());
        assert!(validate_folder(Path::new("/")).is_err());
        assert!(validate_folder(Path::new("/n/existe/pas")).is_err());
        assert!(validate_folder(&std::env::temp_dir()).is_ok());
    }

    // ---- virtio-fs (étape 19e) -------------------------------------------------------------

    fn linux_config(backend: fv_config::LinuxShareBackend) -> VmConfig {
        let mut c = VmConfig::new_linux("t", fv_config::LinuxConfig::default());
        c.sharing.linux_backend = backend;
        c
    }

    #[test]
    fn pile_linux_auto_depend_de_l_agent_et_les_vm_windows_restent_samba() {
        use fv_config::LinuxShareBackend as B;
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("l.fvm"));
        fs::create_dir_all(b.root()).unwrap();
        // Auto sans agent à jour : CIFS (VM existante inchangée).
        assert!(!linux_uses_virtiofs(&b, &linux_config(B::Auto)));
        record_virtiofs_support(&b, true);
        assert!(linux_uses_virtiofs(&b, &linux_config(B::Auto)));
        // Réglages impératifs : indépendants de l'agent.
        assert!(linux_uses_virtiofs(&b, &linux_config(B::Virtiofs)));
        assert!(!linux_uses_virtiofs(&b, &linux_config(B::Cifs)));
        // L'agent n'annonce plus la fonction (noyau changé) : retour au repli.
        record_virtiofs_support(&b, false);
        assert!(!linux_uses_virtiofs(&b, &linux_config(B::Auto)));
        // Windows : jamais.
        let mut w = VmConfig::new("w");
        w.sharing.linux_backend = B::Virtiofs;
        assert!(!linux_uses_virtiofs(&b, &w));
    }

    #[test]
    fn arguments_virtiofs_et_marqueur_de_lancement() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("l.fvm"));
        fs::create_dir_all(b.root()).unwrap();
        let share = d.path().join("Mes, dossiers");
        fs::create_dir_all(&share).unwrap();
        let mut c = linux_config(fv_config::LinuxShareBackend::Virtiofs);
        c.sharing.folders = vec![SharedFolder {
            name: "Mac".into(),
            path: share.clone(),
            read_only: true,
            letter: None,
        }];
        let v = virtiofs_shares(&b, &c);
        let tags: Vec<_> = v.iter().map(|s| (s.tag.as_str(), s.read_only)).collect();
        assert_eq!(
            tags,
            [
                (FS_TAG_FOLDER, true),
                (FS_TAG_TRANSFER, true),
                (FS_TAG_OUTBOX, false)
            ]
        );
        assert!(v[0].vmm_arg(1000, 1001).ends_with(",ro,uid=1000,gid=1001"));
        assert!(v[0].vmm_arg(1000, 1001).starts_with("fvshare="));
        // Le dossier de transfert n'est jamais le dossier de l'utilisateur.
        assert_ne!(v[1].path, v[0].path);
        assert!(v[1].path.starts_with(b.shares_dir()) && v[2].path.starts_with(b.shares_dir()));
        // Marqueur : relu à l'identique (même chemin avec virgule), jamais présent avant.
        assert!(virtiofs_active(&b).is_none() && !status(&b, &c).forwarded);
        write_virtiofs_marker(&b, &v);
        assert_eq!(virtiofs_active(&b), Some(v.clone()));
        let st = status(&b, &c);
        assert!(st.virtiofs && st.forwarded);
        // Dossier changé depuis le lancement : redémarrage nécessaire.
        c.sharing.folders[0].read_only = false;
        assert!(!virtiofs_folders_current(&b, &c));
        c.sharing.folders.clear();
        assert!(!virtiofs_folders_current(&b, &c));
        // Sans dossier au lancement ni maintenant : cohérent.
        write_virtiofs_marker(&b, &virtiofs_shares(&b, &c));
        assert!(virtiofs_folders_current(&b, &c));
    }

    #[test]
    fn reprise_selon_les_reglages_actuels() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("l.fvm"));
        fs::create_dir_all(b.root()).unwrap();
        let share = d.path().join("dossier");
        fs::create_dir_all(&share).unwrap();
        let mut c = linux_config(fv_config::LinuxShareBackend::Virtiofs);
        let set = |c: &mut VmConfig, read_only| {
            c.sharing.folders = vec![SharedFolder {
                name: "Mac".into(),
                path: share.clone(),
                read_only,
                letter: None,
            }]
        };
        set(&mut c, false);
        let saved = d.path().join("virtiofs");
        write_shares(&saved, &virtiofs_shares(&b, &c));
        let resumed = |c: &VmConfig| {
            write_virtiofs_resume(&b, &saved, c).unwrap();
            let v = virtiofs_shares(&b, c);
            assert_eq!(v.len(), 3);
            (v[0].path.clone(), v[0].read_only)
        };
        assert_eq!(resumed(&c), (share.clone(), false));
        set(&mut c, true);
        assert_eq!(resumed(&c), (share.clone(), true));
        // Dossier retiré depuis : le périphérique reste, vide et en lecture seule.
        c.sharing.folders.clear();
        let (path, read_only) = resumed(&c);
        assert!(read_only && path.starts_with(b.shares_dir()));
        assert_eq!(fs::read_dir(path).unwrap().count(), 0);
    }

    #[test]
    fn virtiofs_ne_lance_pas_samba() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("l.fvm"));
        fs::create_dir_all(b.root()).unwrap();
        let c = linux_config(fv_config::LinuxShareBackend::Virtiofs);
        assert!(prepare_for_vm(&b, &c).is_none());
        assert!(!b.shares_dir().join("smb.conf").exists());
        ensure_virtiofs_dirs(&b).unwrap();
        let l = ShareLayout::new(&b);
        for p in [l.transfer_dir(), l.outbox_dir()] {
            let mode = fs::metadata(&p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{p:?}");
        }
    }
}
