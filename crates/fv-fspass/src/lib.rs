//! Accès « passthrough » cloisonné à un dossier du Mac, commun au serveur virtio-fs de `fv-vmm`
//! (FUSE, étape 19e) et au serveur SMB `fv-smbd` (étape 19k).
//!
//! # Cloisonnement
//!
//! - La racine du partage est ouverte **une seule fois** (descripteur de dossier). Toute opération
//!   passe ensuite par `openat`/`fstatat`/`unlinkat`… **relatifs** à un descripteur de dossier, avec
//!   un seul élément de nom à la fois.
//! - Le chemin d'un objet est **re-parcouru depuis la racine, un élément à la fois, avec
//!   `O_NOFOLLOW | O_DIRECTORY`** ([`walk_dirs`]) : aucun lien symbolique n'est jamais suivi, `..`
//!   n'est jamais utilisé, donc aucun parcours ne peut sortir de l'arbre partagé, même si le Mac
//!   remplace un dossier par un lien pendant l'exécution (course renommage / lien). L'identité
//!   `(périphérique, inode)` du résultat ([`key`]) permet de détecter qu'un objet a été remplacé.
//! - Les noms sont validés ([`valid_name`]) : ni vides, ni `.`, ni `..`, ni `/`, ni NUL, 255 octets
//!   au plus.
//!
//! Les fonctions rendent des `errno` **de macOS** : à chaque appelant de les traduire (Linux pour
//! FUSE, NTSTATUS pour SMB).

use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Longueur maximale d'un nom (un seul élément).
pub const NAME_MAX: usize = 255;
/// Profondeur maximale d'un chemin re-parcouru (garde-fou).
pub const MAX_DEPTH: usize = 1024;

/// Indicateurs d'ouverture d'un dossier : jamais de lien suivi.
pub const DIR_FLAGS: i32 = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// Pourquoi un nom est refusé.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameError {
    /// Vide, `.`, `..`, contient `/` ou NUL.
    Invalid,
    /// Plus de [`NAME_MAX`] octets.
    TooLong,
}

/// Nom d'un seul élément : ni vide, ni `.`/`..`, ni `/`, ni NUL, au plus 255 octets.
pub fn valid_name(n: &[u8]) -> Result<CString, NameError> {
    if n.is_empty() || n == b"." || n == b".." {
        return Err(NameError::Invalid);
    }
    if n.len() > NAME_MAX {
        return Err(NameError::TooLong);
    }
    if n.iter().any(|&c| c == b'/' || c == 0) {
        return Err(NameError::Invalid);
    }
    CString::new(n).map_err(|_| NameError::Invalid)
}

/// `errno` de macOS (valeur brute).
pub type Errno = i32;

/// Dernier `errno` du fil.
pub fn last_errno() -> Errno {
    std::io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

/// `fstatat(AT_SYMLINK_NOFOLLOW)`.
pub fn fstatat(dirfd: RawFd, name: &CStr) -> Result<libc::stat, Errno> {
    // SAFETY: `st` est une structure valide à remplir ; `name` est terminé par NUL.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstatat(dirfd, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) != 0 {
            return Err(last_errno());
        }
        Ok(st)
    }
}

/// `fstat`.
pub fn fstat(fd: RawFd) -> Result<libc::stat, Errno> {
    // SAFETY: idem.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstat(fd, &mut st) != 0 {
            return Err(last_errno());
        }
        Ok(st)
    }
}

