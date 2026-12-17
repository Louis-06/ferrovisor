//! Socket Unix protégé et vérification de l'appelant, communs aux assistants privilégiés.

use std::ffi::CString;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use crate::wire::{exe_name_of, exe_path_of, peer_ids, peer_pid};

fn io_err(what: &str, e: std::io::Error) -> String {
    format!("{what} : {e}")
}

/// Crée le dossier et le socket d'un assistant. Le dossier appartient à l'utilisateur courant du
/// démon (root), en 0755 ; le socket en 0600 appartient à `allowed_uid`. Pendant la création, le
/// dossier est fermé (0700) : aucun instant où le socket aurait des droits incomplets. Un ancien
/// socket n'est retiré que s'il **est** un socket (jamais un fichier ou un lien d'un autre type).
pub fn bind_private_socket(
    dir: &Path,
    name: &str,
    allowed_uid: u32,
) -> Result<UnixListener, String> {
    // SAFETY: geteuid sans effet de bord.
    let me = unsafe { libc::geteuid() };
    match std::fs::symlink_metadata(dir) {
        Ok(m) => {
            if !m.is_dir() || m.file_type().is_symlink() || m.uid() != me {
                return Err(format!(
                    "{} existe mais n'est pas un dossier de l'assistant",
                    dir.display()
                ));
            }
        }
        Err(_) => std::fs::create_dir(dir).map_err(|e| io_err("création du dossier", e))?,
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| io_err("droits du dossier", e))?;
    let path = dir.join(name);
    if let Ok(m) = std::fs::symlink_metadata(&path) {
        if !m.file_type().is_socket() {
            return Err(format!("{} existe et n'est pas un socket", path.display()));
        }
        std::fs::remove_file(&path).map_err(|e| io_err("ancien socket", e))?;
    }
    let listener = UnixListener::bind(&path).map_err(|e| io_err("socket", e))?;
    let cpath = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: chemin C valide ; gid inchangé (-1). Rien à faire si le démon est déjà cet
    // utilisateur (essais sans root).
    if allowed_uid != me && unsafe { libc::chown(cpath.as_ptr(), allowed_uid, u32::MAX) } != 0 {
        return Err(io_err("chown du socket", std::io::Error::last_os_error()));
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| io_err("droits du socket", e))?;
    // Dossier ouvert en lecture/traversée seulement : root seul peut y créer ou remplacer.
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| io_err("droits du dossier", e))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| io_err("socket non bloquant", e))?;
    Ok(listener)
}

/// Un appelant est-il autorisé ? `uid` de l'utilisateur installateur uniquement (le démon tourne
/// en root : root lui-même est refusé comme client, ce qui évite qu'un `sudo` hors cadre ne passe
/// par ce canal) ; l'exécutable de l'appelant doit s'appeler comme un des clients de Ferrovisor.
/// Le nom d'exécutable n'est qu'une défense en profondeur : un processus de l'utilisateur peut
/// s'appeler comme il veut (voir `docs/phase-9b.md`, modèle de menace).
pub fn caller_allowed(
    peer_uid: u32,
    allowed_uid: u32,
    peer_exe_name: Option<&str>,
    allowed_names: &[&str],
) -> Result<(), String> {
    if peer_uid != allowed_uid {
        return Err(format!("uid {peer_uid} non autorisé"));
    }
    match peer_exe_name {
        Some(n) if allowed_names.contains(&n) => Ok(()),
        Some(n) => Err(format!("exécutable « {n} » non autorisé")),
        None => Err("exécutable de l'appelant introuvable".into()),
    }
}

/// Identité d'un client connecté.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub uid: u32,
    pub pid: i32,
    /// Nom du fichier exécutable (sans dossier), si le système le dit.
    pub exe_name: Option<String>,
    pub exe_path: String,
}

impl Caller {
    /// Texte de journal : `uid 501 pid 123 "/chemin"`.
    pub fn describe(&self) -> String {
        format!("uid {} pid {} {:?}", self.uid, self.pid, self.exe_path)
    }
}

/// Lit l'identité du pair (uid par `getpeereid`, pid par `LOCAL_PEERPID`, exécutable par
/// `proc_pidpath`).
pub fn identify(s: &UnixStream) -> Result<Caller, String> {
    let fd = s.as_raw_fd();
    let (uid, _gid) = peer_ids(fd).map_err(|e| format!("identité du pair : {e}"))?;
    let pid = peer_pid(fd).map_err(|e| format!("pid du pair : {e}"))?;
    Ok(Caller {
        uid,
        pid,
        exe_name: exe_name_of(pid),
        exe_path: exe_path_of(pid).unwrap_or_default(),
    })
}

/// Vérifie l'appelant : uid obligatoirement `allowed_uid` ; si `names` n'est pas vide,
/// l'exécutable doit en faire partie. Renvoie son identité pour le journal.
pub fn authorize(s: &UnixStream, allowed_uid: u32, names: &[&str]) -> Result<Caller, String> {
    let c = identify(s)?;
    if names.is_empty() {
        if c.uid != allowed_uid {
            return Err(format!("uid {} non autorisé (pid {})", c.uid, c.pid));
        }
    } else {
        caller_allowed(c.uid, allowed_uid, c.exe_name.as_deref(), names)
            .map_err(|e| format!("{e} (pid {}, {:?})", c.pid, c.exe_path))?;
    }
    Ok(c)
}

