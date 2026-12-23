//! Traduction des textes du cœur Rust, juste avant l'affichage.
//!
//! Le code et les journaux restent en français. Les textes destinés à l'app passent par [`tr`] à la
//! frontière (`fv-ffi`), ceux de `fvctl` à l'affichage (la sortie `--json` reste telle quelle) : le texte
//! français est reconnu grâce aux modèles de `en/*.txt`, puis réécrit en anglais. Cette méthode traduit aussi les messages venus d'autres processus
//! (agents des VM, assistant réseau). Un texte inconnu reste en français, jamais une erreur.
//!
//! Format des fichiers (une paire par bloc, `#` : commentaire) :
//! ```text
//! fr: VM « {=} » introuvable : {}
//! en: VM “{1}” not found: {2}
//! ```
//! `{}` : valeur elle-même traduite ; `{=}` : valeur recopiée telle quelle (nom, chemin, nombre).
//! En anglais, `{1}`, `{2}`… désignent les valeurs dans l'ordre du français. `\\n` : saut de ligne.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

static ENGLISH: AtomicBool = AtomicBool::new(false);
/// Imbrication maximale des valeurs traduites.
const MAX_DEPTH: usize = 6;
/// Au-delà, le texte est un journal ou un contenu, pas un message.
const MAX_LEN: usize = 8 * 1024;

/// Choisit la langue d'affichage du processus (français par défaut).
pub fn set_english(on: bool) {
    ENGLISH.store(on, Ordering::Relaxed);
}

/// L'affichage est-il en anglais ? (nombres, unités et pluriels construits par le code)
pub fn english() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}

/// Traduit un texte affiché, si l'app est en anglais.
pub fn tr(s: impl Into<String>) -> String {
    let s = s.into();
    if english() {
        catalog().translate(&s, 0)
    } else {
        s
    }
}

/// [`tr`] pour une valeur facultative.
pub fn tr_opt(s: Option<String>) -> Option<String> {
    s.map(tr)
}

/// [`tr`] pour une liste.
pub fn tr_all(v: Vec<String>) -> Vec<String> {
    v.into_iter().map(tr).collect()
}

/// Fichiers du dictionnaire, par origine des textes.
pub const FILES: &[(&str, &str)] = &[
    ("coeur.txt", include_str!("../en/coeur.txt")),
    ("systeme.txt", include_str!("../en/systeme.txt")),
    ("reseau.txt", include_str!("../en/reseau.txt")),
    ("agents.txt", include_str!("../en/agents.txt")),
    ("fvctl.txt", include_str!("../en/fvctl.txt")),
];

fn catalog() -> &'static Catalog {
    static C: OnceLock<Catalog> = OnceLock::new();
    C.get_or_init(|| shipped().unwrap_or_default())
}

/// Dictionnaire livré, pour les contrôles de `cargo xtask i18n`.
pub fn shipped() -> Result<Catalog, String> {
    let mut c = Catalog::default();
    for (name, text) in FILES {
        c.read(name, text)?;
    }
    Ok(c)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    Text(String),
    /// Valeur (numéro à partir de 1) ; `true` : à traduire aussi.
    Arg(usize, bool),
}

#[derive(Debug)]
struct Template {
    fr: Vec<Piece>,
    en: Vec<Piece>,
    /// Longueur du texte fixe : le modèle le plus précis l'emporte.
    weight: usize,
}

impl Template {
    fn has_dot(&self) -> bool {
        self.fr
            .iter()
            .any(|p| matches!(p, Piece::Text(t) if t.contains('·')))
    }
}

#[derive(Debug, Default)]
pub struct Catalog {
    exact: HashMap<String, String>,
    /// Modèles rangés par premier caractère ; `None` : commence par une valeur.
    templates: HashMap<Option<char>, Vec<Template>>,
}

