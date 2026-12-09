import Foundation

/// Modificateurs « logiques » présents dans `NSEvent.modifierFlags` (sans dépendre d'AppKit).
public struct ModifierSet: OptionSet, Sendable {
    public let rawValue: Int
    public init(rawValue: Int) { self.rawValue = rawValue }
    public static let shift = ModifierSet(rawValue: 1 << 0)
    public static let control = ModifierSet(rawValue: 1 << 1)
    public static let option = ModifierSet(rawValue: 1 << 2)
    public static let command = ModifierSet(rawValue: 1 << 3)
}

/// Événement de touche à envoyer à l'invité (code macOS `kVK_*`).
public struct KeyEvent: Equatable, Sendable {
    public let code: UInt16
    public let down: Bool
    public init(code: UInt16, down: Bool) {
        self.code = code
        self.down = down
    }
}

/// Réconciliation entre les modificateurs réellement enfoncés (drapeaux d'un `NSEvent`) et ceux
/// que l'invité croit enfoncés : un `flagsChanged` peut manquer (Maj tenue avant la prise du
/// focus, frappes synthétiques).
public enum ModifierSync {
    /// (modificateur, variante gauche, variante droite)
    static let table: [(ModifierSet, UInt16, UInt16)] = [
        (.shift, 0x38, 0x3C),
        (.control, 0x3B, 0x3E),
        (.option, 0x3A, 0x3D),
        (.command, 0x37, 0x36),
    ]

    /// Événements à envoyer avant la touche : relâchements d'abord (modificateur enfoncé côté
    /// invité mais absent des drapeaux), puis appuis de la variante gauche (drapeau présent
    /// sans aucune touche de ce modificateur enfoncée côté invité).
    public static func reconcile(flags: ModifierSet, pressed: Set<UInt16>) -> [KeyEvent] {
        var releases: [KeyEvent] = []
        var presses: [KeyEvent] = []
        for (mod, left, right) in table {
            let held = [left, right].filter { pressed.contains($0) }
            if flags.contains(mod) {
                if held.isEmpty { presses.append(KeyEvent(code: left, down: true)) }
            } else {
                releases += held.map { KeyEvent(code: $0, down: false) }
            }
        }
        return releases + presses
    }
}