/// `openat` ; le descripteur rendu appartient à l'appelant. `O_NOFOLLOW` est toujours ajouté.
pub fn openat(dirfd: RawFd, name: &CStr, flags: i32, mode: u32) -> Result<OwnedFd, Errno> {
    // SAFETY: `name` est terminé par NUL ; le descripteur rendu nous appartient.
    unsafe {
        let fd = libc::openat(
            dirfd,
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode as libc::c_uint,
        );
        if fd < 0 {
            return Err(last_errno());
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

/// Ouvre la racine d'un partage (suit les liens du chemin d'**entrée** choisi par l'utilisateur).
pub fn open_root(root: &Path) -> std::io::Result<OwnedFd> {
    let c = CString::new(root.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
    // SAFETY: chemin terminé par NUL ; le descripteur est pris en charge par `OwnedFd`.
    let fd = unsafe { libc::open(c.as_ptr(), DIR_FLAGS & !libc::O_NOFOLLOW) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` vient d'être ouvert.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Identité d'un objet : `(périphérique, inode)`.
pub fn key(st: &libc::stat) -> (u64, u64) {
    (u64::from(st.st_dev as u32), st.st_ino)
}

pub fn is_dir(st: &libc::stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFDIR
}
pub fn is_reg(st: &libc::stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFREG
}
pub fn is_lnk(st: &libc::stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFLNK
}

/// Erreur d'un parcours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkError {
    /// Un élément du chemin n'est pas un nom valide.
    BadName,
    /// Chemin trop profond.
    TooDeep,
    /// Erreur système (macOS) : un élément absent, un lien, un fichier au lieu d'un dossier…
    Errno(Errno),
}

/// Ouvre le dossier désigné par `names` en le parcourant depuis `root_fd`, un élément à la fois,
/// avec `O_NOFOLLOW | O_DIRECTORY` : aucun lien suivi, aucun `..`. `names` vide : la racine.
pub fn walk_dirs<'a>(
    root_fd: RawFd,
    names: impl IntoIterator<Item = &'a [u8]>,
) -> Result<OwnedFd, WalkError> {
    let mut fd = openat(root_fd, c".", DIR_FLAGS, 0).map_err(WalkError::Errno)?;
    for (depth, n) in names.into_iter().enumerate() {
        if depth >= MAX_DEPTH {
            return Err(WalkError::TooDeep);
        }
        let c = valid_name(n).map_err(|_| WalkError::BadName)?;
        fd = openat(fd.as_raw_fd(), &c, DIR_FLAGS, 0).map_err(WalkError::Errno)?;
    }
    Ok(fd)
}

/// Remonte au besoin la limite de descripteurs ouverts (256 par défaut sous macOS).
pub fn raise_nofile_limit() {
    // SAFETY: appels système sur une structure locale.
    unsafe {
        let mut rl: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) == 0 {
            let want = 16384u64;
            let hard = if rl.rlim_max == libc::RLIM_INFINITY {
                want
            } else {
                rl.rlim_max
            };
            let target = want.min(hard);
            if rl.rlim_cur < target {
                rl.rlim_cur = target;
                if libc::setrlimit(libc::RLIMIT_NOFILE, &rl) != 0 {
                    // macOS refuse parfois plus que OPEN_MAX (10240).
                    rl.rlim_cur = 10240.min(hard);
                    let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &rl);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn la_limite_de_256_descripteurs_est_relevee() {
        let lit = || unsafe {
            let mut rl: libc::rlimit = std::mem::zeroed();
            assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl), 0);
            rl
        };
        // Comme un processus lancé par le Finder.
        let mut rl = lit();
        rl.rlim_cur = 256;
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &rl) }, 0);
        raise_nofile_limit();
        assert!(lit().rlim_cur >= 10240.min(rl.rlim_max));
    }

    #[test]
    fn noms_valides() {
        assert!(valid_name(b"a.txt").is_ok());
        assert_eq!(valid_name(b""), Err(NameError::Invalid));
        assert_eq!(valid_name(b"."), Err(NameError::Invalid));
        assert_eq!(valid_name(b".."), Err(NameError::Invalid));
        assert_eq!(valid_name(b"a/b"), Err(NameError::Invalid));
        assert_eq!(valid_name(b"a\0b"), Err(NameError::Invalid));
        assert_eq!(valid_name(&[b'x'; 256]), Err(NameError::TooLong));
        assert!(valid_name(&[b'x'; 255]).is_ok());
    }

    #[test]
    fn parcours_sans_suivre_les_liens() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("racine");
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(d.path().join("dehors")).unwrap();
        symlink(d.path().join("dehors"), root.join("a/lien")).unwrap();
        let rfd = open_root(&root).unwrap();
        let ok = walk_dirs(rfd.as_raw_fd(), [b"a".as_slice(), b"b".as_slice()]).unwrap();
        assert!(is_dir(&fstat(ok.as_raw_fd()).unwrap()));
        // Lien symbolique : jamais suivi (ELOOP ou ENOTDIR selon le système).
        let e = walk_dirs(rfd.as_raw_fd(), [b"a".as_slice(), b"lien".as_slice()]).err();
        assert!(matches!(e, Some(WalkError::Errno(_))), "{e:?}");
        // `..` refusé.
        assert_eq!(
            walk_dirs(rfd.as_raw_fd(), [b"..".as_slice()]).err(),
            Some(WalkError::BadName)
        );
        assert_eq!(
            walk_dirs(rfd.as_raw_fd(), [b"a/b".as_slice()]).err(),
            Some(WalkError::BadName)
        );
        // Racine seule.
        assert!(walk_dirs(rfd.as_raw_fd(), std::iter::empty()).is_ok());
    }

    #[test]
    fn openat_ne_suit_pas_un_lien_final() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("f"), b"x").unwrap();
        symlink(d.path().join("f"), d.path().join("l")).unwrap();
        let rfd = open_root(d.path()).unwrap();
        assert!(openat(rfd.as_raw_fd(), c"f", libc::O_RDONLY, 0).is_ok());
        assert!(openat(rfd.as_raw_fd(), c"l", libc::O_RDONLY, 0).is_err());
        let st = fstatat(rfd.as_raw_fd(), c"l").unwrap();
        assert!(is_lnk(&st));
    }
}
