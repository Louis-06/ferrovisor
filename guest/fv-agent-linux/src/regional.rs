//! Langue, fuseau horaire et clavier (étape 16e).
//!
//! Au premier démarrage, cloud-init applique `locale`, `timezone` et `keyboard` (voir le média
//! `cidata`) ; cet agent complète ce qu'il ne sait pas faire : les **paquets de langue** (réseau
//! nécessaire, donc en tâche de fond : sans réseau, rien n'échoue et la tâche se représente à chaque
//! démarrage jusqu'à réussir) et, pour une VM existante, l'application complète sans cloud-init
//! (`fv-agent regional apply`, lancée par `fvctl`).
//!
//! L'horloge matérielle reste en UTC (`timedatectl set-local-rtc 0`) : seul le fuseau change.

use std::fs;
use std::path::Path;
use std::time::Duration;

use fv_agent_proto::regional;

use crate::desktop::{output, run_apt, run_quiet};

pub const CONF_FILE: &str = "/var/lib/ferrovisor/regional.conf";
pub const STATE_FILE: &str = "/var/lib/ferrovisor/regional.state";
/// Valeur de `kind` passée à `run_apt` pour ne pas toucher à l'état du bureau.
pub const KIND: &str = "langue";
pub const UNIT_NAME: &str = "ferrovisor-regional.service";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packages {
    /// `apt` ou `dnf`.
    pub manager: &'static str,
    pub names: Vec<String>,
}

/// Paquets de langue d'une distribution (`ID` d'os-release), ou `None` si rien n'est à installer.
/// - Ubuntu : paquets `language-pack-<l>` (et `-gnome-` avec GNOME) : les traductions y sont à part ;
/// - Debian et Kali : les traductions sont dans les paquets eux-mêmes, `locales` suffit ;
/// - Fedora : `glibc-langpack-<l>` (la locale n'existe pas sans lui) et `langpacks-<l>` avec un bureau.
pub fn packages(distro: &str, lang: &str, desktop: &str) -> Option<Packages> {
    let valid = (2..=3).contains(&lang.len()) && lang.chars().all(|c| c.is_ascii_lowercase());
    if !valid {
        return None;
    }
    let with_desktop = matches!(desktop, "gnome" | "xfce");
    Some(match distro {
        "ubuntu" => {
            if lang == "en" {
                return None;
            }
            let mut names = vec![format!("language-pack-{lang}")];
            if desktop == "gnome" {
                names.push(format!("language-pack-gnome-{lang}"));
            }
            Packages {
                manager: "apt",
                names,
            }
        }
        "debian" | "kali" => Packages {
            manager: "apt",
            names: vec!["locales".into()],
        },
        "fedora" => {
            if lang == "en" {
                return None;
            }
            let mut names = vec![format!("glibc-langpack-{lang}")];
            if with_desktop {
                names.push(format!("langpacks-{lang}"));
            }
            Packages {
                manager: "dnf",
                names,
            }
        }
        _ => return None,
    })
}

/// Contenu de `/etc/locale.gen` avec `locale` activée (décommentée ou ajoutée).
pub fn locale_gen_with(existing: &str, locale: &str) -> String {
    let want = format!("{locale} UTF-8");
    let mut out = Vec::new();
    let mut found = false;
    for l in existing.lines() {
        let t = l.trim_start_matches('#').trim();
        if t == want {
            if !found {
                out.push(want.clone());
            }
            found = true;
        } else {
            out.push(l.to_string());
        }
    }
    if !found {
        out.push(want);
    }
    out.join("\n") + "\n"
}

/// Fuseau applicable : présent dans la base de l'invité (jamais un chemin qui sort de `zoneinfo`).
pub fn zone_file(root: &Path, tz: &str) -> Option<std::path::PathBuf> {
    regional::validate_timezone(tz).ok()?;
    let p = root.join(tz);
    p.is_file().then_some(p)
}

fn set_state(state: &str, detail: &str) {
    if let Some(d) = Path::new(STATE_FILE).parent() {
        let _ = fs::create_dir_all(d);
    }
    let _ = fs::write(
        STATE_FILE,
        format!(
            "state={state}\ndetail={}\n",
            detail.replace(['\n', '\r'], " ")
        ),
    );
    crate::log::log("INFO", &format!("langue : {state} : {detail}"));
}