fn pieces(s: &str) -> Result<Vec<Piece>, String> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut n = 0;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\\' if it.peek() == Some(&'n') => {
                it.next();
                text.push('\n');
            }
            '{' if it.peek() == Some(&'{') => {
                it.next();
                text.push('{');
            }
            '}' if it.peek() == Some(&'}') => {
                it.next();
                text.push('}');
            }
            '{' => {
                let inner: String = it.by_ref().take_while(|c| *c != '}').collect();
                if !text.is_empty() {
                    out.push(Piece::Text(std::mem::take(&mut text)));
                }
                n += 1;
                out.push(match inner.as_str() {
                    "" => Piece::Arg(n, true),
                    "=" => Piece::Arg(n, false),
                    i => Piece::Arg(
                        i.parse()
                            .ok()
                            .filter(|i| *i > 0)
                            .ok_or_else(|| format!("valeur illisible dans « {s} »"))?,
                        true,
                    ),
                });
            }
            c => text.push(c),
        }
    }
    if !text.is_empty() {
        out.push(Piece::Text(text));
    }
    Ok(out)
}

impl Catalog {
    pub fn parse(src: &str) -> Result<Self, String> {
        let mut c = Self::default();
        c.read("dictionnaire", src)?;
        Ok(c)
    }

    fn read(&mut self, name: &str, src: &str) -> Result<(), String> {
        let mut fr: Option<&str> = None;
        for (i, line) in src.lines().enumerate() {
            let at = |m: String| format!("{name}:{} : {m}", i + 1);
            if let Some(t) = line.strip_prefix("fr: ") {
                if fr.replace(t).is_some() {
                    return Err(at("deux « fr: » de suite".into()));
                }
            } else if let Some(t) = line.strip_prefix("en: ") {
                let f = fr.take().ok_or_else(|| at("« en: » sans « fr: »".into()))?;
                self.add(f, t).map_err(at)?;
            } else if !line.is_empty() && !line.starts_with('#') {
                return Err(at("ligne non reconnue".into()));
            }
        }
        match fr {
            Some(f) => Err(format!("« {f} » sans traduction")),
            None => Ok(()),
        }
    }

    fn add(&mut self, fr: &str, en: &str) -> Result<(), String> {
        let f = pieces(fr)?;
        let e = pieces(en)?;
        let args = |p: &[Piece]| -> Vec<usize> {
            let mut v: Vec<_> = p
                .iter()
                .filter_map(|p| match p {
                    Piece::Arg(n, _) => Some(*n),
                    Piece::Text(_) => None,
                })
                .collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        let count = args(&f).len();
        if args(&e).iter().any(|n| *n > count) {
            return Err(format!("valeur absente du français : « {en} »"));
        }
        if f.windows(2)
            .any(|w| matches!(w, [Piece::Arg(..), Piece::Arg(..)]))
        {
            return Err(format!("deux valeurs collées : « {fr} »"));
        }
        let fixed = |p: &[Piece]| -> String {
            p.iter()
                .filter_map(|p| match p {
                    Piece::Text(t) => Some(t.as_str()),
                    Piece::Arg(..) => None,
                })
                .collect()
        };
        if count == 0 {
            if self.exact.insert(fixed(&f), fixed(&e)).is_some() {
                return Err(format!("doublon : « {fr} »"));
            }
            return Ok(());
        }
        let text = fixed(&f);
        if text.chars().filter(|c| c.is_alphabetic()).count() < 2 {
            return Err(format!("modèle trop vague : « {fr} »"));
        }
        let key = match &f[0] {
            Piece::Text(t) => t.chars().next(),
            Piece::Arg(..) => None,
        };
        let list = self.templates.entry(key).or_default();
        if list.iter().any(|t| same_shape(&t.fr, &f)) {
            return Err(format!("doublon : « {fr} »"));
        }
        list.push(Template {
            weight: text.chars().count(),
            fr: f,
            en: e,
        });
        Ok(())
    }

    /// Le texte a-t-il sa propre entrée, sans valeur ni modèle ? (aide de `fvctl`)
    pub fn has_entry(&self, s: &str) -> bool {
        self.exact.contains_key(s)
    }

    /// Le texte est-il reconnu tel quel, sans repli ?
    pub fn knows(&self, s: &str) -> bool {
        self.exact.contains_key(s) || self.best(s).is_some()
    }

    fn best<'t>(&self, s: &'t str) -> Option<(&Template, Vec<&'t str>)> {
        let mut best: Option<(&Template, Vec<&str>)> = None;
        for key in [s.chars().next(), None] {
            for t in self.templates.get(&key).into_iter().flatten() {
                if best.as_ref().is_some_and(|(b, _)| b.weight >= t.weight) {
                    continue;
                }
                if let Some(v) = capture(&t.fr, s) {
                    best = Some((t, v));
                }
            }
        }
        best
    }

