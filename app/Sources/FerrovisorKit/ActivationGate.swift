import Foundation

/// Synchronisation Mac → Windows de l'activation (phase 6b) : quand faut-il envoyer
/// `window_activate` parce qu'une NSWindow est devenue clé ?
///
/// Cas délicat : on active une fenêtre **réduite** (clic sur l'icône du Dock). Windows la restaure,
/// mais sa NSWindow n'existe pas encore ; Ferrovisor s'active alors et AppKit rend clé la dernière
/// NSWindow existante, celle d'une autre application. Si cette clé était renvoyée à Windows, la
/// fenêtre restaurée repasserait derrière. Tant qu'une activation est **en attente** (au plus
/// `maxWait`), aucune clé n'est donc renvoyée à Windows ; quand la NSWindow attendue apparaît, on
/// la met devant et clé.
///
/// Le temps (secondes) est fourni par l'appelant : tout est testable.
public struct ActivationGate: Equatable, Sendable {
    /// Durée maximale d'attente de la NSWindow d'une fenêtre restaurée.
    public static let maxWait = 2.0
    /// Silence après un changement de clé que l'on provoque soi-même (fermeture de la fenêtre
    /// clé : AppKit choisit seul la suivante, ce qui ne doit pas être renvoyé à Windows).
    public static let quietAfterProgrammatic = 0.5

    public struct Pending: Equatable, Sendable {
        public var window: UInt64
        public var key: String
        public var deadline: Double
    }

    public enum Resolution: Equatable, Sendable {
        /// La NSWindow attendue existe : mettre l'application devant, fenêtre clé.
        case ready(window: UInt64, key: String)
        /// Délai dépassé : on abandonne (plus de blocage).
        case expired(window: UInt64)
        /// La fenêtre a disparu de Windows.
        case gone(window: UInt64)
    }

    public private(set) var pending: Pending?
    private var quietUntil = -Double.infinity

    public init() {}

    /// Une activation vers `window` (de l'application `key`) attend sa NSWindow.
    public mutating func begin(window: UInt64, key: String, now: Double) {
        pending = Pending(window: window, key: key, deadline: now + Self.maxWait)
    }

    public mutating func cancel() { pending = nil }

    /// Changement de clé provoqué par Ferrovisor lui-même (fermeture d'une fenêtre clé…).
    public mutating func noteProgrammaticChange(now: Double) {
        quietUntil = now + Self.quietAfterProgrammatic
    }

    /// À appeler à chaque liste de fenêtres et à chaque battement. `windowReady` : la NSWindow
    /// attendue existe ; `windowKnown` : Windows connaît encore la fenêtre.
    public mutating func resolve(now: Double, windowReady: Bool, windowKnown: Bool) -> Resolution? {
        guard let p = pending else { return nil }
        if windowReady {
            pending = nil
            return .ready(window: p.window, key: p.key)
        }
        if !windowKnown {
            pending = nil
            return .gone(window: p.window)
        }
        if now >= p.deadline {
            pending = nil
            return .expired(window: p.window)
        }
        return nil
    }

    /// Faut-il envoyer `window_activate` pour la NSWindow `id` devenue clé ? Non pendant une
    /// attente d'activation (la fenêtre attendue est déjà activée côté Windows), ni juste
    /// après un changement de clé provoqué par nous.
    public func shouldForwardKey(window id: UInt64, now: Double) -> Bool {
        if let p = pending, now < p.deadline { return false }
        return now >= quietUntil
    }
}
