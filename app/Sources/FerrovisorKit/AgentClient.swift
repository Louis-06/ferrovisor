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
    let scale: @Sendable (Bool, UInt32) -> Void
    let mount: @Sendable (Bool, String, String) -> Void
    let drop: @Sendable (String, Bool, UInt32, String) -> Void

    init(
        connected: @escaping @Sendable (AgentInfo) -> Void,
        clipboard: @escaping @Sendable (String) -> Void,
        disconnected: @escaping @Sendable () -> Void,
        resolution: @escaping @Sendable (Bool, UInt32, UInt32, String) -> Void,
        scale: @escaping @Sendable (Bool, UInt32) -> Void,
        mount: @escaping @Sendable (Bool, String, String) -> Void,
        drop: @escaping @Sendable (String, Bool, UInt32, String) -> Void
    ) {
        self.connected = connected
        self.clipboard = clipboard
        self.disconnected = disconnected
        self.resolution = resolution
        self.scale = scale
        self.mount = mount
        self.drop = drop
    }

    func onConnected(info: AgentInfo) { connected(info) }
    func onClipboard(text: String) { clipboard(text) }
    func onDisconnected() { disconnected() }
    func onResolutionResult(ok: Bool, width: UInt32, height: UInt32, message: String) {
        resolution(ok, width, height, message)
    }
    func onScaleResult(ok: Bool, percent: UInt32) { scale(ok, percent) }
    func onMountResult(ok: Bool, letter: String, message: String) { mount(ok, letter, message) }
    func onDropResult(id: String, ok: Bool, effect: UInt32, message: String) {
        drop(id, ok, effect, message)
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
        onResolution: @escaping @Sendable (Bool, UInt32, UInt32, String) -> Void = { _, _, _, _ in },
        onScale: @escaping @Sendable (Bool, UInt32) -> Void = { _, _ in },
        onMount: @escaping @Sendable (Bool, String, String) -> Void = { _, _, _ in },
        onDrop: @escaping @Sendable (String, Bool, UInt32, String) -> Void = { _, _, _, _ in }
    ) throws {
        let f = Forwarder(
            connected: onConnected, clipboard: onClipboard,
            disconnected: onDisconnected, resolution: onResolution, scale: onScale, mount: onMount,
            drop: onDrop)
        forwarder = f
        session = try AgentSession.open(vmName: vmName, listener: f)
    }

    public var info: AgentInfo? { session.agentInfo() }

    public func setClipboard(_ text: String) throws { try session.setClipboard(text: text) }
    public func shutdown(reboot: Bool) throws { try session.shutdown(reboot: reboot) }
    public func requestResolution(width: UInt32, height: UInt32) throws {
        try session.requestResolution(width: width, height: height)
    }

    /// Mise à l'échelle de l'affichage de Windows (100, 125, … 200 %).
    public func setDisplayScale(percent: Int) throws {
        try session.setDisplayScale(percent: UInt32(clamping: percent))
    }

    /// Demande le montage du dossier partagé configuré ; `false` si rien à monter (aucun dossier,
    /// ou VM lancée sans la redirection SMB : redémarrage nécessaire).
    @discardableResult
    public func mountShare() throws -> Bool { try session.mountShare() }

    /// Demande le démontage du lecteur (« Z »).
    public func unmountShare(letter: String) throws { try session.unmountShare(letter: letter) }

    /// Pourquoi un glisser-déposer est impossible (`nil` : possible) : agent absent, Samba absent,
    /// VM à redémarrer.
    public func dropUnavailableReason() -> String? { session.dropUnavailableReason() }

    /// Clone les fichiers dans le partage de transfert (bloquant : hors du fil principal) et
    /// renvoie le ticket à annoncer à l'agent avec `dropFiles`.
    public func prepareDrop(urls: [URL]) throws -> DropTicket {
        try session.prepareDrop(fileUrls: urls.map(DropFlow.rustURL))
    }

    /// Demande à l'agent de déposer les éléments du ticket au point `(x, y)` de l'écran Windows
    /// (pixels). Le résultat arrive par `onDrop`.
    public func dropFiles(_ ticket: DropTicket, x: Int, y: Int) throws {
        try session.dropFiles(
            id: ticket.id, x: Int32(clamping: x), y: Int32(clamping: y), paths: ticket.uncPaths)
    }

    /// Met l'agent à jour si l'empreinte annoncée dans son `Hello` diffère de l'exécutable
    /// embarqué (au plus une tentative par exécutable et par connexion au relais). Bloquant
    /// (quelques secondes) : hors du fil principal.
    public func updateAgentIfNeeded() throws -> AgentUpdateOutcome {
        try session.updateAgentIfNeeded()
    }

    public func close() { session.close() }
}
