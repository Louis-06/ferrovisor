//! Correspondance « code de touche macOS (kVK_*) → scancode PC XT (set 1) » au format RFB.
//!
//! Format : scancode d'un octet (< 0x7f) tel quel ; scancode étendu `0xE0 xx` → `0x80 | xx`.
//! C'est la valeur du champ `keycode` du message QEMU Extended Key Event : le clavier est donc
//! indépendant de la disposition (l'invité applique sa propre disposition, AZERTY ici).

/// Touches ISO : sur un clavier ISO, macOS échange les codes de la touche en haut à gauche
/// (`@#` / `²`) et de la touche à côté de Maj gauche (`<>`).
pub const KVK_ISO_SECTION: u16 = 0x0A;
pub const KVK_ANSI_GRAVE: u16 = 0x32;

/// Scancode XT pour un code macOS, en supposant un clavier ANSI/JIS.
pub fn mac_keycode_to_xt(code: u16) -> Option<u32> {
    mac_keycode_to_xt_for(code, false)
}

/// Scancode XT pour un code macOS ; `iso` indique un clavier de type ISO
/// (`CGEventSourceKeyboardType` = 41) : le code 0x0A est alors la touche physique en haut à
/// gauche (XT 0x29) et 0x32 la touche `<>` à côté de Maj (XT 0x56).
pub fn mac_keycode_to_xt_for(code: u16, iso: bool) -> Option<u32> {
    if iso {
        match code {
            KVK_ISO_SECTION => return Some(0x29),
            KVK_ANSI_GRAVE => return Some(0x56),
            _ => {}
        }
    }
    let xt: u32 = match code {
        // Lettres (positions physiques)
        0x00 => 0x1E, // A
        0x01 => 0x1F, // S
        0x02 => 0x20, // D
        0x03 => 0x21, // F
        0x04 => 0x23, // H
        0x05 => 0x22, // G
        0x06 => 0x2C, // Z
        0x07 => 0x2D, // X
        0x08 => 0x2E, // C
        0x09 => 0x2F, // V
        0x0A => 0x56, // ISO_Section (clavier non déclaré ISO : touche « <> »)
        0x0B => 0x30, // B
        0x0C => 0x10, // Q
        0x0D => 0x11, // W
        0x0E => 0x12, // E
        0x0F => 0x13, // R
        0x10 => 0x15, // Y
        0x11 => 0x14, // T
        0x12 => 0x02, // 1
        0x13 => 0x03, // 2
        0x14 => 0x04, // 3
        0x15 => 0x05, // 4
        0x16 => 0x07, // 6
        0x17 => 0x06, // 5
        0x18 => 0x0D, // =
        0x19 => 0x0A, // 9
        0x1A => 0x08, // 7
        0x1B => 0x0C, // -
        0x1C => 0x09, // 8
        0x1D => 0x0B, // 0
        0x1E => 0x1B, // ]
        0x1F => 0x18, // O
        0x20 => 0x16, // U
        0x21 => 0x1A, // [
        0x22 => 0x17, // I
        0x23 => 0x19, // P
        0x24 => 0x1C, // Retour
        0x25 => 0x26, // L
        0x26 => 0x24, // J
        0x27 => 0x28, // '
        0x28 => 0x25, // K
        0x29 => 0x27, // ;
        0x2A => 0x2B, // \
        0x2B => 0x33, // ,
        0x2C => 0x35, // /
        0x2D => 0x31, // N
        0x2E => 0x32, // M
        0x2F => 0x34, // .
        0x30 => 0x0F, // Tab
        0x31 => 0x39, // Espace
        0x32 => 0x29, // ` (ANSI : haut gauche)
        0x33 => 0x0E, // Retour arrière
        0x35 => 0x01, // Échap
        // Modificateurs
        0x36 => 0xDC, // Cmd droite -> Windows droite (E0 5C)
        0x37 => 0xDB, // Cmd gauche -> Windows gauche (E0 5B)
        0x38 => 0x2A, // Maj gauche
        0x39 => 0x3A, // Verr. maj.
        0x3A => 0x38, // Option gauche -> Alt
        0x3B => 0x1D, // Ctrl gauche
        0x3C => 0x36, // Maj droite
        0x3D => 0xB8, // Option droite -> Alt Gr (E0 38)
        0x3E => 0x9D, // Ctrl droite (E0 1D)
        // Pavé numérique
        0x41 => 0x53, // .
        0x43 => 0x37, // *
        0x45 => 0x4E, // +
        0x47 => 0x45, // Clear -> Verr. num.
        0x4B => 0xB5, // / (E0 35)
        0x4C => 0x9C, // Entrée pavé (E0 1C)
        0x4E => 0x4A, // -
        0x51 => 0x59, // =
        0x52 => 0x52, // 0
        0x53 => 0x4F, // 1
        0x54 => 0x50, // 2
        0x55 => 0x51, // 3
        0x56 => 0x4B, // 4
        0x57 => 0x4C, // 5
        0x58 => 0x4D, // 6
        0x59 => 0x47, // 7
        0x5B => 0x48, // 8
        0x5C => 0x49, // 9
        // JIS
        0x5D => 0x7D, // Yen
        0x5E => 0x73, // Underscore (ro)
        0x5F => 0x7E, // Virgule pavé
        // Touches de fonction
        0x7A => 0x3B, // F1
        0x78 => 0x3C, // F2
        0x63 => 0x3D, // F3
        0x76 => 0x3E, // F4
        0x60 => 0x3F, // F5
        0x61 => 0x40, // F6
        0x62 => 0x41, // F7
        0x64 => 0x42, // F8
        0x65 => 0x43, // F9
        0x6D => 0x44, // F10
        0x67 => 0x57, // F11
        0x6F => 0x58, // F12
        0x69 => 0x64, // F13
        0x6B => 0x65, // F14
        0x71 => 0x66, // F15
        0x6A => 0x67, // F16
        0x40 => 0x68, // F17
        0x4F => 0x69, // F18
        0x50 => 0x6A, // F19
        0x5A => 0x6B, // F20
        // Navigation (touches étendues E0 xx)
        0x72 => 0xD2, // Aide -> Inser
        0x73 => 0xC7, // Origine
        0x74 => 0xC9, // Page préc.
        0x75 => 0xD3, // Suppr
        0x77 => 0xCF, // Fin
        0x79 => 0xD1, // Page suiv.
        0x7B => 0xCB, // Gauche
        0x7C => 0xCD, // Droite
        0x7D => 0xD0, // Bas
        0x7E => 0xC8, // Haut
        _ => return None,
    };
    Some(xt)
}

