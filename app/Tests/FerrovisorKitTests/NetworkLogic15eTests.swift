import Foundation
import Testing

@testable import FerrovisorKit

@Suite struct NetworkLogic15eTests {
    private func iface(_ n: String, kind: String = "ethernet", usb: Bool = false, up: Bool = true, def: Bool = false)
        -> BridgeInterface
    {
        BridgeInterface(name: n, label: "Port (\(n))", kind: kind, usb: usb, up: up, addresses: [], isDefault: def)
    }

    private func net(_ n: String, _ k: NetworkKind, interface: String? = nil) -> NetworkSummary {
        NetworkSummary(
            name: n, kind: k, subnet: "", dhcp: false, cards: 0, leases: 0, reservations: [], interface: interface,
            bpfFallback: false)
    }

    @Test func typesQuiExigentLAssistant() {
        #expect(NetHelperLogic.needsHelper(.bridge))
        #expect(NetHelperLogic.needsHelper(.hostOnly))
        #expect(!NetHelperLogic.needsHelper(.shared))
        #expect(NetworkLogic.kindTitle(.bridge) == "Pont")
        #expect(NetworkLogic.kindTitle(.hostOnly) == "Hôte seul")
        #expect(NetworkLogic.summary(net("p", .bridge, interface: "en7")) == "Pont · sur en7")
        #expect(NetworkLogic.summary(net("h", .hostOnly)).contains("choisi par vmnet"))
        #expect(!NetworkLogic.supportsForwards(.bridge))
        #expect(NetworkLogic.supportsForwards(.internal))
    }

    @Test func interfacesUsbRepereesEtTriees() {
        let l = [iface("en0", kind: "wifi", def: true), iface("en7", usb: true), iface("en4", up: false)]
        let s = NetHelperLogic.sortedInterfaces(l)
        #expect(s.map(\.name) == ["en7", "en0", "en4"])
        #expect(NetHelperLogic.interfaceTitle(l[1]).contains("Ethernet USB"))
        #expect(NetHelperLogic.interfaceTitle(l[0]).contains("Wi-Fi"))
        #expect(NetHelperLogic.interfaceTitle(l[2]).contains("sans lien"))
        // jamais le Wi-Fi qui porte la connexion par défaut
        #expect(NetHelperLogic.defaultInterface(l) == "en7")
        #expect(NetHelperLogic.defaultInterface([iface("en0", kind: "wifi", def: true)]) == nil)
        #expect(NetHelperLogic.interfaceWarning(l[0])!.contains("connexion"))
        #expect(NetHelperLogic.interfaceWarning(l[1])!.contains("dédié"))
        #expect(NetHelperLogic.interfaceWarning(iface("en5", kind: "wifi"))!.contains("Non confirmé"))
        #expect(NetHelperLogic.interfaceWarning(l[2]) == nil)
    }

    @Test func validationDeLaCreation() {
        let nets = [net("usb", .bridge, interface: "en7")]
        #expect(NetHelperLogic.createProblem(kind: .bridge, interface: nil, subnet: "", networks: nets) != nil)
        #expect(NetHelperLogic.createProblem(kind: .bridge, interface: "en7", subnet: "", networks: nets)!.contains("« usb »"))
        #expect(NetHelperLogic.createProblem(kind: .bridge, interface: "en4", subnet: "", networks: nets) == nil)
        #expect(NetHelperLogic.createProblem(kind: .hostOnly, interface: nil, subnet: "", networks: nets) == nil)
        #expect(NetHelperLogic.createProblem(kind: .hostOnly, interface: nil, subnet: "10.9.0.0/24", networks: nets) == nil)
        for bad in ["10.9.0.0/16", "10.9.0.5/24", "8.8.8.0/24", "abc", "10.9.0/24", "300.1.1.0/24"] {
            #expect(NetHelperLogic.subnetProblem(bad) != nil, "\(bad)")
        }
        #expect(NetHelperLogic.subnetProblem("192.168.50.0/24") == nil)
        #expect(NetHelperLogic.subnetProblem("172.16.3.0/24") == nil)
        #expect(NetHelperLogic.subnetProblem("172.32.3.0/24") != nil)
    }

    @Test func modelesDePareFeu() {
        #expect(NetHelperLogic.firewallTemplates(for: .bridge) == ["allow_all", "cut"])
        #expect(NetHelperLogic.firewallTemplates(for: .shared).contains("internet_only"))
        #expect(NetHelperLogic.firewallTemplates(for: nil).count == 4)
    }

