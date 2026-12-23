//! `cargo xtask i18n` : textes français affichés par l'app sans traduction anglaise.
//!
//! Relevé des chaînes françaises des crates dont les textes arrivent dans l'app (dictionnaire
//! `crates/fv-i18n/en/*.txt`) et de l'app Swift (`app/Resources/en.lproj/Localizable.strings`). Le
//! relevé est volontairement simple : une chaîne jamais affichée va dans `i18n-ignore.txt`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::util::{ctx, root, Res};

/// Crates dont des textes arrivent dans l'app.
const RUST: &[&str] = &[
    "crates/fv-ffi",
    "crates/fv-core",
    "crates/fv-config",
    "crates/fv-backend",
    "crates/fv-catalog",
    "crates/fv-image",
    "crates/fv-net",
    "crates/fv-net-proto",
    "crates/fv-net-helper",
    "crates/fv-net-helper-setup",
    "crates/fv-helper-common",
    "crates/fv-secureboot",
    "crates/fv-display",
    "crates/fv-agent-proto",
    "guest/fv-agent-core",
    "guest/fv-agent",
    "guest/fv-agent-linux",
];
/// Commande en ligne : elle traduit elle-même ce qu'elle affiche (`dire!`, `alerter!`, `t!`), ses
/// affichages sont donc relevés aussi. Son aide clap est contrôlée par ses propres tests.
const CLI: &str = "crates/fvctl";
/// Macros qui affichent sans traduire : pas de texte français en dur dans `fvctl`.
const RAW_PRINTS: &[&str] = &["println!(", "eprintln!(", "print!(", "eprint!("];
const SWIFT: &[&str] = &[
    "app/Sources/Ferrovisor",
    "app/Sources/FerrovisorKit",
    "app/Sources/ProxyKit",
    "app/Sources/FerrovisorAppProxy",
];
const IGNORE: &str = "crates/fv-i18n/i18n-ignore.txt";
const STRINGS: &str = "app/Resources/en.lproj/Localizable.strings";

/// Macros et appels dont les textes ne sont jamais affichés dans l'app.
const SILENT: &[&str] = &[
    "trace!(",
    "debug!(",
    "info!(",
    "warn!(",
    "error!(",
    "println!(",
    "eprintln!(",
    "print!(",
    "eprint!(",
    "panic!(",
    "assert!(",
    "assert_eq!(",
    "assert_ne!(",
    "debug_assert!(",
    "unreachable!(",
    ".expect(",
    "cfg(",
    "doc(",
];

