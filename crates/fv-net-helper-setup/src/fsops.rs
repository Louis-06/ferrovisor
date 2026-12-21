//! Opérations sur fichiers sans suivre de lien symbolique : tout passe par un descripteur de
//! dossier (`openat`, `renameat`, `unlinkat`) et `O_NOFOLLOW`.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

pub type Owner = (u32, u32);

fn cstr(s: &str) -> io::Result<CString> {
    CString::new(s).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL dans un nom"))
}

/// Un nom de fichier simple : ni `/`, ni `.`/`..`, ni vide.
pub fn check_name(name: &str) -> io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("nom de fichier refusé : {name:?}"),
        ));
    }
    Ok(())
}

fn cvt(r: libc::c_int) -> io::Result<libc::c_int> {
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

fn symlink_error(e: io::Error, what: &str) -> io::Error {
    if e.raw_os_error() == Some(libc::ELOOP) || e.raw_os_error() == Some(libc::ENOTDIR) {
        io::Error::other(format!(
            "{what} : lien symbolique ou type inattendu (refusé)"
        ))
    } else {
        e
    }
}

/// Nombre aléatoire du système (`arc4random`).
pub fn random_u64() -> u64 {
    let mut b = [0u8; 8];
    // SAFETY: tampon valide de 8 octets.
    unsafe { libc::arc4random_buf(b.as_mut_ptr().cast(), b.len()) };
    u64::from_le_bytes(b)
}

pub struct DirFd {
    fd: OwnedFd,
}

impl DirFd {
    /// Ouvre un dossier existant ; le dernier composant ne doit pas être un lien symbolique.
    pub fn open(path: &Path) -> io::Result<Self> {
        let p = cstr(
            path.to_str()
                .ok_or_else(|| io::Error::other("chemin non UTF-8"))?,
        )?;
        // SAFETY: chemin C valide ; descripteur propriétaire ci-dessous.
        let fd = cvt(unsafe {
            libc::open(
                p.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        })
        .map_err(|e| symlink_error(e, &path.display().to_string()))?;
        // SAFETY: `fd` vient d'être ouvert et n'appartient à personne d'autre.
        Ok(Self {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        })
    }

    /// `install -d -o root -g wheel -m MODE` : crée le dossier s'il manque (le parent doit exister),
    /// refuse un lien symbolique, fixe propriétaire et mode (sur le descripteur : pas de course).
    pub fn ensure_dir(path: &Path, mode: u32, owner: Owner) -> io::Result<Self> {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("dossier sans parent"))?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| io::Error::other("nom de dossier invalide"))?;
        check_name(name)?;
        let pd = Self::open(parent)?;
        let c = cstr(name)?;
        // SAFETY: descripteur de dossier et nom valides.
        let r = unsafe { libc::mkdirat(pd.fd.as_raw_fd(), c.as_ptr(), 0o700) };
        if r < 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EEXIST) {
                return Err(e);
            }
        }
        let d = pd.open_dir(name)?;
        // SAFETY: descripteur valide.
        cvt(unsafe { libc::fchown(d.fd.as_raw_fd(), owner.0, owner.1) })?;
        cvt(unsafe { libc::fchmod(d.fd.as_raw_fd(), mode as libc::mode_t) })?;
        Ok(d)
    }

    /// Ouvre un sous-dossier sans suivre de lien.
    pub fn open_dir(&self, name: &str) -> io::Result<Self> {
        check_name(name)?;
        let c = cstr(name)?;
        // SAFETY: descripteur de dossier et nom valides.
        let fd = cvt(unsafe {
            libc::openat(
                self.fd.as_raw_fd(),
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        })
        .map_err(|e| symlink_error(e, name))?;
        // SAFETY: descripteur neuf.
        Ok(Self {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        })
    }

    /// Crée un sous-dossier de mode 0700 (échoue s'il existe).
    pub fn mkdir_private(&self, name: &str) -> io::Result<()> {
        check_name(name)?;
        let c = cstr(name)?;
        // SAFETY: descripteur de dossier et nom valides.
        cvt(unsafe { libc::mkdirat(self.fd.as_raw_fd(), c.as_ptr(), 0o700) }).map(|_| ())
    }

    fn write_all(fd: &OwnedFd, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            // SAFETY: tampon valide de `bytes.len()` octets.
            let n = unsafe { libc::write(fd.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            bytes = &bytes[n as usize..];
        }
        Ok(())
    }

    fn create_excl(&self, name: &str) -> io::Result<OwnedFd> {
        let c = cstr(name)?;
        // SAFETY: descripteur de dossier et nom valides ; création exclusive sans suivre de lien.
        let fd = cvt(unsafe {
            libc::openat(
                self.fd.as_raw_fd(),
                c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        })?;
        // SAFETY: descripteur neuf.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        Ok(fd)
    }

    /// Crée un fichier neuf (échoue s'il existe), de propriétaire et mode donnés.
    pub fn create_new(&self, name: &str, bytes: &[u8], mode: u32, owner: Owner) -> io::Result<()> {
        check_name(name)?;
        let fd = self.create_excl(name)?;
        let r = (|| {
            Self::write_all(&fd, bytes)?;
            // SAFETY: descripteur valide.
            cvt(unsafe { libc::fchown(fd.as_raw_fd(), owner.0, owner.1) })?;
            cvt(unsafe { libc::fchmod(fd.as_raw_fd(), mode as libc::mode_t) })?;
            cvt(unsafe { libc::fsync(fd.as_raw_fd()) })?;
            Ok(())
        })();
        if r.is_err() {
            let _ = self.unlink(name);
        }
        r
    }

    /// Installe `bytes` sous `name` de façon atomique : fichier temporaire exclusif, propriétaire
    /// et mode fixés, puis `renameat` (remplace un fichier ou un lien existant, sans le suivre).
    pub fn install_atomic(
        &self,
        name: &str,
        bytes: &[u8],
        mode: u32,
        owner: Owner,
    ) -> io::Result<()> {
        check_name(name)?;
        let tmp = format!(".{name}.tmp.{:016x}", random_u64());
        self.create_new(&tmp, bytes, mode, owner)?;
        let (a, b) = (cstr(&tmp)?, cstr(name)?);
        // SAFETY: descripteur de dossier et noms valides.
        let r = cvt(unsafe {
            libc::renameat(
                self.fd.as_raw_fd(),
                a.as_ptr(),
                self.fd.as_raw_fd(),
                b.as_ptr(),
            )
        });
        if r.is_err() {
            let _ = self.unlink(&tmp);
        }
        r.map(|_| ())
    }

    /// Lit un fichier ordinaire (jamais un lien, un tube ou un périphérique), au plus `max` octets.
    pub fn read_file(&self, name: &str, max: u64) -> io::Result<Vec<u8>> {
        check_name(name)?;
        let c = cstr(name)?;
        read_regular_at(self.fd.as_raw_fd(), &c, max)
    }

    /// Type du nom sans suivre de lien : `None` s'il n'existe pas.
    pub fn lstat_mode(&self, name: &str) -> io::Result<Option<u32>> {
        check_name(name)?;
        let c = cstr(name)?;
        // SAFETY: `st` est écrit par `fstatat`.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let r = unsafe {
            libc::fstatat(
                self.fd.as_raw_fd(),
                c.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if r < 0 {
            let e = io::Error::last_os_error();
            return if e.raw_os_error() == Some(libc::ENOENT) {
                Ok(None)
            } else {
                Err(e)
            };
        }
        Ok(Some(st.st_mode as u32))
    }

    /// `chmod` d'un fichier ordinaire existant ; rien s'il n'existe pas ; refus d'un lien.
    pub fn chmod_regular_if_present(&self, name: &str, mode: u32) -> io::Result<bool> {
        match self.lstat_mode(name)? {
            None => Ok(false),
            Some(m) if (m & libc::S_IFMT as u32) == libc::S_IFREG as u32 => {
                let c = cstr(name)?;
                // SAFETY: descripteur de dossier et nom valides.
                let fd = cvt(unsafe {
                    libc::openat(
                        self.fd.as_raw_fd(),
                        c.as_ptr(),
                        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                })
                .map_err(|e| symlink_error(e, name))?;
                // SAFETY: descripteur neuf.
                let fd = unsafe { OwnedFd::from_raw_fd(fd) };
                cvt(unsafe { libc::fchmod(fd.as_raw_fd(), mode as libc::mode_t) })?;
                Ok(true)
            }
            Some(_) => Err(io::Error::other(format!(
                "{name} n'est pas un fichier ordinaire (lien symbolique ou autre) : refusé"
            ))),
        }
    }

    /// `rm -f` : supprime l'entrée elle-même (un lien est retiré, jamais suivi) ; absent = succès.
    pub fn unlink(&self, name: &str) -> io::Result<()> {
        check_name(name)?;
        let c = cstr(name)?;
        // SAFETY: descripteur de dossier et nom valides.
        let r = unsafe { libc::unlinkat(self.fd.as_raw_fd(), c.as_ptr(), 0) };
        if r < 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::ENOENT) {
                return Err(e);
            }
        }
        Ok(())
    }

    /// `rmdir` d'un sous-dossier vide.
    pub fn rmdir(&self, name: &str) -> io::Result<()> {
        check_name(name)?;
        let c = cstr(name)?;
        // SAFETY: descripteur de dossier et nom valides.
        cvt(unsafe { libc::unlinkat(self.fd.as_raw_fd(), c.as_ptr(), libc::AT_REMOVEDIR) })
            .map(|_| ())
    }
}

fn read_regular_at(dirfd: libc::c_int, c: &CString, max: u64) -> io::Result<Vec<u8>> {
    // SAFETY: descripteur et chemin valides ; ouverture sans suivre de lien.
    let fd = cvt(unsafe {
        libc::openat(
            dirfd,
            c.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    })
    .map_err(|e| symlink_error(e, "fichier"))?;
    // SAFETY: descripteur neuf.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: `st` est écrit par `fstat`.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    cvt(unsafe { libc::fstat(fd.as_raw_fd(), &mut st) })?;
    if (st.st_mode as u32 & libc::S_IFMT as u32) != libc::S_IFREG as u32 {
        return Err(io::Error::other("pas un fichier ordinaire"));
    }
    if st.st_size < 0 || st.st_size as u64 > max {
        return Err(io::Error::other(format!(
            "fichier trop grand (plus de {max} octets)"
        )));
    }
    let mut out = Vec::with_capacity(st.st_size as usize);
    let mut buf = vec![0u8; 1 << 16];
    loop {
        // SAFETY: tampon valide.
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
        if out.len() as u64 > max {
            return Err(io::Error::other(format!(
                "fichier trop grand (plus de {max} octets)"
            )));
        }
    }
    Ok(out)
}

/// Lit un fichier ordinaire par chemin (dernier composant sans lien symbolique, taille bornée).
pub fn read_regular_file(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("chemin sans dossier"))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::other("nom invalide"))?;
    check_name(name)?;
    // Le dossier parent peut passer par des liens système (`/var`) : seul le fichier est contrôlé.
    let p = cstr(
        parent
            .to_str()
            .ok_or_else(|| io::Error::other("chemin non UTF-8"))?,
    )?;
    // SAFETY: chemin C valide.
    let dfd = cvt(unsafe {
        libc::open(
            p.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    })?;
    // SAFETY: descripteur neuf.
    let dfd = unsafe { OwnedFd::from_raw_fd(dfd) };
    read_regular_at(dfd.as_raw_fd(), &cstr(name)?, max)
}

/// Mode (bits de permission) d'un fichier, sans suivre de lien. Utile aux tests.
pub fn mode_and_owner(path: &Path) -> io::Result<(u32, u32, u32)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path)?;
    Ok((m.mode() & 0o7777, m.uid(), m.gid()))
}
