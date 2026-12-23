import FerrovisorKit
import SwiftUI

/// Panneau de droite : détails de ce qui est sélectionné (VM, réseau, carte), avec ses actions.
struct TopologyInspector: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        let ui = model.topology
        ScrollView {
            VStack(alignment: .leading, spacing: 10) {
                if let id = ui.selection, let e = ui.graph.edges.first(where: { $0.id == id }) {
                    edgeDetail(e)
                } else if let id = ui.selection, let n = ui.graph.node(id) {
                    nodeDetail(n)
                } else {
                    intro
                }
            }
            .padding(14)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .background(Color(nsColor: .windowBackgroundColor))
    }

    private var intro: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Topologie du réseau").font(.title3.bold())
            Text("Internet et le Mac à gauche, les réseaux au milieu, les machines virtuelles à droite. Cliquez un élément pour le détailler.")
                .font(.callout).foregroundStyle(.secondary)
            Group {
                Label("Tirez le rond au bout d'un lien jusqu'à un autre réseau pour déplacer la carte (VM arrêtée).", systemImage: "arrow.left.and.right")
                Label("Tirez le « + » sous une VM jusqu'à un réseau pour ajouter une carte.", systemImage: "plus.circle")
                Label("Clic droit sur un lien : câble, pare-feu, qualité, capture.", systemImage: "cursorarrow.click.2")
                Label("L'épaisseur et le mouvement d'un lien montrent le débit en direct.", systemImage: "waveform.path")
            }
            .font(.callout)
            legend
        }
    }

    private var legend: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("Types de réseau").font(.headline).padding(.top, 6)
            ForEach([NetworkKind.shared, .internal, .isolated, .bridge, .hostOnly], id: \.self) { k in
                Label {
                    Text(networkKindTitle(kind: k))
                } icon: {
                    Image(systemName: topologyNetworkIcon(kind: k)).foregroundStyle(topologyNetworkTone(kind: k).color)
                }
                .font(.callout)
            }
            Text("Liens : trait plein = câble branché ; pointillé orange = câble coupé ; pointillé gris = lien conceptuel (pont sans assistant, redirections, sortie imposée).")
                .font(.caption).foregroundStyle(.secondary).padding(.top, 4)
        }
    }

    // MARK: Nœud

    @ViewBuilder private func nodeDetail(_ n: TopoNode) -> some View {
        HStack(spacing: 8) {
            Image(systemName: n.icon).font(.title2).foregroundStyle(n.tone == .neutral ? Color.secondary : n.tone.color)
            VStack(alignment: .leading) {
                Text(networkLabel(n.title)).font(.title3.bold())
                if !n.subtitle.isEmpty { Text(n.subtitle).font(.callout).foregroundStyle(.secondary) }
            }
        }
        switch n.kind {
        case .vm: vmDetail(n)
        case .network: networkDetail(n)
        case .tunnel:
            Text(n.accessibility).font(.callout)
            Text("Gérez-le dans la fiche de la VM, section « Tunnels ».").font(.callout).foregroundStyle(.secondary)
        case .internet:
            Text("Le réseau extérieur. Les réseaux Partagés y accèdent par le Mac (NAT) ; une sortie imposée peut passer par un VPN ou un proxy.")
                .font(.callout).foregroundStyle(.secondary)
        case .mac:
            Text("Votre Mac héberge les machines virtuelles. Les réseaux « Hôte seul » ont une interface côté Mac ; les redirections de ports (pointillés) exposent des services de VM sur 127.0.0.1.")
                .font(.callout).foregroundStyle(.secondary)
        case .iface:
            Text(n.accessibility).font(.callout)
            if let net = model.networkUI.networks.first(where: { $0.interface == n.id.dropFirst(3).description }) {
                Text("Pont utilisé par le réseau « \(net.name) ».").font(.callout).foregroundStyle(.secondary)
            }
        case .proxy:
            Text("Les VM concernées sortent par ce proxy, jamais autrement : s'il ne répond plus, leur trafic est bloqué.")
                .font(.callout).foregroundStyle(.secondary)
        }
    }

    @ViewBuilder private func vmDetail(_ n: TopoNode) -> some View {
        let nics = model.networkUI.nics[n.title] ?? []
        if nics.isEmpty {
            Text(networkLegacyNotice()).font(.callout).foregroundStyle(.secondary)
        }
        ForEach(nics, id: \.index) { nic in
            let edgeID = topologyNicEdgeId(vm: n.title, index: nic.index)
            Button {
                model.topology.selection = edgeID
            } label: {
                HStack {
                    Image(systemName: nic.linkDown ? "cable.connector.slash" : "cable.connector")
                        .foregroundStyle(nic.linkDown ? .orange : .secondary)
                    Text(networkNicText(nic: nic)).lineLimit(1)
                    Spacer()
                }
            }
            .buttonStyle(.plain)
        }
        Text(vmNote(n)).font(.callout).foregroundStyle(.secondary)
        HStack {
            Menu("Ajouter une carte sur") {
                ForEach(model.networkUI.networks.map(\.name), id: \.self) { net in
                    Button(networkLabel(net)) { Task { await model.topologyAdd(vm: n.title, to: net) } }
                }
            }
            Button("Capturer…") { openWindow(id: "capture", value: CaptureWindowTarget(vm: n.title)) }
                .disabled(nics.isEmpty)
        }
    }

    private func vmNote(_ n: TopoNode) -> String {
        let running = model.vms.first { $0.name == n.title }?.state == .running
        return running
            ? String(localized: "VM en marche : le câble se coupe à chaud, mais on ne déplace ni n'ajoute de carte (arrêtez la VM).")
            : String(localized: "VM arrêtée : tirez le rond d'un lien vers un autre réseau pour déplacer une carte.")
    }

    @ViewBuilder private func networkDetail(_ n: TopoNode) -> some View {
        if let kind = n.networkKind {
            Text(networkKindExplanation(kind: kind)).font(.callout).foregroundStyle(.secondary)
        }
        let vms = model.vmsUsing(network: n.title)
        Text(vms.isEmpty ? String(localized: "Aucune machine branchée.") : String(localized: "Machines : \(vms.joined(separator: ", "))")).font(.callout)
        if !n.badges.isEmpty { Text(n.badges.joined(separator: " · ")).font(.callout).foregroundStyle(.secondary) }
        HStack {
            Button("Capturer…") { openWindow(id: "capture", value: CaptureWindowTarget(network: n.title)) }
            Button("Détails…") {
                model.networkUI.selected = n.title
                openWindow(id: "networks")
            }
        }
        Button("Supprimer le réseau…", role: .destructive) { model.topologyAskDeleteNetwork(n.title) }
        if let s = model.networkUI.networks.first(where: { $0.name == n.title }),
            let b = networkDeleteBlock(network: s, usedBy: vms)
        {
            Text(b).font(.caption).foregroundStyle(.secondary)
        }
    }

    // MARK: Lien de carte

    @ViewBuilder private func edgeDetail(_ e: TopoEdge) -> some View {
        if let ref = e.nicRef, let nic = model.networkUI.nics[ref.vm]?.first(where: { $0.index == ref.index }) {
            Text("Carte \(Int(nic.index) + 1) de « \(ref.vm) »").font(.title3.bold())
            Text(networkNicText(nic: nic)).font(.callout).foregroundStyle(.secondary)
            Label(networkLinkText(down: nic.linkDown), systemImage: nic.linkDown ? "cable.connector.slash" : "cable.connector")
                .foregroundStyle(nic.linkDown ? .orange : .primary)
            ForEach(Array(e.chips.filter { $0.role != .cable }.enumerated()), id: \.offset) { _, c in
                Label(c.text, systemImage: c.icon).font(.callout)
            }
            HStack {
                Button(networkCutButtonTitle(down: nic.linkDown)) {
                    Task { await model.topologyToggleCable(vm: ref.vm, index: ref.index) }
                }
                Button("Pare-feu…") { Task { await model.topologyOpenFirewall(vm: ref.vm, index: ref.index) } }
            }
            HStack {
                Menu("Qualité du lien") {
                    ForEach(networkShapeProfileOrder(), id: \.self) { id in
                        Button(networkShapeProfileTitle(id: id)) {
                            Task { await model.setShapeProfile(ref.vm, index: ref.index, profile: id) }
                        }
                    }
                    Divider()
                    Button("Personnalisé…") { model.topologyOpenShape(vm: ref.vm, index: ref.index) }
                }
                Button("Capturer…") { openWindow(id: "capture", value: CaptureWindowTarget(vm: ref.vm)) }
            }
            Menu("Déplacer la carte vers") {
                ForEach(model.networkUI.networks.map(\.name).filter { $0 != nic.network }, id: \.self) { n in
                    Button(networkLabel(n)) { Task { await model.topologyMove(vm: ref.vm, index: ref.index, to: n) } }
                }
            }
            Button("Retirer cette carte…", role: .destructive) { model.topologyAskRemoveNic(vm: ref.vm, index: ref.index) }
            if let stats = (model.networkUI.stats[ref.vm] ?? []).first { $0.nic == ref.index } {
                Divider()
                NicStatsView(stats: stats)
            } else if model.vms.first(where: { $0.name == ref.vm })?.state != .running {
                Text("Les statistiques en direct s'affichent quand la VM tourne.").font(.caption).foregroundStyle(.secondary)
            }
        } else {
            Text(e.accessibility).font(.callout)
        }
    }
}
