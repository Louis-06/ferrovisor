//! Arrêt des processus Samba d'**une** VM (étape 19d).
//!
//! `smbd` (mode inetd, lancé par le relais `guestfwd`) démarre à la demande `samba-dcerpcd` puis des
//! `rpcd_*` (`rpc start on demand helpers`, nécessaire à la liste des partages et à `net use` côté
//! Windows). Ces assistants se détachent (parent 1) et survivent à `smbd`, donc à l'arrêt de la
//! VM : on les arrête explicitement.
//!
//! **Règle d'or : ne jamais arrêter un processus qui ne correspond pas exactement.** Un processus
//! est visé seulement si (1) le nom de son exécutable est l'un de ceux de Samba listés ici et
//! (2) l'un de ses arguments désigne exactement le `smb.conf` de cette VM (`--configfile=<conf>`,
//! `--configfile <conf>`, `-s <conf>` ou `--configfile`/`-s` collé). La correspondance est relue
//! juste avant chaque signal (un PID réutilisé par un autre programme n'est donc pas touché) ;
//! jamais notre propre processus.

use std::path::Path;
use std::time::{Duration, Instant};

use fv_macos::proc::{self, ProcCmd};

/// Noms d'exécutable de Samba visés (hors `rpcd_*`). Le `smbd` de Homebrew s'appelle
/// `samba-dot-org-smbd`.
const EXE_NAMES: &[&str] = &["smbd", "samba-dot-org-smbd", "samba-dcerpcd", "fv-smbd"];

/// Résultat d'un arrêt.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Reaped {
    /// Processus trouvés au départ et arrêtés par SIGTERM.
    pub terminated: usize,
    /// Processus qui ont résisté et ont reçu SIGKILL.
    pub killed: usize,
}

fn exe_is_samba(exe: &str, extra: &[&str]) -> bool {
    let Some(base) = Path::new(exe).file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if EXE_NAMES.contains(&base) || extra.contains(&base) {
        return true;
    }
    // `rpcd_classic`, `rpcd_winreg`, `rpcd_lsad`… : lettres, chiffres et `_` seulement.
    base.strip_prefix("rpcd_")
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
}

