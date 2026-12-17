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

    // Étape 15b : statistiques en direct, pare-feu, redirections.
    /// Statistiques des cartes des VM en marche, par nom de VM.
    var stats: [String: [NicStats]] = [:]
    /// Pare-feu de la carte ouverte dans la feuille (VM, carte).
    var firewallTarget: FirewallTarget?
    var firewall: FirewallInfo?
    var firewallError: String?
    var ruleDirection = "out"
    var ruleAction = "block"
    var ruleProto = "any"
    var ruleNet = ""
    var rulePorts = ""
    /// Redirections de tous les réseaux.
    var forwards: [PortForwardInfo] = []
    var forwardError: String?
    var fwdProto = "tcp"
    var fwdPort = ""
    var fwdTarget = ""
    var fwdTargetPort = ""
    var fwdExpose = false
    var fwdConfirmExpose = false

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

    struct FirewallTarget: Equatable, Identifiable {
        var vm: String
        var index: UInt32
        var id: String { "\(vm)#\(index)" }
    }

    func resetForwardForm() {
        fwdProto = "tcp"
        fwdPort = ""
        fwdTarget = ""
        fwdTargetPort = ""
        fwdExpose = false
        fwdConfirmExpose = false
        forwardError = nil
    }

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

// MARK: Étape 15b : coupure, pare-feu, redirections, statistiques

extension AppModel {
    /// Coupure réseau en un clic (VM arrêtée ou en marche).
    func setLink(_ vm: String, index: UInt32, up: Bool) async {
        do {
            _ = try await service.setNicLink(vm, index: index, up: up)
            await loadNics(vm)
        } catch { errorMessage = message(for: error) }
    }

    /// Un échantillon de statistiques ; vide si la VM n'est pas connectée au démon.
    func refreshStats(_ vm: String) async {
        networkUI.stats[vm] = (try? await service.nicStats(vm)) ?? []
    }

    func openFirewall(_ vm: String, index: UInt32) async {
        let ui = networkUI
        ui.firewallError = nil
        do {
            ui.firewall = try await service.nicFirewall(vm, index: index)
            ui.firewallTarget = .init(vm: vm, index: index)
        } catch { errorMessage = message(for: error) }
    }

    func applyTemplate(_ id: String) async {
        let ui = networkUI
        guard let t = ui.firewallTarget else { return }
        do {
            ui.firewall = try await service.applyFirewallTemplate(t.vm, index: t.index, template: id)
            ui.firewallError = nil
            await loadNics(t.vm)
        } catch { ui.firewallError = message(for: error) }
    }

    func addRule() async {
        let ui = networkUI
        guard let t = ui.firewallTarget else { return }
        if let p = NetworkLogic.ruleProblem(proto: ui.ruleProto, net: ui.ruleNet, ports: ui.rulePorts) {
            ui.firewallError = p
            return
        }
        do {
            ui.firewall = try await service.addFirewallRule(
                t.vm, index: t.index, direction: ui.ruleDirection, action: ui.ruleAction, proto: ui.ruleProto,
                net: ui.ruleNet.isEmpty ? nil : ui.ruleNet, ports: ui.rulePorts.isEmpty ? nil : ui.rulePorts)
            ui.ruleNet = ""
            ui.rulePorts = ""
            ui.firewallError = nil
            await loadNics(t.vm)
        } catch { ui.firewallError = message(for: error) }
    }

    func removeRule(_ rule: UInt32) async {
        let ui = networkUI
        guard let t = ui.firewallTarget else { return }
        do {
            ui.firewall = try await service.removeFirewallRule(t.vm, index: t.index, rule: rule)
            await loadNics(t.vm)
        } catch { ui.firewallError = message(for: error) }
    }

    func loadForwards() async {
        networkUI.forwards = (try? await service.portForwards()) ?? []
    }

    func addForward(network: String) async {
        let ui = networkUI
        if let p = NetworkLogic.forwardProblem(
            port: ui.fwdPort, target: ui.fwdTarget, targetPort: ui.fwdTargetPort, existing: ui.forwards,
            proto: ui.fwdProto)
        {
            ui.forwardError = p
            return
        }
        if ui.fwdExpose && !ui.fwdConfirmExpose {
            ui.forwardError = NetworkLogic.exposeWarning + " Cochez la confirmation pour continuer."
            return
        }
        do {
            try await service.addPortForward(
                network: network, proto: ui.fwdProto, port: UInt16(ui.fwdPort.trimmingCharacters(in: .whitespaces))!,
                target: ui.fwdTarget.trimmingCharacters(in: .whitespaces),
                targetPort: UInt16(ui.fwdTargetPort.trimmingCharacters(in: .whitespaces))!,
                exposeLan: ui.fwdExpose, confirmExpose: ui.fwdConfirmExpose)
            ui.resetForwardForm()
            await loadForwards()
            await loadNetworkDetail()
        } catch { ui.forwardError = message(for: error) }
    }

    func removeForward(_ f: PortForwardInfo) async {
        do {
            try await service.removePortForward(proto: f.proto, port: f.port)
            await loadForwards()
        } catch { errorMessage = message(for: error) }
    }
}
