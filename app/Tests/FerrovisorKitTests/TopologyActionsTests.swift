import Foundation
import Testing

@testable import FerrovisorKit

@Suite struct TopologyActionsTests {
    typealias F = TopoFixtures
    typealias A = TopologyActions

    private let nets = [F.net("partage"), F.net("lab", .internal), F.net("hote", .hostOnly), F.net("pont", .bridge, iface: "en0")]
    private func vm(_ s: VmState) -> TopoVM { TopoVM(name: "web", state: s) }

    @Test func deplacerVmArretee() {
        let v = A.moveNic(vm: vm(.stopped), nic: F.nic(0, "partage"), to: "hote", networks: nets, tunnels: [], helperReady: true)
        #expect(v.isAllowed)
        #expect(v.notes.contains { $0.contains("adresse IP changera") })
        #expect(!v.notes.contains { $0.contains("assistant") })
    }

    @Test func deplacerVmEnMarcheRefuse() {
        for s in [VmState.running, .starting] {
            let v = A.moveNic(vm: vm(s), nic: F.nic(0, "partage"), to: "lab", networks: nets, tunnels: [], helperReady: true)
            #expect(v.refusal?.contains("« web » est en marche : arrêtez-la") == true)
            #expect(v.refusal?.contains("pas à chaud") == true)
        }
        #expect(A.moveNic(vm: vm(.stopping), nic: F.nic(0, "partage"), to: "lab", networks: nets, tunnels: [], helperReady: true).refusal?.contains("s'arrêter") == true)
        #expect(A.moveNic(vm: vm(.error(message: "x")), nic: F.nic(0, "partage"), to: "lab", networks: nets, tunnels: [], helperReady: true).refusal?.contains("erreur") == true)
    }

    @Test func autresRefusDeDeplacement() {
        let same = A.moveNic(vm: vm(.stopped), nic: F.nic(0, "lab"), to: "lab", networks: nets, tunnels: [], helperReady: true)
        #expect(same.refusal == "La carte 1 est déjà sur « lab ».")
        let unknown = A.moveNic(vm: vm(.stopped), nic: F.nic(0, "lab"), to: "zz", networks: nets, tunnels: [], helperReady: true)
        #expect(unknown.refusal?.contains("n'existe pas") == true)
        let tun = A.moveNic(
            vm: vm(.stopped), nic: F.nic(0, "partage"), to: "lab", networks: nets,
            tunnels: [F.tunnel("web", nic: 0)], helperReady: true)
        #expect(tun.refusal?.contains("supprimez-le d'abord") == true)
        // Un tunnel sur une autre carte, ou d'une autre VM, ne bloque pas.
        #expect(A.moveNic(vm: vm(.stopped), nic: F.nic(1, "lab"), to: "partage", networks: nets, tunnels: [F.tunnel("web", nic: 0), F.tunnel("autre", nic: 1, id: "t2")], helperReady: true).isAllowed)
    }

    @Test func notesAssistantEtSortie() {
        let nic = F.nic(0, "partage", template: "internet_only", egress: F.egress("socks5", host: "127.0.0.1", port: 1080))
        let v = A.moveNic(vm: vm(.stopped), nic: nic, to: "pont", networks: nets, tunnels: [], helperReady: false)
        #expect(v.isAllowed)
        #expect(v.notes.contains { $0.contains("sortie imposée") })
        #expect(v.notes.contains { $0.contains("assistant réseau n'est pas installé") })
        #expect(v.notes.contains { $0.contains("pare-feu") })
        // Vers un autre réseau partagé, la sortie imposée est conservée (aucune note).
        let nets2 = nets + [F.net("partage2")]
        let keep = A.moveNic(vm: vm(.stopped), nic: nic, to: "partage2", networks: nets2, tunnels: [], helperReady: true)
        #expect(!keep.notes.contains { $0.contains("sortie imposée") })
    }

    @Test func ajouterUneCarte() {
        #expect(A.addNic(vm: vm(.stopped), nics: [F.nic(0, "partage")], to: "lab", networks: nets, helperReady: true).isAllowed)
        #expect(A.addNic(vm: vm(.running), nics: [F.nic(0, "partage")], to: "lab", networks: nets, helperReady: true).refusal != nil)
        let four = (0..<4).map { F.nic(UInt32($0), "partage") }
        #expect(A.addNic(vm: vm(.stopped), nics: four, to: "lab", networks: nets, helperReady: true).refusal == "Une VM a 4 cartes au plus.")
        let legacy = A.addNic(vm: vm(.stopped), nics: [], to: "lab", networks: nets, helperReady: true)
        #expect(legacy.isAllowed && legacy.notes.first?.contains("réseau historique") == true)
        #expect(A.addNic(vm: vm(.stopped), nics: [], to: "zz", networks: nets, helperReady: true).refusal != nil)
    }