fn same_path(a: &str, b: &Path) -> bool {
    // Égalité de chaînes exacte (`Path ==` ignorerait une `/` finale).
    if b.to_str() == Some(a) {
        return true;
    }
    // Même fichier sous deux écritures (`/var` et `/private/var`) : seulement s'il existe.
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Vrai si `argv` désigne exactement `conf` comme fichier de configuration.
fn argv_names_conf(argv: &[String], conf: &Path) -> bool {
    let mut it = argv.iter().skip(1).peekable();
    while let Some(a) = it.next() {
        if let Some(v) = a
            .strip_prefix("--configfile=")
            .or_else(|| a.strip_prefix("--config="))
        {
            if same_path(v, conf) {
                return true;
            }
        } else if a == "--configfile" || a == "--config" || a == "-s" {
            if it.peek().is_some_and(|v| same_path(v, conf)) {
                return true;
            }
        } else if let Some(v) = a.strip_prefix("-s") {
            // `-s/chemin/smb.conf` : l'option courte collée à sa valeur (chemin absolu).
            if v.starts_with('/') && same_path(v, conf) {
                return true;
            }
        }
    }
    false
}

/// Vrai si `cmd` est un processus Samba de la VM dont le `smb.conf` est `conf`. `extra` ajoute des
/// noms d'exécutable acceptés (tests seulement ; vide en production).
pub fn is_share_process(cmd: &ProcCmd, conf: &Path, extra: &[&str]) -> bool {
    conf.is_absolute() && exe_is_samba(&cmd.exe, extra) && argv_names_conf(&cmd.argv, conf)
}

fn matching_pids(conf: &Path, extra: &[&str]) -> Vec<i32> {
    let me = std::process::id() as i32;
    proc::list_pids()
        .into_iter()
        .filter(|&p| p != me)
        .filter(|&p| proc::process_cmd(p).is_some_and(|c| is_share_process(&c, conf, extra)))
        .collect()
}

/// Identifiants des processus Samba de la VM de `conf` (diagnostic et tests).
pub fn find_share_processes(conf: &Path) -> Vec<i32> {
    matching_pids(conf, &[])
}

/// Signale chaque processus qui correspond **encore** à l'instant de l'envoi.
fn signal_matching(conf: &Path, extra: &[&str], sig: libc::c_int) -> usize {
    let me = std::process::id() as i32;
    let mut n = 0;
    for pid in proc::list_pids() {
        if pid == me {
            continue;
        }
        if proc::process_cmd(pid).is_some_and(|c| is_share_process(&c, conf, extra)) {
            // SAFETY: signal à un processus précis, dont la ligne de commande vient d'être vérifiée.
            if unsafe { libc::kill(pid, sig) } == 0 {
                n += 1;
            }
        }
    }
    n
}

/// Arrête les processus Samba de la VM de `conf` : SIGTERM, attente jusqu'à `grace`, puis SIGKILL
/// pour ceux qui restent. Sans effet (et sans erreur) s'il n'y en a aucun.
pub fn reap_share_processes(conf: &Path, grace: Duration) -> Reaped {
    reap_with(conf, grace, &[])
}

/// Variante avec noms d'exécutable supplémentaires (tests).
pub fn reap_with(conf: &Path, grace: Duration, extra: &[&str]) -> Reaped {
    let terminated = signal_matching(conf, extra, libc::SIGTERM);
    if terminated == 0 {
        return Reaped::default();
    }
    let start = Instant::now();
    while start.elapsed() < grace {
        if matching_pids(conf, extra).is_empty() {
            return Reaped {
                terminated,
                killed: 0,
            };
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    let killed = signal_matching(conf, extra, libc::SIGKILL);
    // Courte attente de la disparition (le noyau libère le processus aussitôt).
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end && !matching_pids(conf, extra).is_empty() {
        std::thread::sleep(Duration::from_millis(20));
    }
    Reaped { terminated, killed }
}

/// Extrait le fichier de configuration d'une ligne `guestfwd` : `smbd` de Samba
/// (`<smbd> -l <logs> -s <smb.conf>`) ou `fv-smbd` (`<fv-smbd> --config <fv-smbd.json>`).
pub fn conf_of_command(argv: &[String]) -> Option<&str> {
    let i = argv.iter().position(|a| a == "-s" || a == "--config")?;
    argv.get(i + 1)
        .map(String::as_str)
        .filter(|c| c.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(exe: &str, args: &[&str]) -> ProcCmd {
        ProcCmd {
            exe: exe.into(),
            argv: args.iter().map(|s| s.to_string()).collect(),
        }
    }
    const CONF: &str = "/Users/x/VMs/a.fvm/shares/smb.conf";
    const DCE: &str = "/opt/homebrew/Cellar/samba/4.25.2/libexec/samba/samba-dcerpcd";

    #[test]
    fn dcerpcd_et_rpcd_de_la_vm() {
        let c = Path::new(CONF);
        assert!(is_share_process(
            &cmd(
                DCE,
                &[
                    DCE,
                    "--configfile=/Users/x/VMs/a.fvm/shares/smb.conf",
                    "--np-helper"
                ]
            ),
            c,
            &[]
        ));
        let rpcd = "/opt/homebrew/Cellar/samba/4.25.2/libexec/samba/rpcd_winreg";
        assert!(is_share_process(
            &cmd(
                rpcd,
                &[rpcd, &format!("--configfile={CONF}"), "--worker-index=5"]
            ),
            c,
            &[]
        ));
        let smbd = "/opt/homebrew/sbin/samba-dot-org-smbd";
        assert!(is_share_process(
            &cmd(smbd, &[smbd, "-l", "/l", "-s", CONF]),
            c,
            &[]
        ));
        assert!(is_share_process(
            &cmd(smbd, &[smbd, &format!("-s{CONF}")]),
            c,
            &[]
        ));
        assert!(is_share_process(
            &cmd(smbd, &[smbd, "--configfile", CONF]),
            c,
            &[]
        ));
    }

    #[test]
    fn refuse_tout_ce_qui_ne_correspond_pas_exactement() {
        let c = Path::new(CONF);
        let smbd = "/opt/homebrew/sbin/samba-dot-org-smbd";
        // Autre VM, même préfixe, suffixe, sous-chaîne.
        for other in [
            "/Users/x/VMs/b.fvm/shares/smb.conf",
            "/Users/x/VMs/a.fvm/shares/smb.conf.bak",
            "/Users/x/VMs/a.fvm/shares/smb.con",
            "/Users/x/VMs/a.fvm/shares/smb.conf/",
            "Users/x/VMs/a.fvm/shares/smb.conf",
            "",
        ] {
            assert!(
                !is_share_process(&cmd(smbd, &[smbd, "-s", other]), c, &[]),
                "{other:?}"
            );
            assert!(!is_share_process(
                &cmd(smbd, &[smbd, &format!("--configfile={other}")]),
                c,
                &[]
            ));
        }
        // Bon argument, mauvais programme.
        for exe in [
            "/bin/sh",
            "/usr/bin/vim",
            "/x/smbd2",
            "/x/rpcd_",
            "/x/rpcd_a-b",
            "/x/xsmbd",
        ] {
            assert!(
                !is_share_process(&cmd(exe, &[exe, "-s", CONF]), c, &[]),
                "{exe}"
            );
        }
        // Le chemin de la VM n'apparaît que comme argv[0] ou dans une autre option.
        assert!(!is_share_process(&cmd(smbd, &[CONF, "-l", CONF]), c, &[]));
        assert!(!is_share_process(&cmd(smbd, &[smbd, "-l", CONF]), c, &[]));
        // `-s` en dernier, sans valeur.
        assert!(!is_share_process(&cmd(smbd, &[smbd, "-s"]), c, &[]));
        // Chemin de VM relatif : refusé d'emblée.
        assert!(!is_share_process(
            &cmd(smbd, &[smbd, "-s", "smb.conf"]),
            Path::new("smb.conf"),
            &[]
        ));
    }

    #[test]
    fn conf_depuis_la_ligne_smbd() {
        let a: Vec<String> = ["/s/smbd", "-l", "/l", "-s", CONF]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(conf_of_command(&a), Some(CONF));
        let b: Vec<String> = ["/s/smbd", "-s", "rel.conf"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(conf_of_command(&b), None);
        assert_eq!(conf_of_command(&[]), None);
    }
}
