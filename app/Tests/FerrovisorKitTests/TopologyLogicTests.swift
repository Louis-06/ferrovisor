import Foundation
import Testing

@testable import FerrovisorKit

/// Constructeurs communs aux tests de l'éditeur de topologie.
enum TopoFixtures {
    static func net(_ name: String, _ kind: NetworkKind = .shared, iface: String? = nil) -> NetworkSummary {
        NetworkSummary(
            name: name, kind: kind, subnet: kind == .bridge ? "" : "10.0.2.0/24", dhcp: true, cards: 0, leases: 0,
            reservations: [], interface: iface, bpfFallback: false)
    }

    static let noShape = ShapeInfo(
        profile: "none", label: "Aucun",
        out: ShapeDirInfo(latencyMs: 0, jitterMs: 0, lossPct: 0, rateKbit: 0, duplicatePct: 0, reorderPct: 0),
        inn: ShapeDirInfo(latencyMs: 0, jitterMs: 0, lossPct: 0, rateKbit: 0, duplicatePct: 0, reorderPct: 0))

    static func egress(_ mode: String = "default", host: String = "", port: UInt16 = 0) -> EgressInfo {
        EgressInfo(mode: mode, host: host, port: port, user: nil, dns: nil, label: "", hasPassword: false)
    }

    static func nic(
        _ i: UInt32, _ network: String, ip: String? = "10.0.2.101", down: Bool = false, template: String? = "allow_all",
        rules: UInt32 = 0, shape: ShapeInfo? = nil, egress e: EgressInfo? = nil
    ) -> VmNic {
        VmNic(
            index: i, network: network, mac: "52:54:00:00:00:0\(i)", ip: ip, linkDown: down, firewallTemplate: template,
            firewallRules: rules, shaping: shape ?? noShape, egress: e ?? egress())
    }

    static func iface(_ name: String, _ kind: String, label: String, up: Bool = true, def: Bool = false) -> NetInterface {
        NetInterface(name: name, kind: kind, label: label, up: up, addresses: up ? ["192.168.1.10"] : [], isDefault: def)
    }

    static func stats(_ vm: String, _ i: UInt32, out: UInt64, inn: UInt64) -> NicStats {
        NicStats(
            network: "partage", vm: vm, nic: i, mac: "", ip: nil, linkUp: true, outFrames: 0, outBytes: 0, inFrames: 0,
            inBytes: 0, dropsQueue: 0, dropsLink: 0, dropsFirewall: 0, outBps: out, inBps: inn, historyOut: [],
            historyIn: [], connections: 0, flows: [],
            firewall: FirewallInfo(
                template: nil, defaultIn: "allow", defaultOut: "allow", blockOther: false, rules: [], blockedTotal: 0,
                defaultInBlocked: 0, defaultOutBlocked: 0, otherBlocked: 0),
            shaping: nil, egress: nil)
    }

    static func tunnel(_ vm: String, nic: UInt32 = 0, id: String = "t1", pub: Bool = true, state: String = "connected") -> TunnelItem {
        TunnelItem(
            id: id, vm: vm, nic: nic, kind: pub ? "cloudflare-quick" : "tailscale-serve", hostname: nil, mode: nil,
            listenPort: nil, port: 8080, httpsBackend: false, autostart: true, state: state, url: nil, detail: "",
            restarts: 0, vmRunning: true, toolOk: true, toolProblem: nil, hasToken: false, isPublic: pub, warning: nil,
            serviceHint: nil, logPath: "")
    }

    static func fwd(_ network: String, port: UInt16 = 8080) -> PortForwardInfo {
        PortForwardInfo(
            network: network, proto: "tcp", listen: "127.0.0.1", port: port, target: "web", targetPort: 80, owner: nil,
            active: true, targetIp: nil, message: "active", accepted: 0, activeConns: 0, bytesIn: 0, bytesOut: 0)
    }
}