pub fn progress(detail: &str) {
    set_state("installing", detail);
}

/// État des paquets de langue : `(état, détail)`, `none` si jamais demandé.
pub fn read_state() -> (String, String) {
    let t = fs::read_to_string(STATE_FILE).unwrap_or_default();
    let get = |k: &str| {
        t.lines()
            .find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
            .unwrap_or("")
            .to_string()
    };
    let s = get("state");
    (if s.is_empty() { "none".into() } else { s }, get("detail"))
}

pub fn cmd(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("setup") => cmd_setup(&args[1..]),
        Some("run") => cmd_run(),
        Some("apply") => cmd_apply(&args[1..]),
        Some("status") => {
            let (s, d) = read_state();
            println!("{s} {d}");
            0
        }
        _ => {
            eprintln!(
                "usage : fv-agent regional <setup --locale fr_FR.UTF-8 [--desktop gnome|xfce|none] | run | apply --locale L --timezone T --keyboard K [--variant V] [--desktop D] | status>"
            );
            2
        }
    }
}

struct Opts {
    locale: String,
    timezone: Option<String>,
    keyboard: Option<String>,
    variant: String,
    desktop: String,
}

fn parse(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        locale: String::new(),
        timezone: None,
        keyboard: None,
        variant: String::new(),
        desktop: "none".into(),
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{a} demande une valeur"));
        match a.as_str() {
            "--locale" => o.locale = regional::normalize_locale(&val()?)?,
            "--timezone" => o.timezone = Some(regional::validate_timezone(&val()?)?.to_string()),
            "--keyboard" => o.keyboard = Some(regional::validate_keyboard(&val()?)?.to_string()),
            "--variant" => o.variant = regional::validate_variant(&val()?)?.to_string(),
            "--desktop" => {
                let d = val()?;
                if !matches!(d.as_str(), "none" | "gnome" | "xfce") {
                    return Err(format!("bureau inconnu : {d}"));
                }
                o.desktop = d;
            }
            other => return Err(format!("option inconnue : {other}")),
        }
    }
    if o.locale.is_empty() {
        return Err("--locale est obligatoire".into());
    }
    Ok(o)
}

/// `regional setup` : mémorise la demande et lance la tâche de fond.
fn cmd_setup(args: &[String]) -> i32 {
    let o = match parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("fv-agent regional setup : {e}");
            return 2;
        }
    };
    if let Some(d) = Path::new(CONF_FILE).parent() {
        let _ = fs::create_dir_all(d);
    }
    // Le clavier n'est donné que par l'installation automatique depuis une ISO (`target-setup`) :
    // cloud-init applique le sien aux images cloud. `run` l'applique quand le système est prêt.
    let mut conf = format!("locale={}\ndesktop={}\n", o.locale, o.desktop);
    if let Some(k) = &o.keyboard {
        conf.push_str(&format!("keyboard={k}\n"));
        if !o.variant.is_empty() {
            conf.push_str(&format!("variant={}\n", o.variant));
        }
    }
    if fs::write(CONF_FILE, conf).is_err() {
        eprintln!("écriture de {CONF_FILE} impossible");
        return 1;
    }
    set_state("pending", "paquets de langue en attente du réseau");
    let exe = format!("{}/{}", crate::install::BIN_DIR, crate::install::BIN_NAME);
    let unit = format!(
        "[Unit]\nDescription=Paquets de langue (Ferrovisor)\nAfter=network-online.target ferrovisor-desktop.service cloud-final.service\nWants=network-online.target\nConditionPathExists={CONF_FILE}\n\n[Service]\nType=oneshot\nExecStart={exe} regional run\nTimeoutStartSec=infinity\n\n[Install]\nWantedBy=multi-user.target\n"
    );
    let unit_path = format!("{}/{}", crate::install::UNIT_DIR, UNIT_NAME);
    if fs::write(&unit_path, unit).is_err() {
        set_state("failed", "écriture de l'unité impossible");
        return 1;
    }
    let _ = run_quiet("systemctl", &["daemon-reload"]);
    let _ = run_quiet("systemctl", &["enable", UNIT_NAME]);
    let _ = run_quiet("systemctl", &["start", "--no-block", UNIT_NAME]);
    0
}

