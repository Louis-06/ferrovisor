import Foundation

/// Textes de la fiche VM qui dépendent du moteur : natif (`fv-vmm`) ou ancien moteur « à migrer ».
public enum EngineSummary {
    /// Ligne « Moteur ».
    public static func engine(native: Bool) -> String {
        native
            ? "Natif (fv-vmm, Hypervisor.framework)"
            : "À migrer : ancien moteur, qui ne démarre plus"
    }

    /// Mention ajoutée sous le nom d'une VM « à migrer » dans la liste (`nil` : VM native).
    public static func legacyTag(native: Bool) -> String? {
        native ? nil : "à migrer"
    }

    /// Bandeau de la fiche d'une VM « à migrer » : pourquoi elle ne démarre pas et quoi faire.
    public static let legacyBanner =
        "Cette VM utilise l'ancien moteur, que Ferrovisor ne démarre plus. Convertissez-la au moteur natif "
        + "(section Moteur) : l'ancien disque est conservé jusqu'à votre validation."

    /// Texte de la section « Moteur » de la fiche.
    public static func engineSectionText(native: Bool) -> String {
        native
            ? "Cette VM utilise le moteur natif (fv-vmm). Une conversion récente peut encore être validée ou annulée ci-dessous."
            : "Une VM ne change jamais de moteur toute seule. La conversion vers le moteur natif réécrit le disque "
                + "(VM arrêtée) et garde l'ancien jusqu'à votre validation. Il n'y a pas de retour, "
                + "seulement l'annulation d'une conversion récente."
    }

    /// Ligne « Firmware » : « Ferrovisor (edk2-stable…) · Secure Boot actif ». Le moteur natif ne
    /// démarre que le firmware Ferrovisor, quel que soit l'indicateur de la configuration ; Secure
    /// Boot suit l'état réel des variables UEFI, sinon la configuration.
    public static func firmware(
        native: Bool, firmwareFerrovisor: Bool, version: String?, secureBootConfigured: Bool,
        secureBootEffective: Bool?
    ) -> String {
        let ferrovisor = native || firmwareFerrovisor
        let fw = ferrovisor ? "Ferrovisor" + (version.map { " (\($0))" } ?? "") : "EDK2 de Homebrew"
        let state = secureBootEffective ?? (secureBootConfigured && ferrovisor)
        return fw + " · Secure Boot " + (state ? "actif" : "inactif")
    }

    // MARK: Conversion de moteur (phase 11)

    /// Titre du bouton de conversion (proposé aux seules VM « à migrer » : le retour vers l'ancien moteur
    /// n'existe plus, seule l'annulation d'une conversion récente est possible).
    public static func convertButtonTitle() -> String {
        "Convertir vers le moteur natif…"
    }

    /// Texte de confirmation de la conversion (ce qui est identique, ce qui change, l'ancien disque).
    public static func convertMessage(vm: String, plan: ConvertPlanInfo) -> String {
        var lines = [
            "« \(vm) » sera convertie vers le moteur natif (fv-vmm). Le disque est réécrit "
                + "(qcow2 vers brut) puis comparé à l'original : l'opération relit tout "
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
        let from = b.fromNative ? "natif" : "ancien moteur"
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
