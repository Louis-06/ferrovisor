import Foundation
import Testing

@testable import FerrovisorKit

@Suite struct TopologyLayoutTests {
    typealias F = TopoFixtures

    private func graph() -> TopologyGraph {
        TopologyLogic.build(
            TopologyInput(
                networks: [F.net("partage"), F.net("lab", .internal), F.net("iso", .isolated), F.net("hote", .hostOnly)],
                vms: [TopoVM(name: "a", state: .running), TopoVM(name: "b", state: .stopped), TopoVM(name: "c", state: .stopped)],
                nics: [
                    "a": [F.nic(0, "partage")], "b": [F.nic(0, "lab"), F.nic(1, "partage")], "c": [F.nic(0, "iso")],
                ],
                interfaces: [F.iface("en0", "wifi", label: "Wi-Fi (en0)", def: true)],
                tunnels: ["a": [F.tunnel("a")]], forwards: []))
    }

    @Test func colonnesDeGaucheADroite() {
        let g = graph()
        let p = TopologyLayout.automatic(g)
        #expect(p.count == g.nodes.count)
        func xs(_ k: TopoKind) -> Set<Double> { Set(g.nodes.filter { $0.kind == k }.map { p[$0.id]!.x }) }
        #expect(xs(.network).count == 1 && xs(.vm).count == 1 && xs(.tunnel).count == 1)
        let x0 = xs(.internet).first!, x1 = xs(.network).first!, x2 = xs(.vm).first!, x3 = xs(.tunnel).first!
        #expect(x0 < x1 && x1 < x2 && x2 < x3)
        #expect(xs(.mac) == xs(.internet) && xs(.iface) == xs(.internet))
    }

    @Test func aucunChevauchement() {
        let g = graph()
        let p = TopologyLayout.automatic(g)
        let frames = g.nodes.map { TopologyLayout.frame(of: $0.id, at: p[$0.id]!) }
        for i in frames.indices {
            for j in frames.indices where j > i {
                let a = frames[i], b = frames[j]
                let overlap = a.x < b.maxX && b.x < a.maxX && a.y < b.maxY && b.y < a.maxY
                #expect(!overlap, "\(g.nodes[i].id) chevauche \(g.nodes[j].id)")
            }
        }
        #expect(frames.allSatisfy { $0.x >= 0 && $0.y >= 0 })
    }

    @Test func deterministeEtLisible() {
        let g = graph()
        #expect(TopologyLayout.automatic(g) == TopologyLayout.automatic(g))
        let p = TopologyLayout.automatic(g)
        // Une VM est alignée sur son réseau quand c'est possible : « a » (seulement sur partage) au niveau de partage.
        #expect(abs(p["vm:a"]!.y - p["net:partage"]!.y) < TopologyLayout.rowPitch)
        // Le tunnel est au niveau de sa VM.
        #expect(p["tun:t1"]!.y == p["vm:a"]!.y)
        // Internet est en haut de la première colonne ; le Mac en bas.
        #expect(p["internet"]!.y < p["if:en0"]!.y && p["if:en0"]!.y < p["mac"]!.y)
    }

    @Test func positionsMemoriseesSuperposees() {
        let g = graph()
        let auto = TopologyLayout.automatic(g)
        let moved = ["vm:a": TopoPoint(x: 900, y: 40), "vm:disparue": TopoPoint(x: 1, y: 1)]
        let m = TopologyLayout.merged(auto: auto, moved: moved)
        #expect(m["vm:a"] == TopoPoint(x: 900, y: 40))
        #expect(m["vm:b"] == auto["vm:b"])
        #expect(m["vm:disparue"] == nil)
    }

