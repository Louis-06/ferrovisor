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

    /// Comme `localChange(changeCount:text:)`, avec les fichiers du presse-papiers : des fichiers
    /// copiés dans le Finder l'emportent sur leur nom (que le Finder place aussi en texte).
    public mutating func localChange(changeCount: Int, text: String?, files: [URL]) -> LocalClipboard? {
        guard changeCount != lastSeen else { return nil }
        lastSeen = changeCount
        if ownWrite == changeCount {
            ownWrite = nil
            return nil
        }
        ownWrite = nil
        if !files.isEmpty { return .files(files) }
        guard let text, !text.isEmpty else { return nil }
        return .text(text)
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
    let events: AgentFileEvents

    init(
        connected: @escaping @Sendable (AgentInfo) -> Void,
        clipboard: @escaping @Sendable (String) -> Void,
        disconnected: @escaping @Sendable () -> Void,
        resolution: @escaping @Sendable (Bool, UInt32, UInt32, String) -> Void,
        scale: @escaping @Sendable (Bool, UInt32) -> Void,
        mount: @escaping @Sendable (Bool, String, String) -> Void,
        drop: @escaping @Sendable (String, Bool, UInt32, String) -> Void,
        events: AgentFileEvents
    ) {
        self.events = events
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
    func onClipboardFiles(seq: UInt64, items: [FileEntry], totalSize: UInt64, replay: Bool) {
        events.clipboardFiles(seq, items, totalSize, replay)
    }
    func onExportProgress(id: String, doneBytes: UInt64, totalBytes: UInt64) {
        events.exportProgress(id, doneBytes, totalBytes)
    }
    func onExportResult(id: String, ok: Bool, message: String, items: [String]) {
        events.exportResult(id, ExportOutcome(ok: ok, message: message, items: items))
    }
    func onDragFiles(seq: UInt64, items: [FileEntry], totalSize: UInt64) {
        events.dragFiles(seq, items, totalSize)
    }
    func onClipboardPutResult(id: String, ok: Bool, message: String) {
        events.clipboardPut(id, ok, message)
    }
    func onWindowsUpdate(seq: UInt64, windows: [WinInfo]) { events.windowsUpdate(seq, windows) }
    func onWindowIcon(id: UInt64, png: Data) { events.windowIcon(id, png) }
    func onAppIcon(appId: String, exePath: String, png: Data) { events.appIcon(appId, exePath, png) }
    func onCoherenceResult(ok: Bool, enabled: Bool, message: String) {
        events.coherenceResult(ok, enabled, message)
    }
}

/// Rappels des fichiers de Windows vers le Mac (presse-papiers, export, glisser), appelés depuis
/// un fil d'arrière-plan.
public struct AgentFileEvents: Sendable {
    public var clipboardFiles: @Sendable (UInt64, [FileEntry], UInt64, Bool) -> Void = { _, _, _, _ in }
    public var exportProgress: @Sendable (String, UInt64, UInt64) -> Void = { _, _, _ in }
    public var exportResult: @Sendable (String, ExportOutcome) -> Void = { _, _ in }
    public var dragFiles: @Sendable (UInt64, [FileEntry], UInt64) -> Void = { _, _, _ in }
    public var clipboardPut: @Sendable (String, Bool, String) -> Void = { _, _, _ in }
    /// Mode Cohérence : liste des fenêtres, icône PNG d'une fenêtre, réponse de l'agent.
    public var windowsUpdate: @Sendable (UInt64, [WinInfo]) -> Void = { _, _ in }
    public var windowIcon: @Sendable (UInt64, Data) -> Void = { _, _ in }
    /// Icône PNG d'une application Windows (phase 6b) : `appId`, `exePath`, PNG.
    public var appIcon: @Sendable (String, String, Data) -> Void = { _, _, _ in }
    public var coherenceResult: @Sendable (Bool, Bool, String) -> Void = { _, _, _ in }

    public init() {}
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
        onDrop: @escaping @Sendable (String, Bool, UInt32, String) -> Void = { _, _, _, _ in },
        fileEvents: AgentFileEvents = AgentFileEvents()
    ) throws {
        let f = Forwarder(
            connected: onConnected, clipboard: onClipboard,
            disconnected: onDisconnected, resolution: onResolution, scale: onScale, mount: onMount,
            drop: onDrop, events: fileEvents)
        forwarder = f
        session = try AgentSession.open(vmName: vmName, listener: f)
    }

    public var info: AgentInfo? { session.agentInfo() }

    /// Distribution, noyau, nom d'hôte et cartes réseau (agent Linux ; `nil` pour Windows).
    /// Bloquant (3 s au plus) : hors du fil principal.
    public func guestDetails() throws -> GuestDetails? { try session.guestDetails() }

    /// Le paquet du pilote 3D (viogpu3d) est-il embarqué dans l'app ?
    public func gpuDriverPackageAvailable() -> Bool { session.gpuDriverPackageAvailable() }

    /// Les trois opérations sont bloquantes (jusqu'à plusieurs minutes) : à appeler hors du fil
    /// principal.
    public func gpuDriverStatus() throws -> GpuDriverInfo { try session.gpuDriverStatus() }
    public func installGpuDriver(testsigning: Bool) throws -> GpuDriverInfo {
        try session.installGpuDriver(testsigning: testsigning)
    }
    public func uninstallGpuDriver(testsigning: Bool) throws -> GpuDriverInfo {
        try session.uninstallGpuDriver(testsigning: testsigning)
    }

    /// Mène l'opération 3D armée dans la configuration (installation puis vérification du pilote,
    /// ou désinstallation) : logique dans le cœur Rust. Bloquant (jusqu'à ~10 min) : hors du fil
    /// principal.
    public func runGpu3dTask() throws -> Gpu3dRunResult { try session.runGpu3dTask() }

    public func setClipboard(_ text: String) throws { try session.setClipboard(text: text) }
    /// Réglage « Partager le presse-papiers » transmis à l'assistant de session Linux (étape 16d),
    /// qui cesse alors de lire et d'écrire le presse-papiers de l'invité.
    public func setClipboardSharing(_ enabled: Bool) throws { try session.setClipboardSharing(enabled: enabled) }
    /// Active la Cohérence (ou la renouvelle : à renvoyer toutes les 2 s). Voir `CoherenceFlow`.
    public func setCoherence(
        enabled: Bool, workArea: WinRect?, leaseMs: UInt32, restore: PixelSize?
    ) throws {
        let area = workArea.map {
            PixelRect(x: Int32($0.x), y: Int32($0.y), width: UInt32($0.width), height: UInt32($0.height))
        }
        try session.setCoherence(
            enabled: enabled, workArea: area, leaseMs: leaseMs,
            restoreWidth: UInt32(restore?.width ?? 0), restoreHeight: UInt32(restore?.height ?? 0))
    }
    public func windowActivate(_ id: UInt64) throws { try session.windowActivate(id: id) }
    public func windowClose(_ id: UInt64) throws { try session.windowClose(id: id) }
    public func windowMinimize(_ id: UInt64) throws { try session.windowMinimize(id: id) }
    public func windowRestore(_ id: UInt64) throws { try session.windowRestore(id: id) }
    public func listWindows() throws { try session.listWindows() }
    public func startMenu() throws { try session.startMenu() }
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

    // MARK: Fichiers de Windows vers le Mac (phase 4b)

    /// Pourquoi l'export de fichiers de Windows est impossible (`nil` : possible).
    public func exportUnavailableReason() -> String? { session.exportUnavailableReason() }

    /// Demande la copie des fichiers du presse-papiers de Windows (`seq` annoncé) dans la boîte
    /// d'envoi ; renvoie l'identifiant de l'export.
    public func exportClipboardFiles(seq: UInt64) throws -> String {
        try session.exportClipboardFiles(seq: seq)
    }

    /// Idem pour le glisser Windows → Mac en cours ou terminé (`seq` annoncé).
    public func exportDragFiles(seq: UInt64) throws -> String { try session.exportDragFiles(seq: seq) }

    public func exportCancel(id: String) throws { try session.exportCancel(id: id) }

    /// Linux vers Mac : copie des fichiers ou dossiers `paths` (chemins absolus dans l'invité) dans
    /// la boîte d'envoi ; renvoie l'identifiant de l'export (fin : `exportResult`).
    public func fetchFiles(paths: [String]) throws -> String { try session.fetchFiles(paths: paths) }

    /// Livre les éléments `names` d'un export terminé dans `folder` (noms uniques, jamais
    /// d'écrasement) ; renvoie les chemins créés. Bloquant : hors du fil principal.
    public func deliverExport(id: String, names: [String], into folder: URL) throws -> [String] {
        try session.deliverExport(id: id, names: names, destDir: folder.path)
    }

    /// URL (sur le Mac) d'un élément d'un export terminé.
    public func exportItemURL(id: String, name: String) throws -> URL {
        URL(fileURLWithPath: try session.exportItemPath(id: id, name: name))
    }

    /// Livre l'élément `name` d'un export à l'emplacement exact `destination` (déplacement).
    public func deliverExportItem(id: String, name: String, to destination: URL) throws {
        try session.deliverExportItem(id: id, name: name, destPath: destination.path)
    }

    /// Supprime un export de la boîte d'envoi.
    public func discardExport(id: String) { try? session.discardExport(id: id) }

    /// Glisser Windows → Mac : pose la cible de l'agent en `(x, y)` (pixels de l'écran Windows).
    public func dragProbe(seq: UInt64, x: Int, y: Int) throws {
        try session.dragProbe(seq: seq, x: Int32(clamping: x), y: Int32(clamping: y))
    }

    /// Fin de la session de glisser côté Mac.
    public func dragFinish(seq: UInt64, dropped: Bool) throws {
        try session.dragFinish(seq: seq, dropped: dropped)
    }

    /// Copier-coller Mac → Windows : clone les fichiers dans le partage de transfert (bloquant :
    /// hors du fil principal) et les place dans le presse-papiers de Windows.
    @discardableResult
    public func putClipboardFiles(urls: [URL]) throws -> String {
        try session.putClipboardFiles(fileUrls: urls.map(DropFlow.rustURL))
    }

    /// Met l'agent à jour si l'empreinte annoncée dans son `Hello` diffère de l'exécutable
    /// embarqué (au plus une tentative par exécutable et par connexion au relais). Bloquant
    /// (quelques secondes) : hors du fil principal.
    public func updateAgentIfNeeded() throws -> AgentUpdateOutcome {
        try session.updateAgentIfNeeded()
    }

    public func close() { session.close() }
}
