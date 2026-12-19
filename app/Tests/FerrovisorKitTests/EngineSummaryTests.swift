import Testing

@testable import FerrovisorKit

@Suite struct EngineSummaryTests {
    @Test func moteurNatifAfficheFerrovisor() {
        let t = EngineSummary.firmware(
            native: true, firmwareFerrovisor: false, version: "edk2-stable202411",
            secureBootConfigured: false, secureBootEffective: nil)
        #expect(t == "Ferrovisor (edk2-stable202411) · Secure Boot inactif")
        #expect(EngineSummary.engine(native: true).contains("fv-vmm"))
    }

    @Test func moteurNatifSecureBootActif() {
        // Secure Boot enrôlé sous le natif : « actif » (phase 13).
        #expect(
            EngineSummary.firmware(
                native: true, firmwareFerrovisor: true, version: "v1", secureBootConfigured: true,
                secureBootEffective: true) == "Ferrovisor (v1) · Secure Boot actif")
        // Sans rapport du cœur : l'état configuré fait foi, le natif ne le force pas à « inactif ».
        #expect(
            EngineSummary.firmware(
                native: true, firmwareFerrovisor: true, version: nil, secureBootConfigured: true,
                secureBootEffective: nil) == "Ferrovisor · Secure Boot actif")
        // Clés non enrôlées dans les variables : inactif, quel que soit le moteur.
        #expect(
            EngineSummary.firmware(
                native: true, firmwareFerrovisor: true, version: nil, secureBootConfigured: true,
                secureBootEffective: false) == "Ferrovisor · Secure Boot inactif")
    }

    @Test func vmAMigrerGardeSonFirmware() {
        #expect(
            EngineSummary.firmware(
                native: false, firmwareFerrovisor: false, version: nil,
                secureBootConfigured: false, secureBootEffective: nil)
                == "EDK2 de Homebrew · Secure Boot inactif")
        #expect(
            EngineSummary.firmware(
                native: false, firmwareFerrovisor: true, version: "v1", secureBootConfigured: true,
                secureBootEffective: true) == "Ferrovisor (v1) · Secure Boot actif")
        #expect(EngineSummary.engine(native: false).contains("À migrer"))
    }

    /// Étape 17h : une VM de l'ancien moteur est présentée « à migrer », sans mot de passe de
    /// l'ancien moteur dans les textes de l'app.
    @Test func vmAMigrerEstAnnoncee() {
        #expect(EngineSummary.legacyTag(native: false) == "à migrer")
        #expect(EngineSummary.legacyTag(native: true) == nil)
        #expect(EngineSummary.legacyBanner.contains("Convertissez-la"))
        #expect(EngineSummary.engineSectionText(native: false).contains("conversion vers le moteur natif"))
        #expect(EngineSummary.engineSectionText(native: true).contains("natif"))
        let textes = [
            EngineSummary.engine(native: false), EngineSummary.engine(native: true),
            EngineSummary.legacyBanner, EngineSummary.engineSectionText(native: false),
            EngineSummary.engineSectionText(native: true), EngineSummary.revertMessage,
        ]
        for t in textes { #expect(!t.lowercased().contains("qemu"), "\(t)") }
    }
}

@Suite struct EngineConversionTextTests {
    @Test func conversion() {
        #expect(EngineSummary.convertButtonTitle() == "Convertir vers le moteur natif…")
        let plan = ConvertPlanInfo(
            toNative: true, possible: true, blockers: [], warnings: ["w"], unchanged: ["NVMe"],
            changed: ["TPM"], sourceBytes: 40 * 1_073_741_824, freeBytes: 1)
        let m = EngineSummary.convertMessage(vm: "win", plan: plan)
        #expect(m.contains("natif (fv-vmm)") && m.contains("qcow2 vers brut") && !m.contains("QEMU"))
        #expect(m.contains("Identique : NVMe") && m.contains("Change : TPM") && m.contains("À noter : w"))
        #expect(m.contains("40.0 Gio"))
        let refused = ConvertPlanInfo(
            toNative: true, possible: false, blockers: ["disque"], warnings: [], unchanged: [], changed: [],
            sourceBytes: 0, freeBytes: 0)
        #expect(EngineSummary.convertRefusal(refused) == "Conversion impossible :\n• disque")
        let snaps = ConvertPlanInfo(
            toNative: true, possible: false, blockers: ["2 instantanés : --drop-snapshots ou --keep-snapshot"],
            warnings: [], unchanged: [], changed: [], sourceBytes: 0, freeBytes: 0)
        #expect(EngineSummary.convertRefusal(snaps).contains("fvctl convert-backend"))
        let b = ConversionBackupInfo(fromNative: false, complete: true, oldDiskBytes: 2 * 1_073_741_824)
        #expect(EngineSummary.backupLine(b).contains("ancien moteur") && EngineSummary.backupLine(b).contains("2.0 Gio"))
        #expect(
            EngineSummary.backupLine(ConversionBackupInfo(fromNative: true, complete: false, oldDiskBytes: 0))
                .contains("interrompue"))
        #expect(EngineSummary.discardMessage(b).contains("2.0 Gio"))
        #expect(EngineSummary.revertMessage.contains("perdu"))
    }
}
