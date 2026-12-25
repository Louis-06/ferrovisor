//! Utilitaires processus : pid, signaux, lancement détaché.

use std::fs::{self, File, OpenOptions};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::BackendError;

/// Lit un pid depuis un fichier.
pub fn read_pid(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// `kill(pid, 0)` : le processus existe-t-il ?
pub fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 = simple test d'existence, aucun effet sur le processus.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Envoie un signal.
/// Pid du fichier `path` si ce processus vit encore **et** que c'est bien lui qui l'a écrit : après un
/// redémarrage du Mac, le même numéro peut appartenir à un tout autre programme.
pub fn read_live_pid(path: &Path) -> Option<u32> {
    let pid = read_pid(path)?;
    let written = fs::metadata(path).and_then(|m| m.modified()).ok()?;
    (pid_alive(pid) && started_before(pid, written)).then_some(pid)
}

/// Le processus existait-il déjà à l'instant `t` ? `false` aussi pour un processus terminé que son parent
/// n'a pas encore relevé.
#[cfg(target_os = "macos")]
fn started_before(pid: u32, t: std::time::SystemTime) -> bool {
    /// L'horloge du Mac peut être corrigée de peu entre les deux instants.
    const SLACK: Duration = Duration::from_secs(5);
    // SAFETY: `proc_bsdinfo` n'est fait que d'entiers : tout à zéro est valide.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: tampon de `size` octets, valide pendant l'appel.
    let n = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            std::ptr::from_mut(&mut info).cast(),
            size,
        )
    };
    n == size && std::time::UNIX_EPOCH + Duration::from_secs(info.pbi_start_tvsec) <= t + SLACK
}

#[cfg(not(target_os = "macos"))]
fn started_before(_: u32, _: std::time::SystemTime) -> bool {
    true
}

/// Relève l'enfant à sa fin. Sans cela, une VM lancée par l'app resterait, éteinte, un processus
/// « zombie » que `kill(pid, 0)` déclare vivant.
pub fn reap(mut child: Child) {
    let _ = std::thread::Builder::new()
        .name("fv-reap".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let _ = child.wait();
        });
}

pub fn signal(pid: u32, sig: libc::c_int) {
    if let Ok(pid) = libc::pid_t::try_from(pid) {
        if pid > 0 {
            // SAFETY: appel kill(2) avec un pid strictement positif.
            unsafe { libc::kill(pid, sig) };
        }
    }
}

/// Attend la disparition d'un processus. Renvoie `true` s'il a disparu.
pub fn wait_gone(pid: u32, timeout: Duration) -> bool {
    let start = Instant::now();
    while pid_alive(pid) {
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

/// Début d'une séance : efface les marqueurs de la séance précédente (agent vu, arrêt demandé),
/// que l'arrêt de la VM conserve exprès (voir `VmBundle::agent_seen_marker`).
pub fn reset_session_markers(bundle: &fv_config::VmBundle) {
    let _ = fs::remove_file(bundle.agent_seen_marker());
    let _ = fs::remove_file(bundle.stop_requested_marker());
}

/// Note que l'hôte demande l'arrêt de la VM : cet arrêt ne signalera jamais la fin d'une
/// installation automatique.
pub fn mark_stop_requested(bundle: &fv_config::VmBundle) {
    let _ = fs::create_dir_all(bundle.run_dir());
    let _ = fs::write(bundle.stop_requested_marker(), "");
}

/// L'arrêt demandé a échoué et la VM tourne toujours : elle peut encore finir seule, la demande
/// est retirée.
pub fn withdraw_stop_requested(bundle: &fv_config::VmBundle) {
    let _ = fs::remove_file(bundle.stop_requested_marker());
}

/// Marge accordée après le délai d'un arrêt ACPI avant de le déclarer échoué : un invité qui
/// s'éteint juste après (Windows termine ses applications ouvertes, notamment en mode Cohérence)
/// ne doit pas être signalé comme resté allumé.
pub const STOP_GRACE: Duration = Duration::from_secs(10);

/// Attend la fin d'un arrêt ACPI : jusqu'à `timeout` depuis `start`, puis [`STOP_GRACE`]. Renvoie
/// `true` si le processus a disparu.
pub fn wait_gone_with_grace(pid: u32, start: Instant, timeout: Duration) -> bool {
    wait_gone(pid, timeout.saturating_sub(start.elapsed())) || wait_gone(pid, STOP_GRACE)
}

/// Message d'un arrêt ACPI sans effet : durée réellement attendue (délai et marge).
pub fn stop_timeout_message(waited: Duration) -> String {
    format!(
        "la VM ne s'est pas éteinte après {} s : une application ouverte attend peut-être une \
         réponse, ou des mises à jour s'installent. Regardez son écran puis réessayez ; forcer \
         l'arrêt pendant une mise à jour peut abîmer le système",
        waited.as_secs()
    )
}

/// Lance une commande détachée (nouvelle session via `setsid`), sortie vers `log`.
pub fn spawn_detached(mut cmd: Command, log: &Path) -> Result<Child, BackendError> {
    let out = open_log(log)?;
    let err = out
        .try_clone()
        .map_err(|e| BackendError::io("duplication du journal", e))?;
    cmd.stdin(Stdio::null()).stdout(out).stderr(err);
    // SAFETY: `setsid` est async-signal-safe, seul appel effectué entre fork et exec.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let program = cmd.get_program().to_string_lossy().into_owned();
    cmd.spawn()
        .map_err(|e| BackendError::io(format!("lancement de {program}"), e))
}

fn open_log(path: &Path) -> Result<File, BackendError> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| BackendError::io(format!("ouverture de {}", path.display()), e))
}