    @Test func etatDeLAssistant() {
        let s = NetHelperStatus(state: "not_installed", message: "", version: nil, sandboxed: false, ready: false)
        #expect(NetHelperLogic.helperTitle(s) == "Assistant réseau non installé")
        let r = NetHelperStatus(state: "ready", message: "", version: "0.1.0", sandboxed: false, ready: true)
        #expect(NetHelperLogic.helperTitle(r).contains("0.1.0"))
        #expect(NetHelperLogic.sandboxNote(r) != nil)
        let ok = NetHelperStatus(state: "ready", message: "", version: "0.1.0", sandboxed: true, ready: true)
        #expect(NetHelperLogic.sandboxNote(ok) == nil)
        #expect(NetHelperLogic.helperExplanation.contains("aucune commande"))
    }

    @Test func etatDeLInterface() {
        let off = NetworkUplink(
            connected: false, interface: "en7", backend: nil, mac: nil, mtu: 0, startAddress: nil, endAddress: nil,
            subnetMask: nil, message: "assistant réseau non installé", rxFrames: 0, txFrames: 0, rxBytes: 0, txBytes: 0,
            dropped: 0)
        #expect(NetHelperLogic.uplinkText(off).contains("non installé"))
        var on = off
        on.connected = true
        on.backend = "vmnet"
        on.mac = "02:00:00:aa:bb:cc"
        on.mtu = 1500
        #expect(NetHelperLogic.uplinkText(on).contains("vmnet sur en7"))
        #expect(NetHelperLogic.uplinkText(nil) == "")
    }

    @Test func commandeAdministrateurSansInjection() {
        let cmd = NetHelperLogic.installCommand(
            script: "/Applications/Ferrovisor.app/Contents/Resources/net-helper/install-net-helper.sh",
            binary: "/Applications/it's/fv-net-helper", uid: 501)
        #expect(cmd.contains("--uid 501"))
        #expect(cmd.contains("'/Applications/it'\\''s/fv-net-helper'"))
        let a = NetHelperLogic.appleScript(forShellCommand: cmd, prompt: "Installer \"l'assistant\"")
        #expect(a.hasPrefix("do shell script \""))
        #expect(a.hasSuffix("with administrator privileges"))
        // les guillemets et barres obliques inverses du texte sont échappés : pas de sortie de chaîne
        #expect(a.contains("Installer \\\"l'assistant\\\""))
        let evil = NetHelperLogic.appleScript(forShellCommand: "x\" & (do shell script \"id\") & \"", prompt: "p")
        #expect(!evil.contains("x\" &"))
        #expect(NetHelperLogic.uninstallCommand(script: "/a b/u.sh", purgeLogs: true) == "'/a b/u.sh' --purge-logs")
    }

    @Test func commandeDeLInstallateurRust() {
        let setup = "/Applications/Ferrovisor.app/Contents/Resources/net-helper/fv-net-helper-setup"
        let cmd = NetHelperLogic.setupInstallCommand(
            setup: setup, binary: "/Applications/it's/fv-net-helper", uid: 501)
        #expect(cmd == "'\(setup)' install --binary '/Applications/it'\\''s/fv-net-helper' --uid 501")
        #expect(NetHelperLogic.setupInstallCommand(setup: "/a", binary: "/b", uid: 7, noSandbox: true).hasSuffix("--uid 7 --no-sandbox"))
        #expect(NetHelperLogic.setupUninstallCommand(setup: "/a b/s", purgeLogs: true) == "'/a b/s' uninstall --purge-logs")
        #expect(NetHelperLogic.setupUninstallCommand(setup: "/a") == "'/a' uninstall")
    }

    @Test func seulsLesFichiersDuBundleSontLances() {
        let res = "/Applications/Ferrovisor.app/Contents/Resources"
        #expect(NetHelperLogic.isInside(res + "/net-helper/install-net-helper.sh", bundleResources: res))
        #expect(!NetHelperLogic.isInside("/tmp/install-net-helper.sh", bundleResources: res))
        #expect(!NetHelperLogic.isInside(res + "/../../../tmp/x", bundleResources: res))
        #expect(!NetHelperLogic.isInside(res, bundleResources: res))
    }
}
