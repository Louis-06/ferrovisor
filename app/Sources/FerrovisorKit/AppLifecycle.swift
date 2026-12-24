import AppKit

/// Quand jeter l'export d'un glisser Windows → Mac : le délai de grâce ne court que lorsque
/// l'export ET toutes les livraisons (promesses de fichiers) sont terminés.
public struct DeliveryTracker: Sendable {
    private var active = 0
    private var quietSince: Date?

    public init() {}

    public mutating func begin() {
        active += 1
        quietSince = nil
    }

    public mutating func end() {
        active -= 1
        quietSince = nil
    }

    /// À sonder régulièrement : `true` après `grace` secondes sans rien en cours.
    public mutating func shouldDiscard(exportRunning: Bool, now: Date, grace: TimeInterval) -> Bool {
        if active > 0 || exportRunning {
            quietSince = nil
            return false
        }
        let since = quietSince ?? now
        quietSince = since
        return now.timeIntervalSince(since) >= grace
    }
}

/// Marque des éléments paresseux que l'app pose sur le presse-papiers du Mac, commune à toutes les
/// VM : les lire reviendrait à demander l'export à la VM d'origine.
public enum LazyClipboard {
    public static let type = NSPasteboard.PasteboardType("org.ferrovisor.lazy-files")

    public static func mark(_ item: NSPasteboardItem) {
        item.setData(Data(), forType: type)
    }

    /// Ne lit que la liste des types : aucune donnée n'est demandée.
    public static func isMarked(_ pasteboard: NSPasteboard) -> Bool {
        pasteboard.types?.contains(type) ?? false
    }
}

/// Une seule alerte d'erreur à la fois ; un message déjà affiché ou en attente n'est pas répété.
public struct AlertQueue: Sendable {
    private var current: String?
    private var waiting: [String] = []

    public init() {}

    /// Renvoie le message à afficher tout de suite, s'il y en a un.
    public mutating func push(_ message: String) -> String? {
        guard current != nil else {
            current = message
            return message
        }
        if message != current, !waiting.contains(message) {
            waiting.append(message)
            if waiting.count > 3 { waiting.removeFirst() }
        }
        return nil
    }

    /// L'alerte affichée est fermée : renvoie la suivante.
    public mutating func dismissed() -> String? {
        current = waiting.isEmpty ? nil : waiting.removeFirst()
        return current
    }
}

public enum PollPolicy {
    /// Intervalle de relecture de la liste des VM : espacé quand rien ne tourne et que personne
    /// ne regarde.
    public static func listInterval(idle: Bool, hidden: Bool) -> TimeInterval {
        idle && hidden ? 15 : 2
    }
}

/// Suspend les sondages d'une vue dont la fenêtre n'est pas visible.
@MainActor
public final class VisibilityGate {
    public private(set) var visible = true
    private var waiters: [UUID: CheckedContinuation<Void, Never>] = [:]

    public init() {}

    public func set(_ visible: Bool) {
        self.visible = visible
        guard visible else { return }
        let all = waiters.values
        waiters = [:]
        for w in all { w.resume() }
    }

    /// Rend la main tout de suite si la fenêtre est visible (ou la tâche annulée).
    public func waitUntilVisible() async {
        guard !visible else { return }
        let id = UUID()
        await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                if visible || Task.isCancelled {
                    continuation.resume()
                } else {
                    waiters[id] = continuation
                }
            }
        } onCancel: {
            Task { @MainActor in self.waiters.removeValue(forKey: id)?.resume() }
        }
    }
}