/// Dernières lignes d'un fichier journal (pour les messages d'erreur).
pub fn tail(path: &Path, lines: usize) -> String {
    let data = fs::read_to_string(path).unwrap_or_default();
    let all: Vec<&str> = data.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_d_arret_donne_la_duree_reellement_attendue() {
        let m = stop_timeout_message(Duration::from_secs(70));
        assert!(m.contains("après 70 s"), "{m}");
        // Forcer pendant une mise à jour du système l'abîme : le message prévient, il n'y pousse pas.
        assert!(m.contains("mises à jour") && !m.contains("--force"), "{m}");
    }

    #[test]
    fn marge_apres_le_delai() {
        // Un processus qui disparaît pendant la marge n'est pas un échec.
        let child = Command::new("/bin/sleep").arg("1").spawn().unwrap();
        let pid = child.id();
        let mut child = child;
        let waiter = std::thread::spawn(move || {
            let _ = child.wait();
        });
        // Délai déjà écoulé : seule la marge attend.
        let start = Instant::now() - Duration::from_secs(100);
        assert!(wait_gone_with_grace(pid, start, Duration::from_secs(60)));
        waiter.join().unwrap();
    }

    #[test]
    fn pid_courant_vivant() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(0));
    }

    #[test]
    fn lecture_pid() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.pid");
        assert_eq!(read_pid(&p), None);
        fs::write(&p, "1234\n").unwrap();
        assert_eq!(read_pid(&p), Some(1234));
        fs::write(&p, "abc").unwrap();
        assert_eq!(read_pid(&p), None);
    }

    #[test]
    fn detache_et_journal() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("l.log");
        let mut cmd = Command::new("/bin/echo");
        cmd.arg("bonjour");
        let mut child = spawn_detached(cmd, &log).unwrap();
        child.wait().unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap().trim(), "bonjour");
        assert_eq!(tail(&log, 5), "bonjour");
    }

    #[test]
    fn pid_d_un_autre_programme_ou_zombie_n_est_pas_vivant() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("vmm.pid");
        fs::write(&f, std::process::id().to_string()).unwrap();
        assert_eq!(read_live_pid(&f), Some(std::process::id()));
        // Fichier d'avant un redémarrage du Mac : le processus d'aujourd'hui est plus jeune que lui.
        let old = std::time::SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
        File::options()
            .write(true)
            .open(&f)
            .unwrap()
            .set_modified(old)
            .unwrap();
        #[cfg(target_os = "macos")]
        assert_eq!(read_live_pid(&f), None);
        // Enfant terminé mais pas relevé, puis relevé.
        let child = Command::new("/usr/bin/true").spawn().unwrap();
        let pid = child.id();
        fs::write(&f, pid.to_string()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        #[cfg(target_os = "macos")]
        assert_eq!(read_live_pid(&f), None);
        reap(child);
        assert!(wait_gone(pid, Duration::from_secs(5)));
    }
}
