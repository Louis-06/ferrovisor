//! Installation de l'agent dans un système en cours d'installation (étape 16f).
//!
//! - `fv-agent target-setup --root /target --user U --locale L --keyboard K [--variant V]
//!   [--desktop gnome|xfce --desktop-keyboard K [--no-autologin]]` : appelé par le script de fin
//!   de l'installateur (preseed, autoinstall, kickstart). Hors ligne, sans `systemctl` : copie
//!   l'agent, écrit son unité et l'active par un lien symbolique, puis arme une unité de
//!   **première configuration** (`ferrovisor-firstboot.service`) ;
//! - `fv-agent firstboot …` (même arguments) : lancé au premier démarrage du système installé, une
//!   fois le réseau là. Fait ce que `runcmd` de cloud-init fait pour une image cloud : installe le
//!   bureau demandé et les paquets de langue, puis se retire.
//!
//! Toutes les valeurs sont validées (listes blanches) : ce sont elles qui finissent dans une unité
//! systemd.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use fv_agent_proto::regional;

use crate::install::{BIN_DIR, BIN_NAME, UNIT_DIR, UNIT_NAME};

pub const STATE_DIR: &str = "/var/lib/ferrovisor";
/// Posé par `target-setup` : le système a été installé par Ferrovisor (pas de cloud-init).
pub const INSTALLED_MARKER: &str = "target-installed";
/// Présent tant que la première configuration n'est pas terminée.
pub const PENDING_MARKER: &str = "firstboot-pending";
const FIRSTBOOT_UNIT: &str = "ferrovisor-firstboot.service";

#[derive(Debug, PartialEq, Eq)]
pub struct Opts {
    pub root: PathBuf,
    pub user: String,
    pub locale: String,
    pub keyboard: String,
    pub variant: String,
    pub desktop: Option<String>,
    pub desktop_keyboard: String,
    pub autologin: bool,
}

fn user_ok(u: &str) -> bool {
    !u.is_empty()
        && u.len() <= 32
        && u != "root"
        && u.chars().enumerate().all(|(i, c)| {
            c.is_ascii_lowercase() || c == '_' || (i > 0 && (c.is_ascii_digit() || c == '-'))
        })
}

pub fn parse(args: &[String], need_root: bool) -> Result<Opts, String> {
    let mut o = Opts {
        root: PathBuf::from("/"),
        user: String::new(),
        locale: String::new(),
        keyboard: String::new(),
        variant: String::new(),
        desktop: None,
        desktop_keyboard: "fr".into(),
        autologin: true,
    };
    let mut have_root = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{a} demande une valeur"))
        };
        match a.as_str() {
            "--root" => {
                o.root = PathBuf::from(val()?);
                have_root = true;
            }
            "--user" => o.user = val()?,
            "--locale" => o.locale = regional::normalize_locale(&val()?)?,
            "--keyboard" => o.keyboard = regional::validate_keyboard(&val()?)?.to_string(),
            "--variant" => o.variant = regional::validate_variant(&val()?)?.to_string(),
            "--desktop" => {
                let d = val()?;
                if !matches!(d.as_str(), "gnome" | "xfce") {
                    return Err(format!("bureau inconnu : {d}"));
                }
                o.desktop = Some(d);
            }
            "--desktop-keyboard" => {
                o.desktop_keyboard = regional::validate_keyboard(&val()?)?.to_string()
            }
            "--no-autologin" => o.autologin = false,
            other => return Err(format!("option inconnue : {other}")),
        }
    }
    if need_root && (!have_root || !o.root.is_absolute() || o.root == Path::new("/")) {
        return Err("--root doit désigner le système cible (jamais /)".into());
    }
    if !user_ok(&o.user) {
        return Err(format!("nom d'utilisateur invalide : {:?}", o.user));
    }
    if o.locale.is_empty() || o.keyboard.is_empty() {
        return Err("--locale et --keyboard sont obligatoires".into());
    }
    Ok(o)
}

