//! Noms et chemins SMB : UTF-16 → UTF-8 (normalisation NFC), caractères interdits de Windows,
//! flux de données alternatifs (`:`), motifs de recherche (`*`, `?`, `<`, `>`, `"`).

use crate::status::{self, Status};
use crate::wire::utf16le_to_string;
use unicode_normalization::UnicodeNormalization;

/// Nombre maximal de composants d'un chemin.
pub const MAX_COMPONENTS: usize = 128;
/// Longueur maximale d'un chemin (en unités UTF-16).
pub const MAX_PATH_UNITS: usize = 32767;

/// Chemin relatif à la racine d'un partage.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SmbPath {
    /// Composants en UTF-8, normalisés NFC.
    pub comps: Vec<Vec<u8>>,
    /// Le chemin se terminait par `\` : ce doit être un dossier.
    pub trailing_slash: bool,
}

/// Caractère interdit dans un nom de fichier Windows (hors séparateur).
fn forbidden(c: char) -> bool {
    (c as u32) < 0x20 || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\')
}

/// Correspondance standard de macOS (« Services for Macintosh ») entre les caractères qu'un nom
/// Windows ne peut pas porter et la zone privée d'Unicode : U+F001 à U+F01F pour les caractères de
/// contrôle, puis cette table.
const PRIVATE: [(char, char); 8] = [
    ('"', '\u{F020}'),
    ('*', '\u{F021}'),
    (':', '\u{F022}'),
    ('<', '\u{F023}'),
    ('>', '\u{F024}'),
    ('?', '\u{F025}'),
    ('\\', '\u{F026}'),
    ('|', '\u{F027}'),
];
/// Espace et point, seulement en fin de nom.
const PRIVATE_END: [(char, char); 2] = [(' ', '\u{F028}'), ('.', '\u{F029}')];

/// Nom du Mac tel que Windows le voit : les caractères qu'il interdit passent en zone privée.
pub fn to_windows(name: &str) -> String {
    let last = name.chars().count().saturating_sub(1);
    name.chars()
        .enumerate()
        .map(|(i, c)| {
            if (1..0x20).contains(&(c as u32)) {
                return char::from_u32(0xF000 + c as u32).unwrap_or(c);
            }
            let end = PRIVATE_END.iter().filter(|_| i == last);
            let found = PRIVATE.iter().chain(end).find(|(mac, _)| *mac == c);
            found.map_or(c, |(_, win)| *win)
        })
        .collect()
}

/// Inverse de [`to_windows`]. Le résultat peut valoir `.` ou `..` : à l'appelant de le refuser.
fn from_windows(name: &str) -> String {
    let last = name.chars().count().saturating_sub(1);
    name.chars()
        .enumerate()
        .map(|(i, c)| {
            if (0xF001..0xF020).contains(&(c as u32)) {
                return char::from_u32(c as u32 - 0xF000).unwrap_or(c);
            }
            let end = PRIVATE_END.iter().filter(|_| i == last);
            let found = PRIVATE.iter().chain(end).find(|(_, win)| *win == c);
            found.map_or(c, |(mac, _)| *mac)
        })
        .collect()
}

/// Un nom utilisable depuis Windows, après [`to_windows`] (sinon il est caché des listes).
pub fn windows_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.encode_utf16().count() <= 255
        && !name.chars().any(forbidden)
        && !name.ends_with(' ')
        && !name.ends_with('.')
        && name != "."
        && name != ".."
}

/// Normalise un composant : NFC.
pub fn nfc(s: &str) -> String {
    s.nfc().collect()
}

/// NFD (repli de recherche sur les volumes qui stockent les noms décomposés).
pub fn nfd(s: &str) -> String {
    s.nfd().collect()
}

