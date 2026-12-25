//! Accès aux fichiers d'un partage, par `fv-fspass` : jamais de lien suivi, jamais de `..`, tout
//! chemin est re-parcouru depuis la racine ouverte une fois.

use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::Path;

use fv_fspass as fsp;

use crate::status::{self, Status};

/// Nombre maximal d'entrées d'un listing de dossier (borne de mémoire).
pub const MAX_DIR_ENTRIES: usize = 1_000_000;

/// Attributs de fichier Windows.
pub const ATTR_READONLY: u32 = 0x1;
pub const ATTR_HIDDEN: u32 = 0x2;
pub const ATTR_DIRECTORY: u32 = 0x10;
pub const ATTR_ARCHIVE: u32 = 0x20;
pub const ATTR_NORMAL: u32 = 0x80;

/// Un partage ouvert.
pub struct ShareRoot {
    pub name: String,
    pub root: OwnedFd,
    pub key: (u64, u64),
    pub readonly: bool,
    /// Non listé par `NetShareEnum` (partages techniques).
    pub hidden: bool,
}

impl ShareRoot {
    pub fn open(name: &str, path: &Path, readonly: bool, hidden: bool) -> std::io::Result<Self> {
        let root = fsp::open_root(path)?;
        let st = fsp::fstat(root.as_raw_fd()).map_err(std::io::Error::from_raw_os_error)?;
        fsp::raise_nofile_limit();
        Ok(Self {
            name: name.to_string(),
            key: fsp::key(&st),
            root,
            readonly,
            hidden,
        })
    }

    /// Dossier parent d'un chemin non vide (tous les composants sauf le dernier), sans lien suivi.
    pub fn parent_dir(&self, comps: &[Vec<u8>]) -> Result<OwnedFd, Status> {
        let n = comps.len().saturating_sub(1);
        fsp::walk_dirs(self.root.as_raw_fd(), comps[..n].iter().map(Vec::as_slice)).map_err(|e| {
            match e {
                fsp::WalkError::BadName => status::OBJECT_NAME_INVALID,
                fsp::WalkError::TooDeep => status::OBJECT_NAME_INVALID,
                fsp::WalkError::Errno(libc::EACCES) | fsp::WalkError::Errno(libc::EPERM) => {
                    status::ACCESS_DENIED
                }
                fsp::WalkError::Errno(_) => status::OBJECT_PATH_NOT_FOUND,
            }
        })
    }
}

/// Résultat d'une recherche de nom dans un dossier.
pub struct Found {
    pub cname: CString,
    pub st: libc::stat,
}

/// Cherche `name` (UTF-8, NFC) dans `dirfd` ; sur ENOENT, retente en NFD (volumes qui stockent les
/// noms décomposés). Les liens symboliques et fichiers spéciaux sont traités comme absents.
pub fn lookup(dirfd: RawFd, name: &[u8]) -> Result<Option<Found>, Status> {
    let try_one = |n: &[u8]| -> Result<Option<Found>, Status> {
        let c = fsp::valid_name(n).map_err(|_| status::OBJECT_NAME_INVALID)?;
        match fsp::fstatat(dirfd, &c) {
            Ok(st) => {
                if fsp::is_dir(&st) || fsp::is_reg(&st) {
                    Ok(Some(Found { cname: c, st }))
                } else {
                    Ok(None) // lien symbolique, tube, socket, périphérique : invisibles
                }
            }
            Err(libc::ENOENT) | Err(libc::ENOTDIR) => Ok(None),
            Err(e) => Err(status::from_errno(e)),
        }
    };
    if let Some(f) = try_one(name)? {
        return Ok(Some(f));
    }
    if let Ok(s) = std::str::from_utf8(name) {
        let d = crate::names::nfd(s);
        if d != s {
            if let Some(f) = try_one(d.as_bytes())? {
                return Ok(Some(f));
            }
        }
        // Fichier dont le nom sur le Mac porte lui-même un caractère de la zone privée.
        let w = crate::names::to_windows(s);
        if w != s && w.len() <= fsp::NAME_MAX {
            return try_one(w.as_bytes());
        }
    }
    Ok(None)
}