fn cmd_run() -> i32 {
    let conf = fs::read_to_string(CONF_FILE).unwrap_or_default();
    let get = |k: &str| {
        conf.lines()
            .find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
            .unwrap_or("")
            .to_string()
    };
    let (Ok(locale), desktop) = (regional::normalize_locale(&get("locale")), get("desktop")) else {
        set_state("failed", "demande illisible");
        return 1;
    };
    let mut o = Opts {
        locale,
        timezone: None,
        keyboard: None,
        variant: String::new(),
        desktop,
    };
    if !matches!(o.desktop.as_str(), "none" | "gnome" | "xfce") {
        o.desktop = "none".into();
    }
    // Le clavier est refait ici : pendant cloud-init, D-Bus et localed ne sont pas toujours prêts
    // (Fedora : `localectl` sans effet à ce moment-là).
    if let Ok(k) = regional::validate_keyboard(&get("keyboard")) {
        let variant = get("variant");
        let v = regional::validate_variant(&variant).unwrap_or("");
        apply_keyboard(k, v);
    }
    // Un bureau en cours d'installation tient le verrou des paquets : on attend sa fin.
    for _ in 0..360 {
        let d = crate::desktop::read_state();
        if matches!(d.state.as_str(), "pending" | "installing") {
            std::thread::sleep(Duration::from_secs(10));
        } else {
            break;
        }
    }
    match install_and_generate(&o) {
        Ok(detail) => {
            set_state("done", &detail);
            let _ = fs::remove_file(CONF_FILE);
            let _ = run_quiet("systemctl", &["disable", UNIT_NAME]);
            0
        }
        Err(e) => {
            // Le service sera relancé au prochain démarrage (réseau absent, dépôt injoignable).
            set_state("failed", &e);
            1
        }
    }
}

/// Paquets de langue puis génération et activation de la locale.
fn install_and_generate(o: &Opts) -> Result<String, String> {
    let os = crate::sysinfo::os_release();
    let lang = regional::language_of(&o.locale).to_string();
    if let Some(p) = packages(&os.id, &lang, &o.desktop) {
        set_state(
            "installing",
            &format!("installation de {}", p.names.join(" ")),
        );
        let list = p.names.join(" ");
        let mut tries = 0;
        loop {
            let cmd = match p.manager {
                "apt" => format!(
                    "apt-get update && apt-get install -y -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold {list}"
                ),
                _ => format!("dnf -y install {list}"),
            };
            match run_apt(&cmd, 0, KIND, "paquets de langue") {
                Ok(()) => break,
                Err(e) if tries >= 3 => return Err(format!("paquets {list} : {e}")),
                Err(_) => {
                    tries += 1;
                    std::thread::sleep(Duration::from_secs(10));
                }
            }
        }
    }
    generate_locale(&o.locale)?;
    Ok(format!("locale {} prête", o.locale))
}

fn generate_locale(locale: &str) -> Result<(), String> {
    // Debian, Ubuntu, Kali : génération par locale-gen (aucun réseau).
    if Path::new("/usr/sbin/locale-gen").exists() || Path::new("/usr/bin/locale-gen").exists() {
        if Path::new("/etc/locale.gen").exists() {
            let cur = fs::read_to_string("/etc/locale.gen").unwrap_or_default();
            fs::write("/etc/locale.gen", locale_gen_with(&cur, locale))
                .map_err(|e| format!("/etc/locale.gen : {e}"))?;
            run_quiet("locale-gen", &[]);
        } else {
            run_quiet("locale-gen", &[locale]);
        }
    }
    let have = output("locale", &["-a"]).lines().any(|l| {
        l.trim()
            .eq_ignore_ascii_case(&locale.replace("UTF-8", "utf8"))
            || l.trim() == locale
    });
    if !have {
        return Err(format!("la locale {locale} n'existe pas dans l'invité"));
    }
    if !run_quiet("localectl", &["set-locale", &format!("LANG={locale}")]) {
        // Sans systemd-localed : fichier d'origine de la famille.
        let path = if Path::new("/etc/default/locale").exists() {
            "/etc/default/locale"
        } else {
            "/etc/locale.conf"
        };
        fs::write(path, format!("LANG={locale}\n")).map_err(|e| format!("{path} : {e}"))?;
    }
    Ok(())
}