/// Décode un chemin SMB (UTF-16LE, séparateur `\`).
///
/// Refusés : UTF-16 invalide, composant vide, `.`/`..`, caractères interdits (dont `:` : flux de
/// données alternatifs, sauf le suffixe `::$DATA`), nom de plus de 255 octets, point ou espace final.
pub fn parse_path(utf16: &[u8]) -> Result<SmbPath, Status> {
    if utf16.len() / 2 > MAX_PATH_UNITS {
        return Err(status::OBJECT_NAME_INVALID);
    }
    let s = utf16le_to_string(utf16).ok_or(status::OBJECT_NAME_INVALID)?;
    let mut s = s.as_str();
    s = s.strip_prefix('\\').unwrap_or(s);
    let mut trailing = false;
    if let Some(t) = s.strip_suffix('\\') {
        s = t;
        trailing = true;
    }
    if s.is_empty() {
        return Ok(SmbPath {
            comps: Vec::new(),
            trailing_slash: trailing,
        });
    }
    // Flux par défaut explicite : `fichier::$DATA` désigne le fichier.
    let owned;
    let sb = s.as_bytes();
    if sb.len() >= 7 && sb[sb.len() - 7..].eq_ignore_ascii_case(b"::$DATA") {
        // Les 7 derniers octets sont de l'ASCII : la coupure tombe sur une frontière de caractère.
        owned = s[..s.len() - 7].to_string();
        s = &owned;
    }
    let mut comps = Vec::new();
    for c in s.split('\\') {
        if c.is_empty() || c == "." || c == ".." {
            return Err(status::OBJECT_NAME_INVALID);
        }
        if c.chars().any(forbidden) || c.ends_with(' ') || c.ends_with('.') {
            return Err(status::OBJECT_NAME_INVALID);
        }
        let n = from_windows(&nfc(c));
        if n == "." || n == ".." {
            return Err(status::OBJECT_NAME_INVALID);
        }
        if n.len() > fv_fspass::NAME_MAX {
            return Err(status::NAME_TOO_LONG);
        }
        comps.push(n.into_bytes());
        if comps.len() > MAX_COMPONENTS {
            return Err(status::OBJECT_NAME_INVALID);
        }
    }
    Ok(SmbPath {
        comps,
        trailing_slash: trailing,
    })
}

/// Minuscule simple d'un caractère (comparaison insensible à la casse).
fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Motif de recherche de `QUERY_DIRECTORY`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    p: Vec<char>,
    all: bool,
}

impl Pattern {
    pub fn new(s: &str) -> Self {
        let p: Vec<char> = s.chars().collect();
        let all = s.is_empty() || s == "*" || s == "*.*" || s == "<.>" || s == "<";
        Self { p, all }
    }

    /// `true` pour `*` : tout correspond.
    pub fn matches_all(&self) -> bool {
        self.all
    }