// ---- temps et attributs ---------------------------------------------------------------------

const EPOCH_DIFF: i64 = 11_644_473_600;

/// Date Unix → FILETIME (100 ns depuis 1601).
pub fn filetime(sec: i64, nsec: i64) -> u64 {
    let s = sec.saturating_add(EPOCH_DIFF);
    if s < 0 {
        return 0;
    }
    (s as u64)
        .saturating_mul(10_000_000)
        .saturating_add((nsec.clamp(0, 999_999_999) / 100) as u64)
}

/// FILETIME → `timespec` (`None` pour 0 et -1 : « inchangé »).
pub fn unix_time(ft: u64) -> Option<libc::timespec> {
    if ft == 0 || ft == u64::MAX {
        return None;
    }
    let secs = (ft / 10_000_000) as i64 - EPOCH_DIFF;
    let nsec = ((ft % 10_000_000) * 100) as i64;
    Some(libc::timespec {
        tv_sec: secs,
        tv_nsec: nsec,
    })
}

pub fn now_filetime() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` est une structure valide.
    unsafe {
        libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts);
    }
    filetime(ts.tv_sec, ts.tv_nsec)
}

/// Fiche d'un objet vue de Windows.
pub struct Info {
    pub creation: u64,
    pub access: u64,
    pub write: u64,
    pub change: u64,
    pub size: u64,
    pub alloc: u64,
    pub attrs: u32,
    pub nlink: u32,
    pub is_dir: bool,
    pub file_id: u64,
}

pub fn info(st: &libc::stat, name: &[u8]) -> Info {
    let is_dir = fsp::is_dir(st);
    let mut attrs = if is_dir { ATTR_DIRECTORY } else { ATTR_ARCHIVE };
    if st.st_mode & 0o200 == 0 {
        attrs |= ATTR_READONLY;
    }
    if name.first() == Some(&b'.') {
        attrs |= ATTR_HIDDEN;
    }
    let size = if is_dir { 0 } else { st.st_size.max(0) as u64 };
    let alloc = if is_dir {
        0
    } else {
        (st.st_blocks.max(0) as u64).saturating_mul(512)
    };
    Info {
        creation: filetime(st.st_birthtime, st.st_birthtime_nsec),
        access: filetime(st.st_atime, st.st_atime_nsec),
        write: filetime(st.st_mtime, st.st_mtime_nsec),
        change: filetime(st.st_ctime, st.st_ctime_nsec),
        size,
        alloc,
        attrs,
        nlink: u32::from(st.st_nlink).max(1),
        is_dir,
        file_id: st.st_ino,
    }
}

/// Un nom de dossier : octets UTF-8 normalisés NFC pour Windows, ou `None` si inutilisable.
pub fn listing_name(raw: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(raw).ok()?;
    let n = crate::names::nfc(s);
    if n.len() > fsp::NAME_MAX {
        return None; // impossible à rouvrir par son nom
    }
    let n = crate::names::to_windows(&n);
    crate::names::windows_safe_name(&n).then_some(n)
}

/// Entrée d'un listing.
pub struct DirEntry {
    pub name: String,
    pub st: libc::stat,
    pub index: u32,
}

/// Flux `readdir` d'un dossier, depuis le début, fermé à la destruction.
struct DirStream(*mut libc::DIR);

impl DirStream {
    fn open(dirfd: RawFd) -> Result<Self, Status> {
        // SAFETY: `dup` d'un descripteur valide ; `fdopendir` en prend possession (fermé par
        // closedir).
        unsafe {
            let d = libc::dup(dirfd);
            if d < 0 {
                return Err(status::from_errno(fsp::last_errno()));
            }
            libc::lseek(d, 0, libc::SEEK_SET);
            let p = libc::fdopendir(d);
            if p.is_null() {
                libc::close(d);
                return Err(status::from_errno(fsp::last_errno()));
            }
            Ok(Self(p))
        }
    }

    /// Nom brut de l'entrée suivante, hors `.` et `..`.
    fn next(&mut self) -> Option<&[u8]> {
        loop {
            // SAFETY: flux valide ; `readdir` renvoie null à la fin.
            let ent = unsafe { libc::readdir(self.0) };
            if ent.is_null() {
                return None;
            }
            // SAFETY: `d_name` est terminé par NUL ; valable jusqu'au prochain `readdir`, ce que
            // l'emprunt exclusif de `self` garantit.
            let raw = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) }.to_bytes();
            if raw != b"." && raw != b".." {
                return Some(raw);
            }
        }
    }
}

impl Drop for DirStream {
    fn drop(&mut self) {
        // SAFETY: flux ouvert par `fdopendir`, fermé une seule fois ici.
        unsafe {
            libc::closedir(self.0);
        }
    }
}

/// Liste un dossier (fd déjà ouvert) : `.` et `..` d'abord, puis les entrées triées. Liens
/// symboliques et fichiers spéciaux omis, noms inutilisables par Windows omis.
pub fn read_dir(dirfd: RawFd, pattern: &crate::names::Pattern) -> Result<Vec<DirEntry>, Status> {
    let mut stream = DirStream::open(dirfd)?;
    let mut out: Vec<DirEntry> = Vec::new();
    let self_st = fsp::fstat(dirfd).map_err(status::from_errno)?;
    // Comme Samba : « . » et « .. » dans tous les dossiers, racine comprise (Windows les masque).
    for dot in [".", ".."] {
        if pattern.is_match(dot) {
            out.push(DirEntry {
                name: dot.to_string(),
                st: self_st,
                index: 0,
            });
        }
    }
    let mut named: Vec<DirEntry> = Vec::new();
    while let Some(raw) = stream.next() {
        let Some(name) = listing_name(raw) else {
            continue;
        };
        if !pattern.is_match(&name) {
            continue;
        }
        let Ok(c) = CString::new(raw) else { continue };
        let Ok(st) = fsp::fstatat(dirfd, &c) else {
            continue;
        };
        if !(fsp::is_dir(&st) || fsp::is_reg(&st)) {
            continue;
        }
        if named.len() >= MAX_DIR_ENTRIES {
            break;
        }
        named.push(DirEntry { name, st, index: 0 });
    }
    named.sort_by(|a, b| a.name.cmp(&b.name));
    out.extend(named);
    for (i, e) in out.iter_mut().enumerate() {
        e.index = i as u32 + 1;
    }
    Ok(out)
}

/// Le dossier est-il vide ? Toutes les entrées comptent, même celles que les listages omettent
/// (liens, tubes, noms inutilisables) : sinon la suppression est acceptée puis échoue en silence.
pub fn dir_is_empty(dirfd: RawFd) -> Result<bool, Status> {
    Ok(DirStream::open(dirfd)?.next().is_none())
}

/// `fstatfs` : (taille totale, octets disponibles, octets libres, taille de bloc).
pub fn statfs(fd: RawFd) -> Result<(u64, u64, u64, u64), Status> {
    // SAFETY: structure locale remplie par fstatfs.
    unsafe {
        let mut s: libc::statfs = std::mem::zeroed();
        if libc::fstatfs(fd, &mut s) != 0 {
            return Err(status::from_errno(fsp::last_errno()));
        }
        let bs = u64::from(s.f_bsize).max(512);
        Ok((
            s.f_blocks.saturating_mul(bs),
            s.f_bavail.saturating_mul(bs),
            s.f_bfree.saturating_mul(bs),
            bs,
        ))
    }
}

/// Ouvre un nouveau descripteur du même dossier (indépendant : position propre).
pub fn reopen_dir(fd: RawFd) -> Result<OwnedFd, Status> {
    fsp::openat(fd, c".", fsp::DIR_FLAGS, 0).map_err(status::from_errno)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filetime_aller_retour() {
        let ft = filetime(1_700_000_000, 123_456_700);
        let ts = unix_time(ft).unwrap();
        assert_eq!(ts.tv_sec, 1_700_000_000);
        assert_eq!(ts.tv_nsec, 123_456_700);
        assert!(unix_time(0).is_none());
        assert!(unix_time(u64::MAX).is_none());
        assert_eq!(filetime(-20_000_000_000, 0), 0);
    }
}
