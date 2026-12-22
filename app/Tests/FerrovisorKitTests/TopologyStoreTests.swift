import Foundation
import Testing

@testable import FerrovisorKit

/// Étape 19h, lot 2 : la logique de la topologie est en Rust (`cargo test -p fv-core topology`).
/// Ici : ce qui reste en Swift (fichier de positions) et le branchement vers Rust.
@Suite struct TopologyStoreTests {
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

    @Test func formatDuFichier() throws {
        // Le format des positions ne change pas : {"x":…,"y":…}.
        let json = Data(#"{"moved":{"vm:a":{"x":10.5,"y":20}},"zoom":0.8}"#.utf8)
        let s = try JSONDecoder().decode(TopologyStore.self, from: json)
        #expect(s.moved["vm:a"] == TopoPoint(x: 10.5, y: 20) && s.zoom == 0.8)
    }

    @Test func dossierDeDonnees() {
        #expect(TopologyStore.defaultDirectory(environment: ["FV_HOME": "/tmp/x"]).path == "/tmp/x")
        #expect(TopologyStore.defaultDirectory(environment: [:]).path.hasSuffix("/Application Support/Ferrovisor"))
        #expect(TopologyStore.defaultDirectory(environment: ["FV_HOME": ""]).path.hasSuffix("/Application Support/Ferrovisor"))
    }
}

/// Le branchement : l'app appelle Rust et en reçoit un graphe, des positions et des verdicts utilisables.
@Suite struct TopologyBindingTests {
    private func input() -> TopologyInput {
        let net = NetworkSummary(
            name: "partage", kind: .shared, subnet: "10.0.2.0/24", dhcp: true, cards: 0, leases: 0, reservations: [],
            interface: nil, bpfFallback: false)
        let none = ShapeDirInfo(latencyMs: 0, jitterMs: 0, lossPct: 0, rateKbit: 0, duplicatePct: 0, reorderPct: 0)
        let nic = VmNic(
            index: 0, network: "partage", mac: "52:54:00:00:00:00", ip: "10.0.2.101", linkDown: false,
            firewallTemplate: "allow_all", firewallRules: 0,
            shaping: ShapeInfo(profile: "none", label: "Aucun", out: none, inn: none),
            egress: EgressInfo(mode: "default", host: "", port: 0, user: nil, dns: nil, label: "", hasPassword: false))
        return TopologyInput(
            networks: [net], vms: [TopoVm(name: "web", state: .stopped)], nics: ["web": [nic]], stats: [:],
            interfaces: [], tunnels: [:], forwards: [], helperReady: true)
    }

    @Test func grapheDispositionEtClic() {
        let g = topologyBuild(input: input())
        #expect(g.nodes.map(\.id) == ["internet", "mac", "net:partage", "vm:web"])
        #expect(g.node("vm:web")?.subtitle == "Arrêtée")
        #expect(g.edges.first { $0.id == "nic:web#0" }?.nicRef?.index == 0)
        #expect(!g.needsAnimation)
        let p = topologyAutomatic(graph: g)
        #expect(p.count == g.nodes.count)
        let c = p["net:partage"]!
        #expect(topologyNodeAt(point: c, graph: g, positions: p, excluding: nil)?.id == "net:partage")
        #expect(topologyNodeAt(point: c, graph: g, positions: p, excluding: "net:partage") == nil)
        let ends = topologyEdgeEnds(graph: g, positions: p)
        #expect(ends["nic:web#0"] != nil)
    }

    @Test func reglesEtTextes() {
        let vm = TopoVm(name: "web", state: .running)
        let v = topologyInspect(nics: [])
        #expect(!v.allowed && v.refusal?.contains("réseau historique") == true)
        let g = topologyBuild(input: input())
        let r = topologyDropAction(
            vm: vm, nics: input().nics["web"]!, existing: nil, dropNode: g.node("net:partage"), networks: input().networks,
            tunnels: [], helperReady: true)
        guard case .refused(let msg) = r.drop else { Issue.record("refus attendu"); return }
        #expect(msg.contains("arrêtez-la") && r.verdict.refusal == msg)
        #expect(topologyAddDone(vm: "web", to: "lab") == "Nouvelle carte de « web » branchée sur « lab ».")
        #expect(topologyClampZoom(zoom: 9) == 2.0)
        #expect(topologyLineWidth(level: 99) == topologyLineWidth(level: 5))
    }
}
