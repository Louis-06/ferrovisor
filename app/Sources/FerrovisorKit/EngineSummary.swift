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
    /// démarre que le firmware Ferrovisor, quel que soit l'indicateur de la configuration ; Secure
    /// Boot s'y comporte comme sous QEMU (état réel des variables UEFI, sinon la configuration).
    public static func firmware(
        native: Bool, firmwareFerrovisor: Bool, version: String?, secureBootConfigured: Bool,
        secureBootEffective: Bool?
    ) -> String {
        let ferrovisor = native || firmwareFerrovisor
        let fw = ferrovisor ? "Ferrovisor" + (version.map { " (\($0))" } ?? "") : "EDK2 de Homebrew"
        let state = secureBootEffective ?? (secureBootConfigured && ferrovisor)
        return fw + " · Secure Boot " + (state ? "actif" : "inactif")
    }

    // MARK: Choix du moteur à la création (phase 11)

    /// Libellé des choix de l'assistant de création.
    public static func choiceTitle(_ choice: EngineChoice) -> String {
        switch choice {
        case .auto: "Automatique (recommandé)"
        case .native: "Natif (fv-vmm)"
        case .qemu: "QEMU"
        }
    }

    /// Ligne affichée sous le sélecteur : moteur retenu et, s'il y a lieu, pourquoi.
    public static func newVMLine(_ plan: EnginePlan) -> String {
        if let refusal = plan.refusal { return refusal }
        if let note = plan.note { return note }
        if plan.explicit { return "Moteur choisi : " + engine(native: plan.native) + "." }
        return plan.native
            ? "Moteur retenu : natif (fv-vmm), le moteur par défaut des nouvelles VM."
            : "Moteur retenu : QEMU."
    }

    // MARK: Conversion de moteur (phase 11)

    /// Titre du bouton de conversion (proposé aux seules VM QEMU : le retour vers QEMU n'existe plus,
    /// seule l'annulation d'une conversion récente est possible).
    public static func convertButtonTitle() -> String {
        "Convertir vers le moteur natif…"
    }

    /// Texte de confirmation de la conversion (ce qui est identique, ce qui change, l'ancien disque).
    public static func convertMessage(vm: String, plan: ConvertPlanInfo) -> String {
        let target = plan.toNative ? "natif (fv-vmm)" : "QEMU"
        var lines = [
            "« \(vm) » sera convertie vers le moteur \(target). Le disque est réécrit "
                + "(qcow2 vers brut, sans QEMU) puis comparé à l'original : l'opération relit tout "
                + "le disque (une à plusieurs minutes) et occupe environ \(byteString(plan.sourceBytes)) de plus."
        ]
        lines.append(
            "L'ancien disque est conservé jusqu'à ce que vous validiez la conversion, "
                + "ou pour l'annuler (« Annuler la conversion »).")
        if !plan.unchanged.isEmpty {
            lines.append("Identique : " + plan.unchanged.joined(separator: " ; "))
        }
        if !plan.changed.isEmpty {
            lines.append("Change : " + plan.changed.joined(separator: " ; "))
        }
        if !plan.warnings.isEmpty {
            lines.append("À noter : " + plan.warnings.joined(separator: " ; "))
        }
        return lines.joined(separator: "\n\n")
    }

    /// Raisons pour lesquelles la conversion est refusée.
    public static func convertRefusal(_ plan: ConvertPlanInfo) -> String {
        "Conversion impossible :\n" + plan.blockers.map { "• " + $0 }.joined(separator: "\n")
            + (plan.blockers.contains { $0.contains("--drop-snapshots") }
                ? "\n\nLes instantanés internes se traitent avec « fvctl convert-backend » (Terminal), "
                    + "qui propose de les abandonner ou d'en garder."
                : "")
    }

    /// Ligne « Conversion » de la fiche quand l'ancien disque est conservé.
    public static func backupLine(_ b: ConversionBackupInfo) -> String {
        let from = b.fromNative ? "natif" : "QEMU"
        if !b.complete {
            return "Conversion interrompue (ancien moteur : \(from)) : « Annuler la conversion » remet l'état d'avant."
        }
        return "Ancien disque (\(from)) conservé : \(byteString(b.oldDiskBytes)). Validez la conversion pour le supprimer."
    }

    /// Confirmation de l'annulation : ce qui est perdu.
    public static let revertMessage =
        "La VM reviendra à son ancien moteur, avec son ancien disque, sa configuration, ses variables UEFI et son TPM "
        + "d'avant la conversion. Tout ce qui a été fait dans Windows depuis la conversion sera perdu."

    /// Confirmation de la validation : l'ancien disque disparaît.
    public static func discardMessage(_ b: ConversionBackupInfo) -> String {
        "L'ancien disque (\(byteString(b.oldDiskBytes))) sera supprimé : le retour arrière ne sera plus possible."
    }

    static func byteString(_ bytes: UInt64) -> String {
        let gib = Double(bytes) / 1_073_741_824
        return gib >= 1 ? String(format: "%.1f Gio", gib) : String(format: "%.0f Mio", Double(bytes) / 1_048_576)
    }
}
