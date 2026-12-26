//! Rapport de diagnostic à joindre à un signalement public : un seul fichier texte, relisible.
//!
//! Deux protections : seuls des champs choisis de la configuration sont écrits (ni nom de VM, ni
//! dossier partagé, ni adresse), et les journaux passent par [`Scrubber`]. Les journaux de la
//! console série et du réseau, trop bavards, ne sont jamais inclus.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;

use fv_config::{GpuMode, VmBundle};
use regex::{Captures, Regex};

use crate::{CoreError, Manager};

/// Fin de chaque journal gardée.
const LOG_BYTES: u64 = 60_000;
/// Plantages récents gardés, au plus.
const MAX_CRASHES: usize = 5;

/// Retire d'un texte ce qui désigne une personne, une machine ou un réseau.
pub struct Scrubber {
    /// Noms propres (compte, Mac, VM) et leur remplacement, du plus long au plus court.
    names: Vec<(Regex, String)>,
    rules: Vec<(Regex, &'static str)>,
    paths: Regex,
}

/// Suite d'un chemin sans intérêt pour le diagnostic : jusqu'à un guillemet ou la fin de la ligne
/// (un nom de fichier peut contenir des espaces).
const PATH: &str = r#"(?:/Users|/home|/root|/Volumes|/private/var/folders|/var/folders|/private/tmp|/tmp)/[^"'»\n]*"#;

impl Scrubber {
    pub fn new(names: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut v: Vec<(String, String)> = names
            .into_iter()
            .filter(|(n, _)| n.chars().count() >= 3)
            .collect();
        v.sort_by_key(|(n, _)| std::cmp::Reverse(n.len()));
        let names = v
            .into_iter()
            .filter_map(|(n, r)| {
                let re = Regex::new(&format!(r"(?i){}", regex::escape(&n))).ok()?;
                Some((re, r))
            })
            .collect();
        let rule = |re: &str, to| (Regex::new(re).expect("motif constant"), to);
        Self {
            names,
            rules: vec![
                rule(
                    r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+",
                    "<courriel>",
                ),
                rule(r"(?i)([A-Z]:\\+Users\\+)[^\\\n]+", "${1}<compte>"),
                rule(r"(?i)\bhttps?://[^\s\x22'»]+", "<adresse web>"),
                rule(r"(?i)\b(?:[0-9a-f]{2}[:-]){5}[0-9a-f]{2}\b", "<mac>"),
                rule(
                    r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b",
                    "<uuid>",
                ),
                // Au moins deux « : » et un groupe de 3 ou 4 chiffres : une heure n'en a pas.
                rule(
                    r"(?i)\b(?:[0-9a-f]{0,4}:){2,7}[0-9a-f]{3,4}\b(?:%\w+)?",
                    "<ip>",
                ),
                rule(r"\b(?:\d{1,3}\.){3}\d{1,3}\b", "<ip>"),
                // Jetons, clés, sommes : longues suites sans espace mêlant lettres et chiffres.
                rule(r"\b[A-Za-z0-9+_-]{40,}={0,2}", "<jeton>"),
                rule(
                    r"(?i)((?:password|passwd|mot de passe|token|jeton|secret|key)\s*[=:]\s*)[^\s\x22]\S*",
                    "${1}<secret>",
                ),
                // JSON : "password":"…", échappements compris.
                rule(
                    r"(?i)(\x22[^\x22]*(?:password|passwd|token|secret|key)\x22\s*:\s*)\x22(?:[^\x22\\]|\\.)*\x22",
                    "${1}\x22<secret>\x22",
                ),
            ],
            paths: Regex::new(PATH).expect("motif constant"),
        }
    }

    pub fn clean(&self, text: &str) -> String {
        // Les chemins d'abord : ils contiennent des noms, et leur fin compte parfois.
        let mut s = self
            .paths
            .replace_all(text, |c: &Captures<'_>| short_path(&c[0]))
            .into_owned();
        for (re, to) in &self.rules {
            s = re.replace_all(&s, *to).into_owned();
        }
        for (re, to) in &self.names {
            s = re.replace_all(&s, regex::NoExpand(to)).into_owned();
        }
        s
    }
}

/// Un chemin de l'app ou de ses données reste lisible ; tout autre disparaît.
fn short_path(p: &str) -> String {
    // Plusieurs chemins sur la même ligne : chacun est traité à part.
    let next = ["/Users/", "/home/", "/Volumes/", "/private/"]
        .iter()
        .filter_map(|r| p[1..].find(r).map(|i| i + 1))
        .min();
    if let Some((first, rest)) = next.map(|i| p.split_at(i)) {
        // ` clients=` entre les deux : une étiquette du journal, pas la fin du premier chemin.
        let label = first.rfind(' ').filter(|i| first[*i..].ends_with('='));
        let (first, label) = first.split_at(label.unwrap_or(first.len()));
        return format!("{}{label}{}", short_path(first), short_path(rest));
    }
    for known in ["/Ferrovisor.app/", "/.ferrovisor/"] {
        if let Some(i) = p.find(known) {
            return format!("<…>{}", &p[i..]);
        }
    }
    match p.find(".fvm/") {
        Some(i) => format!("<vm>{}", &p[i..]),
        None => "<chemin>".into(),
    }
}

/// Fin d'un fichier texte, à partir d'un début de ligne.
fn tail(path: &Path) -> Option<String> {
    let mut f = fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(LOG_BYTES)))
        .ok()?;
    let mut b = Vec::new();
    f.read_to_end(&mut b).ok()?;
    let s = String::from_utf8_lossy(&b).into_owned();
    if len <= LOG_BYTES {
        return Some(s);
    }
    Some(s.split_once('\n').map_or(String::new(), |(_, r)| r.into()))
}

