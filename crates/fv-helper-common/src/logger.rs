//! Journal d'un démon assistant : un seul fichier (`usb-helper.log`, `net-helper.log`), ouvert sans suivre de lien, rotation à
//! 1 Mio (un seul `.1`), en 0644 (lisible par l'utilisateur autorisé). Rien d'autre n'est écrit
//! sur le disque.

use std::ffi::CString;
use std::fs::File;
use std::io::Write;
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_BYTES: u64 = 1 << 20;

pub struct Logger {
    path: Option<PathBuf>,
    inner: Mutex<Inner>,
}

struct Inner {
    file: Option<File>,
    size: u64,
}

fn open_log(path: &Path) -> std::io::Result<File> {
    let c = CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| std::io::Error::other("chemin invalide"))?;
    // SAFETY: chemin C valide ; O_NOFOLLOW refuse un lien symbolique.
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o640,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // Lisible par l'utilisateur (il ne contient rien de sensible : codes d'erreur, identifiants
    // d'appareils, noms de VM) ; seul root écrit. Le umask du démon (077) l'aurait fermé.
    // SAFETY: descripteur valide ; un échec de fchmod n'est pas fatal.
    unsafe { libc::fchmod(fd, 0o644) };
    // SAFETY: descripteur tout juste ouvert, possédé par nous.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn timestamp() -> String {
    // SAFETY: time/localtime_r/strftime avec des tampons locaux.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        let mut buf = [0u8; 40];
        let n = libc::strftime(
            buf.as_mut_ptr().cast(),
            buf.len(),
            c"%Y-%m-%d %H:%M:%S".as_ptr(),
            &tm,
        );
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }
}

impl Logger {
    /// Journal dans `path` ; si l'ouverture échoue, les messages vont sur stderr.
    pub fn open(path: Option<&Path>) -> Self {
        let file = path.and_then(|p| open_log(p).ok());
        let size = file
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map_or(0, |m| m.len());
        Self {
            path: path.map(Path::to_path_buf),
            inner: Mutex::new(Inner { file, size }),
        }
    }

    /// Écrit une ligne. Le texte est filtré : aucun caractère de contrôle ne passe (une valeur
    /// venue d'un client ne peut pas fabriquer de fausses lignes de journal).
    pub fn log(&self, level: &str, msg: &str) {
        let clean: String = msg
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(600)
            .collect();
        let line = format!("{} [{level}] {clean}\n", timestamp());
        let Ok(mut g) = self.inner.lock() else { return };
        if g.size > MAX_BYTES {
            if let Some(p) = &self.path {
                let old = PathBuf::from(format!("{}.1", p.display()));
                let _ = std::fs::rename(p, old);
                g.file = open_log(p).ok();
                g.size = 0;
            }
        }
        match g.file.as_mut() {
            Some(f) => {
                if f.write_all(line.as_bytes()).is_ok() {
                    g.size += line.len() as u64;
                }
            }
            None => eprint!("{line}"),
        }
    }

    pub fn info(&self, msg: &str) {
        self.log("info", msg);
    }
    pub fn warn(&self, msg: &str) {
        self.log("warn", msg);
    }
    pub fn error(&self, msg: &str) {
        self.log("error", msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_filtre_les_controles() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.log");
        let l = Logger::open(Some(&p));
        l.info("a\nfausse ligne\r\x1b[31m");
        let s = std::fs::read_to_string(&p).unwrap();
        assert_eq!(s.lines().count(), 1);
        assert!(s.contains("a fausse ligne"));
    }

    #[test]
    fn journal_lisible_malgre_le_umask() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("m.log");
        // un ancien journal en 0600 (version précédente) est rouvert en 0644
        std::fs::write(&p, "ancien\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        let l = Logger::open(Some(&p));
        l.info("x");
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
    }

    #[test]
    fn refuse_un_lien() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("cible");
        std::fs::write(&target, "").unwrap();
        let link = d.path().join("lien.log");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(open_log(&link).is_err());
    }

    #[test]
    fn rotation() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("r.log");
        let l = Logger::open(Some(&p));
        l.inner.lock().unwrap().size = MAX_BYTES + 1;
        l.info("après rotation");
        assert!(d.path().join("r.log.1").exists());
        assert!(std::fs::read_to_string(&p)
            .unwrap()
            .contains("après rotation"));
    }
}
