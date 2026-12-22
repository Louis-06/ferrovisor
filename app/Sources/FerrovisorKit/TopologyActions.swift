import Foundation

/// Règles des actions de l'éditeur de topologie (pures, testées) : ce qui est permis, refusé, et pourquoi.
public enum TopologyActions {
    public enum Verdict: Equatable, Sendable {
        /// Permis ; `notes` : ce que l'utilisateur doit savoir avant ou après (adresse qui change, sortie retirée…).
        case allowed(notes: [String])
        /// Refusé, avec une phrase claire.
        case refused(String)

        public var isAllowed: Bool { if case .allowed = self { return true } else { return false } }
        public var refusal: String? { if case .refused(let m) = self { return m } else { return nil } }
        public var notes: [String] { if case .allowed(let n) = self { return n } else { return [] } }
    }

    /// Ce que fait un lâcher de lien sur un nœud.
    public enum Drop: Equatable, Sendable {
        case move(vm: String, index: UInt32, to: String)
        case add(vm: String, to: String)
        /// Rien à faire (lâché dans le vide, sur le même réseau).
        case nothing
        case refused(String)
    }

    static func hasTunnel(_ tunnels: [TunnelItem], vm: String, index: UInt32?) -> TunnelItem? {
        tunnels.first { $0.vm == vm && (index == nil || $0.nic == index) }
    }

    private static func stopBlock(_ vm: TopoVM, doing what: String) -> String? {
        switch vm.state {
        case .stopped: return nil
        case .running, .starting:
            return "« \(vm.name) » est en marche : arrêtez-la pour \(what). Le réseau d'une carte ne change pas à chaud."
        case .stopping: return "« \(vm.name) » est en train de s'arrêter : réessayez dans un instant."
        case .error: return "« \(vm.name) » est en erreur : arrêtez-la ou réparez-la avant de \(what)."
        }
    }

    // MARK: Déplacer, ajouter, retirer

    /// Brancher la carte `nic` de la VM sur le réseau `target`.
    public static func moveNic(
        vm: TopoVM, nic: VmNic, to target: String, networks: [NetworkSummary], tunnels: [TunnelItem], helperReady: Bool
    ) -> Verdict {
        if let b = stopBlock(vm, doing: "déplacer sa carte") { return .refused(b) }
        guard let dest = networks.first(where: { $0.name == target }) else {
            return .refused("Le réseau « \(target) » n'existe pas.")
        }
        if nic.network == target { return .refused("La carte \(nic.index + 1) est déjà sur « \(target) ».") }
        if let t = hasTunnel(tunnels, vm: vm.name, index: nic.index) {
            return .refused(
                "La carte \(nic.index + 1) porte le tunnel « \(tunnelTitle(tunnel: t)) » : supprimez-le d'abord (il est lié à ce réseau).")
        }
        var notes = ["Son adresse IP changera (nouvelle adresse du réseau « \(target) »)."]
        if nic.egress.mode != "default" && dest.kind != .shared {
            notes.append("La sortie imposée (VPN ou proxy) sera retirée : elle n'existe que sur les réseaux Partagés.")
        }
        if netHelperNeedsHelper(kind: dest.kind) && !helperReady {
            notes.append("L'assistant réseau n'est pas installé : ce réseau ne fonctionnera qu'après son installation.")
        }
        if netHelperNeedsHelper(kind: dest.kind), ["internet_only", "local_blocked"].contains(nic.firewallTemplate ?? "") {
            notes.append(
                "Le modèle de pare-feu « \(networkTemplateTitle(id: nic.firewallTemplate)) » n'existe pas sur ce type de réseau : vérifiez le pare-feu de la carte.")
        }
        return .allowed(notes: notes)
    }

    /// Ajouter une carte à la VM, branchée sur `target`.
    public static func addNic(
        vm: TopoVM, nics: [VmNic], to target: String, networks: [NetworkSummary], helperReady: Bool
    ) -> Verdict {
        if let b = stopBlock(vm, doing: "ajouter une carte") { return .refused(b) }
        guard let dest = networks.first(where: { $0.name == target }) else {
            return .refused("Le réseau « \(target) » n'existe pas.")
        }
        if !networkCanAddNic(count: UInt32(nics.count)) { return .refused("Une VM a 4 cartes au plus.") }
        var notes: [String] = []
        if nics.isEmpty {
            notes.append(
                "« \(vm.name) » utilise le réseau historique : elle passe d'abord sur « \(networkDefaultName()) » (son adresse IP changera), puis reçoit cette seconde carte.")
        }
        if netHelperNeedsHelper(kind: dest.kind) && !helperReady {
            notes.append("L'assistant réseau n'est pas installé : ce réseau ne fonctionnera qu'après son installation.")
        }
        return .allowed(notes: notes)
    }

