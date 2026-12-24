import AppKit
import FerrovisorKit
import UniformTypeIdentifiers

/// Un export de fichiers de Windows (presse-papiers ou glisser) : la copie dans la boîte d'envoi
/// n'est demandée qu'une fois, à l'avance (petits volumes) ou à la première demande de données.
final class FileExportCoordinator: @unchecked Sendable {
    enum Source: Sendable {
        case clipboard(UInt64)
        case drag(UInt64)
    }

    let client: AgentClient
    let registry: ExportRegistry
    let source: Source
    let items: [FileEntry]
    private let lock = NSLock()
    private var job: ExportJob?
    /// L'échec a-t-il déjà été signalé à l'utilisateur (une seule alerte par export) ?
    private var failureShown = false

    init(client: AgentClient, registry: ExportRegistry, source: Source, items: [FileEntry]) {
        self.client = client
        self.registry = registry
        self.source = source
        self.items = items
    }

    /// Lance l'export s'il ne l'est pas déjà (idempotent, peut bloquer brièvement sur le socket).
    @discardableResult
    func start() -> ExportJob {
        lock.lock()
        defer { lock.unlock() }
        if let job { return job }
        do {
            let id: String
            switch source {
            case .clipboard(let seq): id = try client.exportClipboardFiles(seq: seq)
            case .drag(let seq): id = try client.exportDragFiles(seq: seq)
            }
            let j = ExportJob(id: id)
            registry.register(j)
            job = j
            return j
        } catch {
            let j = ExportJob(id: "")
            j.complete(.failure(error.localizedDescription))
            job = j
            return j
        }
    }

    /// Attend la fin de l'export. Sur le fil principal, la boucle d'événements tourne et une
    /// fenêtre de progression avec Annuler apparaît si la copie dure.
    func result() -> ExportOutcome {
        let outcome = waitForOutcome()
        if !outcome.ok { reportFailure(outcome) }
        return outcome
    }

    /// Signale l'échec par une alerte de l'app (au plus une fois). Le Finder, lui, affichera sa
    /// propre alerte pour un collage sans fichier ; celle-ci en donne la raison.
    private func reportFailure(_ outcome: ExportOutcome) {
        lock.lock()
        let already = failureShown
        failureShown = true
        lock.unlock()
        guard !already, let alert = transferFailureAlert(message: outcome.message) else { return }
        DispatchQueue.main.async {
            MainActor.assumeIsolated { ExportFailureAlert.show(title: alert.title, text: alert.text) }
        }
    }

    private func waitForOutcome() -> ExportOutcome {
        let job = start()
        let timeout = transferExportTimeout()
        if Thread.isMainThread {
            let client = client, count = items.count
            return MainActor.assumeIsolated {
                Self.waitOnMain(job, total: count, cancel: {
                    try? client.exportCancel(id: job.id)
                }, timeout: timeout)
            }
        }
        return job.wait(timeout: timeout, pumpRunLoop: false) ?? .failure(String(localized: "délai dépassé"))
    }

    @MainActor private static func waitOnMain(
        _ job: ExportJob, total count: Int, cancel: () -> Void, timeout: TimeInterval
    ) -> ExportOutcome {
        let started = Date()
        let deadline = Date(timeIntervalSinceNow: timeout)
        var panel: ProgressPanel?
        defer { panel?.close() }
        var cancelled = false
        while job.outcome == nil, Date() < deadline {
            RunLoop.current.run(mode: .default, before: Date(timeIntervalSinceNow: 0.05))
            if panel == nil, Date().timeIntervalSince(started) > transferProgressDelay() {
                panel = ProgressPanel(title: transferProgressTitle(count: UInt64(count)))
            }
            if let p = panel {
                let (d, t) = job.progress
                p.update(done: d, total: t)
                if p.cancelled, !cancelled {
                    cancelled = true
                    cancel()
                }
            }
        }
        return job.outcome ?? .failure(String(localized: "délai dépassé"))
    }

    /// L'export est lancé et pas encore terminé.
    var isExporting: Bool {
        lock.lock()
        defer { lock.unlock() }
        guard let job else { return false }
        return job.outcome == nil
    }

    func cancelAndDiscard() {
        lock.lock()
        let j = job
        lock.unlock()
        guard let j, !j.id.isEmpty else { return }
        if j.outcome == nil { try? client.exportCancel(id: j.id) }
        client.discardExport(id: j.id)
        registry.remove(id: j.id)
    }
}

/// Alerte « la copie depuis Windows a échoué » : en feuille sur la fenêtre de la VM si elle est là,
/// sinon modale. L'app passe au premier plan (le collage se fait dans le Finder).
@MainActor
enum ExportFailureAlert {
    static func show(title: String, text: String) {
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = title
        alert.informativeText = text
        alert.addButton(withTitle: String(localized: "OK"))
        NSApp.activate(ignoringOtherApps: true)
        if let window = NSApp.keyWindow ?? NSApp.mainWindow, window.isVisible {
            alert.beginSheetModal(for: window, completionHandler: nil)
        } else {
            alert.runModal()
        }
    }
}

/// Petite fenêtre de progression avec un bouton Annuler (fil principal).
@MainActor
final class ProgressPanel: NSObject {
    private let panel: NSPanel
    private let label = NSTextField(labelWithString: "")
    private let bar = NSProgressIndicator()
    private(set) var cancelled = false

