import AppKit
import FerrovisorKit
import Observation

/// Résultat du montage du dossier partagé, tel que signalé par l'agent.
struct MountStatus: Equatable {
    let ok: Bool
    let letter: String
    let message: String
}

/// Lien avec l'agent d'une VM en marche et synchronisation du presse-papiers (thread principal).
@MainActor @Observable
final class AgentModel {
    let name: String
    /// Identité de l'agent s'il est connecté.
    var info: AgentInfo?
    /// Détails de l'invité Linux (distribution, noyau, cartes réseau), lus à la connexion.
    private(set) var details: GuestDetails?
    /// Erreur à montrer à l'utilisateur (posée par le modèle de l'app).
    @ObservationIgnored private let report: @MainActor (String) -> Void
    /// Nombre de refus de l'agent à une demande de résolution (lu par le contrôleur d'affichage).
    private(set) var resolutionFailures = 0
    /// Dernière mise à l'échelle de Windows demandée à l'agent par l'hôte (en %), si connue.
    private(set) var desiredScale: Int?

    /// Dernier résultat de montage du dossier partagé signalé par l'agent.
    /// Par lecteur (Windows) ou par nom (Linux).
    private(set) var mounts: [String: MountStatus] = [:]

    /// Trace de la dernière vérification de version de l'agent (mise à jour automatique).
    private(set) var updateNote: String?

    /// Glisser-déposers en attente de l'accusé de l'agent, par identifiant de dépôt.
    @ObservationIgnored private var pendingDrops: [String: CheckedContinuation<DropOutcome, Never>] = [:]
    @ObservationIgnored private var client: AgentClient?
    @ObservationIgnored private var poller: Task<Void, Never>?
    @ObservationIgnored private var detailsPoller: Task<Void, Never>?
    @ObservationIgnored private let sync: ClipboardSyncState
    @ObservationIgnored private var clipboardEnabled: Bool
    @ObservationIgnored private var sentScale: Int?
    /// Exports de fichiers de Windows en cours (presse-papiers, glisser).
    @ObservationIgnored private let exports = ExportRegistry()
    @ObservationIgnored private var clipboardExport: FileExportCoordinator?
    @ObservationIgnored private var clipboardProviders: [ClipboardFileProvider] = []
    @ObservationIgnored private var lastPolled = -1
    @ObservationIgnored private var ownFilesChange: Int?
    /// Dernier échec signalé : la même raison n'est pas répétée à chaque copie.
    @ObservationIgnored private var clipboardFailure: String?
    @ObservationIgnored private var dragSeq: UInt64 = 0
    /// Réponse de l'agent à une sonde de glisser (posée par la vue d'affichage).
    @ObservationIgnored var onDragFiles: ((UInt64, [FileEntry], UInt64) -> Void)?

    /// Mode Cohérence : rappels posés par le contrôleur (thread principal).
    @ObservationIgnored var onWindowsUpdate: ((UInt64, [WinInfo]) -> Void)?
    @ObservationIgnored var onWindowIcon: ((UInt64, Data) -> Void)?
    @ObservationIgnored var onAppIcon: ((String, String, Data) -> Void)?
    @ObservationIgnored var onCoherenceResult: ((Bool, Bool, String) -> Void)?

    init(name: String, clipboardEnabled: Bool, report: @escaping @MainActor (String) -> Void) {
        self.name = name
        self.report = report
        self.clipboardEnabled = clipboardEnabled
        sync = ClipboardSyncState(initialChangeCount: Int64(NSPasteboard.general.changeCount))
        open()
    }

    var isConnected: Bool { info != nil }
    var isLinux: Bool { info?.os == "linux" }

    /// Le client de l'agent, pour les opérations longues sur le pilote 3D (`nil` : non connecté).
    var gpuClient: AgentClient? { isConnected ? client : nil }

    var statusText: String {
        guard let i = info else { return String(localized: "non connecté") }
        let base = String(localized: "connecté (version \(i.agentVersion), \(i.os == "linux" ? "Linux" : "Windows") \(i.osVersion))")
        guard let note = updateNote else { return base }
        return "\(base) — \(note)"
    }

