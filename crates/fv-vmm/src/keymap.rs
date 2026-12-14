//! Correspondances de touches vers les codes `KEY_*` de Linux (ceux de virtio-input) :
//! scancodes XT du message QEMU Extended Key Event (ce qu'envoie l'app), keysyms X11 du
//! KeyEvent RFB classique (clients tiers) et noms de touches QMP (`send-key`).

/// Scancode XT (jeu 1) au format RFB (`0xE0 xx` -> `0x80 | xx`) vers un code Linux.
pub fn xt_to_evdev(xt: u32) -> Option<u16> {
    let code = (xt & 0x7f) as u16;
    if xt & 0x80 != 0 {
        // Touches étendues (préfixe E0).
        return Some(match code {
            0x1c => 96,  // Entrée du pavé
            0x1d => 97,  // Ctrl droite
            0x35 => 98,  // / du pavé
            0x37 => 99,  // Impr. écran
            0x38 => 100, // Alt Gr
            0x47 => 102, // Origine
            0x48 => 103, // Haut
            0x49 => 104, // Page précédente
            0x4b => 105, // Gauche
            0x4d => 106, // Droite
            0x4f => 107, // Fin
            0x50 => 108, // Bas
            0x51 => 109, // Page suivante
            0x52 => 110, // Inser
            0x53 => 111, // Suppr
            0x5b => 125, // Windows gauche
            0x5c => 126, // Windows droite
            0x5d => 127, // Menu contextuel
            _ => return None,
        });
    }
    match xt {
        1..=0x58 => Some(xt as u16),
        0x59 => Some(117), // = du pavé
        0x73 => Some(89),  // JIS « ro »
        0x7d => Some(124), // JIS yen
        0x7e => Some(121), // virgule du pavé
        _ => None,
    }
}

/// Touche de la disposition US pour un caractère ASCII (les caractères décalés donnent la touche
/// de base : le client envoie Maj séparément).
fn ascii_key(c: u8) -> Option<u16> {
    let lower = c.to_ascii_lowercase();
    let row = |keys: &[u8], first: u16, ch: u8| {
        keys.iter().position(|k| *k == ch).map(|i| first + i as u16)
    };
    match lower {
        b'1'..=b'9' => Some(2 + u16::from(lower - b'1')),
        b'0' => Some(11),
        b'a'..=b'z' => row(b"qwertyuiop", 16, lower)
            .or_else(|| row(b"asdfghjkl", 30, lower))
            .or_else(|| row(b"zxcvbnm", 44, lower)),
        b'-' | b'_' => Some(12),
        b'=' | b'+' => Some(13),
        b'[' | b'{' => Some(26),
        b']' | b'}' => Some(27),
        b';' | b':' => Some(39),
        b'\'' | b'"' => Some(40),
        b'`' | b'~' => Some(41),
        b'\\' | b'|' => Some(43),
        b',' | b'<' => Some(51),
        b'.' | b'>' => Some(52),
        b'/' | b'?' => Some(53),
        b' ' => Some(57),
        b'!' => Some(2),
        b'@' => Some(3),
        b'#' => Some(4),
        b'$' => Some(5),
        b'%' => Some(6),
        b'^' => Some(7),
        b'&' => Some(8),
        b'*' => Some(9),
        b'(' => Some(10),
        b')' => Some(11),
        _ => None,
    }
}

