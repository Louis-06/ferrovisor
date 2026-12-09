//! Traduction « caractère → touches » pour la disposition Windows de l'invité.
//!
//! Le Mac produit un caractère (`é`, `@`, `€`…) ; pour que l'invité affiche le même, on lui
//! envoie les scancodes (XT, encodage RFB : étendus `0x80 | xx`) de la combinaison qui produit
//! ce caractère **sous sa disposition**, quelle que soit celle du Mac.
//!
//! Disposition prise en charge : Windows « Français (France) » (KBDFR, AZERTY). Rangée du haut :
//! `&é"'(-è_çà)=` ; Maj : chiffres, `°`, `+` ; AltGr : `~`(morte) `#` `{` `[` `|` `` ` ``(morte)
//! `\` `^` `@` `]` `}` ; AltGr+E = `€`, AltGr+`$` = `¤`. Les touches mortes (`^`, `¨`, `~`, `` ` ``)
//! produisent leur caractère seul suivies d'Espace.
//!
//! Repli : tout caractère Windows-1252 absent de la disposition est saisi par Alt + pavé
//! numérique (`Alt` maintenu, `0` puis le code décimal). Cela ne fonctionne que dans les
//! applications Windows classiques (zones de texte Win32/Office/navigateurs), et exige que
//! Verr. num. soit actif dans l'invité : `VncSource::send_char` le bascule au besoin (état lu via
//! le pseudo-encodage QEMU LED State) puis le rétablit.

/// Scancode XT (RFB) : octet simple, ou `0x80 | xx` pour `E0 xx`.
pub type Scancode = u32;

pub const SC_SHIFT: Scancode = 0x2A;
/// Alt droit étendu (`E0 38`) : AltGr pour Windows.
pub const SC_ALTGR: Scancode = 0xB8;
pub const SC_ALT: Scancode = 0x38;
pub const SC_SPACE: Scancode = 0x39;

/// Disposition clavier de l'invité.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GuestLayout {
    /// Windows « Français (France) » (KBDFR).
    #[default]
    WindowsFrench,
}

/// Une frappe élémentaire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stroke {
    /// Touches pressées dans l'ordre, relâchées dans l'ordre inverse.
    Chord(Vec<Scancode>),
    /// `held` maintenu pendant que chaque touche de `taps` est pressée puis relâchée
    /// (saisie Alt + pavé numérique).
    Hold { held: Scancode, taps: Vec<Scancode> },
}

impl Stroke {
    /// Événements `(scancode, appui)` de la frappe, dans l'ordre d'envoi.
    pub fn events(&self) -> Vec<(Scancode, bool)> {
        match self {
            Stroke::Chord(keys) => keys
                .iter()
                .map(|k| (*k, true))
                .chain(keys.iter().rev().map(|k| (*k, false)))
                .collect(),
            Stroke::Hold { held, taps } => {
                let mut v = vec![(*held, true)];
                for t in taps {
                    v.push((*t, true));
                    v.push((*t, false));
                }
                v.push((*held, false));
                v
            }
        }
    }
}

/// Séquence de frappes produisant `ch` sous `layout`, ou `None` si le caractère est
/// inconnu (ni dans la disposition, ni en Windows-1252).
pub fn char_sequence(layout: GuestLayout, ch: char) -> Option<Vec<Stroke>> {
    match layout {
        GuestLayout::WindowsFrench => french_sequence(ch),
    }
}

// --- Windows « Français (France) » --------------------------------------------------------

/// `(scancode, normal, Maj, AltGr)` ; `'\0'` : rien.
type KeyRow = (Scancode, char, char, char);

