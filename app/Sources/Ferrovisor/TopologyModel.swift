import FerrovisorKit
import Foundation
import Observation

/// Quelle fenêtre présente les feuilles partagées (pare-feu, qualité du lien, proxy, nouveau réseau) :
/// la même feuille ne doit pas s'ouvrir dans deux fenêtres à la fois.
enum SheetOrigin { case standard, topology }

/// État de la fenêtre « Topologie du réseau » (thread principal). Les données (réseaux, cartes,
/// statistiques, tunnels) vivent déjà dans `NetworkUI` et `TunnelUI` ; ici seulement le graphe
/// calculé, les positions, la sélection et les gestes en cours.
@MainActor @Observable
final class TopologyUI {
    var graph = TopologyGraph(nodes: [], edges: [], needsAnimation: false)
    /// Positions finales (automatiques, superposées aux positions déplacées).
    var positions: [String: TopoPoint] = [:]
    var store = TopologyStore()
    @ObservationIgnored var storeDir = TopologyStore.defaultDirectory()
    var selection: String?
    var zoom = 1.0
    var notice: Notice?
    var confirm: Confirm?
    var drag: LinkDrag?
    /// Nœud en cours de déplacement (les positions suivent le pointeur).
    var movingNode: String?
    @ObservationIgnored var loadedStore = false
    /// Taille visible du canevas (pour « Ajuster »).
    @ObservationIgnored var viewport = CGSize.zero
    /// Zoom automatique (« Ajuster », ou aucune disposition mémorisée) : suit la taille de la fenêtre
    /// jusqu'à ce que l'utilisateur zoome lui-même.
    @ObservationIgnored var autoFit = false

    struct Notice: Equatable, Identifiable {
        var id = UUID()
        var text: String
        var isError: Bool
    }

    enum Confirm: Identifiable, Equatable {
        case removeNic(vm: String, index: UInt32)
        case deleteNetwork(String)
        var id: String {
            switch self {
            case .removeNic(let vm, let i): return "nic:\(vm)#\(i)"
            case .deleteNetwork(let n): return "net:" + n
            }
        }
    }

    /// Lien en cours de tirage depuis une VM : `existing` = carte déplacée, `nil` = nouvelle carte.
    struct LinkDrag: Equatable {
        var vm: String
        var existing: UInt32?
        var from: TopoPoint
        var to: TopoPoint
        var targetID: String?
        var verdict: TopoVerdict?
    }

    func say(_ text: String, error: Bool = false) { notice = Notice(text: text, isError: error) }
}

extension AppModel {
    func topologyInput() -> TopologyInput {
        let ui = networkUI
        return TopologyInput(
            networks: ui.networks, vms: vms.map { TopoVm(name: $0.name, state: $0.state) }, nics: ui.nics,
            stats: ui.stats.mapValues { $0.map { TopoStat(nic: $0.nic, outBps: $0.outBps, inBps: $0.inBps) } },
            interfaces: ui.interfaces, tunnels: tunnelUI.tunnels, forwards: ui.forwards,
            helperReady: ui.helper?.ready == true)
    }

    /// Recalcule le graphe et les positions à partir des données déjà chargées (sans accès au cœur).
    func rebuildTopology() {
        let t = topology
        if !t.loadedStore {
            t.loadedStore = true
            t.store = TopologyStore.load(from: t.storeDir)
            t.zoom = t.store.zoom
            t.autoFit = !FileManager.default.fileExists(
                atPath: t.storeDir.appendingPathComponent(TopologyStore.fileName).path)
        }
        let g = topologyBuild(input: topologyInput())
        if g != t.graph { t.graph = g }
        let ids = Set(g.nodes.map(\.id))
        let auto = topologyAutomatic(graph: g)
        var moved = t.store.moved
        // Pendant un déplacement, la position vivante l'emporte.
        if let id = t.movingNode, let p = t.positions[id] { moved[id] = p }
        let merged = topologyMerged(automatic: auto, moved: moved)
        if merged != t.positions { t.positions = merged }
        if t.autoFit, t.movingNode == nil, t.viewport.width > 200, t.viewport.height > 200, !t.positions.isEmpty {
            let z = fittedTopologyZoom()
            if abs(z - t.zoom) > 0.01 { t.zoom = z }
        }
        if let sel = t.selection, !ids.contains(sel), !g.edges.contains(where: { $0.id == sel }) { t.selection = nil }
    }