fn apply_timezone(tz: &str) -> Result<(), String> {
    let file = zone_file(Path::new("/usr/share/zoneinfo"), tz)
        .ok_or_else(|| format!("fuseau {tz} inconnu dans l'invité"))?;
    if !run_quiet("timedatectl", &["set-timezone", tz]) {
        let _ = fs::remove_file("/etc/localtime");
        std::os::unix::fs::symlink(&file, "/etc/localtime")
            .map_err(|e| format!("/etc/localtime : {e}"))?;
        if Path::new("/etc/timezone").exists() {
            let _ = fs::write("/etc/timezone", format!("{tz}\n"));
        }
    }
    // L'horloge matérielle reste en UTC.
    let _ = run_quiet("timedatectl", &["set-local-rtc", "0"]);
    Ok(())
}

/// `/etc/vconsole.conf` avec `KEYMAP=` remplacé (les autres lignes sont conservées).
pub fn vconsole_with(existing: &str, layout: &str) -> String {
    let mut out: Vec<String> = existing
        .lines()
        .filter(|l| !l.trim_start().starts_with("KEYMAP="))
        .map(str::to_string)
        .collect();
    out.push(format!("KEYMAP={layout}"));
    out.join("\n") + "\n"
}

/// Fichier de configuration X11 du clavier (lu par Xorg et par GNOME sous Wayland via localed).
pub fn xorg_keyboard_conf(layout: &str, variant: &str) -> String {
    let mut s = format!(
        "# Écrit par Ferrovisor (fv-agent regional)\nSection \"InputClass\"\n        Identifier \"system-keyboard\"\n        MatchIsKeyboard \"on\"\n        Option \"XkbLayout\" \"{layout}\"\n"
    );
    if !variant.is_empty() {
        s.push_str(&format!("        Option \"XkbVariant\" \"{variant}\"\n"));
    }
    s.push_str("EndSection\n");
    s
}

fn apply_keyboard(layout: &str, variant: &str) {
    if Path::new("/etc/default/keyboard").exists() {
        let cur = fs::read_to_string("/etc/default/keyboard").unwrap_or_default();
        let _ = fs::write(
            "/etc/default/keyboard",
            crate::desktop::keyboard_default(&cur, layout),
        );
    }
    // `localectl` passe par D-Bus et polkit : absent des images cloud minimales (Debian :
    // « Access denied »). Repli : les fichiers que localed écrirait.
    let a = run_quiet("localectl", &["set-keymap", layout]);
    let b = run_quiet("localectl", &["set-x11-keymap", layout, "", variant]);
    if !a {
        let cur = fs::read_to_string("/etc/vconsole.conf").unwrap_or_default();
        let _ = fs::write("/etc/vconsole.conf", vconsole_with(&cur, layout));
    }
    if !b {
        let _ = fs::create_dir_all("/etc/X11/xorg.conf.d");
        let _ = fs::write(
            "/etc/X11/xorg.conf.d/00-keyboard.conf",
            xorg_keyboard_conf(layout, variant),
        );
    }
}