/// Keysym X11 plausible pour un code macOS (indicatif : QEMU utilise le keycode quand
/// l'extension est active ; sert de repli sans l'extension, disposition US).
pub fn mac_keycode_to_keysym(code: u16) -> u32 {
    let ascii = |c: char| c as u32;
    match code {
        0x00 => ascii('a'),
        0x0B => ascii('b'),
        0x08 => ascii('c'),
        0x02 => ascii('d'),
        0x0E => ascii('e'),
        0x03 => ascii('f'),
        0x05 => ascii('g'),
        0x04 => ascii('h'),
        0x22 => ascii('i'),
        0x26 => ascii('j'),
        0x28 => ascii('k'),
        0x25 => ascii('l'),
        0x2E => ascii('m'),
        0x2D => ascii('n'),
        0x1F => ascii('o'),
        0x23 => ascii('p'),
        0x0C => ascii('q'),
        0x0F => ascii('r'),
        0x01 => ascii('s'),
        0x11 => ascii('t'),
        0x20 => ascii('u'),
        0x09 => ascii('v'),
        0x0D => ascii('w'),
        0x07 => ascii('x'),
        0x10 => ascii('y'),
        0x06 => ascii('z'),
        0x12 => ascii('1'),
        0x13 => ascii('2'),
        0x14 => ascii('3'),
        0x15 => ascii('4'),
        0x17 => ascii('5'),
        0x16 => ascii('6'),
        0x1A => ascii('7'),
        0x1C => ascii('8'),
        0x19 => ascii('9'),
        0x1D => ascii('0'),
        0x18 => ascii('='),
        0x1B => ascii('-'),
        0x1E => ascii(']'),
        0x21 => ascii('['),
        0x27 => ascii('\''),
        0x29 => ascii(';'),
        0x2A => ascii('\\'),
        0x2B => ascii(','),
        0x2C => ascii('/'),
        0x2F => ascii('.'),
        0x32 => ascii('`'),
        0x31 => 0x20,
        0x24 => 0xFF0D,
        0x30 => 0xFF09,
        0x33 => 0xFF08,
        0x35 => 0xFF1B,
        0x75 => 0xFFFF,
        0x72 => 0xFF63,
        0x73 => 0xFF50,
        0x77 => 0xFF57,
        0x74 => 0xFF55,
        0x79 => 0xFF56,
        0x7B => 0xFF51,
        0x7E => 0xFF52,
        0x7C => 0xFF53,
        0x7D => 0xFF54,
        0x38 => 0xFFE1,
        0x3C => 0xFFE2,
        0x3B => 0xFFE3,
        0x3E => 0xFFE4,
        0x3A => 0xFFE9,
        0x3D => 0xFFEA,
        0x37 => 0xFFEB,
        0x36 => 0xFFEC,
        0x39 => 0xFFE5,
        0x7A => 0xFFBE,
        0x78 => 0xFFBF,
        0x63 => 0xFFC0,
        0x76 => 0xFFC1,
        0x60 => 0xFFC2,
        0x61 => 0xFFC3,
        0x62 => 0xFFC4,
        0x64 => 0xFFC5,
        0x65 => 0xFFC6,
        0x6D => 0xFFC7,
        0x67 => 0xFFC8,
        0x6F => 0xFFC9,
        0x52..=0x5C => 0xFFB0 + keypad_digit(code),
        0x4C => 0xFF8D,
        0x45 => 0xFFAB,
        0x4E => 0xFFAD,
        0x43 => 0xFFAA,
        0x4B => 0xFFAF,
        0x41 => 0xFFAE,
        0x47 => 0xFF7F,
        _ => 0,
    }
}