    @Test func retirerUneCarte() {
        let two = [F.nic(0, "partage"), F.nic(1, "lab")]
        #expect(A.removeNic(vm: vm(.stopped), nics: two, nic: two[1], tunnels: []).isAllowed)
        #expect(A.removeNic(vm: vm(.stopped), nics: [two[0]], nic: two[0], tunnels: []).refusal?.contains("au moins une carte") == true)
        #expect(A.removeNic(vm: vm(.running), nics: two, nic: two[1], tunnels: []).refusal != nil)
        #expect(A.removeNic(vm: vm(.stopped), nics: two, nic: two[0], tunnels: [F.tunnel("web", nic: 0)]).refusal?.contains("tunnel") == true)
    }

    @Test func cableAChaud() {
        #expect(A.toggleCable(vm: vm(.running), nic: F.nic(0, "partage")).isAllowed)
        #expect(A.toggleCable(vm: vm(.stopped), nic: F.nic(0, "partage")).isAllowed)
        #expect(A.toggleCable(vm: vm(.stopping), nic: F.nic(0, "partage")).refusal != nil)
        #expect(A.toggleCable(vm: vm(.running), nic: nil).refusal?.contains("historique") == true)
    }

    @Test func supprimerReseauEtInspecter() {
        #expect(A.deleteNetwork(F.net("partage"), usedBy: []).refusal?.contains("par défaut") == true)
        #expect(A.deleteNetwork(F.net("lab", .internal), usedBy: ["web"]).refusal == "Utilisé par : web.")
        #expect(A.deleteNetwork(F.net("lab", .internal), usedBy: []).isAllowed)
        #expect(A.inspect(nics: []).refusal != nil && A.inspect(nics: [F.nic(0, "partage")]).isAllowed)
    }

    @Test func lacherDUnLien() {
        let g = TopologyLogic.build(TopologyInput(networks: nets, vms: [vm(.stopped)], nics: ["web": [F.nic(0, "partage")]]))
        let lab = g.node("net:lab")!
        let nics = [F.nic(0, "partage")]
        // Déplacement.
        let m = A.dropAction(vm: vm(.stopped), nics: nics, existing: 0, dropNode: lab, networks: nets, tunnels: [], helperReady: true)
        #expect(m.drop == .move(vm: "web", index: 0, to: "lab") && m.verdict.isAllowed)
        // Ajout.
        let a = A.dropAction(vm: vm(.stopped), nics: nics, existing: nil, dropNode: lab, networks: nets, tunnels: [], helperReady: true)
        #expect(a.drop == .add(vm: "web", to: "lab"))
        // VM en marche : refus clair, rien n'est fait.
        let r = A.dropAction(vm: vm(.running), nics: nics, existing: 0, dropNode: lab, networks: nets, tunnels: [], helperReady: true)
        if case .refused(let msg) = r.drop { #expect(msg.contains("arrêtez-la")) } else { Issue.record("refus attendu") }
        // Lâché dans le vide ou sur le même réseau : rien.
        #expect(A.dropAction(vm: vm(.stopped), nics: nics, existing: 0, dropNode: nil, networks: nets, tunnels: [], helperReady: true).drop == .nothing)
        #expect(A.dropAction(vm: vm(.stopped), nics: nics, existing: 0, dropNode: g.node("net:partage"), networks: nets, tunnels: [], helperReady: true).drop == .nothing)
        // Lâché sur une VM ou Internet : refus explicite.
        let bad = A.dropAction(vm: vm(.stopped), nics: nics, existing: 0, dropNode: g.node("internet"), networks: nets, tunnels: [], helperReady: true)
        if case .refused(let msg) = bad.drop { #expect(msg.contains("sur un réseau")) } else { Issue.record("refus attendu") }
    }

    @Test func textes() {
        #expect(A.moveDone(vm: "web", nic: F.nic(0, "partage"), to: "hote") == "Carte 1 de « web » branchée sur « hote » (elle était sur « partage »).")
        #expect(A.addDone(vm: "web", to: "lab") == "Nouvelle carte de « web » branchée sur « lab ».")
        #expect(A.removeConfirmTitle(vm: "web", nic: F.nic(1, "lab")) == "Retirer la carte 2 de « web » ?")
        #expect(A.deleteNetworkConfirmTitle("lab") == "Supprimer le réseau « lab » ?")
    }
}