    /// Retirer une carte (jamais la dernière).
    public static func removeNic(vm: TopoVM, nics: [VmNic], nic: VmNic, tunnels: [TunnelItem]) -> Verdict {
        if let b = stopBlock(vm, doing: "retirer une carte") { return .refused(b) }
        if nics.count < 2 { return .refused("Une VM garde au moins une carte (utilisez un autre réseau pour la déplacer).") }
        if let t = hasTunnel(tunnels, vm: vm.name, index: nic.index) {
            return .refused("La carte \(nic.index + 1) porte le tunnel « \(tunnelTitle(tunnel: t)) » : supprimez-le d'abord.")
        }
        return .allowed(notes: ["La carte \(nic.index + 1) et son adresse sur « \(nic.network) » sont retirées."])
    }

    /// Couper ou rebrancher le câble : permis à chaud (VM arrêtée ou en marche), pas sur un réseau historique.
    public static func toggleCable(vm: TopoVM, nic: VmNic?) -> Verdict {
        guard nic != nil else { return .refused("Cette VM utilise le réseau historique : ajoutez-lui d'abord une carte.") }
        switch vm.state {
        case .stopping: return .refused("« \(vm.name) » est en train de s'arrêter.")
        default: return .allowed(notes: [])
        }
    }

    /// Supprimer un réseau.
    public static func deleteNetwork(_ n: NetworkSummary, usedBy vms: [String]) -> Verdict {
        if let b = networkDeleteBlock(network: n, usedBy: vms) { return .refused(b) }
        return .allowed(notes: ["Les baux et réservations DHCP de « \(n.name) » sont supprimés (aucune VM n'y est branchée)."])
    }

    /// Capture, statistiques : exigent au moins une carte Ferrovisor.
    public static func inspect(nics: [VmNic]) -> Verdict {
        nics.isEmpty ? .refused("Cette VM utilise le réseau historique : pas de capture ni de statistiques.") : .allowed(notes: [])
    }

    // MARK: Lâcher d'un lien

    /// Interprète le lâcher d'un lien tiré depuis une VM. `existing` : la carte déplacée (lien existant) ;
    /// `nil` : on ajoute une carte. `dropNode` : nœud sous le pointeur.
    public static func dropAction(
        vm: TopoVM, nics: [VmNic], existing: UInt32?, dropNode: TopoNode?, networks: [NetworkSummary],
        tunnels: [TunnelItem], helperReady: Bool
    ) -> (drop: Drop, verdict: Verdict) {
        guard let node = dropNode else { return (.nothing, .allowed(notes: [])) }
        guard node.kind == .network else {
            return (
                .refused("Une carte se branche sur un réseau : lâchez le lien sur un réseau, pas sur « \(node.title) »."),
                .refused("Une carte se branche sur un réseau : lâchez le lien sur un réseau, pas sur « \(node.title) ».")
            )
        }
        let target = node.title
        if let idx = existing, let nic = nics.first(where: { $0.index == idx }) {
            if nic.network == target { return (.nothing, .allowed(notes: [])) }
            let v = moveNic(vm: vm, nic: nic, to: target, networks: networks, tunnels: tunnels, helperReady: helperReady)
            if let r = v.refusal { return (.refused(r), v) }
            return (.move(vm: vm.name, index: idx, to: target), v)
        }
        let v = addNic(vm: vm, nics: nics, to: target, networks: networks, helperReady: helperReady)
        if let r = v.refusal { return (.refused(r), v) }
        return (.add(vm: vm.name, to: target), v)
    }

    // MARK: Textes de confirmation et de résultat

    public static func moveDone(vm: String, nic: VmNic, to target: String) -> String {
        "Carte \(nic.index + 1) de « \(vm) » branchée sur « \(target) » (elle était sur « \(nic.network) »)."
    }

    public static func addDone(vm: String, to target: String) -> String {
        "Nouvelle carte de « \(vm) » branchée sur « \(target) »."
    }

    public static func removeConfirmTitle(vm: String, nic: VmNic) -> String { "Retirer la carte \(nic.index + 1) de « \(vm) » ?" }

    public static func deleteNetworkConfirmTitle(_ name: String) -> String { "Supprimer le réseau « \(name) » ?" }

    /// Message commun : notes d'un verdict autorisé, une par ligne.
    public static func notesText(_ v: Verdict) -> String { v.notes.joined(separator: "\n") }
}
