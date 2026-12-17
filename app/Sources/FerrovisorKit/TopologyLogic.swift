import Foundation

// Étape 15g : modèle du graphe de l'éditeur de topologie (pur, testable). Les vues SwiftUI ne
// font que dessiner ce que ce fichier décrit ; la disposition est dans `TopologyLayout.swift`
// et les règles d'action dans `TopologyActions.swift`.

/// Genre d'un nœud du graphe.
public enum TopoKind: Equatable, Sendable {
    case internet, mac, iface, proxy, network, vm, tunnel
}

/// Teinte d'un nœud ou d'un lien (la vue la traduit en couleur ; clair et sombre).
public enum TopoTone: String, Equatable, Sendable {
    case neutral, blue, teal, orange, indigo, brown, green, red, purple, gray
}

/// État d'un nœud : détermine l'opacité et la pastille.
public enum TopoState: Equatable, Sendable {
    case on, off, starting, warning, error
}

public struct TopoNode: Equatable, Identifiable, Sendable {
    public var id: String
    public var kind: TopoKind
    public var title: String
    public var subtitle: String
    /// Nom d'un symbole SF.
    public var icon: String
    public var tone: TopoTone
    public var state: TopoState
    /// Pastilles de texte (« 2 redirections », « assistant absent »…).
    public var badges: [String]
    /// Phrase lue par VoiceOver.
    public var accessibility: String
    /// Colonne de la disposition : 0 Internet/Mac, 1 réseaux, 2 VM, 3 tunnels.
    public var column: Int
    /// Pour un réseau : son type. Pour une VM : son nom est `title`.
    public var networkKind: NetworkKind?
}

public enum TopoEdgeKind: Equatable, Sendable {
    /// Carte d'une VM branchée sur un réseau (VM → réseau).
    case nic(vm: String, index: UInt32)
    /// Interface du Mac → Internet.
    case uplink
    /// Réseau partagé → interface du Mac qui porte son NAT.
    case nat
    /// Réseau en pont → interface physique.
    case bridge
    /// Réseau hôte seul ou interne → le Mac.
    case hostLink
    /// Réseau → Mac par redirections de ports.
    case forwards
    /// Sortie imposée d'un réseau partagé (interface VPN ou proxy).
    case egress
    /// Tunnel → VM.
    case tunnel(id: String)
}

/// Pastille d'un lien de carte (câble, pare-feu, qualité du lien, sortie).
public struct TopoChip: Equatable, Sendable {
    public enum Role: Equatable, Sendable { case cable, firewall, shaping, egress }
    public var role: Role
    public var icon: String
    public var text: String
    public var tone: TopoTone
}

public struct TopoEdge: Equatable, Identifiable, Sendable {
    public var id: String
    public var from: String
    public var to: String
    public var kind: TopoEdgeKind
    public var tone: TopoTone
    /// Trait pointillé : lien conceptuel, débranché ou inactif.
    public var dashed: Bool
    /// Câble branché (liens de carte) ; faux : le lien est dessiné coupé.
    public var cableUp: Bool
    /// Texte court au milieu du lien (adresse IP, débit en direct).
    public var label: String
    public var chips: [TopoChip]
    /// Débit en direct (octets émis + reçus, en bit/s), seulement VM en marche.
    public var rateBps: UInt64
    /// 0 (silence) à 5 : paliers du débit, qui donnent l'épaisseur et l'animation.
    public var rateLevel: Int
    public var accessibility: String

    public var isNic: Bool { if case .nic = kind { return true } else { return false } }
    public var nicRef: (vm: String, index: UInt32)? {
        if case .nic(let vm, let i) = kind { return (vm, i) } else { return nil }
    }
}

public struct TopologyGraph: Equatable, Sendable {
    public var nodes: [TopoNode]
    public var edges: [TopoEdge]

    public init(nodes: [TopoNode], edges: [TopoEdge]) {
        self.nodes = nodes
        self.edges = edges
    }

    public func node(_ id: String) -> TopoNode? { nodes.first { $0.id == id } }

