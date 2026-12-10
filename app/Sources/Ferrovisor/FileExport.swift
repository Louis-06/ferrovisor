import AppKit
import FerrovisorKit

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
        let job = start()
        let timeout = FileTransferFlow.exportTimeout
        if Thread.isMainThread {
            let client = client, count = items.count
            return MainActor.assumeIsolated {
                Self.waitOnMain(job, total: count, cancel: {
                    try? client.exportCancel(id: job.id)
                }, timeout: timeout)
            }
        }
        return job.wait(timeout: timeout, pumpRunLoop: false) ?? .failure("délai dépassé")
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
            if panel == nil, Date().timeIntervalSince(started) > FileTransferFlow.progressDelay {
                panel = ProgressPanel(title: FileTransferFlow.progressTitle(count: count))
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
        return job.outcome ?? .failure("délai dépassé")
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
        let button = NSButton(title: "Annuler", target: self, action: #selector(cancel))
        button.frame = NSRect(x: 280, y: 10, width: 80, height: 28)
        button.keyEquivalent = "\u{1b}"
        for v in [label, bar, button] as [NSView] { content.addSubview(v) }
        panel.center()
        panel.orderFrontRegardless()
    }

    @objc private func cancel() {
        cancelled = true
        label.stringValue = "Annulation…"
    }

    func update(done: UInt64, total: UInt64) {
        guard !cancelled else { return }
        label.stringValue = FileTransferFlow.progressText(done: done, total: total)
        if let f = FileTransferFlow.fraction(done: done, total: total) {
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
}