    init(title: String) {
        panel = NSPanel(
            contentRect: NSRect(x: 0, y: 0, width: 380, height: 110),
            styleMask: [.titled], backing: .buffered, defer: false)
        super.init()
        panel.title = title
        panel.level = .floating
        let content = panel.contentView!
        label.frame = NSRect(x: 20, y: 70, width: 340, height: 20)
        bar.frame = NSRect(x: 20, y: 48, width: 340, height: 16)
        bar.style = .bar
        bar.isIndeterminate = true
        bar.startAnimation(nil)
        let button = NSButton(title: String(localized: "Annuler"), target: self, action: #selector(cancel))
        button.frame = NSRect(x: 280, y: 10, width: 80, height: 28)
        button.keyEquivalent = "\u{1b}"
        for v in [label, bar, button] as [NSView] { content.addSubview(v) }
        panel.center()
        panel.orderFrontRegardless()
    }

    @objc private func cancel() {
        cancelled = true
        label.stringValue = String(localized: "Annulation…")
    }

    func update(done: UInt64, total: UInt64) {
        guard !cancelled else { return }
        label.stringValue = transferProgressText(done: done, total: total)
        if let f = transferFraction(done: done, total: total) {
            bar.isIndeterminate = false
            bar.doubleValue = f * 100
        }
    }

    func close() { panel.orderOut(nil) }
}

/// Élément paresseux du presse-papiers du Mac : l'URL du fichier n'est fournie (et l'export
/// attendu) qu'au moment du collage.
final class ClipboardFileProvider: NSObject, NSPasteboardItemDataProvider, @unchecked Sendable {
    let index: Int
    let coordinator: FileExportCoordinator

    init(index: Int, coordinator: FileExportCoordinator) {
        self.index = index
        self.coordinator = coordinator
    }

    func pasteboard(_ pasteboard: NSPasteboard?, item: NSPasteboardItem, provideDataForType type: NSPasteboard.PasteboardType) {
        guard type == .fileURL else { return }
        let outcome = coordinator.result()
        guard outcome.ok, index < outcome.items.count,
            let url = try? coordinator.client.exportItemURL(id: coordinator.start().id, name: outcome.items[index])
        else { return }
        item.setData(url.dataRepresentation, forType: .fileURL)
    }
}

/// Promesse de fichier du glisser Windows → Mac : l'export est attendu dans `writePromiseTo`.
final class DragPromiseDelegate: NSObject, NSFilePromiseProviderDelegate, @unchecked Sendable {
    let coordinator: FileExportCoordinator
    private let queue = OperationQueue()
    private let trackerLock = NSLock()
    private var tracker = DeliveryTracker()

    init(coordinator: FileExportCoordinator) {
        self.coordinator = coordinator
        queue.maxConcurrentOperationCount = 1
    }

    private func index(_ provider: NSFilePromiseProvider) -> Int { provider.userInfo as? Int ?? 0 }

    func filePromiseProvider(_ p: NSFilePromiseProvider, fileNameForType fileType: String) -> String {
        coordinator.items[index(p)].name
    }

    func filePromiseProvider(
        _ p: NSFilePromiseProvider, writePromiseTo url: URL,
        completionHandler: @escaping (Error?) -> Void
    ) {
        track { $0.begin() }
        defer { track { $0.end() } }
        let outcome = coordinator.result()
        let i = index(p)
        guard outcome.ok, i < outcome.items.count else {
            completionHandler(NSError(domain: "Ferrovisor", code: 1, userInfo: [NSLocalizedDescriptionKey: outcome.message]))
            return
        }
        do {
            try coordinator.client.deliverExportItem(
                id: coordinator.start().id, name: outcome.items[i], to: url)
            completionHandler(nil)
        } catch {
            completionHandler(error)
        }
    }

    func operationQueue(for p: NSFilePromiseProvider) -> OperationQueue { queue }

    /// Éléments de la session de glisser du Mac, un par fichier, en éventail autour de `location`.
    @MainActor
    func draggingItems(at location: CGPoint) -> [NSDraggingItem] {
        coordinator.items.enumerated().map { i, entry in
            let type = FileTransferFlow.fileType(name: entry.name, isDir: entry.isDir)
            let provider = NSFilePromiseProvider(fileType: type, delegate: self)
            provider.userInfo = i
            let item = NSDraggingItem(pasteboardWriter: provider)
            let shift = CGFloat(i) * 4
            item.setDraggingFrame(
                NSRect(x: location.x - 16 + shift, y: location.y - 16 - shift, width: 32, height: 32),
                contents: NSWorkspace.shared.icon(for: UTType(type) ?? .data))
            return item
        }
    }

    private func track<T>(_ body: (inout DeliveryTracker) -> T) -> T {
        trackerLock.lock()
        defer { trackerLock.unlock() }
        return body(&tracker)
    }

    /// Fin de la session : le Finder demande ensuite les fichiers, à son rythme. Nettoyage 120 s
    /// après la fin de l'export et de la dernière livraison (aussi pour un glisser abandonné).
    func discardLater() {
        Task.detached { [self] in
            let ended = Date()
            while true {
                try? await Task.sleep(for: .seconds(5))
                // Un export resté sans réponse au-delà de son délai ne retient plus le nettoyage.
                let running =
                    coordinator.isExporting
                    && Date().timeIntervalSince(ended) < transferExportTimeout()
                if track({ $0.shouldDiscard(exportRunning: running, now: Date(), grace: 120) }) {
                    break
                }
            }
            coordinator.cancelAndDiscard()
        }
    }
}
