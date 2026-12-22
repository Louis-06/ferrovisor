import Foundation

// Étape 19h, lot 2 : le graphe, la disposition et les règles de l'éditeur de topologie sont
// calculés en Rust (`fv-core::logic::topology*`, exposés par `fv-ffi` : `topologyBuild`,
// `topologyAutomatic`, `topologyMoveNic`…). Il ne reste ici que ce qui touche au système de
// fichiers ou à SwiftUI : le fichier de positions mémorisées et deux ou trois accesseurs.

extension TopoNode: Identifiable {}

extension TopoEdge: Identifiable {
    /// Est-ce le lien d'une carte de VM ?
    public var isNic: Bool { if case .nic = kind { return true } else { return false } }
    /// VM et numéro de carte d'un lien de carte.
    public var nicRef: (vm: String, index: UInt32)? {
        if case .nic(let vm, let i) = kind { return (vm, i) } else { return nil }
    }
}

extension TopologyGraph {
    public func node(_ id: String) -> TopoNode? { nodes.first { $0.id == id } }
}

extension TopoPoint: Codable {
    private enum CodingKeys: String, CodingKey { case x, y }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.init(x: try c.decode(Double.self, forKey: .x), y: try c.decode(Double.self, forKey: .y))
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(x, forKey: .x)
        try c.encode(y, forKey: .y)
    }
}

/// Positions déplacées et zoom, mémorisés dans un fichier JSON (`topology-layout.json` du dossier de
/// données de Ferrovisor).
public struct TopologyStore: Codable, Equatable, Sendable {
    public var moved: [String: TopoPoint] = [:]
    public var zoom: Double = 1
    public init() {}

    public static let fileName = "topology-layout.json"

    /// Dossier de données : `FV_HOME` s'il est défini, sinon le dossier habituel de Ferrovisor.
    public static func defaultDirectory(environment: [String: String] = ProcessInfo.processInfo.environment) -> URL {
        if let h = environment["FV_HOME"], !h.isEmpty { return URL(fileURLWithPath: h, isDirectory: true) }
        return FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("Ferrovisor", isDirectory: true)
    }

    /// Lit le fichier ; absent ou illisible : disposition automatique (jamais d'erreur).
    public static func load(from dir: URL) -> TopologyStore {
        guard let data = try? Data(contentsOf: dir.appendingPathComponent(fileName)),
            var s = try? JSONDecoder().decode(TopologyStore.self, from: data)
        else { return TopologyStore() }
        s.zoom = topologyClampZoom(zoom: s.zoom)
        s.moved = s.moved.filter { $0.value.x.isFinite && $0.value.y.isFinite }
        return s
    }

    @discardableResult
    public func save(to dir: URL) -> Bool {
        let enc = JSONEncoder()
        enc.outputFormatting = [.prettyPrinted, .sortedKeys]
        guard let data = try? enc.encode(self) else { return false }
        do {
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            try data.write(to: dir.appendingPathComponent(Self.fileName), options: .atomic)
            return true
        } catch { return false }
    }

    /// Oublie les positions de nœuds qui n'existent plus (VM ou réseau supprimés).
    public mutating func prune(keeping ids: Set<String>) {
        moved = moved.filter { ids.contains($0.key) }
    }
}
