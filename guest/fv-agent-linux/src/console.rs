//! `fv-agent secure-console` : ferme les ouvertures de session automatiques de la console.
//!
//! L'image cloud de Kali ouvre un **shell root sans mot de passe** sur la console série et sur
//! tty1 (`agetty --autologin root`, dans des surcharges systemd). Pour une VM créée par
//! Ferrovisor, la console doit demander le compte créé à la première utilisation. Le correctif
//! retire la surcharge au lieu de la modifier : le fichier est renommé (`….conf.ferrovisor-off`,
//! ignoré par systemd, restaurable) et l'unité du fournisseur reprend la main. Les options
//! `-o '-p -f -- \u'` qui accompagnent l'autologin ne doivent surtout pas rester seules : `-f`
//! ferait ouvrir la session de n'importe quel nom saisi sans mot de passe.
//!
//! Les gestionnaires de session graphiques ne sont pas touchés ici (aucune des quatre
//! distributions n'en installe de base dans son image cloud).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Suffixe des surcharges désactivées.
pub const OFF_SUFFIX: &str = "ferrovisor-off";

/// La ligne `ExecStart` contient-elle une option d'ouverture de session automatique d'`agetty` ?
pub fn has_autologin(text: &str) -> bool {
    text.lines()
        .filter(|l| l.trim_start().starts_with("ExecStart"))
        .any(|l| {
            l.split_whitespace().any(|t| {
                t == "--autologin" || t == "-a" || t.starts_with("--autologin=") || t == "autologin"
            })
        })
}

fn is_getty_name(name: &str) -> bool {
    name.contains("getty")
}

/// Fichiers de surcharge d'`agetty` avec autologin sous `unit_dirs` (`/etc/systemd/system`…) :
/// `*getty*.d/*.conf` et unités `*getty*.service` qui ne sont pas des liens.
pub fn find_autologin(unit_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for dir in unit_dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !is_getty_name(&name) {
                continue;
            }
            let path = e.path();
            let ft = e.file_type();
            if name.ends_with(".d") && ft.as_ref().is_ok_and(|t| t.is_dir()) {
                if let Ok(files) = fs::read_dir(&path) {
                    for f in files.flatten() {
                        let p = f.path();
                        if p.extension().is_some_and(|x| x == "conf")
                            && fs::read_to_string(&p).is_ok_and(|t| has_autologin(&t))
                        {
                            found.push(p);
                        }
                    }
                }
            } else if name.ends_with(".service")
                && ft.as_ref().is_ok_and(|t| t.is_file())
                && fs::read_to_string(&path).is_ok_and(|t| has_autologin(&t))
            {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// Désactive `path` (renommé `<nom>.ferrovisor-off`).
pub fn disable(path: &Path) -> Result<PathBuf, String> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{OFF_SUFFIX}"));
    let target = path.with_file_name(name);
    fs::rename(path, &target).map_err(|e| format!("renommage de {} : {e}", path.display()))?;
    Ok(target)
}

fn systemctl(args: &[&str]) -> bool {
    ["/usr/bin/systemctl", "/bin/systemctl"]
        .iter()
        .find(|p| Path::new(p).is_file())
        .is_some_and(|p| {
            Command::new(p)
                .args(args)
                .status()
                .is_ok_and(|s| s.success())
        })
}

pub fn cmd_secure_console(args: &[String]) -> i32 {
    let mut root: Option<PathBuf> = None;
    let mut check_only = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--check" => check_only = true,
            "--root" => root = it.next().map(PathBuf::from),
            other => {
                eprintln!("fv-agent secure-console : option inconnue : {other}");
                return 2;
            }
        }
    }
    let base = |p: &str| match &root {
        Some(r) => r.join(p.trim_start_matches('/')),
        None => PathBuf::from(p),
    };
    let dirs = [base("/etc/systemd/system"), base("/run/systemd/system")];
    let found = find_autologin(&dirs);
    if found.is_empty() {
        println!("Console : aucune ouverture de session automatique.");
        return 0;
    }
    if check_only {
        for f in &found {
            println!("autologin : {}", f.display());
        }
        return 1;
    }
    let mut failed = false;
    for f in &found {
        match disable(f) {
            Ok(t) => println!("Autologin désactivé : {} -> {}", f.display(), t.display()),
            Err(e) => {
                eprintln!("fv-agent secure-console : {e}");
                failed = true;
            }
        }
    }
    if root.is_none() {
        let reloaded = systemctl(&["daemon-reload"]);
        // Les shells root déjà ouverts sans mot de passe sont fermés : les gettys redémarrent
        // et demandent maintenant un compte.
        let restarted =
            reloaded && systemctl(&["try-restart", "serial-getty@*.service", "getty@*.service"]);
        if !restarted {
            eprintln!("avertissement : consoles non relancées (effet au prochain démarrage)");
        }
    }
    i32::from(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KALI_SERIAL: &str = "[Service]\nExecStart=\nExecStart=-/sbin/agetty --autologin root -o '-p -f -- \\\\u' --keep-baud 115200,38400,9600 %I $TERM\n";
    const STOCK: &str = "[Service]\nExecStart=-/sbin/agetty -o '-p -- \\\\u' --keep-baud 115200,57600,38400,9600 - $TERM\n";

    #[test]
    fn detection_de_l_autologin() {
        assert!(has_autologin(KALI_SERIAL));
        assert!(has_autologin("ExecStart=/sbin/agetty -a root tty1"));
        assert!(has_autologin(
            "ExecStart=/sbin/agetty --autologin=root tty1"
        ));
        assert!(!has_autologin(STOCK));
        // Commentaire ou autre section : ignoré.
        assert!(!has_autologin(
            "# ExecStart=agetty --autologin root\n[Unit]\n"
        ));
        assert!(!has_autologin(""));
    }

    #[test]
    fn desactivation_dans_une_racine_alternative() {
        let d = tempfile::tempdir().unwrap();
        let sys = d.path().join("etc/systemd/system");
        for (dir, text) in [
            ("serial-getty@.service.d", KALI_SERIAL),
            ("getty@tty1.service.d", KALI_SERIAL),
            ("ssh.service.d", KALI_SERIAL),
            ("getty@tty2.service.d", STOCK),
        ] {
            fs::create_dir_all(sys.join(dir)).unwrap();
            fs::write(sys.join(dir).join("autologin.conf"), text).unwrap();
        }
        let root = d.path().to_string_lossy().into_owned();
        let args = vec!["--root".to_string(), root.clone()];
        assert_eq!(
            cmd_secure_console(&["--check".into(), "--root".into(), root]),
            1
        );
        assert_eq!(cmd_secure_console(&args), 0);
        // Les deux surcharges autologin des gettys sont désactivées, rien d'autre n'est touché.
        assert!(!sys.join("serial-getty@.service.d/autologin.conf").exists());
        assert!(sys
            .join("serial-getty@.service.d/autologin.conf.ferrovisor-off")
            .is_file());
        assert!(sys
            .join("getty@tty1.service.d/autologin.conf.ferrovisor-off")
            .is_file());
        assert!(sys.join("ssh.service.d/autologin.conf").is_file());
        assert!(sys.join("getty@tty2.service.d/autologin.conf").is_file());
        // Idempotent.
        assert_eq!(cmd_secure_console(&args), 0);
        assert!(find_autologin(&[sys]).is_empty());
        assert_eq!(cmd_secure_console(&["--bidule".into()]), 2);
    }
}