#[rustfmt::skip]
const FR_KEYS: &[KeyRow] = &[
    (0x29, '²', '\0', '\0'),
    (0x02, '&', '1', '\0'),
    (0x03, 'é', '2', '~'),  // AltGr : morte
    (0x04, '"', '3', '#'),
    (0x05, '\'', '4', '{'),
    (0x06, '(', '5', '['),
    (0x07, '-', '6', '|'),
    (0x08, 'è', '7', '`'),  // AltGr : morte
    (0x09, '_', '8', '\\'),
    (0x0A, 'ç', '9', '\0'), // AltGr+9 = ^ (morte) : on utilise la touche ^ dédiée
    (0x0B, 'à', '0', '@'),
    (0x0C, ')', '°', ']'),
    (0x0D, '=', '+', '}'),
    (0x10, 'a', 'A', '\0'),
    (0x11, 'z', 'Z', '\0'),
    (0x12, 'e', 'E', '€'),
    (0x13, 'r', 'R', '\0'),
    (0x14, 't', 'T', '\0'),
    (0x15, 'y', 'Y', '\0'),
    (0x16, 'u', 'U', '\0'),
    (0x17, 'i', 'I', '\0'),
    (0x18, 'o', 'O', '\0'),
    (0x19, 'p', 'P', '\0'),
    (0x1A, '^', '¨', '\0'), // deux touches mortes
    (0x1B, '$', '£', '¤'),
    (0x1E, 'q', 'Q', '\0'),
    (0x1F, 's', 'S', '\0'),
    (0x20, 'd', 'D', '\0'),
    (0x21, 'f', 'F', '\0'),
    (0x22, 'g', 'G', '\0'),
    (0x23, 'h', 'H', '\0'),
    (0x24, 'j', 'J', '\0'),
    (0x25, 'k', 'K', '\0'),
    (0x26, 'l', 'L', '\0'),
    (0x27, 'm', 'M', '\0'),
    (0x28, 'ù', '%', '\0'),
    (0x2B, '*', 'µ', '\0'),
    (0x56, '<', '>', '\0'),
    (0x2C, 'w', 'W', '\0'),
    (0x2D, 'x', 'X', '\0'),
    (0x2E, 'c', 'C', '\0'),
    (0x2F, 'v', 'V', '\0'),
    (0x30, 'b', 'B', '\0'),
    (0x31, 'n', 'N', '\0'),
    (0x32, ',', '?', '\0'),
    (0x33, ';', '.', '\0'),
    (0x34, ':', '/', '\0'),
    (0x35, '!', '§', '\0'),
    (SC_SPACE, ' ', ' ', '\0'),
];

/// Caractères qui sont des touches mortes dans la disposition : seuls, ils exigent Espace.
const FR_DEAD: &[char] = &['^', '¨', '~', '`'];

/// `(touche morte, bases, caractères composés)` : mêmes positions dans les deux chaînes.
const FR_COMPOSE: &[(char, &str, &str)] = &[
    ('^', "aeiouAEIOU", "âêîôûÂÊÎÔÛ"),
    ('¨', "aeiouyAEIOU", "äëïöüÿÄËÏÖÜ"),
    ('~', "aonAON", "ãõñÃÕÑ"),
    ('`', "aeiouAEIOU", "àèìòùÀÈÌÒÙ"),
];

/// Touche (avec modificateurs) produisant `ch` directement, sans composition.
fn french_key(ch: char) -> Option<Vec<Scancode>> {
    match ch {
        '\n' | '\r' => return Some(vec![0x1C]),
        '\t' => return Some(vec![0x0F]),
        _ => {}
    }
    for &(sc, normal, shift, altgr) in FR_KEYS {
        if ch == normal {
            return Some(vec![sc]);
        }
        if ch == shift && ch != '\0' {
            return Some(vec![SC_SHIFT, sc]);
        }
        if ch == altgr && ch != '\0' {
            return Some(vec![SC_ALTGR, sc]);
        }
    }
    None
}

fn french_sequence(ch: char) -> Option<Vec<Stroke>> {
    if ch == '\0' {
        return None;
    }
    if let Some(keys) = french_key(ch) {
        let mut seq = vec![Stroke::Chord(keys)];
        if FR_DEAD.contains(&ch) {
            seq.push(Stroke::Chord(vec![SC_SPACE]));
        }
        return Some(seq);
    }
    for &(dead, bases, composed) in FR_COMPOSE {
        if let Some(i) = composed.chars().position(|c| c == ch) {
            let base = bases.chars().nth(i)?;
            return Some(vec![
                Stroke::Chord(french_key(dead)?),
                Stroke::Chord(french_key(base)?),
            ]);
        }
    }
    alt_code_sequence(ch)
}

/// Code Windows-1252 de `ch` (hors contrôles et ASCII, gérés ailleurs).
fn windows_1252(ch: char) -> Option<u8> {
    let c = ch as u32;
    match c {
        0xA0..=0xFF => Some(c as u8),
        _ => {
            let b = match ch {
                '€' => 0x80,
                '‚' => 0x82,
                'ƒ' => 0x83,
                '„' => 0x84,
                '…' => 0x85,
                '†' => 0x86,
                '‡' => 0x87,
                'ˆ' => 0x88,
                '‰' => 0x89,
                'Š' => 0x8A,
                '‹' => 0x8B,
                'Œ' => 0x8C,
                'Ž' => 0x8E,
                '‘' => 0x91,
                '’' => 0x92,
                '“' => 0x93,
                '”' => 0x94,
                '•' => 0x95,
                '–' => 0x96,
                '—' => 0x97,
                '˜' => 0x98,
                '™' => 0x99,
                'š' => 0x9A,
                '›' => 0x9B,
                'œ' => 0x9C,
                'ž' => 0x9E,
                'Ÿ' => 0x9F,
                _ => return None,
            };
            Some(b)
        }
    }
}