/// `regional apply` : tout appliquer maintenant (VM existante).
fn cmd_apply(args: &[String]) -> i32 {
    let o = match parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("fv-agent regional apply : {e}");
            return 2;
        }
    };
    let mut failed = false;
    if let Some(tz) = &o.timezone {
        match apply_timezone(tz) {
            Ok(()) => println!("fuseau horaire : {tz}"),
            Err(e) => {
                eprintln!("{e}");
                failed = true;
            }
        }
    }
    if let Some(k) = &o.keyboard {
        apply_keyboard(k, &o.variant);
        println!("clavier : {k}");
    }
    match install_and_generate(&o) {
        Ok(d) => {
            set_state("done", &d);
            println!("{d}");
        }
        Err(e) => {
            set_state("failed", &e);
            eprintln!("{e}");
            failed = true;
        }
    }
    i32::from(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paquets_par_distribution() {
        let p = packages("ubuntu", "fr", "gnome").unwrap();
        assert_eq!(p.names, ["language-pack-fr", "language-pack-gnome-fr"]);
        assert_eq!(
            packages("ubuntu", "fr", "none").unwrap().names,
            ["language-pack-fr"]
        );
        assert_eq!(
            packages("debian", "fr", "gnome").unwrap().names,
            ["locales"]
        );
        assert_eq!(packages("kali", "de", "xfce").unwrap().manager, "apt");
        let f = packages("fedora", "fr", "gnome").unwrap();
        assert_eq!(
            (f.manager, f.names.as_slice()),
            (
                "dnf",
                ["glibc-langpack-fr".to_string(), "langpacks-fr".to_string()].as_slice()
            )
        );
        assert_eq!(
            packages("fedora", "fr", "none").unwrap().names,
            ["glibc-langpack-fr"]
        );
        assert_eq!(packages("ubuntu", "en", "gnome"), None);
        assert_eq!(packages("alpine", "fr", "none"), None);
        // Jamais de nom de paquet fabriqué avec une langue douteuse.
        assert_eq!(packages("ubuntu", "fr; rm", "none"), None);
        assert_eq!(packages("ubuntu", "FR", "none"), None);
    }

    #[test]
    fn locale_gen() {
        let cur = "# commentaire\n# en_US.UTF-8 UTF-8\n# fr_FR.UTF-8 UTF-8\n# fr_FR ISO-8859-1\n";
        let n = locale_gen_with(cur, "fr_FR.UTF-8");
        assert!(n.contains("\nfr_FR.UTF-8 UTF-8\n") && n.contains("# fr_FR ISO-8859-1"));
        assert!(n.contains("# en_US.UTF-8 UTF-8"));
        // Déjà active : inchangé ; absente : ajoutée.
        assert_eq!(locale_gen_with(&n, "fr_FR.UTF-8"), n);
        assert!(locale_gen_with("", "de_DE.UTF-8").contains("de_DE.UTF-8 UTF-8"));
    }

    #[test]
    fn fuseau_confine_a_zoneinfo() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("Europe")).unwrap();
        fs::write(d.path().join("Europe/Paris"), "x").unwrap();
        assert!(zone_file(d.path(), "Europe/Paris").is_some());
        assert!(zone_file(d.path(), "Europe/Nowhere").is_none());
        assert!(zone_file(d.path(), "../Europe/Paris").is_none());
        assert!(zone_file(d.path(), "/etc/passwd").is_none());
    }

    #[test]
    fn fichiers_du_clavier() {
        assert_eq!(
            vconsole_with("FONT=lat\nKEYMAP=us\n", "fr"),
            "FONT=lat\nKEYMAP=fr\n"
        );
        assert_eq!(vconsole_with("", "fr"), "KEYMAP=fr\n");
        let x = xorg_keyboard_conf("ch", "fr");
        assert!(x.contains("\"XkbLayout\" \"ch\"") && x.contains("\"XkbVariant\" \"fr\""));
        assert!(!xorg_keyboard_conf("fr", "").contains("XkbVariant"));
    }

    #[test]
    fn options() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let o = parse(&a(&[
            "--locale",
            "fr_FR",
            "--timezone",
            "Europe/Paris",
            "--keyboard",
            "fr",
            "--desktop",
            "gnome",
        ]))
        .unwrap();
        assert_eq!(
            (o.locale.as_str(), o.desktop.as_str()),
            ("fr_FR.UTF-8", "gnome")
        );
        assert!(parse(&a(&["--locale", "fr_FR;x"])).is_err());
        assert!(parse(&a(&["--timezone", "UTC"])).is_err());
        assert!(parse(&a(&["--locale", "fr_FR", "--desktop", "kde"])).is_err());
        assert!(parse(&a(&["--locale", "fr_FR", "--bidon"])).is_err());
    }
}
