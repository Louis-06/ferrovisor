import Foundation

/// Logique pure de la synchronisation Mac → Windows du presse-papiers : décide quoi envoyer
/// d'après le compteur `NSPasteboard.changeCount`, sans renvoyer ce que Windows a écrit.
public struct ClipboardSyncState: Sendable {
    private var lastSeen: Int
    private var ownWrite: Int?

    /// `initialChangeCount` : le contenu déjà présent au démarrage n'est pas envoyé.
    public init(initialChangeCount: Int) {
        lastSeen = initialChangeCount
    }

    /// À appeler à chaque sondage. Renvoie le texte à envoyer à Windows, s'il y en a un.
    public mutating func localChange(changeCount: Int, text: String?) -> String? {
        guard changeCount != lastSeen else { return nil }
        lastSeen = changeCount
        if ownWrite == changeCount {
            ownWrite = nil
            return nil
        }
        ownWrite = nil
        guard let text, !text.isEmpty else { return nil }
        return text
    }

    /// À appeler après avoir écrit le texte venu de Windows, avec le nouveau `changeCount`.
    public mutating func recordOwnWrite(changeCount: Int) {
        ownWrite = changeCount
    }
}

/// Reçoit les rappels UniFFI (fil d'arrière-plan) et les passe à des fermetures.
private final class Forwarder: AgentListener, @unchecked Sendable {
    let connected: @Sendable (AgentInfo) -> Void
    let clipboard: @Sendable (String) -> Void
    let disconnected: @Sendable () -> Void
    let resolution: @Sendable (Bool, UInt32, UInt32, String) -> Void

    init(
        connected: @escaping @Sendable (AgentInfo) -> Void,
        clipboard: @escaping @Sendable (String) -> Void,
        disconnected: @escaping @Sendable () -> Void,
        resolution: @escaping @Sendable (Bool, UInt32, UInt32, String) -> Void
    ) {
        self.connected = connected
        self.clipboard = clipboard
        self.disconnected = disconnected
        self.resolution = resolution
    }

    func onConnected(info: AgentInfo) { connected(info) }
    func onClipboard(text: String) { clipboard(text) }
    func onDisconnected() { disconnected() }
    func onResolutionResult(ok: Bool, width: UInt32, height: UInt32, message: String) {
        resolution(ok, width, height, message)
    }
}

/// Lien avec l'agent d'une VM (enveloppe de `AgentSession`). Les fermetures sont appelées depuis
/// un fil d'arrière-plan.
public final class AgentClient: Sendable {
    private let session: AgentSession
    // Garde le rappel en vie aussi longtemps que le lien.
    private let forwarder: any AgentListener

    public init(
        vmName: String,
        onConnected: @escaping @Sendable (AgentInfo) -> Void,
        onClipboard: @escaping @Sendable (String) -> Void,
        onDisconnected: @escaping @Sendable () -> Void,
        onResolution: @escaping @Sendable (Bool, UInt32, UInt32, String) -> Void = { _, _, _, _ in }
    ) throws {
        let f = Forwarder(
            connected: onConnected, clipboard: onClipboard,
            disconnected: onDisconnected, resolution: onResolution)
        forwarder = f
        session = try AgentSession.open(vmName: vmName, listener: f)
    }

    public var info: AgentInfo? { session.agentInfo() }

    public func setClipboard(_ text: String) throws { try session.setClipboard(text: text) }
    public func shutdown(reboot: Bool) throws { try session.shutdown(reboot: reboot) }
    public func requestResolution(width: UInt32, height: UInt32) throws {
        try session.requestResolution(width: width, height: height)
    }

    public func close() { session.close() }
}