    /// Y a-t-il au moins un lien qui s'anime (débit non nul sur un câble branché) ?
    public var needsAnimation: Bool { edges.contains { $0.cableUp && $0.rateLevel > 0 } }

    public func edges(of nodeID: String) -> [TopoEdge] { edges.filter { $0.from == nodeID || $0.to == nodeID } }
}

/// Une VM telle que l'éditeur la voit (nom, état).
public struct TopoVM: Equatable {
    public var name: String
    public var state: VmState
    public init(name: String, state: VmState) {
        self.name = name
        self.state = state
    }
    public var isRunning: Bool { state == .running }
    public var isStopped: Bool { state == .stopped }
}

/// Tout ce qu'il faut pour dessiner le graphe : l'état déjà chargé par l'app.
public struct TopologyInput {
    public var networks: [NetworkSummary]
    public var vms: [TopoVM]
    public var nics: [String: [VmNic]]
    public var stats: [String: [NicStats]]
    public var interfaces: [NetInterface]
    public var tunnels: [String: [TunnelItem]]
    public var forwards: [PortForwardInfo]
    public var helperReady: Bool

    public init(
        networks: [NetworkSummary], vms: [TopoVM], nics: [String: [VmNic]], stats: [String: [NicStats]] = [:],
        interfaces: [NetInterface] = [], tunnels: [String: [TunnelItem]] = [:], forwards: [PortForwardInfo] = [],
        helperReady: Bool = false
    ) {
        self.networks = networks
        self.vms = vms
        self.nics = nics
        self.stats = stats
        self.interfaces = interfaces
        self.tunnels = tunnels
        self.forwards = forwards
        self.helperReady = helperReady
    }
}

public enum TopologyLogic {
    // MARK: Identifiants

    public static let internetID = "internet"
    public static let macID = "mac"
    public static func networkID(_ name: String) -> String { "net:" + name }
    public static func vmID(_ name: String) -> String { "vm:" + name }
    public static func ifaceID(_ name: String) -> String { "if:" + name }
    public static func proxyID(_ mode: String, _ host: String, _ port: UInt16) -> String { "proxy:\(mode):\(host):\(port)" }
    public static func tunnelID(_ id: String) -> String { "tun:" + id }
    public static func nicEdgeID(_ vm: String, _ index: UInt32) -> String { "nic:\(vm)#\(index)" }

    // MARK: Débit : paliers, épaisseur

    /// 0 : silence (< 1 kbit/s), 1 : < 100 kbit/s, 2 : < 1 Mbit/s, 3 : < 10 Mbit/s, 4 : < 100 Mbit/s, 5 : au-delà.
    /// Des paliers (pas la valeur) pilotent l'épaisseur : le lien ne « tremble » pas à chaque échantillon.
    public static func rateLevel(_ bps: UInt64) -> Int {
        switch bps {
        case 0..<1_000: return 0
        case 1_000..<100_000: return 1
        case 100_000..<1_000_000: return 2
        case 1_000_000..<10_000_000: return 3
        case 10_000_000..<100_000_000: return 4
        default: return 5
        }
    }

    public static func lineWidth(level: Int) -> Double {
        let table: [Double] = [1.5, 2, 3, 4.5, 6, 8]
        return table[max(0, min(5, level))]
    }

    /// Durée (en secondes) d'un cycle de l'animation des pointillés : plus le débit est fort, plus c'est rapide.
    public static func flowPeriod(level: Int) -> Double {
        let table: [Double] = [0, 3.0, 2.2, 1.5, 1.0, 0.6]
        return table[max(0, min(5, level))]
    }

    // MARK: Textes

    public static func vmStateTitle(_ s: VmState) -> String {
        switch s {
        case .stopped: return "Arrêtée"
        case .starting: return "Démarrage…"
        case .running: return "En marche"
        case .stopping: return "Arrêt…"
        case .error: return "En erreur"
        }
    }

    static func vmNodeState(_ s: VmState) -> TopoState {
        switch s {
        case .stopped: return .off
        case .starting, .stopping: return .starting
        case .running: return .on
        case .error: return .error
        }
    }