fn output(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd)
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Résumé d'un rapport de plantage de macOS : programme, cause et pile du fil en faute.
fn crash_summary(text: &str) -> Option<String> {
    let (head, body) = text.split_once('\n')?;
    let head: serde_json::Value = serde_json::from_str(head).ok()?;
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let mut s = format!(
        "{} {} : {} {}\n",
        head["app_name"].as_str()?,
        head["timestamp"].as_str().unwrap_or(""),
        v["exception"]["type"].as_str().unwrap_or("?"),
        v["termination"]["indicator"].as_str().unwrap_or(""),
    );
    let thread = v["faultingThread"].as_u64().unwrap_or(0) as usize;
    let frames = v["threads"][thread]["frames"].as_array();
    for f in frames.into_iter().flatten().take(20) {
        let image = f["imageIndex"].as_u64().unwrap_or(u64::MAX) as usize;
        let _ = writeln!(
            s,
            "    {} {} +{}",
            v["usedImages"][image]["name"].as_str().unwrap_or("?"),
            f["symbol"].as_str().unwrap_or("?"),
            f["imageOffset"].as_u64().unwrap_or(0),
        );
    }
    Some(s)
}

fn crashes(home: &Path) -> Vec<String> {
    let Ok(dir) = fs::read_dir(home.join("Library/Logs/DiagnosticReports")) else {
        return Vec::new();
    };
    let ours = ["Ferrovisor", "fv-", "fvctl", "virgl_render_server"];
    let mut files: Vec<_> = dir
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.ends_with(".ips") && ours.iter().any(|p| n.starts_with(p))
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    files
        .iter()
        .take(MAX_CRASHES)
        .filter_map(|(_, p)| crash_summary(&fs::read_to_string(p).ok()?))
        .collect()
}

impl Manager {
    /// Rapport complet, déjà nettoyé.
    pub fn diagnostic(&self) -> String {
        let vms = self.list().unwrap_or_default();
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let user = home
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut names = vec![(user, "<compte>".to_string())];
        let mut people: BTreeSet<String> = BTreeSet::new();
        people.extend(output("/usr/bin/id", &["-F"]).split(' ').map(String::from));
        people.extend(
            vms.iter()
                .filter_map(|v| v.config.linux.as_ref()?.username.clone()),
        );
        names.extend(people.into_iter().map(|p| (p, "<compte>".into())));
        for key in ["ComputerName", "LocalHostName"] {
            names.push((
                output("/usr/sbin/scutil", &["--get", key]),
                "<mac-name>".into(),
            ));
        }
        for (i, v) in vms.iter().enumerate() {
            names.push((v.config.name.clone(), format!("<VM {}>", i + 1)));
        }
        let scrub = Scrubber::new(names);

        let mut s = String::new();
        // Le rapport suit la langue de l'app : l'utilisateur le relit avant de le publier.
        let mut line = |t: String| {
            s.push_str(&fv_i18n::tr(t));
            s.push('\n');
        };
        line(format!("Ferrovisor {}", env!("CARGO_PKG_VERSION")));
        line(format!("Date : {}", chrono::Utc::now().format("%F %T UTC")));
        line(format!(
            "macOS {} ({}), {}, {}, {} Mio",
            output("/usr/bin/sw_vers", &["-productVersion"]),
            output("/usr/bin/sw_vers", &["-buildVersion"]),
            output("/usr/sbin/sysctl", &["-n", "hw.model"]),
            output("/usr/sbin/sysctl", &["-n", "machdep.cpu.brand_string"]),
            output("/usr/sbin/sysctl", &["-n", "hw.memsize"])
                .parse::<u64>()
                .unwrap_or(0)
                >> 20,
        ));
        line(String::new());
        line("== Composants ==".into());
        for c in self.doctor() {
            line(format!(
                "{} {}",
                if c.ok { "ok   " } else { "ABSENT" },
                c.name
            ));
        }
        for (i, v) in vms.iter().enumerate() {
            let c = &v.config;
            line(String::new());
            line(format!("== VM {} ==", i + 1));
            line(format!(
                "système {:?} {}, moteur {:?}, état {}",
                c.os,
                c.linux
                    .as_ref()
                    .map(|l| format!("{:?} {:?}", l.distro, l.desktop))
                    .unwrap_or_default(),
                c.backend,
                v.state,
            ));
            line(format!(
                "vCPU {}, mémoire {} Mio, disque {} Gio, 3D {}, Secure Boot {}, son {}, micro {}",
                c.cpus,
                c.memory_mib,
                c.disk_gib,
                c.display.gpu == GpuMode::Virgl,
                c.firmware.secure_boot,
                c.audio,
                c.mic,
            ));
            line(format!(
                "écran {}x{} {:?}, cartes réseau {}, dossier partagé {}, suspendue {}, en pause {}, \
                 disque à étendre {:?}",
                c.display.width,
                c.display.height,
                c.display.resize,
                c.network.adapters.len(),
                !c.sharing.folders.is_empty(),
                v.suspended,
                v.paused,
                v.disk_grow,
            ));
            let b = VmBundle::at(&v.path);
            for (name, path) in [
                ("vmm.log", b.vmm_log()),
                ("agent-relay.log", b.agent_relay_log()),
            ] {
                if let Some(t) = tail(&path).filter(|t| !t.trim().is_empty()) {
                    line(format!("\n-- VM {}, {name} --\n{t}", i + 1));
                }
            }
        }
        let crashes = crashes(&home);
        if !crashes.is_empty() {
            line(String::new());
            line("== Plantages récents ==".into());
            crashes.into_iter().for_each(&mut line);
        }
        scrub.clean(&s)
    }

