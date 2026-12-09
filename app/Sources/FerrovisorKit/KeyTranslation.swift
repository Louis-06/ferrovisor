import Foundation

/// Décision prise pour une frappe en mode « Traduire les caractères ».
public enum KeyAction: Equatable, Sendable {
    /// Envoyer la position physique de la touche (comme le mode « Positions physiques »).
    case positional
    /// Touche morte en attente (`characters` vide) : ne rien envoyer, attendre la suivante.
    case waitDead
    /// La touche ne produit aucun caractère (combinaison sans sortie) : ne rien envoyer.
    case noOutput
    /// Envoyer ces caractères tels que macOS les a produits (après Maj/Option et touches mortes).
    case characters(String)
}

/// Règles de décision du mode « Traduire » (sans dépendre d'AppKit).
public enum KeyTranslation {
    /// Touches non imprimables, toujours positionnelles : Retour, Tab, Retour arrière, Échap,
    /// Suppr, Aide, Début/Fin, PgPréc/PgSuiv, flèches, Entrée du pavé, Clear (Verr. num.),
    /// F1–F20.
    static let positionalKeys: Set<UInt16> = [
        0x24, 0x4C, 0x30, 0x33, 0x35, 0x47, 0x72, 0x73, 0x74, 0x75, 0x77, 0x79,
        0x7B, 0x7C, 0x7D, 0x7E,
        0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F,
        0x69, 0x6B, 0x71, 0x6A, 0x40, 0x4F, 0x50, 0x5A,
    ]

    /// Touche à envoyer par position physique quels que soient les caractères : touches non
    /// imprimables, ou ⌘/Ctrl enfoncés (raccourcis).
    public static func isPositional(keyCode: UInt16, flags: ModifierSet) -> Bool {
        positionalKeys.contains(keyCode) || flags.contains(.command) || flags.contains(.control)
    }

    /// - Parameters:
    ///   - keyCode: `NSEvent.keyCode`.
    ///   - characters: `NSEvent.characters` (après modificateurs et touches mortes).
    ///   - flags: modificateurs enfoncés.
    public static func decide(keyCode: UInt16, characters: String?, flags: ModifierSet)
        -> KeyAction
    {
        if positionalKeys.contains(keyCode) { return .positional }
        // ⌘ et Ctrl : raccourcis, la position physique fait foi.
        if flags.contains(.command) || flags.contains(.control) { return .positional }
        guard let characters, !characters.isEmpty else { return .waitDead }
        // Caractères de contrôle ou touches spéciales AppKit (zone privée U+F700…) : positionnel.
        for s in characters.unicodeScalars {
            if s.value < 0x20 || (0x7F...0x9F).contains(s.value) || (0xE000...0xF8FF).contains(s.value) {
                return .positional
            }
        }
        return .characters(characters)
    }
}