impl Opts {
    /// Arguments de `fv-agent firstboot` (déjà validés).
    fn firstboot_args(&self) -> String {
        let mut a = format!(
            "--user {} --locale {} --keyboard {}",
            self.user, self.locale, self.keyboard
        );
        if !self.variant.is_empty() {
            a.push_str(&format!(" --variant {}", self.variant));
        }
        if let Some(d) = &self.desktop {
            a.push_str(&format!(
                " --desktop {d} --desktop-keyboard {}",
                self.desktop_keyboard
            ));
            if !self.autologin {
                a.push_str(" --no-autologin");
            }
        }
        a
    }
}

pub fn firstboot_unit(o: &Opts) -> String {
    format!(
        "[Unit]\n\
         Description=Premiere configuration Ferrovisor (bureau, langue)\n\
         After=network-online.target ferrovisor-agent.service\n\
         Wants=network-online.target\n\
         ConditionPathExists={STATE_DIR}/{PENDING_MARKER}\n\
         \n\
         [Service]\n\
         Type=oneshot\n\
         ExecStart={BIN_DIR}/{BIN_NAME} firstboot {args}\n\
         TimeoutStartSec=infinity\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        args = o.firstboot_args()
    )
}

fn at(root: &Path, abs: &str) -> PathBuf {
    root.join(abs.trim_start_matches('/'))
}

fn enable(root: &Path, unit: &str) -> Result<(), String> {
    let dir = at(root, &format!("{UNIT_DIR}/multi-user.target.wants"));
    fs::create_dir_all(&dir).map_err(|e| format!("création de {} : {e}", dir.display()))?;
    let link = dir.join(unit);
    let _ = fs::remove_file(&link);
    symlink(format!("{UNIT_DIR}/{unit}"), &link)
        .map_err(|e| format!("lien {} : {e}", link.display()))
}

pub fn cmd_target_setup(args: &[String]) -> i32 {
    let o = match parse(args, true) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("fv-agent target-setup : {e}");
            return 2;
        }
    };
    match target_setup(&o) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("fv-agent target-setup : {e}");
            1
        }
    }
}

fn target_setup(o: &Opts) -> Result<(), String> {
    if !o.root.is_dir() {
        return Err(format!("{} n'est pas un dossier", o.root.display()));
    }
    let root = o.root.to_string_lossy().into_owned();
    // Exécutable, unité et démarrage XDG : le mécanisme de `fv-agent install`, sans systemctl.
    let code = crate::install::cmd_install(&["--root".into(), root, "--no-start".into()]);
    if code != 0 {
        return Err("installation de l'agent impossible".into());
    }
    enable(&o.root, UNIT_NAME)?;
    let state = at(&o.root, STATE_DIR);
    fs::create_dir_all(&state).map_err(|e| format!("création de {} : {e}", state.display()))?;
    fs::write(state.join(INSTALLED_MARKER), "").map_err(|e| format!("marqueur : {e}"))?;
    fs::write(state.join(PENDING_MARKER), "").map_err(|e| format!("marqueur : {e}"))?;
    let unit = at(&o.root, &format!("{UNIT_DIR}/{FIRSTBOOT_UNIT}"));
    fs::write(&unit, firstboot_unit(o)).map_err(|e| format!("{} : {e}", unit.display()))?;
    enable(&o.root, FIRSTBOOT_UNIT)?;
    println!(
        "Agent et première configuration installés dans {}",
        o.root.display()
    );
    Ok(())
}

