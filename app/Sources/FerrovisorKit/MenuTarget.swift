import Foundation

/// VM visée par une commande de menu (Cohérence, Machine, instantanés…).
///
/// Cause du défaut « Présentation › Cohérence ne fait rien » (phase 11) : le menu ne connaissait la
/// VM de la fenêtre Écran que par `@FocusedValue` / `focusedSceneValue`, que SwiftUI renseigne à
/// partir du *répondeur actif* de la fenêtre. Quand le clavier est rendu au Mac (Ctrl + Option :
/// `makeFirstResponder(nil)`), plus aucune vue de la fenêtre n'a le focus : la valeur disparaît, la
/// commande retombait sur la sélection de la liste (souvent vide ou une autre VM) et, comme le
/// bouton était désactivé ou son message d'erreur affiché dans l'autre fenêtre, rien ne se passait
/// à l'écran. Le raccourci ⌃⌘C marchait parce qu'il n'était essayé que clavier capturé, donc avec
/// la valeur présente. Ici la VM vient d'abord de la fenêtre **clé** (qui ne change pas quand le
/// clavier est rendu), puis de la valeur focalisée.
public enum MenuTarget {
    /// Ordre : valeur focalisée, fenêtre Écran clé, VM en Cohérence, sélection de la liste.
    public static func resolve(
        focused: String?, keyDisplay: String?, coherenceActive: String?, selection: String?
    ) -> String? {
        focused ?? keyDisplay ?? coherenceActive ?? selection
    }
}

/// Suit les fenêtres Écran et laquelle est la fenêtre clé (donc la VM « en cours » pour les menus).
/// Les fenêtres sont désignées par un entier opaque (identité de la `NSWindow`).
public struct DisplayKeyTracker: Equatable, Sendable {
    private var vmByWindow: [Int: String] = [:]
    private var key: Int?

    public init() {}

    /// VM de la fenêtre Écran clé ; `nil` si la fenêtre clé est une autre fenêtre (liste, alerte…).
    public var keyVM: String? { key.flatMap { vmByWindow[$0] } }

    /// VM d'une fenêtre donnée, si c'est une fenêtre Écran.
    public func vm(forWindow window: Int?) -> String? { window.flatMap { vmByWindow[$0] } }

    public mutating func register(window: Int, vm: String, isKey: Bool) {
        vmByWindow[window] = vm
        if isKey { key = window }
    }

    public mutating func becameKey(window: Int) { key = window }

    /// La fenêtre perd la clé. Une autre fenêtre devient clé juste après (`becameKey`), mais
    /// l'ordre des notifications n'est pas garanti : on ne touche qu'à la fenêtre concernée.
    public mutating func resignedKey(window: Int) {
        if key == window { key = nil }
    }

    public mutating func unregister(window: Int) {
        vmByWindow.removeValue(forKey: window)
        if key == window { key = nil }
    }
}
