import Foundation
import Testing

@testable import FerrovisorKit

private func device(
    _ vid: UInt16 = 0x1234, _ pid: UInt16 = 0x0001, name: String = "Clé", vendor: String = "Fab",
    location: String = "20-1", verdict: UsbVerdict = .ok, mounted: [String] = [], attached: Bool = false,
    rule: Bool = false, reason: String? = nil
) -> UsbDeviceInfo {
    UsbDeviceInfo(
        vendorId: vid, productId: pid, name: name, vendorName: vendor, location: location, isStorage: false,
        verdict: verdict, reason: reason, mounted: mounted, attached: attached, rule: rule)
}

@Suite struct UsbLogicTests {
    @Test func identifiants() {
        let d = device(0x05ac, 0x12a8, location: "20-1.2")
        #expect(UsbLogic.hexID(d) == "05ac:12a8")
        #expect(UsbLogic.key(d) == "05ac:12a8@20-1.2")
        #expect(UsbLogic.selector(d) == "20-1.2")
    }

    @Test func nouveauxAppareils() {
        let a = device(1, 1, location: "20-1")
        let b = device(2, 2, location: "20-2")
        let known: Set<String> = [UsbLogic.key(a)]
        #expect(UsbLogic.newlyPlugged(known: known, current: [a, b]).map(\.productId) == [2])
        // Refusé, indisponible, avec règle ou déjà connecté : pas d'invite.
        let refused = device(3, 3, location: "20-3", verdict: .refused)
        let capture = device(4, 4, location: "20-4", verdict: .needsCapture)
        let ruled = device(5, 5, location: "20-5", rule: true)
        let attached = device(6, 6, location: "20-6", attached: true)
        #expect(UsbLogic.newlyPlugged(known: [], current: [refused, capture, ruled, attached]).isEmpty)
        // Même appareil sur un autre port : nouveau.
        #expect(UsbLogic.newlyPlugged(known: known, current: [device(1, 1, location: "20-9")]).count == 1)
    }

    @Test func titre() {
        #expect(UsbLogic.menuTitle(device(0x1234, 1, name: "Clé", vendor: "Fab")) == "Clé (Fab) — 1234:0001")
        #expect(UsbLogic.menuTitle(device(0x1234, 1, name: "Fab Clé", vendor: "Fab")) == "Fab Clé — 1234:0001")
        #expect(UsbLogic.menuTitle(device(0x1234, 1, name: "Clé", vendor: " ")) == "Clé — 1234:0001")
    }

    @Test func entreeGrisee() {
        #expect(UsbLogic.disabledReason(device(), running: false) != nil)
        #expect(UsbLogic.disabledReason(device(), running: true) == nil)
        #expect(UsbLogic.disabledReason(device(verdict: .refused, reason: "clavier"), running: true) == "clavier")
        #expect(UsbLogic.disabledReason(device(verdict: .needsCapture), running: true) != nil)
        // Un appareil déjà connecté peut toujours être rendu au Mac.
        #expect(UsbLogic.disabledReason(device(verdict: .needsCapture, attached: true), running: true) == nil)
    }

    @Test func demontage() {
        #expect(UsbLogic.unmountPrompt(device()) == nil)
        #expect(UsbLogic.unmountPrompt(device(mounted: ["/Volumes/CLE"]))!.contains("/Volumes/CLE"))
    }

    @Test func invite() {
        let t = UsbLogic.promptText(device(name: "Clé"), vm: "win11")
        #expect(t.title.contains("Clé"))
        #expect(t.info.contains("win11"))
    }

    // MARK: assistant USB privilégié (phase 9b)

    private func helper(_ kind: UsbHelperKind, version: String = "0.1.0") -> UsbHelperInfo {
        UsbHelperInfo(kind: kind, detail: "", version: version, expected: "0.1.0")
    }

    @Test func installationDeLAssistant() {
        #expect(UsbLogic.helperInstallTitle(helper(.ready)) == nil)
        #expect(UsbLogic.helperInstallTitle(helper(.notInstalled)) == "Installer l'assistant USB…")
        #expect(UsbLogic.helperInstallTitle(helper(.notRunning)) == "Installer l'assistant USB…")
        #expect(UsbLogic.helperInstallTitle(helper(.outdated, version: "0.0.9")) == "Mettre à jour l'assistant USB…")
        #expect(UsbLogic.helperStatusLine(helper(.ready)).contains("prêt"))
        #expect(UsbLogic.helperStatusLine(helper(.outdated, version: "0.0.9")).contains("0.0.9"))
    }

    @Test func commandeAdministrateur() {
        // Chemins avec espace et apostrophe : jamais interprétés par le shell.
        let cmd = UsbLogic.installCommand(
            script: "/Applications/Ferro visor.app/Contents/Resources/usb-helper/install-usb-helper.sh",
            binary: "/tmp/it's/fv-usb-helper", uid: 501)
        #expect(cmd.hasPrefix("'/Applications/Ferro visor.app/"))
        #expect(cmd.contains("--binary '/tmp/it'\\''s/fv-usb-helper'"))
        #expect(cmd.hasSuffix("--uid 501"))
        // AppleScript : guillemets et antislash échappés
        let src = UsbLogic.osascriptSource("a \"b\" \\c", prompt: "P")
        #expect(src == "do shell script \"a \\\"b\\\" \\\\c\" with prompt \"P\" with administrator privileges")
    }
}