/// Chaîne relevée : modèle (valeurs remplacées par `{}`) et ligne.
type Found = (String, usize);

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Fin (exclue) du groupe ouvert en `open` (indice de la parenthèse), chaînes comprises.
fn close_paren(c: &[char], open: usize) -> usize {
    let (mut depth, mut i) = (0usize, open);
    while i < c.len() {
        match c[i] {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            '"' => {
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    c.len()
}

/// Chaînes d'un source. `swift` : interpolation `\(…)` ; sinon valeurs `{…}` de Rust. `silent` :
/// macros et appels dont les textes sont ignorés.
fn strings(src: &str, swift: bool, silent: &[&str]) -> Vec<Found> {
    let src = if swift {
        src
    } else {
        // Les modules de tests sont en fin de fichier dans ce dépôt.
        // (`#[cfg(test)] mod x;`, sans corps, peut être n'importe où.)
        src.match_indices("#[cfg(test)]\nmod ")
            .find(|(i, _)| {
                let decl = &src[i + 13..];
                decl.find('{').unwrap_or(usize::MAX) < decl.find(';').unwrap_or(usize::MAX)
            })
            .map_or(src, |(i, _)| &src[..i])
    };
    let c: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let (mut i, mut line) = (0, 1);
    while i < c.len() {
        let rest = |n: &str| {
            c[i..].len() >= n.chars().count() && c[i..].iter().zip(n.chars()).all(|(a, b)| *a == b)
        };
        if c[i] == '\n' {
            line += 1;
            i += 1;
        } else if rest("//") {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if rest("/*") {
            while i < c.len() && !(c[i] == '*' && c.get(i + 1) == Some(&'/')) {
                line += usize::from(c[i] == '\n');
                i += 1;
            }
            i += 2;
        } else if !swift && c[i] == '\'' {
            // Caractère (`'"'`, `'\''`) ou durée de vie.
            i += match (c.get(i + 1), c.get(i + 2)) {
                (Some('\\'), _) => {
                    let end = c[i + 3..].iter().position(|x| *x == '\'').unwrap_or(0);
                    end + 4
                }
                (_, Some('\'')) => 3,
                _ => 1,
            };
        } else if !swift && (rest("r#\"") || rest("r\"")) && (i == 0 || !is_ident(c[i - 1])) {
            // Chaîne brute : scripts et XML, jamais des messages.
            let hash = c[i + 1] == '#';
            i += if hash { 3 } else { 2 };
            while i < c.len() && !(c[i] == '"' && (!hash || c.get(i + 1) == Some(&'#'))) {
                line += usize::from(c[i] == '\n');
                i += 1;
            }
            i += 1;
        } else if !swift && (i == 0 || !is_ident(c[i - 1])) && silent.iter().any(|m| rest(m)) {
            let open = i + c[i..].iter().position(|x| *x == '(').unwrap_or(0);
            let end = close_paren(&c, open);
            line += c[i..end].iter().filter(|x| **x == '\n').count();
            i = end;
        } else if c[i] == '"' {
            let at = line;
            let multi = swift && rest("\"\"\"");
            i += if multi { 3 } else { 1 };
            let mut s = String::new();
            while i < c.len() {
                if c[i] == '"' && (!multi || c[i..].iter().take(3).all(|x| *x == '"')) {
                    break;
                }
                line += usize::from(c[i] == '\n');
                if c[i] == '\\' {
                    match c.get(i + 1) {
                        Some('(') if swift => {
                            s.push_str("{}");
                            i = close_paren(&c, i + 1);
                            continue;
                        }
                        Some('\n') => {
                            // Suite de ligne : les espaces de tête disparaissent.
                            line += 1;
                            i += 2;
                            while i < c.len() && c[i].is_whitespace() {
                                line += usize::from(c[i] == '\n');
                                i += 1;
                            }
                            continue;
                        }
                        Some('n') => s.push_str("\\n"),
                        Some('u') => {
                            let end = i + c[i..].iter().position(|x| *x == '}').unwrap_or(1);
                            let hex: String = c[(i + 3).min(end)..end].iter().collect();
                            if let Some(x) =
                                u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                            {
                                s.push(x);
                            }
                            i = end + 1;
                            continue;
                        }
                        Some(x) => s.push(*x),
                        None => {}
                    }
                    i += 2;
                    continue;
                }
                if !swift && c[i] == '{' {
                    if c.get(i + 1) == Some(&'{') {
                        s.push_str("{{");
                        i += 2;
                        continue;
                    }
                    s.push_str("{}");
                    while i < c.len() && c[i] != '}' {
                        i += 1;
                    }
                    i += 1;
                    continue;
                }
                s.push(c[i]);
                i += 1;
            }
            i += if multi { 3 } else { 1 };
            out.push((s, at));
        } else {
            i += 1;
        }
    }
    out
}

/// Script, fichier de configuration ou aide de ligne de commande : jamais un message de l'app.
/// Un saut de ligne réel dans une chaîne Rust n'existe que dans un script.
fn script(s: &str) -> bool {
    s.starts_with("#!") || s.starts_with("# ") || s.starts_with("usage") || s.contains('\n')
}

/// Textes français passés directement à `println!` et consorts : ils échapperaient à la traduction.
fn untranslated_prints(src: &str) -> Vec<Found> {
    // Le relevé avec et sans les affichages : la différence est ce qu'ils contiennent.
    let without: BTreeSet<Found> = strings(src, false, SILENT).into_iter().collect();
    let silent: Vec<&str> = SILENT
        .iter()
        .copied()
        .filter(|m| !RAW_PRINTS.contains(m))
        // Un fragment déjà traduit, passé à `println!` (colonnes d'un tableau), est en règle.
        .chain(["t!(", "tr("])
        .collect();
    strings(src, false, &silent)
        .into_iter()
        .filter(|f| !without.contains(f) && french(&f.0))
        .collect()
}

/// Texte français destiné à être lu (et non clé, chemin ou commande).
fn french(s: &str) -> bool {
    const WORDS: &[&str] = &[
        "le",
        "la",
        "les",
        "des",
        "une",
        "un",
        "est",
        "pas",
        "dans",
        "pour",
        "sur",
        "avec",
        "du",
        "au",
        "de",
        "en",
        "et",
        "ou",
        "par",
        "non",
        "sans",
        "aucun",
        "aucune",
        "impossible",
        "arrêter",
        "ce",
        "cette",
        "votre",
        "octets",
        "attendu",
        "invalide",
        "illisible",
    ];
    let accent = s.chars().any(|c| "àâçéèêëîïôûùœÀÂÇÉÈÊÎÔŒ«»’".contains(c));
    let word = s
        .split(|c: char| !c.is_alphabetic())
        .any(|w| WORDS.contains(&w.to_lowercase().as_str()));
    let letters = s.chars().filter(|c| c.is_alphabetic()).count();
    letters >= 3 && (accent || (word && s.contains(' ')))
}

/// `%@`, `%lld`, `%1$@`, `{=}`, `{2}` -> `{}` : seule la forme du texte compte.
fn shape(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if c[i] == '%' && c.get(i + 1) == Some(&'%') {
            out.push('%');
            i += 2;
            continue;
        }
        if c[i] == '%' {
            let mut j = i + 1;
            while j < c.len() && (c[j].is_ascii_digit() || "$.l".contains(c[j])) {
                j += 1;
            }
            if j < c.len() && "@dufs".contains(c[j]) && (j > i + 1 || c[j] == '@' || c[j] == 'd') {
                out.push_str("{}");
                i = j + 1;
                continue;
            }
        }
        if c[i] == '{' && c.get(i + 1) == Some(&'{') {
            out.push_str("{{");
            i += 2;
            continue;
        }
        if c[i] == '{' {
            while i < c.len() && c[i] != '}' {
                i += 1;
            }
            out.push_str("{}");
            i += 1;
            continue;
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// Paires `"clé" = "valeur";` d'un fichier `.strings`.
pub fn parse_strings(s: &str) -> Res<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for (n, l) in s.lines().enumerate() {
        let l = l.trim();
        if l.is_empty() || l.starts_with("/*") || l.starts_with("//") {
            continue;
        }
        let err = || format!("{STRINGS}:{} : ligne mal formée", n + 1);
        let lits = strings(l, true, SILENT);
        let [(_, _), (_, _)] = lits.as_slice() else {
            return Err(err());
        };
        let (k, v) = raw_pair(l).ok_or_else(err)?;
        if out.insert(k.clone(), v).is_some() {
            return Err(format!("{STRINGS}:{} : doublon « {k} »", n + 1));
        }
    }
    Ok(out)
}

/// Clé et valeur brutes (échappements compris).
fn raw_pair(l: &str) -> Option<(String, String)> {
    let l = l.strip_prefix('"')?.strip_suffix("\";")?;
    let (k, v) = l.split_once("\" = \"")?;
    Some((k.to_string(), v.to_string()))
}

/// Valeurs `%…` d'un texte, dans l'ordre des arguments.
fn specifiers(s: &str) -> Vec<String> {
    let c: Vec<char> = s.replace("%%", "").chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if c[i] != '%' {
            i += 1;
            continue;
        }
        let end = c[i..]
            .iter()
            .position(|x| x.is_ascii_alphabetic() && *x != 'l' || *x == '@')
            .map_or(c.len() - 1, |p| i + p);
        let t: String = c[i + 1..=end].iter().collect();
        match t.split_once('$') {
            Some((n, k)) => out.push((n.parse::<usize>().unwrap_or(0), k.to_string())),
            None => out.push((out.len() + 1, t)),
        }
        i = end + 1;
    }
    out.sort();
    out.dedup();
    out.into_iter().map(|(_, k)| k).collect()
}

fn sources(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if p.is_dir() {
            if name != "Generated" && name != "tests" {
                sources(&p, ext, out);
            }
        } else if name.ends_with(ext) && !name.ends_with("tests.rs") && name != "testutil.rs" {
            out.push(p);
        }
    }
    out.sort();
}

pub fn run(args: &[&str]) -> Res<()> {
    let r = root();
    fv_i18n::shipped()?;
    let read = |p: &str| fs::read_to_string(r.join(p)).map_err(ctx(p));
    let mut known: BTreeSet<String> = fv_i18n::FILES
        .iter()
        .flat_map(|(_, t)| t.lines())
        .filter_map(|l| l.strip_prefix("fr: ").map(shape))
        .collect();
    known.extend(
        read(IGNORE)?
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .map(shape),
    );
    let table = parse_strings(&read(STRINGS)?)?;
    for (k, v) in &table {
        if specifiers(k) != specifiers(v) {
            return Err(format!(
                "{STRINGS} : valeurs différentes pour « {k} » et « {v} »"
            ));
        }
    }
    let swift_known: BTreeSet<String> = table
        .keys()
        .map(|k| shape(&k.replace("\\\"", "\"")))
        .chain(known.iter().cloned())
        .collect();
    let only = args.first().copied().unwrap_or("");
    let mut missing = 0;
    // `fvctl` affiche lui-même : seuls les journaux et les assertions y sont muets.
    let cli_silent: Vec<&str> = SILENT
        .iter()
        .copied()
        .filter(|m| !RAW_PRINTS.contains(m))
        .collect();
    let rust: Vec<&str> = RUST.iter().copied().chain([CLI]).collect();
    for (dirs, ext, swift) in [(rust.as_slice(), ".rs", false), (SWIFT, ".swift", true)] {
        for d in dirs.iter().filter(|d| d.contains(only)) {
            let mut files = Vec::new();
            let base = if swift {
                r.join(d)
            } else {
                r.join(d).join("src")
            };
            sources(&base, ext, &mut files);
            for f in files {
                let src = fs::read_to_string(&f).map_err(ctx("lecture d'un source"))?;
                let mut seen = BTreeSet::new();
                let cli = *d == CLI;
                let silent = if cli { &cli_silent[..] } else { SILENT };
                if cli {
                    for (s, line) in untranslated_prints(&src) {
                        let p = f.strip_prefix(&r).unwrap_or(&f);
                        println!("{}:{line}\taffiché sans traduction : {s}", p.display());
                        missing += 1;
                    }
                }
                for (s, line) in strings(&src, swift, silent) {
                    let k = shape(&s);
                    let set = if swift { &swift_known } else { &known };
                    // Dans `fvctl`, un texte de plusieurs lignes est un message, pas un script.
                    let read = swift || cli || !script(&s);
                    if french(&s) && read && !set.contains(&k) && seen.insert(k) {
                        let p = f.strip_prefix(&r).unwrap_or(&f);
                        println!("{}:{line}\t{s}", p.display());
                        missing += 1;
                    }
                }
            }
        }
    }
    if missing == 0 {
        println!("Tous les textes affichés ont une traduction anglaise.");
        Ok(())
    } else {
        Err(format!("{missing} texte(s) sans traduction anglaise"))
    }
}

/// Contenu de `fr.lproj` : chaque clé vaut elle-même. Sans lui, macOS prendrait l'anglais pour un
/// Mac en français (l'anglais est la langue de repli de l'app).
pub fn french_table(english: &str) -> Res<String> {
    Ok(parse_strings(english)?
        .keys()
        .map(|k| format!("\"{k}\" = \"{k}\";\n"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releve_rust() {
        let s = "// \"pas ça\"\nlet a = 'x'; let q = '\"'; info!(n = 1, \"journal (ouvert)\");\n\
                 format!(\"VM « {name} » : {:?}, {{x}} \\\n   suite\", b);\n#[cfg(test)]\nmod tests { \"test\" }";
        assert_eq!(
            strings(s, false, SILENT),
            [("VM « {} » : {}, {{x}} suite".to_string(), 3)]
        );
    }

    #[test]
    fn module_de_test_sans_corps_ignore() {
        let s = "#[cfg(test)]\nmod t;\nlet a = \"texte\";\n#[cfg(test)]\nmod u {\n\"non\"; }";
        assert_eq!(strings(s, false, SILENT), [("texte".to_string(), 3)]);
    }

    #[test]
    fn affichage_direct_en_francais_repere() {
        let s = "println!(\"Aucune VM.\");\nprintln!(\"{}\", t!(\"Aucune règle\"));\ndire!(\"Prête à l'emploi\");";
        assert_eq!(untranslated_prints(s), [("Aucune VM.".to_string(), 1)]);
    }

    #[test]
    fn releve_swift() {
        let s = "Text(\"Outils : \\(a.map { \"(\\($0))\" }.joined()) fin\") // \"non\"";
        assert_eq!(
            strings(s, true, SILENT),
            [("Outils : {} fin".to_string(), 1)]
        );
    }

    #[test]
    fn formes_equivalentes() {
        assert_eq!(shape("a %@ b %2$lld à 100 % é"), "a {} b {} à 100 % é");
        assert_eq!(shape("a {=} b {2}"), "a {} b {}");
        assert_eq!(shape("50 %% x"), "50 % x");
    }

    #[test]
    fn valeurs_dans_l_ordre() {
        assert_eq!(specifiers("%@ %lld"), specifiers("%2$lld of %1$@"));
        assert_ne!(specifiers("%@ %lld"), specifiers("%@"));
    }

    #[test]
    fn table_francaise_identite() {
        let e = "/* x */\n\"Réseau « %@ »\" = \"Network “%@”\";\n";
        assert_eq!(
            french_table(e).unwrap(),
            "\"Réseau « %@ »\" = \"Réseau « %@ »\";\n"
        );
        assert!(french_table("\"a\" = \"b\"\n").is_err());
        assert!(french_table("\"a\" = \"b\";\n\"a\" = \"c\";\n").is_err());
    }

    #[test]
    fn detection_du_francais() {
        assert!(french("Arrêtée") && french("carte de la VM"));
        assert!(!french("disk.raw") && !french("en-US") && !french("de"));
    }
}
