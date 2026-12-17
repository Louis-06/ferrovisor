import Foundation

public struct TopoPoint: Equatable, Hashable, Codable, Sendable {
    public var x: Double
    public var y: Double
    public init(x: Double, y: Double) {
        self.x = x
        self.y = y
    }
}

public struct TopoRect: Equatable, Sendable {
    public var x: Double, y: Double, width: Double, height: Double
    public init(x: Double, y: Double, width: Double, height: Double) {
        self.x = x
        self.y = y
        self.width = width
        self.height = height
    }
    public var maxX: Double { x + width }
    public var maxY: Double { y + height }
    public func contains(_ p: TopoPoint) -> Bool { p.x >= x && p.x <= maxX && p.y >= y && p.y <= maxY }
}

/// Disposition du graphe : colonnes Internet/Mac → réseaux → VM → tunnels, lignes ordonnées pour
/// limiter les croisements ; positions déplacées par l'utilisateur superposées (centres des nœuds).
public enum TopologyLayout {
    public static let nodeWidth = 196.0
    public static let nodeHeight = 64.0
    public static let columnGap = 130.0
    public static let rowGap = 26.0
    public static let margin = 60.0

    static var columnPitch: Double { nodeWidth + columnGap }
    static var rowPitch: Double { nodeHeight + rowGap }

    public static func size(of node: TopoNode) -> (width: Double, height: Double) { (nodeWidth, nodeHeight) }

    /// Positions automatiques (centre de chaque nœud). Déterministe : même graphe, même disposition.
    public static func automatic(_ g: TopologyGraph) -> [String: TopoPoint] {
        var pos: [String: TopoPoint] = [:]
        func cx(_ col: Int) -> Double { margin + nodeWidth / 2 + Double(col) * columnPitch }

        // Colonne 0 : Internet, puis les interfaces et proxys (voisins d'Internet), puis le Mac.
        let col0 = orderedColumn0(g)
        for (i, n) in col0.enumerated() {
            pos[n.id] = TopoPoint(x: cx(0), y: margin + nodeHeight / 2 + Double(i) * rowPitch)
        }
        // Colonnes suivantes : placées au plus près de la moyenne de leurs voisins déjà placés.
        for col in 1...3 {
            let nodes = g.nodes.filter { $0.column == col }
            if nodes.isEmpty { continue }
            struct Row {
                var id: String
                var want: Double?
                var name: String
                var rank: Int
            }
            var rows: [Row] = nodes.map { n in
                let ys = neighbours(of: n.id, in: g, placed: pos).map(\.y)
                return Row(
                    id: n.id, want: ys.isEmpty ? nil : ys.reduce(0, +) / Double(ys.count), name: n.title.lowercased(),
                    rank: n.networkKind.map(kindRank) ?? 0)
            }
            rows.sort { a, b in
                switch (a.want, b.want) {
                case (let x?, let y?): return x != y ? x < y : (a.rank, a.name) < (b.rank, b.name)
                case (_?, nil): return true
                case (nil, _?): return false
                default: return (a.rank, a.name) < (b.rank, b.name)
                }
            }
            var minY = margin + nodeHeight / 2
            for r in rows {
                let y = max(r.want ?? minY, minY)
                pos[r.id] = TopoPoint(x: cx(col), y: y)
                minY = y + rowPitch
            }
        }
        return pos
    }

    static func kindRank(_ k: NetworkKind) -> Int {
        switch k {
        case .shared: return 0
        case .bridge: return 1
        case .hostOnly: return 2
        case .internal: return 3
        case .isolated: return 4
        }
    }

    static func orderedColumn0(_ g: TopologyGraph) -> [TopoNode] {
        let internet = g.nodes.filter { $0.kind == .internet }
        let ifaces = g.nodes.filter { $0.kind == .iface }.sorted { a, b in
            func rank(_ n: TopoNode) -> Int { n.badges.contains("route par défaut") ? 0 : (n.state == .on ? 1 : 2) }
            return (rank(a), a.title) < (rank(b), b.title)
        }
        let proxies = g.nodes.filter { $0.kind == .proxy }.sorted { $0.title < $1.title }
        let mac = g.nodes.filter { $0.kind == .mac }
        return internet + ifaces + proxies + mac
    }