    public static func networkTone(_ kind: NetworkKind) -> TopoTone {
        switch kind {
        case .shared: return .blue
        case .internal: return .teal
        case .isolated: return .orange
        case .bridge: return .indigo
        case .hostOnly: return .brown
        }
    }

    public static func networkIcon(_ kind: NetworkKind) -> String {
        switch kind {
        case .shared: return "arrow.triangle.2.circlepath"
        case .internal: return "rectangle.connected.to.line.below"
        case .isolated: return "lock.shield"
        case .bridge: return "cable.connector.horizontal"
        case .hostOnly: return "desktopcomputer.and.arrow.down"
        }
    }

    /// `bridgeNNN` avec NNN ≥ 100 : pont créé par vmnet (le `bridge0` de Thunderbolt reste affiché).
    static func isVmnetBridge(_ name: String) -> Bool {
        guard name.hasPrefix("bridge"), let n = Int(name.dropFirst("bridge".count)) else { return false }
        return n >= 100
    }

    static func interfaceTone(_ kind: String) -> TopoTone {
        switch kind {
        case "wifi": return .blue
        case "ethernet": return .gray
        case "vpn", "tailscale": return .purple
        case "warp": return .orange
        default: return .gray
        }
    }

    // MARK: Construction

    public static func build(_ input: TopologyInput) -> TopologyGraph {
        var nodes: [TopoNode] = []
        var edges: [TopoEdge] = []
        let netByName = Dictionary(input.networks.map { ($0.name, $0) }, uniquingKeysWith: { a, _ in a })

        // Réseaux utilisés par chaque VM, pour les compteurs.
        var vmsOnNetwork: [String: [String]] = [:]
        for vm in input.vms {
            for n in input.nics[vm.name] ?? [] where !(vmsOnNetwork[n.network]?.contains(vm.name) ?? false) {
                vmsOnNetwork[n.network, default: []].append(vm.name)
            }
        }

        // --- Internet et le Mac
        nodes.append(
            TopoNode(
                id: internetID, kind: .internet, title: "Internet", subtitle: "", icon: "globe", tone: .neutral,
                state: .on, badges: [], accessibility: "Internet", column: 0, networkKind: nil))
        nodes.append(
            TopoNode(
                id: macID, kind: .mac, title: "Ce Mac", subtitle: "hôte des machines virtuelles", icon: "desktopcomputer",
                tone: .neutral, state: .on, badges: [], accessibility: "Ce Mac, hôte des machines virtuelles",
                column: 0, networkKind: nil))

        // --- Interfaces du Mac : celles qui ont un lien, plus celles que le graphe référence.
        var referenced = Set<String>()
        for n in input.networks where n.kind == .bridge { if let i = n.interface { referenced.insert(i) } }
        for list in input.nics.values {
            for nic in list where nic.egress.mode == "interface" { referenced.insert(nic.egress.host) }
        }
        let defaultIface = input.interfaces.first { $0.isDefault }?.name
        var ifaceNames = Set<String>()
        for i in input.interfaces {
            // Ponts créés par vmnet (`bridge100`, `bridge101`…) : déjà représentés par le réseau Hôte
            // seul (lien vers « Ce Mac ») ou appartenant à une autre app de virtualisation.
            let vmnetBridge = isVmnetBridge(i.name)
            let keep =
                i.up && !vmnetBridge && (i.isDefault || i.kind != "other") || referenced.contains(i.name)
            guard keep, ifaceNames.insert(i.name).inserted else { continue }
            let unusable = !i.up
            var badges: [String] = []
            if i.isDefault { badges.append("route par défaut") }
            nodes.append(
                TopoNode(
                    id: ifaceID(i.name), kind: .iface, title: i.label,
                    subtitle: unusable ? "sans lien" : (i.addresses.first ?? ""),
                    icon: NetworkLogic.interfaceIcon(i), tone: interfaceTone(i.kind), state: unusable ? .off : .on,
                    badges: badges,
                    accessibility: "Interface du Mac : \(i.label)" + (i.isDefault ? ", route par défaut" : "")
                        + (unusable ? ", sans lien" : ""),
                    column: 0, networkKind: nil))
            if i.up && (i.isDefault || ["vpn", "tailscale", "warp"].contains(i.kind)) {
                edges.append(
                    plainEdge(
                        "uplink:" + i.name, from: ifaceID(i.name), to: internetID, kind: .uplink, tone: .gray,
                        text: "Interface \(i.label) vers Internet"))
            }
        }
        // Interface référencée mais inconnue du système (débranchée, retirée) : nœud « absente ».
        for name in referenced.sorted() where !ifaceNames.contains(name) {
            ifaceNames.insert(name)
            nodes.append(
                TopoNode(
                    id: ifaceID(name), kind: .iface, title: name, subtitle: "introuvable", icon: "network",
                    tone: .gray, state: .error, badges: [], accessibility: "Interface \(name), introuvable",
                    column: 0, networkKind: nil))
        }

        // --- Sorties par proxy
        var proxies = Set<String>()
        for list in input.nics.values {
            for nic in list where nic.egress.mode == "socks5" || nic.egress.mode == "http" {
                let id = proxyID(nic.egress.mode, nic.egress.host, nic.egress.port)
                guard proxies.insert(id).inserted else { continue }
                nodes.append(
                    TopoNode(
                        id: id, kind: .proxy, title: NetworkLogic.egressTitle(nic.egress, interfaces: input.interfaces),
                        subtitle: "sortie imposée", icon: "arrow.triangle.branch", tone: .purple, state: .on, badges: [],
                        accessibility: "Proxy " + NetworkLogic.egressTitle(nic.egress, interfaces: input.interfaces),
                        column: 0, networkKind: nil))
                edges.append(
                    plainEdge(
                        "uplink:" + id, from: id, to: internetID, kind: .uplink, tone: .purple, text: "Proxy vers Internet"))
            }
        }

        // --- Réseaux
        for n in input.networks {
            let used = vmsOnNetwork[n.name] ?? []
            let fwds = input.forwards.filter { $0.network == n.name }
            var badges: [String] = []
            if !used.isEmpty { badges.append("\(used.count) VM") }
            if !fwds.isEmpty { badges.append("\(fwds.count) redirection\(fwds.count > 1 ? "s" : "")") }
            var state = TopoState.on
            if NetHelperLogic.needsHelper(n.kind) && !input.helperReady {
                badges.append("assistant requis")
                state = .warning
            }
            nodes.append(
                TopoNode(
                    id: networkID(n.name), kind: .network, title: n.name,
                    subtitle: NetworkLogic.kindTitle(n.kind) + (n.subnet.isEmpty ? "" : " · " + n.subnet),
                    icon: networkIcon(n.kind), tone: networkTone(n.kind), state: state, badges: badges,
                    accessibility: "Réseau \(n.name), \(NetworkLogic.kindTitle(n.kind))"
                        + (n.subnet.isEmpty ? "" : ", \(n.subnet)")
                        + (used.isEmpty ? ", aucune machine" : ", \(used.count) machine\(used.count > 1 ? "s" : "")")
                        + (state == .warning ? ", l'assistant réseau doit être installé" : ""),
                    column: 1, networkKind: n.kind))

            switch n.kind {
            case .shared:
                let target = defaultIface.map(ifaceID) ?? macID
                edges.append(
                    plainEdge(
                        "nat:" + n.name, from: networkID(n.name), to: nodes.contains { $0.id == target } ? target : macID,
                        kind: .nat, tone: .blue, text: "Réseau \(n.name), NAT par le Mac vers Internet"))
            case .bridge:
                if let i = n.interface {
                    edges.append(
                        plainEdge(
                            "bridge:" + n.name, from: networkID(n.name), to: ifaceID(i), kind: .bridge, tone: .indigo,
                            dashed: !input.helperReady,
                            text: "Réseau \(n.name), pont sur \(i)" + (input.helperReady ? "" : ", assistant absent")))
                }
            case .hostOnly:
                edges.append(
                    plainEdge(
                        "host:" + n.name, from: networkID(n.name), to: macID, kind: .hostLink, tone: .brown,
                        dashed: !input.helperReady,
                        text: "Réseau \(n.name), interface hôte seul du Mac"))
            case .internal, .isolated:
                if n.kind == .internal && !fwds.isEmpty {
                    edges.append(
                        plainEdge(
                            "fwd:" + n.name, from: networkID(n.name), to: macID, kind: .forwards, tone: .teal, dashed: true,
                            text: "Réseau \(n.name), \(fwds.count) redirection\(fwds.count > 1 ? "s" : "") vers le Mac"))
                }
            }
            if n.kind == .shared && !fwds.isEmpty {
                edges.append(
                    plainEdge(
                        "fwd:" + n.name, from: networkID(n.name), to: macID, kind: .forwards, tone: .blue, dashed: true,
                        text: "Réseau \(n.name), \(fwds.count) redirection\(fwds.count > 1 ? "s" : "") vers le Mac"))
            }
        }

        // --- Sortie imposée (par réseau et par cible, avec les VM concernées)
        var egressTargets: [String: (network: String, target: String, vms: [String])] = [:]
        for vm in input.vms {
            for nic in input.nics[vm.name] ?? [] where nic.egress.mode != "default" {
                let target =
                    nic.egress.mode == "interface"
                    ? ifaceID(nic.egress.host) : proxyID(nic.egress.mode, nic.egress.host, nic.egress.port)
                let key = nic.network + "→" + target
                var e = egressTargets[key] ?? (nic.network, target, [])
                if !e.vms.contains(vm.name) { e.vms.append(vm.name) }
                egressTargets[key] = e
            }
        }
        for (key, e) in egressTargets.sorted(by: { $0.key < $1.key }) where netByName[e.network] != nil {
            edges.append(
                plainEdge(
                    "egress:" + key, from: networkID(e.network), to: e.target, kind: .egress, tone: .purple, dashed: true,
                    text: "Sortie imposée du réseau \(e.network) pour \(e.vms.joined(separator: ", "))",
                    label: "sortie imposée · " + e.vms.joined(separator: ", ")))
        }

        // --- VM et leurs cartes
        for vm in input.vms {
            let list = input.nics[vm.name] ?? []
            let stats = input.stats[vm.name] ?? []
            var badges: [String] = []
            if list.isEmpty { badges.append("réseau historique") }
            let ips = list.compactMap { $0.ip }.filter { !$0.isEmpty }
            var subtitle = vmStateTitle(vm.state)
            if vm.isRunning, let ip = ips.first { subtitle += " · " + ip }
            let cut = list.filter(\.linkDown).count
            if cut > 0 { badges.append(cut > 1 ? "\(cut) câbles coupés" : "câble coupé") }
            nodes.append(
                TopoNode(
                    id: vmID(vm.name), kind: .vm, title: vm.name, subtitle: subtitle, icon: "display",
                    tone: vm.isRunning ? .green : .gray, state: vmNodeState(vm.state), badges: badges,
                    accessibility: "Machine virtuelle \(vm.name), \(vmStateTitle(vm.state))"
                        + (list.isEmpty ? ", réseau historique, sans carte Ferrovisor" : ", \(list.count) carte\(list.count > 1 ? "s" : "")"),
                    column: 2, networkKind: nil))
            for nic in list where netByName[nic.network] != nil {
                let st = vm.isRunning ? NetworkLogic.stats(for: nic.index, in: stats) : nil
                edges.append(nicEdge(vm: vm, nic: nic, stats: st, network: netByName[nic.network]!, many: list.count > 1,
                        interfaces: input.interfaces))
            }
        }

        // --- Tunnels
        for vm in input.vms {
            for t in input.tunnels[vm.name] ?? [] {
                let tone: TopoTone = t.isPublic ? .red : .purple
                nodes.append(
                    TopoNode(
                        id: tunnelID(t.id), kind: .tunnel, title: TunnelLogic.title(t),
                        subtitle: TunnelLogic.stateTitle(t.state), icon: t.isPublic ? "cloud" : "point.3.connected.trianglepath.dotted",
                        tone: tone,
                        state: t.state == "connected" ? .on : (t.state == "error" ? .error : (t.state == "stopped" ? .off : .starting)),
                        badges: t.isPublic ? ["public"] : ["tailnet"],
                        accessibility: "Tunnel \(TunnelLogic.title(t)) vers le port \(t.port) de \(vm.name), "
                            + TunnelLogic.stateTitle(t.state) + (t.isPublic ? ", public sur Internet" : ", réservé à votre tailnet"),
                        column: 3, networkKind: nil))
                edges.append(
                    plainEdge(
                        "tunnel:" + t.id, from: tunnelID(t.id), to: vmID(vm.name), kind: .tunnel(id: t.id), tone: tone,
                        dashed: t.state != "connected", text: "Tunnel vers le port \(t.port) de \(vm.name)",
                        label: "port \(t.port)"))
            }
        }
        return TopologyGraph(nodes: nodes, edges: edges)
    }