fn keypad_digit(code: u16) -> u32 {
    match code {
        0x52 => 0,
        0x53 => 1,
        0x54 => 2,
        0x55 => 3,
        0x56 => 4,
        0x57 => 5,
        0x58 => 6,
        0x59 => 7,
        0x5B => 8,
        0x5C => 9,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn lettres_azerty_sont_des_positions_physiques() {
        // Positions QWERTY : la touche « Q » physique (kVK 0x0C) est XT 0x10 (A en AZERTY).
        assert_eq!(mac_keycode_to_xt(0x0C), Some(0x10));
        assert_eq!(mac_keycode_to_xt(0x00), Some(0x1E));
        assert_eq!(mac_keycode_to_xt(0x06), Some(0x2C));
        assert_eq!(mac_keycode_to_xt(0x2E), Some(0x32));
    }

    #[test]
    fn chiffres_et_ponctuation() {
        let digits = [
            (0x12, 0x02),
            (0x13, 0x03),
            (0x14, 0x04),
            (0x15, 0x05),
            (0x17, 0x06),
            (0x16, 0x07),
            (0x1A, 0x08),
            (0x1C, 0x09),
            (0x19, 0x0A),
            (0x1D, 0x0B),
        ];
        for (k, x) in digits {
            assert_eq!(mac_keycode_to_xt(k), Some(x), "{k:#x}");
        }
        assert_eq!(mac_keycode_to_xt(0x31), Some(0x39));
        assert_eq!(mac_keycode_to_xt(0x24), Some(0x1C));
        assert_eq!(mac_keycode_to_xt(0x33), Some(0x0E));
        assert_eq!(mac_keycode_to_xt(0x35), Some(0x01));
        assert_eq!(mac_keycode_to_xt(0x30), Some(0x0F));
    }

    #[test]
    fn touches_etendues() {
        assert_eq!(mac_keycode_to_xt(0x7E), Some(0xC8)); // haut E0 48
        assert_eq!(mac_keycode_to_xt(0x7D), Some(0xD0));
        assert_eq!(mac_keycode_to_xt(0x7B), Some(0xCB));
        assert_eq!(mac_keycode_to_xt(0x7C), Some(0xCD));
        assert_eq!(mac_keycode_to_xt(0x3E), Some(0x9D)); // Ctrl droit E0 1D
        assert_eq!(mac_keycode_to_xt(0x37), Some(0xDB)); // Windows gauche E0 5B
        assert_eq!(mac_keycode_to_xt(0x36), Some(0xDC));
        assert_eq!(mac_keycode_to_xt(0x3D), Some(0xB8)); // Alt Gr E0 38
        assert_eq!(mac_keycode_to_xt(0x75), Some(0xD3)); // Suppr E0 53
        assert_eq!(mac_keycode_to_xt(0x4C), Some(0x9C)); // Entrée pavé E0 1C
        assert_eq!(mac_keycode_to_xt(0x4B), Some(0xB5)); // / pavé E0 35
    }

    #[test]
    fn modificateurs_fonctions_pave() {
        assert_eq!(mac_keycode_to_xt(0x38), Some(0x2A));
        assert_eq!(mac_keycode_to_xt(0x3B), Some(0x1D));
        assert_eq!(mac_keycode_to_xt(0x3A), Some(0x38)); // Option -> Alt
        assert_eq!(mac_keycode_to_xt(0x39), Some(0x3A));
        let f = [0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D];
        for (i, k) in f.iter().enumerate() {
            assert_eq!(mac_keycode_to_xt(*k), Some(0x3B + i as u32), "F{}", i + 1);
        }
        assert_eq!(mac_keycode_to_xt(0x67), Some(0x57));
        assert_eq!(mac_keycode_to_xt(0x6F), Some(0x58));
        assert_eq!(mac_keycode_to_xt(0x52), Some(0x52)); // pavé 0
        assert_eq!(mac_keycode_to_xt(0x59), Some(0x47)); // pavé 7
        assert_eq!(mac_keycode_to_xt(0x5C), Some(0x49)); // pavé 9
    }

    #[test]
    fn touches_iso() {
        // Clavier non ISO : 0x32 est « ` » en haut à gauche.
        assert_eq!(mac_keycode_to_xt_for(0x32, false), Some(0x29));
        // Clavier ISO (français) : 0x0A est la touche en haut à gauche, 0x32 est « <> ».
        assert_eq!(mac_keycode_to_xt_for(0x0A, true), Some(0x29));
        assert_eq!(mac_keycode_to_xt_for(0x32, true), Some(0x56));
        // Les autres touches ne changent pas.
        assert_eq!(mac_keycode_to_xt_for(0x00, true), Some(0x1E));
    }

    #[test]
    fn table_coherente() {
        let mut seen = HashSet::new();
        let mut count = 0;
        for k in 0u16..0x80 {
            if let Some(x) = mac_keycode_to_xt(k) {
                count += 1;
                // Un seul octet de base : < 0x7f, ou étendu 0x80 | xx avec xx < 0x7f.
                assert!(x < 0xFF && (x & 0x7F) != 0x7F, "{k:#x} -> {x:#x}");
                // 0x0A (ISO) double volontairement 0x56 avec 0x32 selon le type de clavier ;
                // hors ISO, 0x0A et un autre code ne partagent pas de scancode.
                assert!(seen.insert(x), "scancode en double {x:#x} (touche {k:#x})");
            }
        }
        assert!(count > 100, "{count}");
        assert_eq!(mac_keycode_to_xt(0x34), None);
        assert_eq!(mac_keycode_to_xt(0x3F), None); // Fn
        assert_eq!(mac_keycode_to_xt(0x1234), None);
    }

    #[test]
    fn keysyms_indicatifs() {
        assert_eq!(mac_keycode_to_keysym(0x00), 'a' as u32);
        assert_eq!(mac_keycode_to_keysym(0x24), 0xFF0D);
        assert_eq!(mac_keycode_to_keysym(0x52), 0xFFB0);
        assert_eq!(mac_keycode_to_keysym(0x5C), 0xFFB9);
        assert_eq!(mac_keycode_to_keysym(0x34), 0);
    }
}