    func setClipboardEnabled(_ enabled: Bool) {
        clipboardEnabled = enabled
        sendClipboardSharing()
    }

    /// Linux : l'assistant de session applique lui-même le réglage (il lit le presse-papiers de
    /// l'invité) ; renvoyé à chaque (re)connexion et à chaque changement du réglage.
    private func sendClipboardSharing() {
        guard info?.os == "linux", let client else { return }
        try? client.setClipboardSharing(clipboardEnabled)
    }

    private func open() {
        do {
            client = try AgentClient(
                vmName: name,
                onConnected: { [weak self] i in
                    Task { @MainActor in
                        self?.info = i
                        // L'agent vient de (re)démarrer : réappliquer l'échelle voulue.
                        self?.sentScale = nil
                        self?.sendScaleIfNeeded()
                        self?.checkAgentUpdate()
                        self?.sendClipboardSharing()
                        self?.loadDetails(for: i)
                    }
                },
                onClipboard: { [weak self] text in
                    Task { @MainActor in self?.receive(text) }
                },
                onDisconnected: { [weak self] in
                    Task { @MainActor in
                        self?.info = nil
                        self?.detailsPoller?.cancel()
                        self?.details = nil
                        self?.sentScale = nil
                        self?.mounts = [:]
                        self?.failPendingDrops(String(localized: "l'agent s'est déconnecté"))
                        self?.exports.failAll(String(localized: "l'agent s'est déconnecté"))
                    }
                },
                onResolution: { [weak self] ok, _, _, _ in
                    if !ok { Task { @MainActor in self?.resolutionFailures += 1 } }
                },
                onScale: { ok, _ in
                    if !ok {
                        FileHandle.standardError.write(Data("[affichage] échelle refusée\n".utf8))
                    }
                },
                onMount: { [weak self] ok, letter, message in
                    Task { @MainActor in
                        self?.mounts[letter] = MountStatus(ok: ok, letter: letter, message: message)
                    }
                },
                onDrop: { [weak self] id, ok, effect, message in
                    Task { @MainActor in
                        self?.finishDrop(
                            id,
                            DropOutcome.from(
                                ok: ok, effect: effect, message: message,
                                linux: self?.isLinux ?? false))
                    }
                },
                fileEvents: fileEvents())
        } catch {
            report(message(for: error))
            return
        }
        poller = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(500))
                self?.pollPasteboard()
            }
        }
    }

    private func fileEvents() -> AgentFileEvents {
        var e = AgentFileEvents()
        let registry = exports
        e.exportProgress = { id, d, t in registry.progress(id: id, done: d, total: t) }
        e.exportResult = { id, outcome in registry.complete(id: id, outcome) }
        e.clipboardFiles = { [weak self] seq, items, total, replay in
            Task { @MainActor in self?.receiveFiles(seq, items, total, replay: replay) }
        }
        e.clipboardPut = { [weak self] _, ok, message in
            Task { @MainActor in self?.clipboardResult(ok ? nil : message) }
        }
        e.dragFiles = { [weak self] seq, items, total in
            Task { @MainActor in self?.onDragFiles?(seq, items, total) }
        }
        e.windowsUpdate = { [weak self] seq, windows in
            Task { @MainActor in self?.onWindowsUpdate?(seq, windows) }
        }
        e.windowIcon = { [weak self] id, png in
            Task { @MainActor in self?.onWindowIcon?(id, png) }
        }
        e.appIcon = { [weak self] appId, exePath, png in
            Task { @MainActor in self?.onAppIcon?(appId, exePath, png) }
        }
        e.coherenceResult = { [weak self] ok, enabled, message in
            Task { @MainActor in self?.onCoherenceResult?(ok, enabled, message) }
        }
        return e
    }

    // MARK: Mode Cohérence

    /// Envoie une commande de Cohérence à l'agent ; `false` si l'agent n'est pas joignable.
    @discardableResult
    private func coherenceCommand(_ body: (AgentClient) throws -> Void) -> Bool {
        guard isConnected, let client else { return false }
        do {
            try body(client)
            return true
        } catch {
            report(message(for: error))
            return false
        }
    }

    @discardableResult
    func setCoherence(enabled: Bool, workArea: PixelRect?, restore: PixelSize?) -> Bool {
        coherenceCommand {
            try $0.setCoherence(
                enabled: enabled, workArea: workArea, leaseMs: coherenceLeaseMs(),
                restore: restore)
        }
    }
    func windowActivate(_ id: UInt64) { coherenceCommand { try $0.windowActivate(id) } }
    func windowClose(_ id: UInt64) { coherenceCommand { try $0.windowClose(id) } }
    func windowMinimize(_ id: UInt64) { coherenceCommand { try $0.windowMinimize(id) } }
    func windowRestore(_ id: UInt64) { coherenceCommand { try $0.windowRestore(id) } }
    func listWindows() { coherenceCommand { try $0.listWindows() } }
    func startMenu() { coherenceCommand { try $0.startMenu() } }

    /// Windows → Mac : annonce des fichiers copiés dans Windows. Éléments paresseux sur le
    /// presse-papiers du Mac ; copie anticipée en arrière-plan si le volume est modeste.
    private func receiveFiles(_ seq: UInt64, _ items: [FileEntry], _ total: UInt64, replay: Bool) {
        guard clipboardEnabled, !replay, let client, !items.isEmpty else { return }
        if let reason = client.exportUnavailableReason() { return clipboardResult(reason) }
        clipboardResult(nil)
        clipboardExport?.cancelAndDiscard()
        let coordinator = FileExportCoordinator(
            client: client, registry: exports, source: .clipboard(seq), items: items)
        clipboardExport = coordinator
        clipboardProviders = items.indices.map { ClipboardFileProvider(index: $0, coordinator: coordinator) }
        let pbItems = clipboardProviders.map { provider -> NSPasteboardItem in
            let item = NSPasteboardItem()
            item.setDataProvider(provider, forTypes: [.fileURL])
            LazyClipboard.mark(item)
            return item
        }
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.writeObjects(pbItems)
        sync.recordOwnWrite(changeCount: Int64(pb.changeCount))
        ownFilesChange = pb.changeCount
        if transferShouldPrecopy(totalSize: total) {
            Task.detached { coordinator.start() }
        }
    }

    /// Glisser Windows → Mac : prépare l'export des fichiers annoncés par `drag_files`.
    func dragCoordinator(seq: UInt64, items: [FileEntry]) -> FileExportCoordinator? {
        guard let client else { return nil }
        return FileExportCoordinator(client: client, registry: exports, source: .drag(seq), items: items)
    }

    func nextDragSeq() -> UInt64 {
        dragSeq += 1
        return dragSeq
    }

    func dragProbe(seq: UInt64, x: Int, y: Int) -> Bool {
        guard isConnected, client?.exportUnavailableReason() == nil else { return false }
        return (try? client?.dragProbe(seq: seq, x: x, y: y)) != nil
    }

    func pointerAt(screen: Int, x: Int, y: Int, size: (width: Int, height: Int)) -> Bool {
        isConnected && client?.pointerAt(screen: screen, x: x, y: y, size: size) == true
    }

    func dragFinish(seq: UInt64, dropped: Bool) {
        try? client?.dragFinish(seq: seq, dropped: dropped)
    }

    /// Détails de l'invité Linux, à la connexion de l'agent.
    private func loadDetails(for i: AgentInfo) {
        guard i.os == "linux", let client else { return }
        detailsPoller?.cancel()
        // Relu toutes les 5 s tant que l'agent est connecté : l'état de l'assistant de session
        // (session ouverte, écran, installation du bureau) change pendant que la VM tourne.
        detailsPoller = Task { [weak self] in
            while !Task.isCancelled {
                let d = await Task.detached { try? client.guestDetails() }.value
                guard let self, self.info != nil else { return }
                if let d, d != self.details { self.details = d }
                try? await Task.sleep(for: .seconds(5))
            }
        }
    }

    /// Compare l'empreinte de l'agent à l'exécutable embarqué et le met à jour s'il diffère
    /// (une tentative par exécutable et par connexion, côté Rust). Trace sur stderr et dans
    /// `updateNote`.
    private func checkAgentUpdate() {
        guard let client else { return }
        let vm = name
        Task { [weak self] in
            let result = await Task.detached { Result { try client.updateAgentIfNeeded() } }.value
            switch result {
            case .success(let outcome):
                guard !outcome.message.isEmpty else { return }
                let line = outcome.updated
                    ? String(localized: "agent mis à jour automatiquement (\(outcome.message))")
                    : outcome.message
                FileHandle.standardError.write(Data("[agent \(vm)] \(line)\n".utf8))
                self?.updateNote = line
            case .failure(let error):
                let line = String(localized: "mise à jour de l'agent impossible : \(message(for: error))")
                FileHandle.standardError.write(Data("[agent \(vm)] \(line)\n".utf8))
                self?.updateNote = line
            }
        }
    }

    /// Demande à l'agent de passer à la résolution exacte `width`×`height` (repli de SetDesktopSize).
    func requestResolution(width: Int, height: Int) {
        guard isConnected, let client else { return }
        do {
            try client.requestResolution(width: UInt32(clamping: width), height: UInt32(clamping: height))
        } catch {
            report(message(for: error))
        }
    }

    /// Échelle de Windows voulue (100, 200…) : envoyée tout de suite si l'agent est connecté,
    /// puis à chaque (re)connexion ; renvoyée seulement si la valeur change.
    func setDesiredScale(_ percent: Int) {
        desiredScale = percent
        sendScaleIfNeeded()
    }

    private func sendScaleIfNeeded() {
        guard isConnected, let client, let percent = desiredScale, sentScale != percent else { return }
        do {
            try client.setDisplayScale(percent: percent)
            sentScale = percent
        } catch {
            report(message(for: error))
        }
    }

    /// Monte les dossiers partagés. Celui qui a changé est d'abord démonté, car Windows garderait sinon la connexion SMB ouverte vers l'ancienne cible.
    /// Renvoie `false` si l'agent n'est pas joignable ou s'il n'y a rien à monter.
    @discardableResult
    func remountShare(_ share: SharedFolderInfo?) -> Bool {
        guard isConnected, let client else { return false }
        do {
            if let share {
                try? client.unmountShare(share)
                mounts[share.letter] = nil
                mounts[share.name] = nil
            }
            return try client.mountShare()
        } catch {
            report(message(for: error))
            return false
        }
    }

    /// Rend au Mac la place que la VM n'utilise plus.
    func reclaimSpace() async throws {
        guard isConnected, let client else { return }
        try await Task.detached { try client.reclaimSpace() }.value
    }

    /// Linux vers Mac : copie `paths` (chemins absolus dans l'invité) puis les livre dans `folder`
    /// (jamais d'écrasement : « nom (1).ext »). Renvoie un message lisible (réussite ou échec).
    func fetchFromGuest(paths: [String], into folder: URL) async -> String {
        guard isConnected, let client else { return String(localized: "L'agent n'est pas connecté.") }
        let registry = exports
        return await Task.detached { () -> String in
            do {
                let id = try client.fetchFiles(paths: paths)
                let job = ExportJob(id: id)
                registry.register(job)
                defer { registry.remove(id: id) }
                guard let outcome = job.wait(timeout: transferExportTimeout(), pumpRunLoop: false)
                else {
                    try? client.exportCancel(id: id)
                    client.discardExport(id: id)
                    return String(localized: "Délai dépassé.")
                }
                guard outcome.ok else {
                    client.discardExport(id: id)
                    return String(localized: "Échec : \(outcome.message)")
                }
                let made = try client.deliverExport(id: id, names: outcome.items, into: folder)
                client.discardExport(id: id)
                return made.count == 1 ? String(localized: "1 élément copié dans \(folder.lastPathComponent).") : String(localized: "\(String(made.count)) éléments copiés dans \(folder.lastPathComponent).")
            } catch {
                return String(localized: "Échec : \(error.localizedDescription)")
            }
        }.value
    }

    /// Démonte le lecteur du dossier partagé (partage retiré).
    func unmountShare(_ share: SharedFolderInfo) {
        guard isConnected, let client else { return }
        try? client.unmountShare(share)
    }

    // MARK: Glisser-déposer Mac → Windows

    /// Pourquoi le glisser-déposer est impossible (`nil` : possible).
    var dropUnavailableReason: String? {
        DropFlow.refusal(agentConnected: isConnected, reason: client?.dropUnavailableReason())
    }

    /// Dépose `urls` (fichiers et dossiers du Finder) au point `(x, y)` de l'écran Windows
    /// (pixels du framebuffer) : clonage dans le partage de transfert hors du fil principal, puis
    /// attente de l'accusé de l'agent (90 s au plus).
    func dropFiles(urls: [URL], x: Int, y: Int) async -> DropOutcome {
        guard isConnected, let client else { return .failed(String(localized: "l'agent n'est pas connecté")) }
        let ticket: DropTicket
        do {
            ticket = try await Task.detached { try client.prepareDrop(urls: urls) }.value
        } catch {
            return .failed(message(for: error))
        }
        return await withCheckedContinuation { continuation in
            pendingDrops[ticket.id] = continuation
            do {
                try client.dropFiles(ticket, x: x, y: y)
            } catch {
                finishDrop(ticket.id, .failed(message(for: error)))
                return
            }
            let id = ticket.id
            Task { [weak self] in
                try? await Task.sleep(for: .seconds(90))
                self?.finishDrop(id, .failed(String(localized: "la VM n'a pas répondu")))
            }
        }
    }

    private func finishDrop(_ id: String, _ outcome: DropOutcome) {
        pendingDrops.removeValue(forKey: id)?.resume(returning: outcome)
    }

    private func failPendingDrops(_ reason: String) {
        for id in Array(pendingDrops.keys) { finishDrop(id, .failed(reason)) }
    }

    /// Mac → Windows : envoie le texte copié sur le Mac s'il ne vient pas de Windows.
    private func pollPasteboard() {
        let pb = NSPasteboard.general
        let count = pb.changeCount
        guard count != lastPolled else { return }
        lastPolled = count
        // Partage coupé ou agent absent : le presse-papiers n'est pas lu du tout.
        guard clipboardEnabled, isConnected, let client else { return }
        // Ne pas relire (donc ne pas déclencher) nos éléments paresseux, ni ceux d'une autre VM.
        let own = count == ownFilesChange || LazyClipboard.isMarked(pb)
        let files: [URL] = own ? [] : (pb.readObjects(
            forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? [])
        let change = sync.localChange(
            changeCount: Int64(count), text: own ? nil : pb.string(forType: .string), files: files.map(\.path))
        guard let change else { return }
        switch change {
        case .text(let text): try? client.setClipboard(text)
        case .files(let paths):
            let urls = paths.map { URL(fileURLWithPath: $0) }
            Task.detached { [weak self] in
                do { _ = try client.putClipboardFiles(urls: urls) } catch {
                    let reason = message(for: error)
                    await self?.clipboardResult(reason)
                }
            }
        }
    }

    /// Fin d'une copie de fichiers (`nil` : réussie).
    private func clipboardResult(_ failure: String?) {
        defer { clipboardFailure = failure }
        guard let failure, failure != clipboardFailure else { return }
        report(String(localized: "Copie de fichiers impossible : \(failure)"))
    }

    /// Windows → Mac : écrit dans le presse-papiers et mémorise le compteur résultant.
    private func receive(_ text: String) {
        guard clipboardEnabled else { return }
        let pb = NSPasteboard.general
        if pb.string(forType: .string) == text { return }
        pb.clearContents()
        pb.setString(text, forType: .string)
        sync.recordOwnWrite(changeCount: Int64(pb.changeCount))
    }

    /// Arrêt ou redémarrage de Windows par l'agent ; `false` si l'agent n'est pas joignable.
    @discardableResult
    func shutdown(reboot: Bool) -> Bool {
        guard isConnected, let client else { return false }
        do {
            try client.shutdown(reboot: reboot)
            return true
        } catch {
            report(message(for: error))
            return false
        }
    }

    func close() {
        poller?.cancel()
        poller = nil
        client?.close()
        client = nil
        info = nil
        failPendingDrops(String(localized: "l'agent est arrêté"))
        exports.failAll(String(localized: "l'agent est arrêté"))
        clipboardExport?.cancelAndDiscard()
    }
}
