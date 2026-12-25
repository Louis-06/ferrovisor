//! Verrou « lire, modifier, réécrire » d'un fichier de réglages partagé par l'app et `fvctl`.
//!
//! Chaque écriture est déjà atomique, mais pas la séquence : deux programmes qui lisent la même
//! version puis réécrivent chacun la leur perdent l'un des deux changements. Le verrou couvre la
//! séquence entière ; il tombe avec le processus, même tué.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Error, ErrorKind};
use std::marker::PhantomData;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Au-delà, l'autre programme est sans doute bloqué : on le dit au lieu d'attendre sans fin.
const WAIT: Duration = Duration::from_secs(10);

thread_local! {
    /// Verrous tenus par ce fil : un réglage qui en modifie un autre ne s'attend pas lui-même.
    static HELD: RefCell<HashMap<PathBuf, (File, u32)>> = RefCell::new(HashMap::new());
}

/// Tenu jusqu'à sa destruction, sur le fil qui l'a pris.
#[derive(Debug)]
#[must_use]
pub struct EditLock {
    path: PathBuf,
    _same_thread: PhantomData<*const ()>,
}

impl EditLock {
    /// Attend le verrou `path` (créé au besoin). [`ErrorKind::WouldBlock`] : toujours pris après 10 s.
    pub fn acquire(path: &Path) -> std::io::Result<Self> {
        Self::acquire_within(path, WAIT)
    }

    fn acquire_within(path: &Path, wait: Duration) -> std::io::Result<Self> {
        let again = HELD.with_borrow_mut(|h| h.get_mut(path).map(|(_, n)| *n += 1).is_some());
        if !again {
            let file = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path)?;
            let end = Instant::now() + wait;
            // SAFETY: descripteur ouvert, valide pendant l'appel ; flock n'a pas d'autre effet.
            while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                let e = Error::last_os_error();
                match e.kind() {
                    ErrorKind::Interrupted => {}
                    ErrorKind::WouldBlock if Instant::now() < end => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    _ => return Err(e),
                }
            }
            HELD.with_borrow_mut(|h| h.insert(path.to_path_buf(), (file, 1)));
        }
        Ok(Self {
            path: path.to_path_buf(),
            _same_thread: PhantomData,
        })
    }
}

impl Drop for EditLock {
    fn drop(&mut self) {
        // Fil en cours d'arrêt : le fichier est déjà fermé, donc le verrou rendu.
        let _ = HELD.try_with(|h| {
            let mut h = h.borrow_mut();
            if let Some((_, n)) = h.get_mut(&self.path) {
                *n -= 1;
                if *n == 0 {
                    h.remove(&self.path);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repris_par_le_meme_fil_refuse_aux_autres_puis_rendu() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.lock");
        let court = Duration::from_millis(30);
        let autre = |p: &Path| {
            let p = p.to_path_buf();
            std::thread::spawn(move || EditLock::acquire_within(&p, court).map(|_| ()))
                .join()
                .unwrap()
        };
        let a = EditLock::acquire(&p).unwrap();
        let b = EditLock::acquire(&p).unwrap();
        assert_eq!(autre(&p).unwrap_err().kind(), ErrorKind::WouldBlock);
        drop(a);
        assert!(autre(&p).is_err(), "encore tenu par le second");
        drop(b);
        autre(&p).unwrap();
    }
}
