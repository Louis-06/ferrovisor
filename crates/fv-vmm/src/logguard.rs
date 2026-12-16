//! Borne la taille du journal (`vmm.log`) : la sortie d'erreur de `fv-vmm` est un fichier ouvert en
//! ajout par le backend ; un veilleur le tronque quand il dépasse la limite (le descripteur étant
//! en `O_APPEND`, les écritures suivantes repartent du début du fichier vide).

use std::os::fd::RawFd;
use std::time::Duration;

/// Horodatage relatif au premier appel (« +12.345s »), pour les lignes de diagnostic du journal.
pub fn stamp() -> String {
    static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let t = T0.get_or_init(std::time::Instant::now).elapsed();
    format!("+{}.{:03}s", t.as_secs(), t.subsec_millis())
}

/// Taille maximale du journal avant troncature (8 Mio).
pub const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;

/// Tronque `fd` à zéro s'il s'agit d'un fichier régulier de plus de `limit` octets.
/// Renvoie `true` s'il a été tronqué.
pub fn truncate_if_larger(fd: RawFd, limit: u64) -> bool {
    // SAFETY: `st` est une structure C entièrement initialisée par fstat(2) en cas de succès.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstat(fd, &mut st) != 0 || (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return false;
        }
        if u64::try_from(st.st_size).unwrap_or(0) <= limit {
            return false;
        }
        libc::ftruncate(fd, 0) == 0
    }
}

/// Lance le veilleur sur la sortie d'erreur (vérification toutes les 20 s).
pub fn spawn_stderr_guard(limit: u64) {
    let _ = std::thread::Builder::new()
        .name("log-guard".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(20));
            if truncate_if_larger(2, limit) {
                eprintln!("fv-vmm : journal tronqué (limite {} Mio)", limit >> 20);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsRawFd;

    #[test]
    fn tronque_au_dela_de_la_limite_et_reprend_au_debut() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("l.log");
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&p)
            .unwrap();
        f.write_all(&[b'x'; 100]).unwrap();
        assert!(!truncate_if_larger(f.as_raw_fd(), 100));
        f.write_all(b"y").unwrap();
        assert!(truncate_if_larger(f.as_raw_fd(), 100));
        assert_eq!(std::fs::metadata(&p).unwrap().len(), 0);
        f.write_all(b"abc").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"abc");
    }

    #[test]
    fn ignore_les_non_fichiers() {
        let f = std::fs::File::open("/dev/null").unwrap();
        assert!(!truncate_if_larger(f.as_raw_fd(), 0));
    }
}
