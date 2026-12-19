//! Étapes 17i et 17j du retrait de QEMU : le mot « qemu » ne reste, dans `crates/`, `app/` et `guest/`, que
//! là où `docs/qemu-exceptions.txt` l'autorise (protocoles et matériel empruntés, lecture des anciennes
//! données, outil de migration, tests). Toute autre occurrence,
//! comme toute exception devenue inutile, fait échouer le test.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const SKIP_DIRS: [&str; 5] = ["target", ".build", ".git", "node_modules", ".swiftpm"];
const MAX_FILE_BYTES: u64 = 8 << 20;

#[derive(Debug)]
enum Exception {
    /// Tout le fichier.
    File,
    /// Seulement ces textes (comparaison sans casse).
    Patterns(Vec<String>),
}

struct Rule {
    kind: Exception,
    reason: String,
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn parse(text: &str) -> BTreeMap<String, Rule> {
    let mut rules = BTreeMap::new();
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (spec, reason) = line
            .split_once("  # ")
            .or_else(|| line.split_once(" # "))
            .unwrap_or_else(|| panic!("ligne {} sans raison (« # raison ») : {raw}", n + 1));
        assert!(!reason.trim().is_empty(), "ligne {} : raison vide", n + 1);
        let (kind, rest) = spec
            .split_once(' ')
            .unwrap_or_else(|| panic!("ligne {} illisible : {raw}", n + 1));
        let rest = rest.trim();
        let (path, kind) = match kind {
            "FICHIER" => (rest.to_string(), Exception::File),
            "MOTIF" => {
                let (path, pats) = rest
                    .split_once(' ')
                    .unwrap_or_else(|| panic!("ligne {} : MOTIF sans texte : {raw}", n + 1));
                let pats: Vec<String> = pats
                    .split('¦')
                    .map(|p| p.trim().to_lowercase())
                    .filter(|p| !p.is_empty())
                    .collect();
                assert!(!pats.is_empty(), "ligne {} : MOTIF vide", n + 1);
                (path.to_string(), Exception::Patterns(pats))
            }
            other => panic!("ligne {} : type inconnu « {other} »", n + 1),
        };
        let rule = Rule {
            kind,
            reason: reason.trim().to_string(),
        };
        assert!(
            rules.insert(path.clone(), rule).is_none(),
            "{path} listé deux fois"
        );
    }
    rules
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            if !SKIP_DIRS.contains(&name.as_str()) {
                walk(&p, out);
            }
        } else if ft.is_file() {
            out.push(p);
        }
    }
}

/// Retire de la ligne les textes autorisés (les plus longs d'abord) ; le mot ne doit plus y être.
fn still_flagged(line: &str, pats: &[String]) -> bool {
    let mut l = line.to_lowercase();
    let mut sorted: Vec<&String> = pats.iter().collect();
    sorted.sort_by_key(|p| std::cmp::Reverse(p.len()));
    for p in sorted {
        l = l.replace(p.as_str(), "");
    }
    l.contains("qemu")
}

#[test]
fn aucun_qemu_hors_des_exceptions_ecrites() {
    let root = root();
    let rules = parse(
        &fs::read_to_string(root.join("docs/qemu-exceptions.txt"))
            .expect("docs/qemu-exceptions.txt"),
    );
    let mut files = Vec::new();
    for top in ["crates", "app", "guest"] {
        walk(&root.join(top), &mut files);
    }
    assert!(
        files.len() > 200,
        "parcours incomplet : {} fichiers",
        files.len()
    );

    let mut violations = Vec::new();
    let mut seen_files: BTreeMap<String, usize> = BTreeMap::new();
    let mut used_patterns: BTreeMap<(String, String), bool> = BTreeMap::new();
    for (path, rule) in &rules {
        if let Exception::Patterns(ps) = &rule.kind {
            for p in ps {
                used_patterns.insert((path.clone(), p.clone()), false);
            }
        }
    }

    for f in &files {
        if fs::metadata(f).map_or(true, |m| m.len() > MAX_FILE_BYTES) {
            continue;
        }
        let Ok(bytes) = fs::read(f) else { continue };
        let Ok(text) = String::from_utf8(bytes) else {
            continue; // binaire
        };
        let rel = f
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        for (i, line) in text.lines().enumerate() {
            if !line.to_lowercase().contains("qemu") {
                continue;
            }
            *seen_files.entry(rel.clone()).or_default() += 1;
            match rules.get(&rel).map(|r| &r.kind) {
                Some(Exception::File) => {}
                Some(Exception::Patterns(ps)) => {
                    if still_flagged(line, ps) {
                        violations.push(format!("{rel}:{} : {}", i + 1, line.trim()));
                    }
                    let low = line.to_lowercase();
                    for p in ps {
                        if low.contains(p.as_str()) {
                            used_patterns.insert((rel.clone(), p.clone()), true);
                        }
                    }
                }
                None => violations.push(format!("{rel}:{} : {}", i + 1, line.trim())),
            }
        }
    }

    let mut stale = Vec::new();
    for (path, rule) in &rules {
        if !root.join(path).is_file() {
            stale.push(format!("{path} : fichier inexistant ({})", rule.reason));
        } else if !seen_files.contains_key(path) {
            stale.push(format!("{path} : exception inutile, plus aucun « qemu »"));
        }
    }
    for ((path, pat), used) in &used_patterns {
        if !used && seen_files.contains_key(path) {
            stale.push(format!("{path} : motif « {pat} » jamais rencontré"));
        }
    }

    assert!(
        violations.is_empty(),
        "« qemu » hors des exceptions de docs/qemu-exceptions.txt ({}) :\n{}",
        violations.len(),
        violations.join("\n")
    );
    assert!(
        stale.is_empty(),
        "exceptions devenues inutiles, à retirer de docs/qemu-exceptions.txt :\n{}",
        stale.join("\n")
    );
}

#[test]
fn le_fichier_d_exceptions_est_bien_forme() {
    let text = fs::read_to_string(root().join("docs/qemu-exceptions.txt")).unwrap();
    let rules = parse(&text);
    assert!(rules.len() > 20);
    // Chaque raison porte une catégorie connue.
    for (path, r) in &rules {
        assert!(
            ["PROTOCOLE", "HERITAGE", "MIGRATION", "TEST"]
                .iter()
                .any(|c| r.reason.contains(c)),
            "{path} : raison sans catégorie : {}",
            r.reason
        );
    }
    // Le moteur QEMU est supprimé (17j) : ses fichiers ne doivent plus exister ni être listés.
    for f in [
        "crates/fv-backend/src/qemu.rs",
        "crates/fv-backend/src/auto.rs",
        "crates/fv-backend/src/snapshot.rs",
    ] {
        assert!(!rules.contains_key(f), "{f} listé alors qu'il est supprimé");
        assert!(!root().join(f).exists(), "{f} existe encore");
    }
}