/// Première configuration : bureau puis paquets de langue (comme le `runcmd` de cloud-init).
pub fn cmd_firstboot(args: &[String]) -> i32 {
    let o = match parse(args, false) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("fv-agent firstboot : {e}");
            return 2;
        }
    };
    let mut code = 0;
    if let Some(d) = &o.desktop {
        let mut a = vec![
            "setup".to_string(),
            d.clone(),
            "--user".into(),
            o.user.clone(),
            "--keyboard".into(),
            o.desktop_keyboard.clone(),
        ];
        if !o.autologin {
            a.push("--no-autologin".into());
        }
        code |= crate::desktop::cmd(&a);
    }
    let mut a = vec![
        "setup".to_string(),
        "--locale".into(),
        o.locale.clone(),
        "--keyboard".into(),
        o.keyboard.clone(),
        "--desktop".into(),
        o.desktop.clone().unwrap_or_else(|| "none".into()),
    ];
    if !o.variant.is_empty() {
        a.push("--variant".into());
        a.push(o.variant.clone());
    }
    code |= crate::regional::cmd(&a);
    // La première configuration est lancée (les unités du bureau et de la langue prennent le
    // relais et publient leur propre état) : on se retire.
    let _ = fs::remove_file(Path::new(STATE_DIR).join(PENDING_MARKER));
    let _ = fs::remove_file(format!(
        "{UNIT_DIR}/multi-user.target.wants/{FIRSTBOOT_UNIT}"
    ));
    let _ = fs::remove_file(format!("{UNIT_DIR}/{FIRSTBOOT_UNIT}"));
    crate::desktop::run_quiet("systemctl", &["daemon-reload"]);
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn arguments_valides_et_refus() {
        let o = parse(
            &a(&[
                "--root",
                "/target",
                "--user",
                "louis",
                "--locale",
                "fr_FR",
                "--keyboard",
                "fr",
                "--desktop",
                "gnome",
                "--no-autologin",
            ]),
            true,
        )
        .unwrap();
        assert_eq!(o.locale, "fr_FR.UTF-8");
        assert_eq!(o.desktop.as_deref(), Some("gnome"));
        assert!(!o.autologin);
        let base = ["--user", "louis", "--locale", "fr_FR", "--keyboard", "fr"];
        let with = |extra: &[&str]| {
            let mut v: Vec<&str> = base.to_vec();
            v.extend_from_slice(extra);
            parse(&a(&v), true)
        };
        assert!(with(&[]).is_err(), "--root absent");
        assert!(
            with(&["--root", "/"]).is_err(),
            "jamais la racine de l'invité"
        );
        assert!(with(&["--root", "relatif"]).is_err());
        assert!(with(&["--root", "/t", "--desktop", "kde"]).is_err());
        assert!(with(&["--root", "/t", "--bidon"]).is_err());
        assert!(parse(
            &a(&[
                "--root",
                "/t",
                "--user",
                "a;b",
                "--locale",
                "fr_FR",
                "--keyboard",
                "fr"
            ]),
            true
        )
        .is_err());
        assert!(parse(
            &a(&[
                "--root",
                "/t",
                "--user",
                "root",
                "--locale",
                "fr_FR",
                "--keyboard",
                "fr"
            ]),
            true
        )
        .is_err());
        assert!(parse(
            &a(&[
                "--root",
                "/t",
                "--user",
                "u",
                "--locale",
                "fr;x",
                "--keyboard",
                "fr"
            ]),
            true
        )
        .is_err());
    }

    #[test]
    fn installation_dans_une_racine_de_test() {
        let d = tempfile::tempdir().unwrap();
        let o = parse(
            &a(&[
                "--root",
                d.path().to_str().unwrap(),
                "--user",
                "louis",
                "--locale",
                "fr_FR",
                "--keyboard",
                "fr",
                "--desktop",
                "xfce",
            ]),
            true,
        )
        .unwrap();
        target_setup(&o).unwrap();
        let r = d.path();
        assert!(r.join("usr/local/sbin/fv-agent").is_file());
        assert!(r
            .join("etc/systemd/system/ferrovisor-agent.service")
            .is_file());
        let link = r.join("etc/systemd/system/multi-user.target.wants/ferrovisor-agent.service");
        assert_eq!(
            fs::read_link(&link).unwrap(),
            Path::new("/etc/systemd/system/ferrovisor-agent.service")
        );
        let unit =
            fs::read_to_string(r.join("etc/systemd/system/ferrovisor-firstboot.service")).unwrap();
        assert!(unit.contains("firstboot --user louis --locale fr_FR.UTF-8 --keyboard fr --desktop xfce --desktop-keyboard fr"));
        assert!(r.join("var/lib/ferrovisor/firstboot-pending").exists());
        assert!(r.join("var/lib/ferrovisor/target-installed").exists());
    }
}