    /// Traduit `s` ; ce qui n'est pas reconnu reste tel quel.
    pub fn translate(&self, s: &str, depth: usize) -> String {
        let multiline = s.contains(['\n', '\r']);
        if depth > MAX_DEPTH || s.trim().is_empty() || (s.len() > MAX_LEN && !multiline) {
            return s.to_string();
        }
        if let Some(e) = self.exact.get(s) {
            return e.clone();
        }
        let best = (s.len() <= MAX_LEN).then(|| self.best(s)).flatten();
        // « a · b » : des parties indépendantes. Un modèle sans « · » n'en décrit qu'une, sa
        // dernière valeur avalerait les suivantes.
        let parts = !multiline && s.contains(" · ");
        if parts && !best.as_ref().is_some_and(|(t, _)| t.has_dot()) {
            let out: Vec<_> = s
                .split(" · ")
                .map(|p| self.translate(p, depth + 1))
                .collect();
            let out = out.join(" · ");
            if out != s {
                return out;
            }
        }
        if let Some((t, values)) = best {
            let mut out = String::new();
            for p in &t.en {
                match p {
                    Piece::Text(x) => out.push_str(x),
                    Piece::Arg(n, _) => {
                        let v = values.get(n - 1).copied().unwrap_or("");
                        let recurse =
                            t.fr.iter()
                                .any(|p| matches!(p, Piece::Arg(m, true) if m == n));
                        if recurse {
                            out.push_str(&self.translate(v, depth + 1));
                        } else {
                            out.push_str(v);
                        }
                    }
                }
            }
            return out;
        }
        // Textes assemblés par le code : lignes, parties « a · b », « contexte : détail », phrases.
        if multiline {
            return self.lines(s, depth);
        }
        for (sep, joined) in [(" : ", ": "), (". ", ". "), (" ; ", "; ")] {
            if let Some((a, b)) = s.split_once(sep) {
                // Pour « a. b », le modèle de la première phrase garde son point.
                let head = if sep == ". " { &s[..a.len() + 1] } else { a };
                let ta = self.translate(head, depth + 1);
                let tb = self.translate(b, depth + 1);
                if ta != head || tb != b {
                    let j = if sep == ". " { " " } else { joined };
                    return format!("{ta}{j}{tb}");
                }
            }
        }
        s.to_string()
    }

    /// Toutes les lignes d'un coup, à la même profondeur : un long texte ne l'épuise pas. Les fins
    /// de ligne (`\n`, `\r`) et les puces sont gardées.
    fn lines(&self, s: &str, depth: usize) -> String {
        let mut out = String::with_capacity(s.len());
        for part in s.split_inclusive(['\n', '\r']) {
            let line = part.trim_end_matches(['\n', '\r']);
            let mut t = self.translate(line, depth);
            if t == line {
                let body = line.trim_start_matches([' ', '-', '•']);
                if body.len() < line.len() {
                    let head = &line[..line.len() - body.len()];
                    t = format!("{head}{}", self.translate(body, depth));
                }
            }
            out.push_str(&t);
            out.push_str(&part[line.len()..]);
        }
        out
    }
}

fn same_shape(a: &[Piece], b: &[Piece]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| match (x, y) {
            (Piece::Text(x), Piece::Text(y)) => x == y,
            (Piece::Arg(..), Piece::Arg(..)) => true,
            _ => false,
        })
}

