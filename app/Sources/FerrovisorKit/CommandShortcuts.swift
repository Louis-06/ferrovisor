import Foundation

/// Un geste à envoyer à l'invité par le clavier.
public enum GuestKeyAction: Equatable, Sendable {
    /// Touche (code macOS `kVK_*`) enfoncée ou relâchée.
    case key(UInt16, down: Bool)
    /// Caractère tapé selon la disposition de l'invité (appui et relâchement).
    case char(Character)
}

/// Raccourcis ⌘ du Mac traduits en Ctrl pour Windows (comme Parallels) : ⌘C, ⌘V, ⌘X, ⌘A, ⌘Z, ⌘S,
/// ⌘F, ⌘W, ⌘T, ⌘N, ⌘P… deviennent Ctrl+C, Ctrl+V… dans l'invité, au lieu de Win+C (Copilot), Win+A
/// (réglages rapides)…
///
/// Règles :
/// - seules les combinaisons ⌘ + une lettre, avec ou sans Maj, sont traduites ; ⌘ avec Ctrl ou
///   Option (⌃⌘C, ⌥⌘S…) et ⌘ + autre chose que des lettres (Espace, Tab, chiffres, flèches) gardent
///   leur rôle : touche Windows + la touche ;
/// - ⌘Q, ⌘H et ⌘M restent au Mac (quitter, masquer, réduire : une frappe distraite ne doit pas
///   quitter l'app ni cacher la VM) ;
/// - la lettre est celle que **produit la touche sur le Mac** (`charactersIgnoringModifiers`), pas sa
///   position : sur un clavier AZERTY, la touche « A » a le code 0x0C (position du Q). Côté invité on
///   tape la même lettre sous la disposition de l'invité (`.char`), donc Ctrl+A reste Ctrl+A ;
///   en mode « positions physiques » on envoie la position de la touche avec Ctrl ;
/// - ⌘ seule (appui puis relâchement sans autre touche) reste la touche Windows (menu Démarrer) :
///   l'appui sur ⌘ n'est donc transmis qu'à la première autre touche non traduite.
public enum CommandShortcuts {
    /// Touches Ctrl et Maj gauches (codes macOS).
    static let leftControl: UInt16 = 0x3B
    static let leftShift: UInt16 = 0x38
    public static let commandKeys: [UInt16] = [0x37, 0x36]
    public static let guestModifiers: [UInt16] = [0x37, 0x36, 0x38, 0x3C, 0x3A, 0x3D]

    /// Lettres traduites (toutes sauf H, M et Q, gardées par le Mac).
    static let letters: Set<Character> = Set("abcdefgijklnoprstuvwxyz")

    /// Position ANSI (QWERTY) des lettres : repli quand la disposition du Mac ne donne pas de lettre
    /// latine (clavier cyrillique, grec…) : macOS y garde les raccourcis ⌘ sur les positions latines.
    static let ansiLetters: [UInt16: Character] = [
        0x00: "a", 0x0B: "b", 0x08: "c", 0x02: "d", 0x0E: "e", 0x03: "f", 0x05: "g", 0x22: "i",
        0x26: "j", 0x28: "k", 0x25: "l", 0x2D: "n", 0x1F: "o", 0x23: "p", 0x0F: "r", 0x01: "s",
        0x11: "t", 0x20: "u", 0x09: "v", 0x0D: "w", 0x07: "x", 0x10: "y", 0x06: "z",
    ]

    /// Lettre de la combinaison, ou `nil` si elle n'est pas traduite.
    public static func controlLetter(
        characters: String?, keyCode: UInt16, flags: ModifierSet
    ) -> Character? {
        guard flags.contains(.command), !flags.contains(.control), !flags.contains(.option) else {
            return nil
        }
        if let characters, characters.count == 1, let c = characters.lowercased().first,
            c.isASCII, c.isLetter
        {
            return letters.contains(c) ? c : nil
        }
        // Pas de lettre latine : on se rabat sur la position de la touche.
        guard let c = ansiLetters[keyCode] else { return nil }
        return letters.contains(c) ? c : nil
    }

    /// Gestes à envoyer pour Ctrl+lettre (Maj conservée), en partant de l'état de l'invité :
    /// les touches ⌘/Maj/Option qu'il croit enfoncées sont d'abord relâchées (sinon Win+Ctrl+C).
    /// `keyCode` : position de la touche, utilisée en mode « positions physiques » (`char == nil`).
    public static func controlSequence(
        letter: Character?, keyCode: UInt16, shift: Bool, guestPressed: Set<UInt16>
    ) -> [GuestKeyAction] {
        var out: [GuestKeyAction] = []
        for k in guestModifiers where guestPressed.contains(k) {
            out.append(.key(k, down: false))
        }
        out.append(.key(leftControl, down: true))
        if shift { out.append(.key(leftShift, down: true)) }
        if let letter {
            out.append(.char(letter))
        } else {
            out.append(.key(keyCode, down: true))
            out.append(.key(keyCode, down: false))
        }
        if shift { out.append(.key(leftShift, down: false)) }
        out.append(.key(leftControl, down: false))
        return out
    }

    /// Changement de l'état d'une touche ⌘ du Mac quand les raccourcis sont traduits.
    /// `pending` : ⌘ enfoncée sur le Mac mais pas encore transmise à l'invité.
    public static func commandChange(
        code: UInt16, down: Bool, pending: UInt16?, guestPressed: Set<UInt16>
    ) -> (actions: [GuestKeyAction], pending: UInt16?) {
        if down { return ([], code) }
        if pending == code {
            // ⌘ seule : un appui bref de la touche Windows (menu Démarrer).
            return ([.key(code, down: true), .key(code, down: false)], nil)
        }
        if guestPressed.contains(code) { return ([.key(code, down: false)], nil) }
        return ([], pending == code ? nil : pending)
    }
}