    /// Le nom correspond-il (insensible à la casse) ? Jokers : `*`, `?`, et ceux de DOS
    /// (`<` = `*` pour tout sauf le dernier point, `>` = `?` ou fin, `"` = point ou fin).
    pub fn is_match(&self, name: &str) -> bool {
        if self.all {
            return true;
        }
        let n: Vec<char> = name.chars().map(lower).collect();
        let p: Vec<char> = self.p.iter().map(|&c| lower(c)).collect();
        // Programmation dynamique bornée (motif et nom ≤ 255 + motif ≤ 4096).
        if p.len() > 4096 || n.len() > 512 {
            return false;
        }
        let last_dot = n.iter().rposition(|&c| c == '.');
        let mut cur = vec![false; n.len() + 1];
        cur[0] = true;
        // `states[i]` : le préfixe de longueur i du nom est couvert.
        let mut states = cur;
        for &pc in &p {
            let mut next = vec![false; n.len() + 1];
            match pc {
                '*' => {
                    let mut any = false;
                    for i in 0..=n.len() {
                        any |= states[i];
                        next[i] = any;
                    }
                }
                '<' => {
                    for i in 0..=n.len() {
                        if states[i] {
                            next[i] = true;
                            let mut j = i;
                            while j < n.len() && !(n[j] == '.' && Some(j) == last_dot) {
                                j += 1;
                                next[j] = true;
                            }
                        }
                    }
                }
                '?' => {
                    for i in 0..n.len() {
                        if states[i] {
                            next[i + 1] = true;
                        }
                    }
                }
                '>' => {
                    for i in 0..=n.len() {
                        if states[i] {
                            if i < n.len() && n[i] != '.' {
                                next[i + 1] = true;
                            } else {
                                next[i] = true;
                            }
                        }
                    }
                }
                '"' => {
                    for i in 0..=n.len() {
                        if states[i] {
                            if i < n.len() && n[i] == '.' {
                                next[i + 1] = true;
                            } else if i == n.len() {
                                next[i] = true;
                            }
                        }
                    }
                }
                c => {
                    for i in 0..n.len() {
                        if states[i] && n[i] == c {
                            next[i + 1] = true;
                        }
                    }
                }
            }
            states = next;
        }
        states[n.len()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::string_to_utf16le;

    fn p(s: &str) -> Result<SmbPath, Status> {
        parse_path(&string_to_utf16le(s))
    }

    #[test]
    fn chemins_valides() {
        assert_eq!(p("").unwrap().comps.len(), 0);
        assert_eq!(p("\\").unwrap().comps.len(), 0);
        let x = p("a\\b\\c.txt").unwrap();
        assert_eq!(
            x.comps,
            vec![b"a".to_vec(), b"b".to_vec(), b"c.txt".to_vec()]
        );
        assert!(p("dossier\\").unwrap().trailing_slash);
        assert_eq!(p("f.txt::$DATA").unwrap().comps, vec![b"f.txt".to_vec()]);
        // NFC : « e » + accent combinant devient « é ».
        assert_eq!(p("e\u{301}").unwrap().comps, vec!["é".as_bytes().to_vec()]);
    }

    #[test]
    fn chemins_refuses() {
        for bad in [
            "a\\\\b",
            "..",
            "a\\..\\b",
            ".",
            "a:b",
            "f:flux",
            "f:flux:$DATA",
            "a*",
            "a?",
            "a<",
            "a>",
            "a\"",
            "a|",
            "a/b",
            "fin.",
            "fin ",
            "a\u{1}b",
        ] {
            assert!(p(bad).is_err(), "{bad:?} devrait être refusé");
        }
        assert!(parse_path(&[0x00, 0xD8]).is_err()); // surrogate seul
        assert!(parse_path(&[0x41]).is_err()); // longueur impaire
        assert!(p(&"x".repeat(256)).is_err());
        assert!(p(&"x".repeat(255)).is_ok());
        let deep = vec!["d"; MAX_COMPONENTS + 1].join("\\");
        assert!(p(&deep).is_err());
    }

    #[test]
    fn motifs() {
        let m = |pat: &str, n: &str| Pattern::new(pat).is_match(n);
        assert!(m("*", "a"));
        assert!(m("*.txt", "A.TXT"));
        assert!(!m("*.txt", "a.txt.bak"));
        assert!(m("a?c", "abc"));
        assert!(!m("a?c", "ac"));
        assert!(m("exact.doc", "Exact.DOC"));
        assert!(!m("exact.doc", "exact.docx"));
        assert!(m("<.txt", "nom.txt"));
        assert!(m("a>", "a"));
        assert!(m("a>", "ab"));
        assert!(!m("a>", "abc"));
        assert!(m("é*", "ÉCOLE"));
        assert!(!m("", "x") || Pattern::new("").matches_all());
    }

    #[test]
    fn noms_du_mac_interdits_sous_windows() {
        for mac in [
            "deux:points",
            "question?",
            "étoile*",
            "chevron<>",
            "guillemet\"",
            "barre|",
            "anti\\slash",
            "point.",
            "espace ",
            "a. ",
            "...",
            "a\u{7}b",
            "normal.txt",
        ] {
            let win = to_windows(mac);
            assert!(windows_safe_name(&win), "{mac:?} -> {win:?}");
            assert_eq!(
                p(&win).unwrap().comps,
                vec![mac.as_bytes().to_vec()],
                "{mac:?}"
            );
        }
        assert_eq!(to_windows("normal.txt"), "normal.txt");
        // La correspondance ne doit pas permettre de fabriquer « . » ni « .. ».
        assert!(p("\u{F029}").is_err());
        assert!(p(".\u{F029}").is_err());
        assert!(p("a\\.\u{F029}\\b").is_err());
    }

    #[test]
    fn noms_windows() {
        assert!(windows_safe_name("café.txt"));
        assert!(!windows_safe_name("a:b"));
        assert!(!windows_safe_name("fin."));
        assert!(!windows_safe_name(""));
        assert!(!windows_safe_name("a\u{7}"));
    }
}
