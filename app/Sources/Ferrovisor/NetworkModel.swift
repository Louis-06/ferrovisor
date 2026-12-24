import FerrovisorKit
import Foundation
import Observation

/// Nom affiché d'un réseau : seul celui créé par Ferrovisor (« partage ») est traduit, les autres sont
/// ceux de l'utilisateur. Le vrai nom reste l'identifiant partout ailleurs.
func networkLabel(_ name: String) -> String {
    name == "partage" ? String(localized: "partage") : name
}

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
    /// Modification du pare-feu en cours : les numéros de règle affichés ne sont plus sûrs.
    var firewallBusy = false
    /// Lecture des cartes d'une VM en échec (les dernières connues restent affichées).
    var nicsError: [String: String] = [:]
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
    /// Fenêtre qui présente les feuilles partagées (voir `SheetOrigin`).
    var sheetOrigin: SheetOrigin = .standard
    var newName = ""
    var newKind: NetworkKind = .internal
    var newDhcp = true
    var newSubnet = ""
    var createError: String?
    // Étape 15e : ponts, hôte seul, assistant réseau.
    var newInterface = ""
    var newBpfFallback = false
    var bridgeInterfaces: [BridgeInterface] = []
    var helper: NetHelperStatus?
    /// Installation ou retrait de l'assistant en cours, et son résultat.
    var helperBusy = false
    var helperMessage: String?
    var confirmInstallHelper = false
    var confirmUninstallHelper = false

    // Réservation DHCP.
    var reserveMac = ""
    var reserveIp = ""

    // Étape 15d : qualité du lien et sortie imposée.
    /// Interfaces du Mac proposées comme sortie (relues à l'ouverture du menu).
    var interfaces: [NetInterface] = []
    var shapeTarget: FirewallTarget?
    var shapeOutForm = ShapeForm()
    var shapeInForm = ShapeForm()
    /// Mêmes réglages dans les deux sens (sinon un formulaire par sens).
    var shapeSameBoth = true
    var shapeError: String?
    var egressTarget: FirewallTarget?
    /// `socks5` ou `http`.
    var egressMode = "socks5"
    var egressHost = "127.0.0.1"
    var egressPort = "1080"
    var egressUser = ""
    var egressPassword = ""
    var egressDns = ""
    var egressHasStoredPassword = false
    var egressError: String?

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
        newName = networkSuggestName(existing: existing)
        newKind = .internal
        newDhcp = true
        newSubnet = ""
        newInterface = ""
        newBpfFallback = false
        createError = nil
        showCreate = true
    }
}

extension AppModel {
    func loadNetworks() async {
        do {
            let list = try await service.networks()
            if networkUI.networks != list { networkUI.networks = list }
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
            let detail = try await service.networkDetail(name)
            // Une autre sélection a pu être faite pendant la lecture.
            guard name == networkUI.selected else { return }
            if networkUI.detail != detail { networkUI.detail = detail }
            if networkUI.listError != nil { networkUI.listError = nil }
        } catch {
            guard name == networkUI.selected else { return }
            networkUI.detail = nil
            networkUI.listError = message(for: error)
        }
    }

    /// Relit l'état de l'assistant réseau et la liste des interfaces physiques (lecture seule).
    func loadNetHelper() async {
        networkUI.helper = await service.netHelperStatus()
        networkUI.bridgeInterfaces = netHelperSortedInterfaces(list: await service.bridgeInterfaces())
    }

    /// Ressources embarquées de l'assistant (script et binaire), seulement si elles sont bien dans l'app.
    private func netHelperResources(script: String) -> (script: String, binary: String)? {
        guard let res = Bundle.main.resourceURL?.path else { return nil }
        let dir = res + "/net-helper"
        let s = dir + "/" + script
        let b = dir + "/fv-net-helper"
        guard netHelperIsInside(path: s, bundleResources: res), netHelperIsInside(path: b, bundleResources: res),
            FileManager.default.isExecutableFile(atPath: s)
        else { return nil }
        return (s, b)
    }

