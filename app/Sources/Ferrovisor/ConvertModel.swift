import FerrovisorKit
import Foundation
import Observation

/// État de la feuille « Convertir le moteur… » (thread principal ; pas de @State, voir
/// FerrovisorApp).
@MainActor @Observable
final class ConvertUI {
    /// VM à convertir (feuille ouverte tant qu'elle est renseignée).
    var vm: String?
    var toNative = true
    var plan: ConvertPlanInfo?
    var loading = false
    var working = false
    var error: String?

    func start(vm: String, toNative: Bool) {
        self.vm = vm
        self.toNative = toNative
        plan = nil
        loading = true
        working = false
        error = nil
    }
}

extension AppModel {
    /// Ouvre la feuille et calcule ce que ferait la conversion (rien n'est modifié).
    func startConvert(_ name: String) async {
        // Seul le sens « à migrer » vers natif existe.
        guard let vm = vms.first(where: { $0.name == name }), !vm.engineNative else { return }
        let toNative = true
        convertUI.start(vm: name, toNative: toNative)
        do {
            convertUI.plan = try await service.planConvert(name, toNative: toNative)
        } catch {
            convertUI.error = message(for: error)
        }
        convertUI.loading = false
    }

    /// Convertit la VM de `convertUI.vm` ; la feuille reste ouverte (avec l'erreur) en cas d'échec.
    func convertEngine() async {
        guard let name = convertUI.vm else { return }
        let ui = convertUI
        ui.working = true
        ui.error = nil
        var failed = false
        await runLong(
            name, String(localized: "Conversion du moteur…"),
            { progress in
                _ = try await service.convertEngine(name, toNative: ui.toNative, progress: progress)
            },
            onError: { error in
                ui.error = message(for: error)
                failed = true
                return true
            })
        ui.working = false
        if !failed { ui.vm = nil }
    }

    /// Valide la conversion : supprime l'ancien disque.
    func discardConversionBackup(_ name: String) async {
        await run(name, String(localized: "Suppression de l'ancien disque…")) {
            try await service.discardConversionBackup(name)
        }
    }

    /// Annule la conversion : ancien moteur, ancien disque, UEFI et TPM d'avant.
    func revertConversion(_ name: String) async {
        await runLong(name, String(localized: "Retour à l'état d'avant la conversion…")) { progress in
            try await service.revertEngineConversion(name, progress: progress)
        }
    }

    /// Sauvegarde de conversion par VM (pour la fiche), relue quand l'état de la VM change.
    func refreshConversionBackup(_ name: String) async {
        conversionBackups[name] = try? await service.conversionBackup(name)
    }
}