    private static func plainEdge(
        _ id: String, from: String, to: String, kind: TopoEdgeKind, tone: TopoTone, dashed: Bool = false, text: String,
        label: String = ""
    ) -> TopoEdge {
        TopoEdge(
            id: id, from: from, to: to, kind: kind, tone: tone, dashed: dashed, cableUp: true, label: label, chips: [],
            rateBps: 0, rateLevel: 0, accessibility: text)
    }

    static func nicEdge(
        vm: TopoVM, nic: VmNic, stats: NicStats?, network: NetworkSummary, many: Bool, interfaces: [NetInterface]
    ) -> TopoEdge {
        var chips: [TopoChip] = []
        if nic.linkDown {
            chips.append(.init(role: .cable, icon: "cable.connector.slash", text: "Câble débranché", tone: .orange))
        }
        let template = nic.firewallTemplate
        if template != "allow_all" && !(template == nil && nic.firewallRules == 0) {
            chips.append(
                .init(
                    role: .firewall, icon: "flame",
                    text: "Pare-feu : " + NetworkLogic.firewallTitle(template: template, rules: nic.firewallRules),
                    tone: template == "cut" ? .red : .orange))
        }
        if !NetworkLogic.isShapeNone(nic.shaping) {
            chips.append(
                .init(role: .shaping, icon: "speedometer", text: "Lien : " + nic.shaping.label, tone: .indigo))
        }
        if nic.egress.mode != "default" {
            chips.append(
                .init(
                    role: .egress, icon: "lock.shield", text: "Sortie : " + NetworkLogic.egressTitle(nic.egress, interfaces: interfaces),
                    tone: .purple))
        }
        let rate = (stats?.outBps ?? 0) + (stats?.inBps ?? 0)
        let level = nic.linkDown ? 0 : rateLevel(rate)
        var label = ""
        if vm.isRunning && !nic.linkDown && rate >= 1_000 {
            label = NetworkLogic.rateText(rate)
        } else if let ip = nic.ip, !ip.isEmpty {
            label = ip
        } else if many {
            label = "carte \(nic.index + 1)"
        }
        var say =
            "Carte \(nic.index + 1) de \(vm.name) sur le réseau \(nic.network), "
            + (nic.linkDown ? "câble débranché" : "câble branché")
        for c in chips where c.role != .cable { say += ", " + c.text.lowercasedFirst() }
        if let ip = nic.ip, !ip.isEmpty { say += ", adresse \(ip)" }
        if vm.isRunning && !nic.linkDown { say += ", débit " + NetworkLogic.rateText(rate) }
        return TopoEdge(
            id: nicEdgeID(vm.name, nic.index), from: vmID(vm.name), to: networkID(nic.network),
            kind: .nic(vm: vm.name, index: nic.index), tone: networkTone(network.kind), dashed: nic.linkDown,
            cableUp: !nic.linkDown, label: label, chips: chips, rateBps: rate, rateLevel: level, accessibility: say)
    }
}

extension String {
    fileprivate func lowercasedFirst() -> String {
        guard let f = first else { return self }
        return f.lowercased() + dropFirst()
    }
}