    private static func neighbours(of id: String, in g: TopologyGraph, placed: [String: TopoPoint]) -> [TopoPoint] {
        g.edges.compactMap { e in
            if e.from == id { return placed[e.to] }
            if e.to == id { return placed[e.from] }
            return nil
        }
    }

    /// Positions finales : l'automatique, sauf pour les nœuds que l'utilisateur a déplacés (et qui existent encore).
    public static func merged(auto: [String: TopoPoint], moved: [String: TopoPoint]) -> [String: TopoPoint] {
        var out = auto
        for (id, p) in moved where auto[id] != nil { out[id] = p }
        return out
    }

    public static func frame(of id: String, at c: TopoPoint) -> TopoRect {
        TopoRect(x: c.x - nodeWidth / 2, y: c.y - nodeHeight / 2, width: nodeWidth, height: nodeHeight)
    }

    /// Étendue du canevas : tous les nœuds plus la marge.
    public static func canvasSize(_ pos: [String: TopoPoint]) -> (width: Double, height: Double) {
        guard !pos.isEmpty else { return (480, 320) }
        let w = (pos.values.map(\.x).max() ?? 0) + nodeWidth / 2 + margin
        let h = (pos.values.map(\.y).max() ?? 0) + nodeHeight / 2 + margin
        return (max(w, 480), max(h, 320))
    }

    /// Nœud sous le point (le dernier de la liste gagne : dessiné au-dessus), en excluant éventuellement un nœud.
    public static func node(at p: TopoPoint, in g: TopologyGraph, positions: [String: TopoPoint], excluding: String? = nil)
        -> TopoNode?
    {
        g.nodes.last { n in
            guard n.id != excluding, let c = positions[n.id] else { return false }
            return frame(of: n.id, at: c).contains(p)
        }
    }

    /// Points d'attache d'un lien : bords gauche/droit des nœuds selon leur position relative, avec un
    /// léger décalage vertical quand plusieurs liens partent du même côté (`slot` sur `count`).
    public static func anchor(
        of id: String, toward other: TopoPoint, positions: [String: TopoPoint], slot: Int, count: Int
    ) -> TopoPoint? {
        guard let c = positions[id] else { return nil }
        let right = other.x >= c.x
        let spread = 10.0
        let dy = (Double(slot) - Double(count - 1) / 2) * spread
        return TopoPoint(x: c.x + (right ? 1 : -1) * nodeWidth / 2, y: c.y + dy)
    }

    /// Rang de chaque lien parmi ceux d'un même côté d'un nœud (pour `anchor`).
    public static func slots(_ g: TopologyGraph, positions: [String: TopoPoint]) -> [String: (from: (Int, Int), to: (Int, Int))] {
        func side(_ id: String, other: String) -> Int {
            guard let a = positions[id], let b = positions[other] else { return 1 }
            return b.x >= a.x ? 1 : 0
        }
        var groups: [String: [String]] = [:]  // « nœud|côté » → ids de liens, dans l'ordre du graphe
        for e in g.edges {
            groups["\(e.from)|\(side(e.from, other: e.to))", default: []].append(e.id)
            groups["\(e.to)|\(side(e.to, other: e.from))", default: []].append(e.id)
        }
        var out: [String: (from: (Int, Int), to: (Int, Int))] = [:]
        for e in g.edges {
            let kf = "\(e.from)|\(side(e.from, other: e.to))", kt = "\(e.to)|\(side(e.to, other: e.from))"
            let f = groups[kf] ?? [], t = groups[kt] ?? []
            out[e.id] = (
                (f.firstIndex(of: e.id) ?? 0, max(f.count, 1)), (t.firstIndex(of: e.id) ?? 0, max(t.count, 1))
            )
        }
        return out
    }

    // MARK: Zoom

    public static let zoomRange: ClosedRange<Double> = 0.4...2.0

    public static func clampZoom(_ z: Double) -> Double { min(max(z, zoomRange.lowerBound), zoomRange.upperBound) }

    /// Zoom qui fait tenir tout le graphe dans une fenêtre de `viewport` (jamais au-dessus de 1).
    public static func fitZoom(canvas: (width: Double, height: Double), viewport: (width: Double, height: Double)) -> Double {
        guard canvas.width > 0, canvas.height > 0 else { return 1 }
        return clampZoom(min(1, viewport.width / canvas.width, viewport.height / canvas.height))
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
        s.zoom = TopologyLayout.clampZoom(s.zoom)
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