    /// Installateur Rust embarqué (`fv-net-helper-setup`, étape 19d), s'il est bien dans l'app. Les
    /// scripts shell restent livrés en repli (app construite sans lui).
    private func netHelperSetup() -> String? {
        guard let res = Bundle.main.resourceURL?.path else { return nil }
        let p = res + "/net-helper/fv-net-helper-setup"
        guard netHelperIsInside(path: p, bundleResources: res), FileManager.default.isExecutableFile(atPath: p)
        else { return nil }
        return p
    }

    /// Lance `command` avec la demande de mot de passe administrateur de macOS : c'est l'utilisateur
    /// qui le tape, dans la fenêtre du système ; Ferrovisor ne le voit pas.
    private func runAsAdministrator(_ command: String, prompt: String) async -> (ok: Bool, output: String) {
        let source = netHelperAppleScript(command: command, prompt: prompt)
        return await Task.detached {
            let p = Process()
            p.executableURL = URL(fileURLWithPath: "/usr/bin/osascript")
            p.arguments = ["-e", source]
            let pipe = Pipe()
            p.standardOutput = pipe
            p.standardError = pipe
            do { try p.run() } catch { return (false, String(localized: "osascript : \(error.localizedDescription)")) }
            let data = pipe.fileHandleForReading.readDataToEndOfFile()
            p.waitUntilExit()
            let out = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
            return (p.terminationStatus == 0, out)
        }.value
    }

    /// Installe (ou met à jour) l'assistant réseau, après confirmation explicite de l'utilisateur.
    func installNetHelper() async {
        let ui = networkUI
        guard let r = netHelperResources(script: "install-net-helper.sh"),
            FileManager.default.isExecutableFile(atPath: r.binary)
        else {
            ui.helperMessage =
                String(localized: "Cette version de Ferrovisor n'embarque pas l'assistant réseau (lancez scripts/build-net-helper.sh puis scripts/build-app.sh, ou `fvctl net-helper install-command`).")
            return
        }
        ui.helperBusy = true
        defer { ui.helperBusy = false }
        let cmd: String
        if let setup = netHelperSetup() {
            cmd = netHelperSetupInstallCommand(setup: setup, binary: r.binary, uid: getuid())
        } else {
            cmd = netHelperInstallCommand(script: r.script, binary: r.binary, uid: getuid())
        }
        let res = await runAsAdministrator(cmd, prompt: String(localized: "Ferrovisor installe l'assistant réseau (ponts et hôte seul)."))
        ui.helperMessage = res.ok ? translateText(text: res.output) : String(localized: "Installation non effectuée : \(translateText(text: res.output))")
        await loadNetHelper()
    }

    func uninstallNetHelper() async {
        let ui = networkUI
        guard let r = netHelperResources(script: "uninstall-net-helper.sh") else {
            ui.helperMessage = String(localized: "Script de désinstallation introuvable dans l'application (`fvctl net-helper uninstall-command`).")
            return
        }
        ui.helperBusy = true
        defer { ui.helperBusy = false }
        let cmd =
            netHelperSetup().map { netHelperSetupUninstallCommand(setup: $0) }
            ?? netHelperUninstallCommand(script: r.script)
        let res = await runAsAdministrator(cmd, prompt: String(localized: "Ferrovisor retire l'assistant réseau."))
        ui.helperMessage = res.ok ? translateText(text: res.output) : String(localized: "Retrait non effectué : \(translateText(text: res.output))")
        await loadNetHelper()
    }