    /// Relit l'état. Chaque seconde : statistiques des VM en marche. `full` (toutes les 5 s) : VM,
    /// réseaux, cartes, redirections, interfaces, tunnels, assistant.
    func refreshTopology(full: Bool) async {
        if full {
            await refresh()
            if let list = try? await service.networks() { networkUI.networks = list }
            await loadAllNics()
            await loadForwards()
            await loadInterfaces()
            networkUI.helper = await service.netHelperStatus()
            for v in vms { await loadTunnels(v.name) }
        }
        for v in vms where v.state == .running { await refreshStats(v.name) }
        for v in vms where v.state != .running && networkUI.stats[v.name] != nil { networkUI.stats[v.name] = nil }
        rebuildTopology()
    }

    func saveTopologyStore() {
        let t = topology
        t.store.zoom = t.zoom
        t.store.prune(keeping: Set(t.graph.nodes.map(\.id)))
        t.store.save(to: t.storeDir)
    }

    /// Zoom qui fait tenir tout le graphe dans la partie visible (jamais au-delà de 100 %).
    func fittedTopologyZoom() -> Double {
        let t = topology
        return topologyFitZoom(
            canvas: topologyCanvasSize(positions: t.positions),
            viewport: TopoSize(width: Double(t.viewport.width), height: Double(t.viewport.height)))
    }

    func topologyViewportChanged(_ size: CGSize) {
        topology.viewport = size
        if topology.autoFit { rebuildTopology() }
    }

    /// « Ajuster » : tout montrer, puis suivre la taille de la fenêtre.
    func fitTopology() {
        topology.autoFit = true
        rebuildTopology()
    }

    func setTopologyZoom(_ z: Double) {
        topology.autoFit = false
        topology.zoom = topologyClampZoom(zoom: z)
        saveTopologyStore()
    }

    /// Oublie les positions déplacées : retour à la disposition automatique.
    func resetTopologyLayout() {
        topology.store.moved = [:]
        topology.movingNode = nil
        saveTopologyStore()
        rebuildTopology()
    }

    // MARK: Déplacement d'un nœud

    func topologyMoveNode(_ id: String, to p: TopoPoint) {
        let t = topology
        t.movingNode = id
        t.positions[id] = topologyClampNodeCenter(p: p)
    }

    func topologyEndMoveNode(_ id: String) {
        let t = topology
        if let p = t.positions[id] { t.store.moved[id] = p }
        t.movingNode = nil
        saveTopologyStore()
    }

    // MARK: Lien tiré depuis une VM

    private func topoVM(_ name: String) -> TopoVm? {
        vms.first { $0.name == name }.map { TopoVm(name: $0.name, state: $0.state) }
    }

    func topologyDragChanged(vm: String, existing: UInt32?, from: TopoPoint, to: TopoPoint) {
        let t = topology
        let node = topologyNodeAt(point: to, graph: t.graph, positions: t.positions, excluding: topologyVmId(name: vm))
        var verdict: TopoVerdict?
        if let node, let v = topoVM(vm) {
            let r = topologyDropAction(
                vm: v, nics: networkUI.nics[vm] ?? [], existing: existing, dropNode: node, networks: networkUI.networks,
                tunnels: tunnelUI.tunnels[vm] ?? [], helperReady: networkUI.helper?.ready == true)
            verdict = r.verdict
        }
        t.drag = .init(vm: vm, existing: existing, from: from, to: to, targetID: node?.id, verdict: verdict)
    }

    func topologyDragEnded(vm: String, existing: UInt32?, at p: TopoPoint) async {
        let t = topology
        // Effacé tout de suite : un glisser commencé pendant le déplacement n'est pas touché.
        t.drag = nil
        guard let v = topoVM(vm) else { return }
        let node = topologyNodeAt(point: p, graph: t.graph, positions: t.positions, excluding: topologyVmId(name: vm))
        let nics = networkUI.nics[vm] ?? []
        let r = topologyDropAction(
            vm: v, nics: nics, existing: existing, dropNode: node, networks: networkUI.networks,
            tunnels: tunnelUI.tunnels[vm] ?? [], helperReady: networkUI.helper?.ready == true)
        switch r.drop {
        case .nothing: return
        case .refused(let msg): t.say(msg, error: true)
        case .move(let vm, let index, let target):
            await topologyMove(vm: vm, index: index, to: target, notes: r.verdict.notes)
        case .add(let vm, let target):
            await topologyAdd(vm: vm, to: target, notes: r.verdict.notes)
        }
    }

    func topologyMove(vm: String, index: UInt32, to target: String, notes: [String]? = nil) async {
        let t = topology
        guard let v = topoVM(vm), let nic = networkUI.nics[vm]?.first(where: { $0.index == index }) else { return }
        let verdict = topologyMoveNic(
            vm: v, nic: nic, to: target, networks: networkUI.networks, tunnels: tunnelUI.tunnels[vm] ?? [],
            helperReady: networkUI.helper?.ready == true)
        if let r = verdict.refusal {
            t.say(r, error: true)
            return
        }
        do {
            try await service.setNicNetwork(vm, index: index, network: target)
            await loadNics(vm)
            t.say(([topologyMoveDone(vm: vm, nic: nic, to: target)] + (notes ?? verdict.notes)).joined(separator: " "))
            rebuildTopology()
        } catch { t.say(message(for: error), error: true) }
    }

