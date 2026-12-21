//! Essai réel de l'arrêt des processus Samba d'une VM (étape 19d), sans Samba : le binaire de test
//! lui-même, copié sous le nom `samba-dcerpcd` / `rpcd_classic`, joue des processus Samba
//! inoffensifs (il dort). Banc sans harnais : le même exécutable sert de « faux Samba » quand
//! `FV_FAKE_SAMBA` est défini.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

use fv_net::smbreap::{find_share_processes, reap_share_processes, Reaped};

fn fake(dir: &Path, name: &str, conf: &Path) -> Child {
    let exe: PathBuf = dir.join(name);
    if !exe.exists() {
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
    }
    Command::new(&exe)
        .arg(format!("--configfile={}", conf.display()))
        .env("FV_FAKE_SAMBA", "1")
        .spawn()
        .expect("faux processus Samba")
}

fn wait_found(conf: &Path, n: usize) -> Vec<i32> {
    for _ in 0..100 {
        let f = find_share_processes(conf);
        if f.len() == n {
            return f;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    find_share_processes(conf)
}

fn arrete_seulement_les_processus_de_la_vm() {
    let dir = tempfile::tempdir().unwrap();
    let conf_a = dir.path().join("a.fvm/shares/smb.conf");
    let conf_b = dir.path().join("b.fvm/shares/smb.conf");
    let mut a1 = fake(dir.path(), "samba-dcerpcd", &conf_a);
    let mut a2 = fake(dir.path(), "rpcd_classic", &conf_a);
    let mut b1 = fake(dir.path(), "samba-dcerpcd", &conf_b);
    let mut found = wait_found(&conf_a, 2);
    found.sort();
    let mut want = vec![a1.id() as i32, a2.id() as i32];
    want.sort();
    assert_eq!(found, want, "processus de la VM A");
    assert_eq!(wait_found(&conf_b, 1), vec![b1.id() as i32]);

    let r = reap_share_processes(&conf_a, Duration::from_secs(5));
    assert_eq!(r.terminated, 2);
    assert_eq!(r.killed, 0);
    let _ = a1.wait();
    let _ = a2.wait();
    assert!(find_share_processes(&conf_a).is_empty());
    // La VM B n'a pas été touchée.
    assert!(b1.try_wait().unwrap().is_none(), "VM B arrêtée à tort");
    assert_eq!(find_share_processes(&conf_b), vec![b1.id() as i32]);
    assert_eq!(
        reap_share_processes(&conf_a, Duration::from_secs(1)),
        Reaped::default()
    );
    let _ = b1.kill();
    let _ = b1.wait();
    println!("test arrete_seulement_les_processus_de_la_vm ... ok");
}

fn un_processus_qui_ignore_sigterm_est_tue() {
    let dir = tempfile::tempdir().unwrap();
    let conf = dir.path().join("c.fvm/shares/smb.conf");
    let exe = dir.path().join("samba-dcerpcd");
    std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
    let mut c = Command::new(&exe)
        .arg(format!("--configfile={}", conf.display()))
        .env("FV_FAKE_SAMBA", "ignore-term")
        .spawn()
        .unwrap();
    // Laisse le temps d'installer le gestionnaire de SIGTERM.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(wait_found(&conf, 1), vec![c.id() as i32]);
    let r = reap_share_processes(&conf, Duration::from_millis(400));
    assert_eq!((r.terminated, r.killed), (1, 1));
    let _ = c.wait();
    assert!(find_share_processes(&conf).is_empty());
    println!("test un_processus_qui_ignore_sigterm_est_tue ... ok");
}

fn main() {
    if let Ok(mode) = std::env::var("FV_FAKE_SAMBA") {
        if mode == "ignore-term" {
            // SAFETY: SIG_IGN est un gestionnaire valide.
            unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
        }
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }
    arrete_seulement_les_processus_de_la_vm();
    un_processus_qui_ignore_sigterm_est_tue();
}
