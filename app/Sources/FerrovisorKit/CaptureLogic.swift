import Foundation

// Fenêtre « Capture » : les règles (couleurs, textes, arbre de décodage, hexadécimal, suivi de
// flux) sont en Rust (`fv_core::logic::capture`, étape 19h lot 3) ; cette enveloppe garde les
// noms que la vue utilise. Restent ici `merge` (la liste peut compter 50 000 lignes : la recopier à
// travers la frontière Rust toutes les 250 ms coûterait plus que le calcul), la recherche de
// Wireshark (FileManager) et l'identifiant de fenêtre (Codable).

extension CaptureTreeItem: Identifiable {}
extension HexLineInfo: Identifiable {}
extension StreamBlockInfo: Identifiable {}

public enum CaptureLogic {
    /// Dossier des copies pcapng ouvertes dans Wireshark.
    public static var temporaryFolder: URL {
        FileManager.default.temporaryDirectory.appendingPathComponent("ferrovisor-captures", isDirectory: true)
    }

    /// Efface les copies de plus d'un jour : pas plus tôt, Wireshark peut encore les lire
    /// (« Enregistrer sous » repart du fichier).
    public static func purgeTemporaryCaptures(
        in folder: URL = temporaryFolder, olderThan age: TimeInterval = 86_400, now: Date = Date()
    ) {
        let files = (try? FileManager.default.contentsOfDirectory(
            at: folder, includingPropertiesForKeys: [.contentModificationDateKey])) ?? []
        for file in files where file.pathExtension == "pcapng" {
            guard
                let date = try? file.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate,
                now.timeIntervalSince(date) > age
            else { continue }
            try? FileManager.default.removeItem(at: file)
        }
    }

    /// Nombre maximal de lignes gardées côté interface (les plus anciennes sortent) : la liste reste
    /// fluide même avec des dizaines de milliers de paquets, le tampon complet reste dans le démon.
    public static let displayLimit = 50_000
    /// Lignes demandées par lecture (une fois par 250 ms en direct).
    public static let pageSize: UInt32 = 1_000

    public typealias Tone = CaptureTone

    public static func tone(_ row: CaptureRow) -> Tone { captureTone(verdict: row.verdict, proto: row.proto) }
    public static func relativeTime(_ ts: UInt64, origin: UInt64) -> String {
        captureRelativeTime(ts: ts, origin: origin)
    }
    public static func directionText(_ row: CaptureRow) -> String { captureDirectionText(dir: row.dir) }
    public static func verdictText(_ row: CaptureRow) -> String? { captureVerdictText(verdict: row.verdict) }
    public static func verdictExplanation(_ row: CaptureRow) -> String? {
        captureVerdictExplanation(verdict: row.verdict)
    }
    public static func statusText(_ s: CaptureStatus) -> String { captureStatusText(status: s) }
    public static func grouped(_ n: UInt64) -> String { captureGrouped(n: n) }
    public static func isTcpFlow(_ row: CaptureRow) -> Bool { captureIsTcpFlow(proto: row.proto) }
    public static func exportName(target: String) -> String { captureExportName(target: target) }
    public static func filterProblem(_ text: String) -> String? { captureFilterProblem(text: text) }
    public static func tree(_ lines: [CaptureTreeLine]) -> [CaptureTreeItem] { captureTree(lines: lines) }
    public static func hexLines(_ bytes: [UInt8], highlight: Range<Int>? = nil) -> [HexLineInfo] {
        captureHexLines(
            bytes: Data(bytes), highlightFrom: highlight.map { UInt32($0.lowerBound) },
            highlightTo: highlight.map { UInt32($0.upperBound) })
    }
    public static func streamBlocks(_ info: CaptureStreamInfo, hex: Bool) -> [StreamBlockInfo] {
        captureStreamBlocks(info: info, hex: hex)
    }
    public static func streamTitle(_ s: CaptureStreamInfo) -> String { captureStreamTitle(info: s) }
    public static func streamPlainText(_ info: CaptureStreamInfo) -> String { captureStreamPlainText(info: info) }
    public static func startBlock(vmRunning: Bool, isNetworkScope: Bool) -> String? {
        captureStartBlock(vmRunning: vmRunning, isNetworkScope: isNetworkScope)
    }

    /// Ajoute les lignes de `page` à `rows`, sans doublon (numéro de séquence strictement croissant)
    /// et en gardant au plus `limit` lignes. Renvoie le nombre de lignes retirées du début.
    @discardableResult
    public static func merge(_ rows: inout [CaptureRow], page: [CaptureRow], limit: Int = displayLimit) -> Int {
        var last = rows.last?.seq ?? 0
        for r in page where r.seq > last {
            rows.append(r)
            last = r.seq
        }
        guard rows.count > limit else { return 0 }
        let extra = rows.count - limit
        rows.removeFirst(extra)
        return extra
    }

    private static let wiresharkCandidates = [
        "/Applications/Wireshark.app", "\(NSHomeDirectory())/Applications/Wireshark.app",
    ]

    /// Chemin de Wireshark s'il est installé (le bouton « Ouvrir dans Wireshark » est masqué sinon).
    public static func wiresharkPath(exists: (String) -> Bool = { FileManager.default.fileExists(atPath: $0) }) -> String? {
        wiresharkCandidates.first(where: exists)
    }
}

/// Ce que la fenêtre « Capture » observe : une VM (toutes ses cartes ou une seule) ou un réseau.
/// Sert d'identifiant de fenêtre (une fenêtre par cible).
public struct CaptureWindowTarget: Codable, Hashable, Sendable {
    public var vm: String?
    public var network: String?

    public init(vm: String) { self.vm = vm }
    public init(network: String) { self.network = network }

    public var title: String {
        if let vm { return String(localized: "Capture · \(vm)") }
        return String(localized: "Capture · réseau \(network ?? "?")")
    }

    public var isNetwork: Bool { vm == nil }
}