    func topologyAdd(vm: String, to target: String, notes: [String]? = nil) async {
        let t = topology
        guard let v = topoVM(vm) else { return }
        let verdict = topologyAddNic(
            vm: v, nics: networkUI.nics[vm] ?? [], to: target, networks: networkUI.networks,
            helperReady: networkUI.helper?.ready == true)
        if let r = verdict.refusal {
            t.say(r, error: true)
            return
        }
        do {
            _ = try await service.addNic(vm, network: target)
            await loadNics(vm)
            t.say(([topologyAddDone(vm: vm, to: target)] + (notes ?? verdict.notes)).joined(separator: " "))
            rebuildTopology()
        } catch { t.say(message(for: error), error: true) }
    }

    func topologyToggleCable(vm: String, index: UInt32) async {
        let t = topology
        guard let v = topoVM(vm) else { return }
        let nic = networkUI.nics[vm]?.first { $0.index == index }
        if let r = topologyCableVerdict(vm: v, nic: nic).refusal {
            t.say(r, error: true)
            return
        }
        guard let nic else { return }
        do {
            _ = try await service.setNicLink(vm, index: index, up: nic.linkDown)
            await loadNics(vm)
            t.say(nic.linkDown ? String(localized: "Câble de la carte \(Int(index) + 1) de « \(vm) » rebranché.") : String(localized: "Câble de la carte \(Int(index) + 1) de « \(vm) » coupé."))
            rebuildTopology()
        } catch { t.say(message(for: error), error: true) }
    }

    /// Demande de retrait d'une carte : confirmation si permis, sinon message de refus.
    func topologyAskRemoveNic(vm: String, index: UInt32) {
        let t = topology
        guard let v = topoVM(vm), let nic = networkUI.nics[vm]?.first(where: { $0.index == index }) else { return }
        let verdict = topologyRemoveNic(
            vm: v, nics: networkUI.nics[vm] ?? [], nic: nic, tunnels: tunnelUI.tunnels[vm] ?? [])
        if let r = verdict.refusal { t.say(r, error: true) } else { t.confirm = .removeNic(vm: vm, index: index) }
    }

    func topologyAskDeleteNetwork(_ name: String) {
        let t = topology
        guard networkUI.networks.contains(where: { $0.name == name }) else { return }
        let verdict = topologyDeleteNetwork(name: name, usedBy: vmsUsing(network: name))
        if let r = verdict.refusal { t.say(r, error: true) } else { t.confirm = .deleteNetwork(name) }
    }

    func topologyConfirm(_ c: TopologyUI.Confirm) async {
        let t = topology
        t.confirm = nil
        switch c {
        case .removeNic(let vm, let index):
            do {
                try await service.removeNic(vm, index: index)
                await loadNics(vm)
                t.say(String(localized: "Carte \(Int(index) + 1) de « \(vm) » retirée."))
            } catch { t.say(message(for: error), error: true) }
        case .deleteNetwork(let name):
            do {
                try await service.deleteNetwork(name)
                if let list = try? await service.networks() { networkUI.networks = list }
                t.say(String(localized: "Réseau « \(name) » supprimé."))
            } catch { t.say(message(for: error), error: true) }
        }
        rebuildTopology()
    }

    /// Ouvre une feuille partagée (pare-feu, qualité, nouveau réseau) dans la fenêtre de topologie.
    func topologyOpenFirewall(vm: String, index: UInt32) async {
        networkUI.sheetOrigin = .topology
        await openFirewall(vm, index: index)
        if networkUI.firewallTarget == nil { networkUI.sheetOrigin = .standard }
    }

    func topologyOpenShape(vm: String, index: UInt32) {
        networkUI.sheetOrigin = .topology
        openShapeSheet(vm, index: index)
    }

    func topologyStartCreate() {
        networkUI.sheetOrigin = .topology
        networkUI.startCreate(existing: networkUI.networks.map(\.name))
        Task { await loadNetHelper() }
    }

    /// Rend les feuilles à leur fenêtre habituelle quand plus aucune n'est ouverte.
    func topologySheetsClosedIfNeeded() {
        let ui = networkUI
        if ui.firewallTarget == nil && ui.shapeTarget == nil && ui.egressTarget == nil && !ui.showCreate {
            ui.sheetOrigin = .standard
        }
    }
}