/// Scancode du pavé numérique pour un chiffre décimal.
fn numpad(digit: u8) -> Scancode {
    const PAD: [Scancode; 10] = [0x52, 0x4F, 0x50, 0x51, 0x4B, 0x4C, 0x4D, 0x47, 0x48, 0x49];
    PAD[usize::from(digit)]
}

fn alt_code_sequence(ch: char) -> Option<Vec<Stroke>> {
    let code = windows_1252(ch)?;
    // « 0 » puis le code décimal : Windows l'interprète en ANSI (Windows-1252).
    let taps = [0, code / 100, code / 10 % 10, code % 10]
        .map(numpad)
        .to_vec();
    Some(vec![Stroke::Hold { held: SC_ALT, taps }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const FR: GuestLayout = GuestLayout::WindowsFrench;

    fn chord(ch: char) -> Vec<Vec<Scancode>> {
        char_sequence(FR, ch)
            .unwrap_or_else(|| panic!("{ch:?} inconnu"))
            .into_iter()
            .map(|s| match s {
                Stroke::Chord(k) => k,
                other => panic!("{ch:?} : {other:?}"),
            })
            .collect()
    }

    #[test]
    fn ascii_imprimable_complet() {
        for c in (0x20u8..=0x7E).map(char::from) {
            assert!(char_sequence(FR, c).is_some(), "{c:?}");
        }
    }

    #[test]
    fn cas_cibles() {
        assert_eq!(chord('@'), vec![vec![0xB8, 0x0B]]);
        assert_eq!(chord('a'), vec![vec![0x10]]);
        assert_eq!(chord('A'), vec![vec![0x2A, 0x10]]);
        assert_eq!(chord('ê'), vec![vec![0x1A], vec![0x12]]);
        assert_eq!(chord('<'), vec![vec![0x56]]);
        assert_eq!(chord('>'), vec![vec![0x2A, 0x56]]);
        assert_eq!(chord('€'), vec![vec![0xB8, 0x12]]);
    }

    #[test]
    fn rangee_du_haut() {
        let sans: Vec<char> = "&é\"'(-è_çà)=".chars().collect();
        let maj: Vec<char> = "1234567890°+".chars().collect();
        for (i, (a, b)) in sans.iter().zip(&maj).enumerate() {
            let sc = 0x02 + i as u32;
            assert_eq!(chord(*a), vec![vec![sc]], "{a}");
            assert_eq!(chord(*b), vec![vec![SC_SHIFT, sc]], "{b}");
        }
        // AltGr : 2=~ (morte) 3=# 4={ 5=[ 6=| 7=` (morte) 8=\ 0=@ °=] +=}
        assert_eq!(chord('#'), vec![vec![0xB8, 0x04]]);
        assert_eq!(chord('{'), vec![vec![0xB8, 0x05]]);
        assert_eq!(chord('['), vec![vec![0xB8, 0x06]]);
        assert_eq!(chord('|'), vec![vec![0xB8, 0x07]]);
        assert_eq!(chord('\\'), vec![vec![0xB8, 0x09]]);
        assert_eq!(chord(']'), vec![vec![0xB8, 0x0C]]);
        assert_eq!(chord('}'), vec![vec![0xB8, 0x0D]]);
    }

    #[test]
    fn touches_mortes_seules() {
        assert_eq!(chord('~'), vec![vec![0xB8, 0x03], vec![0x39]]);
        assert_eq!(chord('`'), vec![vec![0xB8, 0x08], vec![0x39]]);
        assert_eq!(chord('^'), vec![vec![0x1A], vec![0x39]]);
        assert_eq!(chord('¨'), vec![vec![0x2A, 0x1A], vec![0x39]]);
    }

    #[test]
    fn ponctuation_et_symboles() {
        assert_eq!(chord('²'), vec![vec![0x29]]);
        assert_eq!(chord('$'), vec![vec![0x1B]]);
        assert_eq!(chord('£'), vec![vec![0x2A, 0x1B]]);
        assert_eq!(chord('¤'), vec![vec![0xB8, 0x1B]]);
        assert_eq!(chord('ù'), vec![vec![0x28]]);
        assert_eq!(chord('%'), vec![vec![0x2A, 0x28]]);
        assert_eq!(chord('*'), vec![vec![0x2B]]);
        assert_eq!(chord('µ'), vec![vec![0x2A, 0x2B]]);
        assert_eq!(chord(','), vec![vec![0x32]]);
        assert_eq!(chord('?'), vec![vec![0x2A, 0x32]]);
        assert_eq!(chord(';'), vec![vec![0x33]]);
        assert_eq!(chord('.'), vec![vec![0x2A, 0x33]]);
        assert_eq!(chord(':'), vec![vec![0x34]]);
        assert_eq!(chord('/'), vec![vec![0x2A, 0x34]]);
        assert_eq!(chord('!'), vec![vec![0x35]]);
        assert_eq!(chord('§'), vec![vec![0x2A, 0x35]]);
        assert_eq!(chord(' '), vec![vec![0x39]]);
    }

    #[test]
    fn lettres_azerty() {
        assert_eq!(chord('q'), vec![vec![0x1E]]);
        assert_eq!(chord('w'), vec![vec![0x2C]]);
        assert_eq!(chord('z'), vec![vec![0x11]]);
        assert_eq!(chord('m'), vec![vec![0x27]]);
        assert_eq!(chord('M'), vec![vec![0x2A, 0x27]]);
    }

    #[test]
    fn accents_composes() {
        assert_eq!(chord('â'), vec![vec![0x1A], vec![0x10]]);
        assert_eq!(chord('Î'), vec![vec![0x1A], vec![0x2A, 0x17]]);
        assert_eq!(chord('ö'), vec![vec![0x2A, 0x1A], vec![0x18]]);
        assert_eq!(chord('ÿ'), vec![vec![0x2A, 0x1A], vec![0x15]]);
        assert_eq!(chord('ñ'), vec![vec![0xB8, 0x03], vec![0x31]]);
        assert_eq!(chord('Ã'), vec![vec![0xB8, 0x03], vec![0x2A, 0x10]]);
        assert_eq!(chord('ì'), vec![vec![0xB8, 0x08], vec![0x17]]);
        assert_eq!(chord('È'), vec![vec![0xB8, 0x08], vec![0x2A, 0x12]]);
        // Directs : pas de composition.
        assert_eq!(chord('é'), vec![vec![0x03]]);
        assert_eq!(chord('à'), vec![vec![0x0B]]);
        assert_eq!(chord('ù'), vec![vec![0x28]]);
    }

    #[test]
    fn repli_alt_pave_numerique() {
        // É = 201 : Alt + 0 2 0 1
        let s = char_sequence(FR, 'É').unwrap();
        assert_eq!(
            s,
            vec![Stroke::Hold {
                held: 0x38,
                taps: vec![0x52, 0x50, 0x52, 0x4F]
            }]
        );
        let ev = s[0].events();
        assert_eq!(ev.first(), Some(&(0x38, true)));
        assert_eq!(ev.last(), Some(&(0x38, false)));
        assert_eq!(ev.len(), 2 + 8);
        // … = 133 (0x85)
        assert!(matches!(
            char_sequence(FR, '…').unwrap()[0],
            Stroke::Hold { .. }
        ));
        // Hors Windows-1252 : inconnu.
        assert_eq!(char_sequence(FR, '≠'), None);
        assert_eq!(char_sequence(FR, '😀'), None);
        assert_eq!(char_sequence(FR, '\0'), None);
        assert_eq!(char_sequence(FR, '\u{7f}'), None);
    }

    #[test]
    fn evenements_accord() {
        let ev = Stroke::Chord(vec![0xB8, 0x0B]).events();
        assert_eq!(
            ev,
            vec![(0xB8, true), (0x0B, true), (0x0B, false), (0xB8, false)]
        );
    }

    #[test]
    fn rien_ne_reste_enfonce() {
        for c in (0x20u8..=0x7E)
            .map(char::from)
            .chain("éÉçÇàâÿ€…œ²°§µ£¤ñÃ".chars())
        {
            let mut down: HashMap<Scancode, i32> = HashMap::new();
            for s in char_sequence(FR, c).unwrap() {
                for (k, d) in s.events() {
                    *down.entry(k).or_default() += if d { 1 } else { -1 };
                }
            }
            assert!(down.values().all(|v| *v == 0), "{c:?}");
        }
    }

    #[test]
    fn combinaisons_uniques() {
        // Deux caractères directs distincts n'ont jamais la même combinaison.
        let mut seen: HashMap<Vec<Vec<Scancode>>, char> = HashMap::new();
        for &(_, a, b, c) in FR_KEYS {
            for ch in [a, b, c] {
                if ch == '\0' || (ch == ' ') {
                    continue;
                }
                let seq = chord(ch);
                if let Some(prev) = seen.insert(seq, ch) {
                    assert_eq!(prev, ch, "collision {prev:?} / {ch:?}");
                }
            }
        }
    }

    #[test]
    fn tous_les_composes_resolus() {
        for &(dead, bases, composed) in FR_COMPOSE {
            assert_eq!(bases.chars().count(), composed.chars().count());
            for c in composed.chars() {
                let s = chord(c);
                // Soit directe (1 frappe), soit morte + base.
                assert!(s.len() <= 2, "{c:?}");
                if s.len() == 2 {
                    assert_eq!(s[0], french_key(dead).unwrap(), "{c:?}");
                }
            }
        }
    }
}