@Suite struct TopologyLogicTests {
    typealias F = TopoFixtures

    /// Mac typique : Wi-Fi par défaut, Ethernet USB sans lien, WARP et Tailscale.
    private var interfaces: [NetInterface] {
        [
            F.iface("en0", "wifi", label: "Wi-Fi (en0)", def: true),
            F.iface("en7", "ethernet", label: "Ethernet USB (en7)", up: false),
            F.iface("utun6", "warp", label: "Cloudflare WARP (utun6)"),
            F.iface("utun4", "tailscale", label: "Tailscale (utun4)"),
            F.iface("bridge100", "bridge", label: "Pont (bridge100)"),
            F.iface("bridge0", "bridge", label: "Thunderbolt Bridge (bridge0)"),
        ]
    }

    private func sample(running: Bool = true) -> TopologyInput {
        TopologyInput(
            networks: [F.net("partage"), F.net("lab", .internal), F.net("hote", .hostOnly), F.net("pontwifi", .bridge, iface: "en0")],
            vms: [
                TopoVM(name: "web", state: running ? .running : .stopped), TopoVM(name: "vieux", state: .stopped),
            ],
            nics: ["web": [F.nic(0, "partage"), F.nic(1, "lab", ip: "10.0.3.5")], "vieux": []],
            stats: running ? ["web": [F.stats("web", 0, out: 2_000_000, inn: 3_000_000)]] : [:],
            interfaces: interfaces, tunnels: ["web": [F.tunnel("web")]], forwards: [F.fwd("lab")], helperReady: true)
    }

    @Test func noeudsDuGraphe() {
        let g = TopologyLogic.build(sample())
        let ids = Set(g.nodes.map(\.id))
        #expect(ids.isSuperset(of: ["internet", "mac", "net:partage", "net:lab", "net:hote", "net:pontwifi", "vm:web", "vm:vieux", "tun:t1"]))
        // Interfaces : Wi-Fi, WARP, Tailscale (avec lien) ; l'Ethernet USB sans lien et non référencé est omis.
        #expect(ids.contains("if:en0") && ids.contains("if:utun6") && ids.contains("if:utun4"))
        #expect(!ids.contains("if:en7"))
        // Pont vmnet de l'hôte seul : représenté par le lien réseau → « Ce Mac », pas en interface.
        #expect(!ids.contains("if:bridge100"))
        #expect(ids.contains("if:bridge0"))
        #expect(Set(g.nodes.map(\.id)).count == g.nodes.count, "identifiants uniques")
        #expect(g.node("net:partage")?.tone == .blue)
        #expect(g.node("net:lab")?.tone == .teal)
        #expect(g.node("net:hote")?.tone == .brown)
        #expect(g.node("net:pontwifi")?.tone == .indigo)
        #expect(g.node("vm:web")?.state == .on && g.node("vm:vieux")?.state == .off)
        #expect(g.node("vm:vieux")!.badges.contains("réseau historique"))
        #expect(g.node("vm:web")!.subtitle == "En marche · 10.0.2.101")
        #expect(g.node("tun:t1")!.badges == ["public"])
        #expect(g.node("net:lab")!.badges.contains("1 redirection"))
        #expect(g.node("net:partage")!.badges == ["1 VM"])
    }

    @Test func colonnes() {
        let g = TopologyLogic.build(sample())
        #expect(g.nodes.filter { $0.kind == .network }.allSatisfy { $0.column == 1 })
        #expect(g.nodes.filter { $0.kind == .vm }.allSatisfy { $0.column == 2 })
        #expect(g.nodes.filter { $0.kind == .tunnel }.allSatisfy { $0.column == 3 })
        #expect(g.nodes.filter { [.internet, .mac, .iface, .proxy].contains($0.kind) }.allSatisfy { $0.column == 0 })
    }