    @Test func clicSurUnNoeud() {
        let g = graph()
        let p = TopologyLayout.automatic(g)
        let c = p["net:lab"]!
        #expect(TopologyLayout.node(at: c, in: g, positions: p)?.id == "net:lab")
        #expect(TopologyLayout.node(at: c, in: g, positions: p, excluding: "net:lab") == nil)
        #expect(TopologyLayout.node(at: TopoPoint(x: -500, y: -500), in: g, positions: p) == nil)
        let edge = TopoPoint(x: c.x + TopologyLayout.nodeWidth / 2 - 1, y: c.y + TopologyLayout.nodeHeight / 2 - 1)
        #expect(TopologyLayout.node(at: edge, in: g, positions: p)?.id == "net:lab")
        let out = TopoPoint(x: c.x + TopologyLayout.nodeWidth / 2 + 5, y: c.y)
        #expect(TopologyLayout.node(at: out, in: g, positions: p) == nil)
    }

    @Test func attachesEtEtendue() {
        let g = graph()
        let p = TopologyLayout.automatic(g)
        let slots = TopologyLayout.slots(g, positions: p)
        #expect(slots.count == g.edges.count)
        // Les deux liens de « b » partent du même côté : décalés l'un de l'autre.
        let s0 = slots["nic:b#0"]!.from, s1 = slots["nic:b#1"]!.from
        #expect(s0.1 == 2 && s1.1 == 2 && s0.0 != s1.0)
        let a0 = TopologyLayout.anchor(of: "vm:b", toward: p["net:lab"]!, positions: p, slot: s0.0, count: s0.1)!
        let a1 = TopologyLayout.anchor(of: "vm:b", toward: p["net:partage"]!, positions: p, slot: s1.0, count: s1.1)!
        #expect(a0 != a1)
        #expect(a0.x < p["vm:b"]!.x, "le lien vers un réseau (à gauche) part du bord gauche")
        let size = TopologyLayout.canvasSize(p)
        #expect(size.width > p.values.map(\.x).max()! && size.height > p.values.map(\.y).max()!)
        #expect(TopologyLayout.canvasSize([:]).width >= 480)
    }

    @Test func zoom() {
        #expect(TopologyLayout.clampZoom(0.1) == 0.4 && TopologyLayout.clampZoom(9) == 2.0 && TopologyLayout.clampZoom(1.2) == 1.2)
        #expect(TopologyLayout.fitZoom(canvas: (2000, 1000), viewport: (1000, 1000)) == 0.5)
        #expect(TopologyLayout.fitZoom(canvas: (500, 400), viewport: (1000, 1000)) == 1)
        #expect(TopologyLayout.fitZoom(canvas: (9000, 9000), viewport: (100, 100)) == 0.4)
    }

    @Test func fichierDeDisposition() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("topo-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        #expect(TopologyStore.load(from: dir) == TopologyStore(), "pas de fichier : disposition automatique")
        var s = TopologyStore()
        s.moved["vm:a"] = TopoPoint(x: 10, y: 20)
        s.moved["vm:gone"] = TopoPoint(x: 1, y: 2)
        s.zoom = 0.8
        #expect(s.save(to: dir))
        #expect(TopologyStore.load(from: dir) == s)
        var t = TopologyStore.load(from: dir)
        t.prune(keeping: ["vm:a"])
        #expect(t.moved.keys.sorted() == ["vm:a"])
        // Fichier corrompu : repli sans erreur ; zoom hors bornes ramené dans les bornes.
        try Data("pas du json".utf8).write(to: dir.appendingPathComponent(TopologyStore.fileName))
        #expect(TopologyStore.load(from: dir) == TopologyStore())
        try Data(#"{"moved":{},"zoom":50}"#.utf8).write(to: dir.appendingPathComponent(TopologyStore.fileName))
        #expect(TopologyStore.load(from: dir).zoom == 2.0)
    }

    @Test func dossierDeDonnees() {
        #expect(TopologyStore.defaultDirectory(environment: ["FV_HOME": "/tmp/x"]).path == "/tmp/x")
        #expect(TopologyStore.defaultDirectory(environment: [:]).path.hasSuffix("/Application Support/Ferrovisor"))
        #expect(TopologyStore.defaultDirectory(environment: ["FV_HOME": ""]).path.hasSuffix("/Application Support/Ferrovisor"))
    }
}
