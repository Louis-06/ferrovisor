import Testing

@testable import FerrovisorKit

@Suite struct EngineSummaryTests {
    @Test func moteurNatifAfficheFerrovisor() {
        let t = EngineSummary.firmware(
            native: true, firmwareFerrovisor: false, version: "edk2-stable202411",
            secureBootConfigured: false, secureBootEffective: nil)
        #expect(t == "Ferrovisor (edk2-stable202411) · Secure Boot inactif")
        #expect(EngineSummary.engine(native: true).contains("fv-vmm"))
        #expect(EngineSummary.display(appWindow: false, native: true) == "Fenêtre fv-vmm")
    }

    @Test func qemuInchange() {
        #expect(
            EngineSummary.firmware(
                native: false, firmwareFerrovisor: false, version: nil,
                secureBootConfigured: false, secureBootEffective: nil)
                == "EDK2 de Homebrew · Secure Boot inactif")
        #expect(
            EngineSummary.firmware(
                native: false, firmwareFerrovisor: true, version: "v1", secureBootConfigured: true,
                secureBootEffective: true) == "Ferrovisor (v1) · Secure Boot actif")
        #expect(EngineSummary.engine(native: false) == "QEMU")
        #expect(EngineSummary.display(appWindow: false, native: false) == "Fenêtre QEMU")
    }
}
