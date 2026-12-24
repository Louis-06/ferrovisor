import AppKit
import FerrovisorKit
import Foundation
import Observation

/// État d'une fenêtre « Capture » (thread principal). Une instance par fenêtre ; la capture est
/// arrêtée et libérée à la fermeture.
@MainActor @Observable
final class CaptureModel {
    let target: CaptureWindowTarget
    private let service: VmService

    /// Carte observée (nil : toutes) pour une VM ; numéro à partir de 0.
    var nic: UInt32?
    /// Filtre de capture (champ de la barre) et filtre d'affichage (appliqué à la liste).
    var captureFilter = ""
    var displayFilter = ""
    var snaplen: UInt32 = 0
    var writeFile = false

    private(set) var status: CaptureStatus?
    private(set) var rows: [CaptureRow] = []
    private(set) var droppedFromView = 0
    var selected: UInt64?
    private(set) var detail: CaptureDetail?
    private(set) var stream: CaptureStreamInfo?
    var showStream = false
    var streamHex = false
    var followLive = true
    var message: String?
    /// Démarrage en cours : un second démarrage créerait une capture orpheline.
    private(set) var starting = false

    private var cursor: UInt64 = 0
    private var origin: UInt64 = 0
    private var poller: Task<Void, Never>?
    private var readGeneration = 0
    /// La fenêtre est fermée : une capture qui finit de démarrer est aussitôt retirée.
    private var closed = false

    init(target: CaptureWindowTarget, service: VmService) {
        self.target = target
        self.service = service
    }

    var isRunning: Bool { status?.running ?? false }
    var hasCapture: Bool { status != nil }
    /// Heure de référence de la colonne « Temps ».
    var timeOrigin: UInt64 { origin }

    var captureFilterProblem: String? { CaptureLogic.filterProblem(captureFilter) }
    var displayFilterProblem: String? { CaptureLogic.filterProblem(displayFilter) }
    var selectedRow: CaptureRow? { selected.flatMap { s in rows.last { $0.seq == s } } }

    // MARK: Démarrer, arrêter

    func start() async {
        guard captureFilterProblem == nil, !starting else { return }
        starting = true
        defer { starting = false }
        closed = false
        message = nil
        var file: String?
        if writeFile {
            let panel = NSSavePanel()
            panel.nameFieldStringValue = CaptureLogic.exportName(target: target.title)
            panel.title = String(localized: "Fichier de capture continue (pcapng)")
            guard panel.runModal() == .OK, let url = panel.url else { return }
            file = url.path
        }
        // Après le panneau : « Annuler » garde les paquets de la capture précédente.
        if let old = status { try? await service.removeCapture(old.id) }
        reset()
        do {
            let st = try await service.startCapture(
                vm: target.vm ?? "", nic: nic, network: target.network ?? "", filter: captureFilter.trimmingCharacters(in: .whitespaces),
                file: file, snaplen: snaplen)
            guard !closed else {
                try? await service.removeCapture(st.id)
                return
            }
            status = st
            poll()
        } catch {
            message = FerrovisorKit.message(for: error)
        }
    }

    func stop() async {
        poller?.cancel()
        guard let st = status else { return }
        do {
            status = try await service.stopCapture(st.id)
            await readNew()
        } catch {
            message = FerrovisorKit.message(for: error)
        }
    }

    /// À la fermeture de la fenêtre : arrête et libère la capture.
    func close() {
        closed = true
        poller?.cancel()
        guard let id = status?.id else { return }
        status = nil
        let service = service
        Task.detached { try? await service.removeCapture(id) }
    }

    func clear() {
        reset()
        // Repart du paquet suivant : le tampon du démon n'est pas vidé, seule la vue l'est.
        cursor = status?.nextSeq ?? 0
    }

    private func reset() {
        rows = []
        droppedFromView = 0
        selected = nil
        detail = nil
        stream = nil
        showStream = false
        cursor = 0
        origin = 0
        status = nil
        readGeneration += 1
    }

    // MARK: Lecture en direct

    private func poll() {
        poller?.cancel()
        poller = Task { [weak self] in
            while !Task.isCancelled {
                guard let self else { return }
                await self.readNew()
                if self.status?.running != true { return }
                try? await Task.sleep(for: .milliseconds(250))
            }
        }
    }

    /// Lit les nouvelles lignes (par pages, sans attendre tant qu'une page est pleine).
    func readNew() async {
        guard let st = status else { return }
        let gen = readGeneration
        let filter = displayFilterProblem == nil ? displayFilter.trimmingCharacters(in: .whitespaces) : ""
        while true {
            do {
                let page = try await service.readCapture(st.id, after: cursor, max: CaptureLogic.pageSize, filter: filter)
                guard gen == readGeneration else { return }
                cursor = page.next
                if origin == 0, let f = page.rows.first { origin = f.tsNs }
                droppedFromView += CaptureLogic.merge(&rows, page: page.rows)
                if page.rows.count < Int(CaptureLogic.pageSize) { break }
            } catch {
                message = FerrovisorKit.message(for: error)
                break
            }
        }
        if let list = try? await service.listCaptures(), gen == readGeneration, status?.id == st.id {
            if let cur = list.first(where: { $0.id == st.id }) {
                status = cur
            } else {
                // Capture disparue du démon (arrêt, redémarrage) : la lecture s'arrête là.
                status?.running = false
                message = String(localized: "La capture n'existe plus dans le démon réseau.")
            }
        }
    }

    /// Changement du filtre d'affichage : la liste est relue depuis le début du tampon.
    func applyDisplayFilter() async {
        guard status != nil, displayFilterProblem == nil else { return }
        rows = []
        droppedFromView = 0
        cursor = 0
        origin = 0
        readGeneration += 1
        await readNew()
    }

    // MARK: Détails

    func select(_ seq: UInt64?) async {
        selected = seq
        detail = nil
        guard let seq, let id = status?.id else { return }
        do { detail = try await service.capturePacket(id, seq: seq) } catch { message = FerrovisorKit.message(for: error) }
    }

    func followStream() async {
        guard let seq = selected, let id = status?.id else { return }
        do {
            stream = try await service.followCapture(id, seq: seq)
            showStream = true
        } catch { message = FerrovisorKit.message(for: error) }
    }

    // MARK: Export

    func exportPcapng() async {
        guard let id = status?.id else { return }
        let panel = NSSavePanel()
        panel.nameFieldStringValue = CaptureLogic.exportName(target: target.title)
        panel.title = String(localized: "Exporter en pcapng")
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do {
            let n = try await service.exportCapture(id, path: url.path, filter: displayFilterProblem == nil ? displayFilter : "", overwrite: true)
            message = String(localized: "\(String(n)) paquet(s) exporté(s) dans \(url.lastPathComponent).")
        } catch { message = FerrovisorKit.message(for: error) }
    }

    func openInWireshark() async {
        guard let id = status?.id, let app = CaptureLogic.wiresharkPath() else { return }
        CaptureLogic.purgeTemporaryCaptures()
        let folder = CaptureLogic.temporaryFolder
        let url = folder.appendingPathComponent("ferrovisor-\(id)-\(UInt32.random(in: 0...9999)).pcapng")
        do {
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            try await service.exportCapture(id, path: url.path, filter: displayFilterProblem == nil ? displayFilter : "", overwrite: true)
            _ = try await NSWorkspace.shared.open([url], withApplicationAt: URL(fileURLWithPath: app), configuration: NSWorkspace.OpenConfiguration())
        } catch {
            try? FileManager.default.removeItem(at: url)
            message = FerrovisorKit.message(for: error)
        }
    }
}
