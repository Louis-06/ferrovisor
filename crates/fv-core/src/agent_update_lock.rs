//! Une seule mise à jour de l'agent à la fois par VM, tous programmes confondus (app et `fvctl`).
//!
//! Le relais diffuse à l'agent les messages de tous ses clients. Un agent antérieur à l'étape 23b
//! écrit tout envoi dans le même fichier `fv-agent.new` : un second envoi arrivé entre la validation
//! et le remplacement abîmait l'exécutable mis en place, et l'agent ne démarrait plus.
//!
//! Le verrou est un `flock` sur `run/agent-update.lock` (relâché à la mort du processus). Le fichier
//! garde l'empreinte de la dernière mise à jour réussie : celui qui a attendu ne la renvoie pas.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

/// Durée pendant laquelle une mise à jour réussie n'est pas renvoyée (redémarrage de l'agent).
const RECENT: Duration = Duration::from_secs(30);

/// Verrou tenu jusqu'à la fin de la portée.
pub(crate) struct UpdateLock(File);

pub(crate) enum Acquired {
    /// À nous d'envoyer la mise à jour.
    Go(UpdateLock),
    /// Un autre programme vient d'installer exactement cet exécutable.
    JustDone,
}

impl UpdateLock {
    /// Attend le verrou au plus `wait`. `Err` : toujours pris, ou dossier inaccessible.
    pub(crate) fn acquire(run_dir: &Path, sha: &str, wait: Duration) -> std::io::Result<Acquired> {
        std::fs::create_dir_all(run_dir)?;
        let mut f = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(run_dir.join("agent-update.lock"))?;
        let end = Instant::now() + wait;
        // SAFETY: descripteur valide pour la durée de l'appel ; flock n'a pas d'autre effet.
        while unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::WouldBlock || Instant::now() >= end {
                return Err(e);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut last = String::new();
        // Contenu illisible : traité comme absent.
        let _ = f.read_to_string(&mut last);
        let recent = f
            .metadata()?
            .modified()?
            .elapsed()
            .is_ok_and(|age| age < RECENT);
        if recent && !sha.is_empty() && last.trim().eq_ignore_ascii_case(sha) {
            return Ok(Acquired::JustDone);
        }
        f.set_len(0)?;
        Ok(Acquired::Go(Self(f)))
    }

    /// Note l'empreinte installée, pour les programmes qui attendent le verrou.
    pub(crate) fn done(&mut self, sha: &str) {
        let _ = self
            .0
            .seek(SeekFrom::Start(0))
            .and_then(|_| self.0.write_all(sha.as_bytes()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COURT: Duration = Duration::from_millis(50);

    #[test]
    fn un_seul_envoi_a_la_fois_puis_le_second_ne_renvoie_pas() {
        let d = tempfile::tempdir().unwrap();
        let Acquired::Go(mut premier) = UpdateLock::acquire(d.path(), "aa", COURT).unwrap() else {
            panic!("libre");
        };
        assert!(UpdateLock::acquire(d.path(), "aa", COURT).is_err(), "pris");
        // Le second attend, puis constate que c'est fait.
        let dir = d.path().to_path_buf();
        let second =
            std::thread::spawn(move || UpdateLock::acquire(&dir, "AA", Duration::from_secs(5)));
        std::thread::sleep(COURT);
        premier.done("aa");
        drop(premier);
        assert!(matches!(
            second.join().unwrap().unwrap(),
            Acquired::JustDone
        ));
        // Un autre exécutable reste à envoyer.
        assert!(matches!(
            UpdateLock::acquire(d.path(), "bb", COURT).unwrap(),
            Acquired::Go(_)
        ));
    }

    #[test]
    fn apres_un_echec_le_suivant_envoie() {
        let d = tempfile::tempdir().unwrap();
        drop(UpdateLock::acquire(d.path(), "aa", COURT).unwrap());
        assert!(matches!(
            UpdateLock::acquire(d.path(), "aa", COURT).unwrap(),
            Acquired::Go(_)
        ));
    }
}
