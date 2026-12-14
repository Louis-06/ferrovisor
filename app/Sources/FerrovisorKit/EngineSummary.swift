import Foundation

/// Textes de la fiche VM qui dépendent du moteur (QEMU ou natif `fv-vmm`).
public enum EngineSummary {
    /// Ligne « Moteur ».
    public static func engine(native: Bool) -> String {
        native ? "Natif (fv-vmm, Hypervisor.framework)" : "QEMU"
    }

    /// Ligne « Écran » : fenêtre de l'app, ou fenêtre du moteur.
    public static func display(appWindow: Bool, native: Bool) -> String {
        if appWindow { return "Fenêtre Ferrovisor" }
        return native ? "Fenêtre fv-vmm" : "Fenêtre QEMU"
    }

    /// Ligne « Firmware » : « Ferrovisor (edk2-stable…) · Secure Boot actif ». Le moteur natif ne
    /// démarre que le firmware Ferrovisor, quel que soit l'indicateur de la configuration.
    public static func firmware(
        native: Bool, firmwareFerrovisor: Bool, version: String?, secureBootConfigured: Bool,
        secureBootEffective: Bool?
    ) -> String {
        let ferrovisor = native || firmwareFerrovisor
        let fw = ferrovisor ? "Ferrovisor" + (version.map { " (\($0))" } ?? "") : "EDK2 de Homebrew"
        let state = secureBootEffective ?? (secureBootConfigured && ferrovisor)
        return fw + " · Secure Boot " + (state ? "actif" : "inactif")
    }
}