/// Keysym X11 (KeyEvent RFB classique) vers un code Linux, disposition US.
pub fn keysym_to_evdev(keysym: u32) -> Option<u16> {
    match keysym {
        0x20..=0x7e => ascii_key(keysym as u8),
        0xff08 => Some(14),                                     // BackSpace
        0xff09 => Some(15),                                     // Tab
        0xff0d => Some(28),                                     // Return
        0xff8d => Some(96),                                     // KP_Enter
        0xff13 => Some(119),                                    // Pause
        0xff14 => Some(70),                                     // Scroll_Lock
        0xff15 => Some(99),                                     // Sys_Req
        0xff1b => Some(1),                                      // Escape
        0xff50 => Some(102),                                    // Home
        0xff51 => Some(105),                                    // Left
        0xff52 => Some(103),                                    // Up
        0xff53 => Some(106),                                    // Right
        0xff54 => Some(108),                                    // Down
        0xff55 => Some(104),                                    // Page_Up
        0xff56 => Some(109),                                    // Page_Down
        0xff57 => Some(107),                                    // End
        0xff61 => Some(99),                                     // Print
        0xff63 => Some(110),                                    // Insert
        0xff67 => Some(127),                                    // Menu
        0xff7f => Some(69),                                     // Num_Lock
        0xffbe..=0xffc7 => Some(59 + (keysym - 0xffbe) as u16), // F1..F10
        0xffc8 => Some(87),                                     // F11
        0xffc9 => Some(88),                                     // F12
        0xffe1 => Some(42),                                     // Shift_L
        0xffe2 => Some(54),                                     // Shift_R
        0xffe3 => Some(29),                                     // Control_L
        0xffe4 => Some(97),                                     // Control_R
        0xffe5 => Some(58),                                     // Caps_Lock
        0xffe9 | 0xffe7 => Some(56),                            // Alt_L, Meta_L
        0xffea | 0xffe8 => Some(100),                           // Alt_R, Meta_R
        0xffeb => Some(125),                                    // Super_L
        0xffec => Some(126),                                    // Super_R
        0xffff => Some(111),                                    // Delete
        _ => None,
    }
}