/// Valeurs de `s` selon le modèle, ou `None`. Chaque valeur est la plus courte possible ; le
/// dernier texte fixe est ancré à la fin.
fn capture<'t>(t: &[Piece], s: &'t str) -> Option<Vec<&'t str>> {
    let mut rest = s;
    let mut out = Vec::new();
    let mut open = false;
    for (i, p) in t.iter().enumerate() {
        match p {
            Piece::Arg(..) => open = true,
            Piece::Text(x) if !open => rest = rest.strip_prefix(x.as_str())?,
            Piece::Text(x) => {
                let at = if i + 1 == t.len() {
                    rest.strip_suffix(x.as_str())?.len()
                } else {
                    rest.find(x.as_str())?
                };
                out.push(&rest[..at]);
                rest = &rest[at + x.len()..];
                open = false;
            }
        }
    }
    if open {
        out.push(rest);
        rest = "";
    }
    rest.is_empty().then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: &str = "# essai\n\
        fr: arrêtée\nen: stopped\n\n\
        fr: VM « {=} » introuvable\nen: VM “{1}” not found\n\
        fr: {} de {=}\nen: {2}’s {1}\n\
        fr: démarrage impossible : {}\nen: could not start: {1}\n\
        fr: Première phrase.\nen: First sentence.\n\
        fr: ligne\\\\ndeux {=} x\nen: two\\\\nlines {1} x\n";

    fn c() -> Catalog {
        Catalog::parse(&C.replace("\\\\n", "\\n")).unwrap()
    }

    #[test]
    fn exact_modele_et_imbrication() {
        let c = c();
        assert_eq!(c.translate("arrêtée", 0), "stopped");
        assert_eq!(
            c.translate("démarrage impossible : VM « a » introuvable", 0),
            "could not start: VM “a” not found"
        );
        assert_eq!(c.translate("ligne\ndeux 3 x", 0), "two\nlines 3 x");
        assert_eq!(c.translate("inconnu é", 0), "inconnu é");
        assert_eq!(c.translate("", 0), "");
    }

    #[test]
    fn un_nom_n_est_jamais_traduit() {
        assert_eq!(
            c().translate("VM « arrêtée » introuvable", 0),
            "VM “arrêtée” not found"
        );
    }

    #[test]
    fn parties_separees_par_un_point_median() {
        assert_eq!(
            c().translate("arrêtée · VM « a » introuvable · 10.0.1.2", 0),
            "stopped · VM “a” not found · 10.0.1.2"
        );
    }

    #[test]
    fn long_texte_de_plusieurs_lignes() {
        let fr = "arrêtée\r\n".repeat(40) + "  - VM « a » introuvable\ndisk0 : arrêtée";
        let en = "stopped\r\n".repeat(40) + "  - VM “a” not found\ndisk0: stopped";
        assert_eq!(c().translate(&fr, 0), en);
        let long = "arrêtée\n".repeat(2000);
        assert_eq!(c().translate(&long, 0), "stopped\n".repeat(2000));
    }

    #[test]
    fn textes_assembles() {
        let c = c();
        assert_eq!(c.translate("disk0 : arrêtée", 0), "disk0: stopped");
        assert_eq!(
            c.translate("Première phrase. VM « b » introuvable", 0),
            "First sentence. VM “b” not found"
        );
        assert_eq!(c.translate("arrêtée\nxyz", 0), "stopped\nxyz");
        // Rien de reconnu : pas même la ponctuation ne change.
        assert_eq!(c.translate("a : b", 0), "a : b");
    }

    #[test]
    fn dictionnaire_mal_forme_refuse() {
        for bad in [
            "fr: a\n",
            "en: a\n",
            "fr: a\nfr: b\nen: c\n",
            "fr: a {}\nen: b {2}\n",
            "fr: aa {}{}\nen: b\n",
            "fr: {} : {}\nen: {1}\n",
            "fr: a\nen: b\nfr: a\nen: c\n",
            "n'importe quoi\n",
        ] {
            assert!(Catalog::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn dictionnaire_livre_valide() {
        shipped().unwrap();
    }

    #[test]
    fn texte_enorme_ou_profond_sans_effet() {
        let c = c();
        let big = "é : ".repeat(5000);
        assert_eq!(c.translate(&big, 0), big);
        let deep = "é : ".repeat(200);
        assert_eq!(c.translate(&deep, 0), deep);
    }
}