    @Test func liensEntreReseauxEtMac() {
        let g = TopologyLogic.build(sample())
        func edge(_ id: String) -> TopoEdge? { g.edges.first { $0.id == id } }
        #expect(edge("nat:partage")?.to == "if:en0", "le NAT passe par l'interface de la route par défaut")
        #expect(edge("bridge:pontwifi")?.to == "if:en0")
        #expect(edge("host:hote")?.to == "mac")
        #expect(edge("fwd:lab")?.kind == .forwards)
        #expect(edge("uplink:en0")?.to == "internet")
        #expect(edge("uplink:utun6") != nil && edge("uplink:utun4") != nil)
        #expect(edge("uplink:en7") == nil)
        #expect(edge("tunnel:t1")?.from == "tun:t1" && edge("tunnel:t1")?.to == "vm:web")
        // Tous les liens relient des nœuds qui existent.
        let ids = Set(g.nodes.map(\.id))
        #expect(g.edges.allSatisfy { ids.contains($0.from) && ids.contains($0.to) })
    }

    @Test func lienDeCarteEtDebit() {
        let g = TopologyLogic.build(sample())
        let e = g.edges.first { $0.id == "nic:web#0" }!
        #expect(e.from == "vm:web" && e.to == "net:partage")
        #expect(e.nicRef?.vm == "web" && e.nicRef?.index == 0)
        #expect(e.rateBps == 5_000_000 && e.rateLevel == 3)
        #expect(e.label == "5,0 Mbit/s")
        #expect(e.cableUp && !e.dashed && e.chips.isEmpty)
        #expect(g.needsAnimation)
        // La carte sans statistiques affiche son adresse et ne s'anime pas.
        let e1 = g.edges.first { $0.id == "nic:web#1" }!
        #expect(e1.rateLevel == 0 && e1.label == "10.0.3.5")
        // VM arrêtée : aucun débit, aucune animation.
        let stopped = TopologyLogic.build(sample(running: false))
        #expect(!stopped.needsAnimation)
        #expect(stopped.edges.first { $0.id == "nic:web#0" }!.rateBps == 0)
    }

    @Test func cableCoupePareFeuQualiteSortie() {
        var input = sample()
        let shape = ShapeInfo(
            profile: "3g", label: "3G", out: F.noShape.out, inn: F.noShape.inn)
        input.nics["web"] = [
            F.nic(0, "partage", down: true, template: "internet_only", shape: shape, egress: F.egress("interface", host: "utun4")),
            F.nic(1, "lab", template: nil, rules: 2),
        ]
        let g = TopologyLogic.build(input)
        let e = g.edges.first { $0.id == "nic:web#0" }!
        #expect(!e.cableUp && e.dashed && e.rateLevel == 0, "câble coupé : pas d'animation")
        #expect(e.chips.map(\.role) == [.cable, .firewall, .shaping, .egress])
        #expect(e.chips[1].text == "Pare-feu : Internet seulement")
        #expect(e.chips[2].text == "Lien : 3G")
        #expect(e.chips[3].text.contains("Tailscale"))
        #expect(e.accessibility.contains("câble débranché") && e.accessibility.contains("pare-feu"))
        let e1 = g.edges.first { $0.id == "nic:web#1" }!
        #expect(e1.chips.map(\.role) == [.firewall])
        #expect(e1.chips[0].text == "Pare-feu : Personnalisé (2 règles)")
        // Sortie imposée : lien conceptuel du réseau vers l'interface Tailscale.
        let eg = g.edges.first { $0.kind == .egress }!
        #expect(eg.from == "net:partage" && eg.to == "if:utun4" && eg.dashed)
        #expect(eg.label.contains("web"))
        #expect(g.node("vm:web")!.badges.contains("câble coupé"))
    }

