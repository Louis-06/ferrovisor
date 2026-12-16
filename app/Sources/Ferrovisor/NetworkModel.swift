import FerrovisorKit
import Foundation
import Observation

/// État de la fenêtre « Réseaux » et des cartes réseau des VM (thread principal).
@MainActor @Observable
final class NetworkUI {
    var networks: [NetworkSummary] = []
    var selected: String?
    var detail: NetworkDetail?
    var listError: String?
    /// Cartes de chaque VM (liste vide : réseau « user » historique), par nom de VM.
    var nics: [String: [VmNic]] = [:]

    // Feuille « Nouveau réseau ».
    var showCreate = false
    var newName = ""
    var newKind: NetworkKind = .internal
    var newDhcp = true
    var newSubnet = ""
    var createError: String?

    // Réservation DHCP.
    var reserveMac = ""
    var reserveIp = ""

    func startCreate(existing: [String]) {
        newName = NetworkLogic.suggestName(existing: existing)
        newKind = .internal
        newDhcp = true
        newSubnet = ""
        createError = nil
        showCreate = true
    }
}

extension AppModel {
    func loadNetworks() async {
        do {
            networkUI.networks = try await service.networks()
            networkUI.listError = nil
            if let sel = networkUI.selected, !networkUI.networks.contains(where: { $0.name == sel }) {
                networkUI.selected = nil
                networkUI.detail = nil
            }
            if networkUI.selected == nil { networkUI.selected = networkUI.networks.first?.name }
            await loadNetworkDetail()
        } catch {
            networkUI.listError = message(for: error)
        }
    }

    func loadNetworkDetail() async {
        guard let name = networkUI.selected else { return }
        do {
            networkUI.detail = try await service.networkDetail(name)
        } catch {
            networkUI.detail = nil
            networkUI.listError = message(for: error)
        }
    }

    func createNetwork() async {
        let ui = networkUI
        if let problem = NetworkLogic.nameProblem(ui.newName, existing: ui.networks.map(\.name)) {
            ui.createError = problem
            return
        }
        do {
            let made = try await service.createNetwork(
                ui.newName.trimmingCharacters(in: .whitespaces), kind: ui.newKind,
                subnet: ui.newSubnet.isEmpty ? nil : ui.newSubnet,
                dhcp: ui.newKind == .isolated ? ui.newDhcp : nil)
            ui.showCreate = false
            ui.selected = made.name
            await loadNetworks()
        } catch {
            ui.createError = message(for: error)
        }
    }

    func deleteNetwork(_ name: String) async {
        do {
            try await service.deleteNetwork(name)
            await loadNetworks()
        } catch {
            errorMessage = message(for: error)
        }
    }

    func reserveAddress() async {
        let ui = networkUI
        guard let net = ui.selected else { return }
        do {
            try await service.reserveAddress(
                network: net, mac: ui.reserveMac.trimmingCharacters(in: .whitespaces),
                ip: ui.reserveIp.trimmingCharacters(in: .whitespaces))
            ui.reserveMac = ""
            ui.reserveIp = ""
            await loadNetworks()
        } catch {
            errorMessage = message(for: error)
        }
    }

    /// Noms des VM branchées sur ce réseau (d'après les cartes déjà chargées).
    func vmsUsing(network: String) -> [String] {
        networkUI.nics.filter { $0.value.contains { $0.network == network } }.keys.sorted()
    }

    func loadNics(_ vm: String) async {
        do { networkUI.nics[vm] = try await service.vmNics(vm) } catch { networkUI.nics[vm] = nil }
    }

    func loadAllNics() async {
        for v in vms { await loadNics(v.name) }
    }

    func addNic(_ vm: String, network: String) async {
        do {
            _ = try await service.addNic(vm, network: network)
            await loadNics(vm)
        } catch { errorMessage = message(for: error) }
    }

    func removeNic(_ vm: String, index: UInt32) async {
        do {
            try await service.removeNic(vm, index: index)
            await loadNics(vm)
        } catch { errorMessage = message(for: error) }
    }

    func setNicNetwork(_ vm: String, index: UInt32, network: String) async {
        do {
            try await service.setNicNetwork(vm, index: index, network: network)
            await loadNics(vm)
        } catch { errorMessage = message(for: error) }
    }
}

extension AppModel {
    /// Retire la réservation de cette carte sur le réseau sélectionné.
    func removeReservation(mac: String) async {
        guard let net = networkUI.selected else { return }
        do {
            try await service.reserveAddress(network: net, mac: mac, ip: nil)
            await loadNetworks()
        } catch {
            errorMessage = message(for: error)
        }
    }
}