/// Le descripteur est-il un socket ?
pub fn is_socket(fd: RawFd) -> bool {
    // SAFETY: fstat sur un descripteur valide avec un tampon local.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        libc::fstat(fd, &mut st) == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFSOCK
    }
}

/// Le descripteur est-il un socket Unix de type `SOCK_DGRAM` ?
pub fn is_unix_dgram(fd: RawFd) -> bool {
    if !is_socket(fd) {
        return false;
    }
    // SAFETY: lectures d'options sur un descripteur valide, tampons locaux.
    unsafe {
        let mut ty: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        if libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&mut ty as *mut libc::c_int).cast(),
            &mut len,
        ) != 0
            || ty != libc::SOCK_DGRAM
        {
            return false;
        }
        let mut sa: libc::sockaddr_storage = std::mem::zeroed();
        let mut sl = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
        libc::getsockname(fd, (&mut sa as *mut libc::sockaddr_storage).cast(), &mut sl) == 0
            && i32::from(sa.ss_family) == libc::AF_UNIX
    }
}

/// Raisons pour lesquelles un client ne parle pas à un serveur.
#[derive(Debug)]
pub enum TrustError {
    Unreachable(String),
    Untrusted(String),
    Io(std::io::Error),
}

/// Connexion côté client : le dossier du socket doit appartenir à `expected_uid` (root en
/// production) et ne pas être modifiable par d'autres, le socket ne doit pas être un lien, et le
/// processus en face doit être `expected_uid` : un faux démon d'un processus utilisateur ne reçoit
/// ni requête ni descripteur.
pub fn connect_trusted(path: &Path, expected_uid: u32) -> Result<UnixStream, TrustError> {
    let dir: PathBuf = path
        .parent()
        .unwrap_or_else(|| Path::new("/"))
        .to_path_buf();
    let md = std::fs::symlink_metadata(&dir)
        .map_err(|e| TrustError::Unreachable(format!("{} : {e}", dir.display())))?;
    if !md.is_dir() || md.uid() != expected_uid || md.mode() & 0o022 != 0 {
        return Err(TrustError::Untrusted(format!(
            "le dossier {} n'appartient pas à l'assistant ou est modifiable par d'autres",
            dir.display()
        )));
    }
    let sm = std::fs::symlink_metadata(path)
        .map_err(|e| TrustError::Unreachable(format!("{} : {e}", path.display())))?;
    if sm.file_type().is_symlink() {
        return Err(TrustError::Untrusted("le socket est un lien".into()));
    }
    let s = UnixStream::connect(path)
        .map_err(|e| TrustError::Unreachable(format!("{} : {e}", path.display())))?;
    let (uid, _) = peer_ids(s.as_raw_fd()).map_err(TrustError::Io)?;
    if uid != expected_uid {
        return Err(TrustError::Untrusted(format!(
            "le socket est servi par l'uid {uid}, pas {expected_uid}"
        )));
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::{UnixDatagram, UnixStream};

    #[test]
    fn appelants() {
        let names = &["fvctl", "Ferrovisor"][..];
        assert!(caller_allowed(501, 501, Some("fvctl"), names).is_ok());
        assert!(caller_allowed(501, 501, Some("Ferrovisor"), names).is_ok());
        assert!(caller_allowed(502, 501, Some("fvctl"), names).is_err());
        assert!(caller_allowed(0, 501, Some("fvctl"), names).is_err());
        assert!(caller_allowed(501, 501, Some("python3"), names).is_err());
        assert!(caller_allowed(501, 501, None, names).is_err());
    }

    #[test]
    fn types_de_sockets() {
        let (a, _b) = UnixDatagram::pair().unwrap();
        assert!(is_unix_dgram(a.as_raw_fd()));
        let (s, _t) = UnixStream::pair().unwrap();
        assert!(is_socket(s.as_raw_fd()));
        assert!(!is_unix_dgram(s.as_raw_fd()));
        let f = std::fs::File::open("/dev/null").unwrap();
        assert!(!is_socket(f.as_raw_fd()));
        assert!(!is_unix_dgram(f.as_raw_fd()));
    }

    #[test]
    fn liaison_et_connexion_de_confiance() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("run");
        let me = unsafe { libc::geteuid() };
        let l = bind_private_socket(&dir, "x.sock", me).unwrap();
        let mode = std::fs::metadata(dir.join("x.sock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o755
        );
        let s = connect_trusted(&dir.join("x.sock"), me).unwrap();
        let (srv, _) = loop {
            if let Ok(x) = l.accept() {
                break x;
            }
        };
        let c = authorize(&srv, me, &[]).unwrap();
        assert_eq!(c.uid, me);
        assert!(authorize(&srv, me + 1, &[]).is_err());
        drop(s);
        // un autre uid attendu côté serveur : refusé par le client
        assert!(matches!(
            connect_trusted(&dir.join("x.sock"), me + 1),
            Err(TrustError::Untrusted(_))
        ));
        // un dossier modifiable par d'autres est refusé
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(matches!(
            connect_trusted(&dir.join("x.sock"), me),
            Err(TrustError::Untrusted(_))
        ));
    }
}