/// Noms de touches de QMP (`QKeyCode`) vers un code Linux.
pub fn qcode_to_evdev(name: &str) -> Option<u16> {
    const NAMED: &[(&str, u16)] = &[
        ("esc", 1),
        ("minus", 12),
        ("equal", 13),
        ("backspace", 14),
        ("tab", 15),
        ("bracket_left", 26),
        ("bracket_right", 27),
        ("ret", 28),
        ("ctrl", 29),
        ("ctrl_l", 29),
        ("semicolon", 39),
        ("apostrophe", 40),
        ("grave_accent", 41),
        ("shift", 42),
        ("shift_l", 42),
        ("backslash", 43),
        ("comma", 51),
        ("dot", 52),
        ("slash", 53),
        ("shift_r", 54),
        ("asterisk", 55),
        ("alt", 56),
        ("alt_l", 56),
        ("spc", 57),
        ("caps_lock", 58),
        ("num_lock", 69),
        ("scroll_lock", 70),
        ("kp_7", 71),
        ("kp_8", 72),
        ("kp_9", 73),
        ("kp_subtract", 74),
        ("kp_4", 75),
        ("kp_5", 76),
        ("kp_6", 77),
        ("kp_add", 78),
        ("kp_1", 79),
        ("kp_2", 80),
        ("kp_3", 81),
        ("kp_0", 82),
        ("kp_decimal", 83),
        ("less", 86),
        ("f11", 87),
        ("f12", 88),
        ("kp_enter", 96),
        ("ctrl_r", 97),
        ("kp_divide", 98),
        ("sysrq", 99),
        ("print", 99),
        ("alt_r", 100),
        ("home", 102),
        ("up", 103),
        ("pgup", 104),
        ("left", 105),
        ("right", 106),
        ("end", 107),
        ("down", 108),
        ("pgdn", 109),
        ("insert", 110),
        ("delete", 111),
        ("pause", 119),
        ("meta_l", 125),
        ("meta_r", 126),
        ("menu", 127),
    ];
    if let Some((_, k)) = NAMED.iter().find(|(n, _)| *n == name) {
        return Some(*k);
    }
    let b = name.as_bytes();
    match b {
        [c @ (b'a'..=b'z' | b'0'..=b'9')] => ascii_key(*c),
        [b'f', rest @ ..] => {
            let n: u16 = std::str::from_utf8(rest).ok()?.parse().ok()?;
            match n {
                1..=10 => Some(58 + n),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scancodes_xt() {
        assert_eq!(xt_to_evdev(0x1e), Some(30), "A");
        assert_eq!(xt_to_evdev(0x39), Some(57), "espace");
        assert_eq!(xt_to_evdev(0x56), Some(86), "touche <>");
        assert_eq!(xt_to_evdev(0x58), Some(88), "F12");
        assert_eq!(
            xt_to_evdev(0x80 | 0x5b),
            Some(125),
            "Windows gauche (E0 5B)"
        );
        assert_eq!(xt_to_evdev(0x80 | 0x48), Some(103), "flèche haut");
        assert_eq!(xt_to_evdev(0x80 | 0x38), Some(100), "Alt Gr");
        assert_eq!(xt_to_evdev(0x80 | 0x1d), Some(97), "Ctrl droite");
        assert_eq!(xt_to_evdev(0x80 | 0x1c), Some(96));
        assert_eq!(xt_to_evdev(0), None);
        assert_eq!(xt_to_evdev(0x80 | 0x01), None);
        assert_eq!(xt_to_evdev(0x7f), None);
    }

    #[test]
    fn toutes_les_touches_xt_de_l_app_sont_annoncees_par_le_clavier() {
        // Chaque code produit doit appartenir au bitmap annoncé par le clavier virtuel.
        let announced = crate::dev::virtio_input::keyboard_keys();
        for xt in (1u32..0x80).chain((1u32..0x80).map(|x| x | 0x80)) {
            if let Some(k) = xt_to_evdev(xt) {
                assert!(announced.contains(&k), "XT {xt:#x} -> {k} non annoncé");
            }
        }
        for sym in 0x20u32..0x7f {
            if let Some(k) = keysym_to_evdev(sym) {
                assert!(announced.contains(&k), "keysym {sym:#x} -> {k}");
            }
        }
    }

    #[test]
    fn keysyms() {
        assert_eq!(keysym_to_evdev(u32::from(b'a')), Some(30));
        assert_eq!(keysym_to_evdev(u32::from(b'A')), Some(30));
        assert_eq!(keysym_to_evdev(u32::from(b'z')), Some(44));
        assert_eq!(keysym_to_evdev(u32::from(b'p')), Some(25));
        assert_eq!(keysym_to_evdev(u32::from(b'm')), Some(50));
        assert_eq!(keysym_to_evdev(u32::from(b'0')), Some(11));
        assert_eq!(keysym_to_evdev(u32::from(b'!')), Some(2));
        assert_eq!(keysym_to_evdev(u32::from(b' ')), Some(57));
        assert_eq!(keysym_to_evdev(0xff0d), Some(28));
        assert_eq!(keysym_to_evdev(0xffbe), Some(59), "F1");
        assert_eq!(keysym_to_evdev(0xffc9), Some(88), "F12");
        assert_eq!(keysym_to_evdev(0xffe3), Some(29));
        assert_eq!(keysym_to_evdev(0xffeb), Some(125));
        assert_eq!(keysym_to_evdev(0x1234), None);
    }

    #[test]
    fn noms_qmp() {
        assert_eq!(qcode_to_evdev("ctrl"), Some(29));
        assert_eq!(qcode_to_evdev("alt"), Some(56));
        assert_eq!(qcode_to_evdev("delete"), Some(111));
        assert_eq!(qcode_to_evdev("ret"), Some(28));
        assert_eq!(qcode_to_evdev("meta_l"), Some(125));
        assert_eq!(qcode_to_evdev("a"), Some(30));
        assert_eq!(qcode_to_evdev("9"), Some(10));
        assert_eq!(qcode_to_evdev("f1"), Some(59));
        assert_eq!(qcode_to_evdev("f10"), Some(68));
        assert_eq!(qcode_to_evdev("f12"), Some(88));
        assert_eq!(qcode_to_evdev("f13"), None);
        assert_eq!(qcode_to_evdev("inconnue"), None);
    }
}