    /// Écrit le rapport dans `path` (remplacé s'il existe).
    pub fn export_diagnostic(&self, path: &Path) -> Result<(), CoreError> {
        fs::write(path, self.diagnostic()).map_err(|source| CoreError::Io {
            context: format!("écriture de {}", path.display()),
            source,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scrub() -> Scrubber {
        Scrubber::new([
            ("camille".to_string(), "<compte>".to_string()),
            ("Mac de Camille".into(), "<mac-name>".into()),
            ("Compta 2026".into(), "<VM 1>".into()),
            ("ab".into(), "<court>".into()),
        ])
    }

    #[test]
    fn donnees_personnelles_retirees() {
        let s = scrub();
        for (avant, apres) in [
            ("ouvre /Users/camille/Documents/Impôts 2026.pdf", "ouvre <chemin>"),
            ("lit \"/Volumes/Clé/a b\" puis", "lit \"<chemin>\" puis"),
            (
                "/Users/camille/Library/Application Support/Ferrovisor/VMs/Compta 2026.fvm/run/x.sock",
                "<vm>.fvm/run/x.sock",
            ),
            (
                "/Users/camille/Applications/Ferrovisor.app/Contents/MacOS/fv-vmm",
                "<…>/Ferrovisor.app/Contents/MacOS/fv-vmm",
            ),
            (
                "a=/Users/camille/VMs/Compta 2026.fvm/run/a.sock b=/Users/camille/secret c",
                "a=<vm>.fvm/run/a.sock b=<chemin>",
            ),
            (r"C:\Users\Camille Dupont\a.txt", r"C:\Users\<compte>\a.txt"),
            ("de camille@exemple.fr", "de <courriel>"),
            ("bail 10.0.2.15 pour 52:54:00:d3:d3:56", "bail <ip> pour <mac>"),
            ("via fe80::1c2:3ff:fe04:5566%en0", "via <ip>"),
            ("sur Mac de Camille, CAMILLE", "sur <mac-name>, <compte>"),
            ("VM « Compta 2026 »", "VM « <VM 1> »"),
            ("password: hunter2", "password: <secret>"),
            (
                r#"{"user":"x","password":"a b\"c d","n":1}"#,
                r#"{"user":"x","password":"<secret>","n":1}"#,
            ),
            ("lit /home/dupont/lettre.txt", "lit <chemin>"),
            ("lit /private/tmp/essai/x", "lit <chemin>"),
            ("voir https://exemple.trycloudflare.com/x?y", "voir <adresse web>"),
        ] {
            assert_eq!(s.clean(avant), apres);
        }
    }

    #[test]
    fn informations_utiles_gardees() {
        let t = "2026-12-23T17:06:51.123Z WARN fv_vmm: fence (ring=32 id=1) 0x0000000000001358 \
                 17:46:50 abstrait 1.0.0-alpha.3";
        assert_eq!(scrub().clean(t), t);
    }

    #[test]
    fn resume_de_plantage() {
        let t =
            "{\"app_name\":\"fv-vmm\",\"timestamp\":\"t\"}\n{\"exception\":{\"type\":\"EXC_X\"},\
                 \"faultingThread\":0,\"threads\":[{\"frames\":[{\"imageIndex\":0,\"symbol\":\"f\",\
                 \"imageOffset\":7}]}],\"usedImages\":[{\"name\":\"libA\"}],\"userID\":501}";
        let s = crash_summary(t).unwrap();
        assert!(s.contains("libA f +7") && !s.contains("501"));
        assert!(crash_summary("x").is_none());
    }
}