    func createNetwork() async {
        let ui = networkUI
        if let problem = networkNameProblem(name: ui.newName, existing: ui.networks.map(\.name)) {
            ui.createError = problem
            return
        }
        if let problem = netHelperCreateProblem(
            kind: ui.newKind, interface: ui.newInterface, subnet: ui.newSubnet, networks: ui.networks)
        {
            ui.createError = problem
            return
        }
        do {
            let name = ui.newName.trimmingCharacters(in: .whitespaces)
            let made: NetworkSummary
            switch ui.newKind {
            case .bridge:
                made = try await service.createBridgeNetwork(
                    name, interface: ui.newInterface, bpfFallback: ui.newBpfFallback)
            case .hostOnly:
                made = try await service.createHostOnlyNetwork(
                    name, subnet: ui.newSubnet.trimmingCharacters(in: .whitespaces).isEmpty ? nil : ui.newSubnet)
            default:
                made = try await service.createNetwork(
                    name, kind: ui.newKind,
                    subnet: ui.newSubnet.isEmpty ? nil : ui.newSubnet,
                    dhcp: ui.newKind == .isolated ? ui.newDhcp : nil)
            }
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
        do {
            let nics = try await service.vmNics(vm)
            // Relevé périodique : rien n'est redessiné si rien n'a changé.
            if networkUI.nics[vm] != nics { networkUI.nics[vm] = nics }
            if networkUI.nicsError[vm] != nil { networkUI.nicsError[vm] = nil }
        } catch {
            // VM disparue : ses cartes sont oubliées (elles ne doivent plus retenir un réseau).
            if !vms.contains(where: { $0.name == vm }) {
                networkUI.nics[vm] = nil
                networkUI.nicsError[vm] = nil
            } else if networkUI.nicsError[vm] != message(for: error) {
                networkUI.nicsError[vm] = message(for: error)
            }
        }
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
        let stats = (try? await service.nicStats(vm)) ?? []
        if networkUI.stats[vm] != stats { networkUI.stats[vm] = stats }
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
        guard let t = ui.firewallTarget, !ui.firewallBusy else { return }
        ui.firewallBusy = true
        defer { ui.firewallBusy = false }
        do {
            ui.firewall = try await service.applyFirewallTemplate(t.vm, index: t.index, template: id)
            ui.firewallError = nil
            await refreshStats(t.vm)
            await loadNics(t.vm)
        } catch { ui.firewallError = message(for: error) }
    }

    func addRule() async {
        let ui = networkUI
        guard let t = ui.firewallTarget, !ui.firewallBusy else { return }
        if let p = networkRuleProblem(proto: ui.ruleProto, net: ui.ruleNet, ports: ui.rulePorts) {
            ui.firewallError = p
            return
        }
        ui.firewallBusy = true
        defer { ui.firewallBusy = false }
        do {
            ui.firewall = try await service.addFirewallRule(
                t.vm, index: t.index, direction: ui.ruleDirection, action: ui.ruleAction, proto: ui.ruleProto,
                net: ui.ruleNet.isEmpty ? nil : ui.ruleNet, ports: ui.rulePorts.isEmpty ? nil : ui.rulePorts)
            ui.ruleNet = ""
            ui.rulePorts = ""
            ui.firewallError = nil
            await refreshStats(t.vm)
            await loadNics(t.vm)
        } catch { ui.firewallError = message(for: error) }
    }

    func removeRule(_ rule: UInt32) async {
        let ui = networkUI
        guard let t = ui.firewallTarget, !ui.firewallBusy else { return }
        ui.firewallBusy = true
        defer { ui.firewallBusy = false }
        do {
            ui.firewall = try await service.removeFirewallRule(t.vm, index: t.index, rule: rule)
            // Les compteurs relevés en direct portent encore l'ancienne liste.
            await refreshStats(t.vm)
            await loadNics(t.vm)
        } catch { ui.firewallError = message(for: error) }
    }

    func loadForwards() async {
        networkUI.forwards = (try? await service.portForwards()) ?? []
    }

    func addForward(network: String) async {
        let ui = networkUI
        if let p = networkForwardProblem(
            port: ui.fwdPort, target: ui.fwdTarget, targetPort: ui.fwdTargetPort, existing: ui.forwards,
            proto: ui.fwdProto)
        {
            ui.forwardError = p
            return
        }
        if ui.fwdExpose && !ui.fwdConfirmExpose {
            ui.forwardError = networkExposeWarning() + String(localized: " Cochez la confirmation pour continuer.")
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


// MARK: Étape 15d : qualité du lien et sortie imposée

extension AppModel {
    func loadInterfaces() async {
        networkUI.interfaces = await service.networkInterfaces()
    }

    /// Profil prêt (Aucun, 3G…), appliqué à chaud si la VM tourne.
    func setShapeProfile(_ vm: String, index: UInt32, profile: String) async {
        do {
            _ = try await service.setNicShapingProfile(vm, index: index, profile: profile)
            await loadNics(vm)
        } catch { errorMessage = message(for: error) }
    }

    func openShapeSheet(_ vm: String, index: UInt32) {
        let ui = networkUI
        let nic = ui.nics[vm]?.first { $0.index == index }
        ui.shapeOutForm = nic.map { networkShapeFormFrom(dir: $0.shaping.out) } ?? ShapeForm()
        ui.shapeInForm = nic.map { networkShapeFormFrom(dir: $0.shaping.inn) } ?? ShapeForm()
        ui.shapeSameBoth = nic.map { $0.shaping.out == $0.shaping.inn } ?? true
        ui.shapeError = nil
        ui.shapeTarget = .init(vm: vm, index: index)
    }

    func applyCustomShape() async {
        let ui = networkUI
        guard let t = ui.shapeTarget else { return }
        do {
            let o = try networkParseShapeForm(form: ui.shapeOutForm)
            let i = ui.shapeSameBoth ? o : try networkParseShapeForm(form: ui.shapeInForm)
            _ = try await service.setNicShaping(t.vm, index: t.index, out: o, inn: i)
            ui.shapeTarget = nil
            await loadNics(t.vm)
        } catch ShapeFormError.Invalid(let reason) {
            ui.shapeError = reason
        } catch { ui.shapeError = message(for: error) }
    }

    /// Sortie par une interface du Mac (ou retour à la sortie normale avec `default`).
    func setEgressInterface(_ vm: String, index: UInt32, name: String?) async {
        do {
            _ = try await service.setNicEgress(
                vm, index: index, mode: name == nil ? "default" : "interface", host: name ?? "", port: 0,
                user: nil, password: nil, dns: nil)
            await loadNics(vm)
            await refreshStats(vm)
        } catch { errorMessage = message(for: error) }
    }

    func openProxySheet(_ vm: String, index: UInt32, mode: String) async {
        let ui = networkUI
        let cur: EgressInfo
        do {
            cur = try await service.nicEgress(vm, index: index)
        } catch {
            errorMessage = message(for: error)
            return
        }
        ui.egressMode = mode
        if cur.mode == mode {
            ui.egressHost = cur.host
            ui.egressPort = String(cur.port)
            ui.egressUser = cur.user ?? ""
            ui.egressDns = cur.dns ?? ""
            ui.egressHasStoredPassword = cur.hasPassword
        } else {
            ui.egressHost = "127.0.0.1"
            ui.egressPort = mode == "http" ? "8080" : "1080"
            ui.egressUser = ""
            ui.egressDns = ""
            ui.egressHasStoredPassword = cur.hasPassword
        }
        ui.egressPassword = ""
        ui.egressError = nil
        ui.egressTarget = .init(vm: vm, index: index)
    }

    func applyProxy() async {
        let ui = networkUI
        guard let t = ui.egressTarget else { return }
        if let p = networkProxyProblem(
            host: ui.egressHost, port: ui.egressPort, user: ui.egressUser, password: ui.egressPassword,
            hasStoredPassword: ui.egressHasStoredPassword) ?? networkDnsProblem(resolver: ui.egressDns)
        {
            ui.egressError = p
            return
        }
        let user = ui.egressUser.trimmingCharacters(in: .whitespaces)
        do {
            _ = try await service.setNicEgress(
                t.vm, index: t.index, mode: ui.egressMode,
                host: ui.egressHost.trimmingCharacters(in: .whitespaces),
                port: UInt16(ui.egressPort.trimmingCharacters(in: .whitespaces)) ?? 0,
                user: user.isEmpty ? nil : user, password: ui.egressPassword.isEmpty ? nil : ui.egressPassword,
                dns: ui.egressDns.isEmpty ? nil : ui.egressDns)
            ui.egressPassword = ""
            ui.egressTarget = nil
            await loadNics(t.vm)
            await refreshStats(t.vm)
        } catch { ui.egressError = message(for: error) }
    }
}