    @Test func proxyDevientUnNoeud() {
        var input = sample()
        input.nics["web"] = [F.nic(0, "partage", egress: F.egress("socks5", host: "127.0.0.1", port: 1080))]
        let g = TopologyLogic.build(input)
        let p = g.nodes.first { $0.kind == .proxy }!
        #expect(p.id == "proxy:socks5:127.0.0.1:1080" && p.title == "SOCKS5 127.0.0.1:1080")
        #expect(g.edges.contains { $0.kind == .egress && $0.to == p.id })
        #expect(g.edges.contains { $0.id == "uplink:" + p.id && $0.to == "internet" })
    }

    @Test func assistantAbsentEtInterfaceIntrouvable() {
        var input = sample()
        input.helperReady = false
        input.networks.append(F.net("usb", .bridge, iface: "en9"))
        let g = TopologyLogic.build(input)
        #expect(g.node("net:pontwifi")!.state == .warning && g.node("net:pontwifi")!.badges.contains("assistant requis"))
        #expect(g.edges.first { $0.id == "bridge:pontwifi" }!.dashed)
        #expect(g.node("net:partage")!.state == .on)
        let missing = g.node("if:en9")!
        #expect(missing.state == .error && missing.subtitle == "introuvable")
        #expect(g.edges.first { $0.id == "bridge:usb" }?.to == "if:en9")
    }

    @Test func interfaceReferenceeSansLienAffichee() {
        var input = sample()
        input.networks.append(F.net("usb", .bridge, iface: "en7"))
        let g = TopologyLogic.build(input)
        #expect(g.node("if:en7")?.state == .off && g.node("if:en7")?.subtitle == "sans lien")
        #expect(g.edges.first { $0.id == "uplink:en7" } == nil)
    }

    @Test func graphePresqueVide() {
        let g = TopologyLogic.build(TopologyInput(networks: [], vms: [], nics: [:]))
        #expect(g.nodes.map(\.id) == ["internet", "mac"] && g.edges.isEmpty)
        let layout = TopologyLayout.automatic(g)
        #expect(layout.count == 2)
    }

    @Test func nicSurReseauSupprimeEstIgnoree() {
        var input = sample()
        input.nics["web"] = [F.nic(0, "disparu")]
        let g = TopologyLogic.build(input)
        #expect(g.edges.allSatisfy { $0.nicRef == nil })
    }

    @Test func paliersDeDebit() {
        #expect(TopologyLogic.rateLevel(0) == 0 && TopologyLogic.rateLevel(999) == 0)
        #expect(TopologyLogic.rateLevel(1_000) == 1 && TopologyLogic.rateLevel(99_999) == 1)
        #expect(TopologyLogic.rateLevel(100_000) == 2 && TopologyLogic.rateLevel(999_999) == 2)
        #expect(TopologyLogic.rateLevel(1_000_000) == 3)
        #expect(TopologyLogic.rateLevel(50_000_000) == 4)
        #expect(TopologyLogic.rateLevel(1_000_000_000) == 5)
        let widths = (0...5).map { TopologyLogic.lineWidth(level: $0) }
        #expect(widths == widths.sorted() && Set(widths).count == 6, "l'épaisseur croît avec le débit")
        #expect(TopologyLogic.lineWidth(level: 99) == widths.last)
        #expect(TopologyLogic.flowPeriod(level: 0) == 0)
        #expect(TopologyLogic.flowPeriod(level: 5) < TopologyLogic.flowPeriod(level: 1))
    }

    @Test func accessibilite() {
        let g = TopologyLogic.build(sample())
        #expect(g.node("vm:web")!.accessibility.hasPrefix("Machine virtuelle web, En marche, 2 cartes"))
        #expect(g.node("vm:vieux")!.accessibility.contains("réseau historique"))
        #expect(g.node("net:hote")!.accessibility.contains("Hôte seul"))
        #expect(g.node("tun:t1")!.accessibility.contains("public sur Internet"))
        #expect(g.edges.allSatisfy { !$0.accessibility.isEmpty })
        #expect(g.nodes.allSatisfy { !$0.accessibility.isEmpty })
    }
}
