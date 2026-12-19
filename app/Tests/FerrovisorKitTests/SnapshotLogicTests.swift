import Foundation
import Testing

@testable import FerrovisorKit

@Suite struct SnapshotLogicTests {
    @Test func tailles() {
        #expect(SnapshotLogic.sizeText(bytes: 0) == "—")
        #expect(SnapshotLogic.sizeText(bytes: 106_954_752) == "102 Mio")
        #expect(SnapshotLogic.sizeText(bytes: 1_610_612_736) == "1,5 Gio")
    }

    @Test func nature() {
        #expect(SnapshotLogic.kindText(isLive: false, vmStateBytes: 0) == "À froid")
        #expect(SnapshotLogic.kindText(isLive: true, vmStateBytes: 106_954_752) == "Avec mémoire (102 Mio)")
        #expect(SnapshotLogic.kindText(isLive: true, vmStateBytes: 0) == "Avec mémoire")
    }

    @Test func priseSelonEtat() {
        #expect(SnapshotLogic.takeDescription(running: true, stopped: false)!.contains("mémoire"))
        #expect(SnapshotLogic.takeDescription(running: false, stopped: true)!.contains("à froid"))
        #expect(SnapshotLogic.takeDescription(running: false, stopped: false) == nil)
    }

    @Test func textesNeutresEtLinux() {
        // Aucun texte commun à Linux et Windows ne cite Windows (étape 16h).
        let communs = [
            SnapshotLogic.takeDescription(running: true, stopped: false)!,
            SnapshotLogic.restoreConfirmation(running: true, isLive: true),
            SnapshotLogic.diskOnlyConfirmation,
        ]
        for t in communs { #expect(!t.contains("Windows"), "\(t)") }
        #expect(SnapshotLogic.shutdownOfferButton(linux: true) == "Arrêter la VM et prendre l'instantané")
        #expect(SnapshotLogic.shutdownOfferButton(linux: false).contains("Windows"))
        #expect(SnapshotLogic.shutdownOfferExplanation(linux: true).hasPrefix("Linux"))
        let note = SnapshotLogic.cloneLinuxNote
        #expect(note.contains("nom d'hôte") && note.contains("MAC") && note.contains("mot de passe"))
        #expect(!note.contains("TPM") && !note.contains("SID"))
    }

    @Test func restaurationBloquee() {
        // À froid sur VM en marche : bloqué ; à chaud sur VM en marche ou arrêtée : permis.
        #expect(SnapshotLogic.restoreBlock(running: true, stopped: false, isLive: false, diskPresent: true) != nil)
        #expect(SnapshotLogic.restoreBlock(running: true, stopped: false, isLive: true, diskPresent: true) == nil)
        #expect(SnapshotLogic.restoreBlock(running: false, stopped: true, isLive: false, diskPresent: true) == nil)
        #expect(SnapshotLogic.restoreBlock(running: false, stopped: true, isLive: true, diskPresent: true) == nil)
        #expect(SnapshotLogic.restoreBlock(running: false, stopped: false, isLive: true, diskPresent: true) != nil)
        #expect(SnapshotLogic.restoreBlock(running: false, stopped: true, isLive: false, diskPresent: false) != nil)
    }

    @Test func confirmations() {
        #expect(SnapshotLogic.restoreConfirmation(running: true, isLive: true).contains("non sauvegardé"))
        #expect(SnapshotLogic.restoreConfirmation(running: true, isLive: true).contains("sans redémarrer"))
        #expect(SnapshotLogic.restoreConfirmation(running: false, isLive: true).contains("mémoire rechargée"))
        #expect(!SnapshotLogic.restoreConfirmation(running: false, isLive: false).contains("mémoire"))
        // Le disque seul d'un instantané avec mémoire n'est jamais silencieux.
        #expect(SnapshotLogic.diskOnlyConfirmation.contains("coupure de courant"))
    }

    @Test func nomDeVM() {
        #expect(SnapshotLogic.isValidVMName("Windows 11 copie"))
        #expect(!SnapshotLogic.isValidVMName(""))
        #expect(!SnapshotLogic.isValidVMName("../x"))
        #expect(!SnapshotLogic.isValidVMName("é"))
        #expect(!SnapshotLogic.isValidVMName(String(repeating: "a", count: 65)))
    }

    @Test func nomDuClone() {
        #expect(SnapshotLogic.suggestCloneName(from: "win", existing: []) == "win copie")
        #expect(SnapshotLogic.suggestCloneName(from: "win", existing: ["win copie"]) == "win copie 2")
        #expect(SnapshotLogic.suggestCloneName(from: "win", existing: ["win copie", "win copie 2"]) == "win copie 3")
        #expect(SnapshotLogic.suggestCloneName(from: String(repeating: "a", count: 64), existing: []).count <= 64)
    }
}
