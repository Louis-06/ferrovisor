//! Textes de la fiche VM qui dépendent du moteur : natif (`fv-vmm`) ou ancien moteur « à migrer ».
//! Descendu de Swift (`EngineSummary`, étape 19h lot 1).

use super::text::engine_byte_text as byte_string;

/// Ligne « Moteur ».
pub fn engine(native: bool) -> &'static str {
    if native {
        "Natif (fv-vmm, Hypervisor.framework)"
    } else {
        "À migrer : ancien moteur, qui ne démarre plus"
    }
}

/// Mention ajoutée sous le nom d'une VM « à migrer » dans la liste (`None` : VM native).
pub fn legacy_tag(native: bool) -> Option<&'static str> {
    (!native).then_some("à migrer")
}

/// Bandeau de la fiche d'une VM « à migrer » : pourquoi elle ne démarre pas et quoi faire.
pub const LEGACY_BANNER: &str = "Cette VM utilise l'ancien moteur, que Ferrovisor ne démarre plus. Convertissez-la au moteur natif (section Moteur) : l'ancien disque est conservé jusqu'à votre validation.";

/// Texte de la section « Moteur » de la fiche.
pub fn engine_section_text(native: bool) -> &'static str {
    if native {
        "Cette VM utilise le moteur natif (fv-vmm). Une conversion récente peut encore être validée ou annulée ci-dessous."
    } else {
        "Une VM ne change jamais de moteur toute seule. La conversion vers le moteur natif réécrit le disque (VM arrêtée) et garde l'ancien jusqu'à votre validation. Il n'y a pas de retour, seulement l'annulation d'une conversion récente."
    }
}

/// Ligne « Firmware » : « Ferrovisor (edk2-stable…) · Secure Boot actif ». Le moteur natif ne
/// démarre que le firmware Ferrovisor, quel que soit l'indicateur de la configuration ; Secure
/// Boot suit l'état réel des variables UEFI, sinon la configuration.
pub fn firmware(
    native: bool,
    firmware_ferrovisor: bool,
    version: Option<&str>,
    secure_boot_configured: bool,
    secure_boot_effective: Option<bool>,
) -> String {
    let ferrovisor = native || firmware_ferrovisor;
    let fw = if ferrovisor {
        format!(
            "Ferrovisor{}",
            version.map(|v| format!(" ({v})")).unwrap_or_default()
        )
    } else {
        "EDK2 de Homebrew".to_string()
    };
    let state = secure_boot_effective.unwrap_or(secure_boot_configured && ferrovisor);
    format!(
        "{fw} · Secure Boot {}",
        if state { "actif" } else { "inactif" }
    )
}

/// Titre du bouton de conversion (proposé aux seules VM « à migrer »).
pub const CONVERT_BUTTON_TITLE: &str = "Convertir vers le moteur natif…";

/// Ce que dit le plan de conversion (copie des champs utiles de `ConvertPlanInfo`).
pub struct PlanFacts<'a> {
    pub source_bytes: u64,
    pub unchanged: &'a [String],
    pub changed: &'a [String],
    pub warnings: &'a [String],
    pub blockers: &'a [String],
}

/// Texte de confirmation de la conversion (ce qui est identique, ce qui change, l'ancien disque).
pub fn convert_message(vm: &str, plan: &PlanFacts) -> String {
    let mut lines = vec![
        format!(
            "« {vm} » sera convertie vers le moteur natif (fv-vmm). Le disque est réécrit (qcow2 vers brut) puis comparé à l'original : l'opération relit tout le disque (une à plusieurs minutes) et occupe environ {} de plus.",
            byte_string(plan.source_bytes)
        ),
        "L'ancien disque est conservé jusqu'à ce que vous validiez la conversion, ou pour l'annuler (« Annuler la conversion »).".to_string(),
    ];
    if !plan.unchanged.is_empty() {
        lines.push(format!("Identique : {}", plan.unchanged.join(" ; ")));
    }
    if !plan.changed.is_empty() {
        lines.push(format!("Change : {}", plan.changed.join(" ; ")));
    }
    if !plan.warnings.is_empty() {
        lines.push(format!("À noter : {}", plan.warnings.join(" ; ")));
    }
    lines.join("\n\n")
}

/// Raisons pour lesquelles la conversion est refusée.
pub fn convert_refusal(plan: &PlanFacts) -> String {
    let list = plan
        .blockers
        .iter()
        .map(|b| format!("• {b}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut out = format!("Conversion impossible :\n{list}");
    if plan.blockers.iter().any(|b| b.contains("--drop-snapshots")) {
        out.push_str("\n\nLes instantanés internes se traitent avec « fvctl convert-backend » (Terminal), qui propose de les abandonner ou d'en garder.");
    }
    out
}

/// Ligne « Conversion » de la fiche quand l'ancien disque est conservé.
pub fn backup_line(from_native: bool, complete: bool, old_disk_bytes: u64) -> String {
    let from = if from_native {
        "natif"
    } else {
        "ancien moteur"
    };
    if !complete {
        return format!(
            "Conversion interrompue (ancien moteur : {from}) : « Annuler la conversion » remet l'état d'avant."
        );
    }
    format!(
        "Ancien disque ({from}) conservé : {}. Validez la conversion pour le supprimer.",
        byte_string(old_disk_bytes)
    )
}

/// Confirmation de l'annulation : ce qui est perdu.
pub const REVERT_MESSAGE: &str = "La VM reviendra à son ancien moteur, avec son ancien disque, sa configuration, ses variables UEFI et son TPM d'avant la conversion. Tout ce qui a été fait dans Windows depuis la conversion sera perdu.";

/// Confirmation de la validation : l'ancien disque disparaît.
pub fn discard_message(old_disk_bytes: u64) -> String {
    format!(
        "L'ancien disque ({}) sera supprimé : le retour arrière ne sera plus possible.",
        byte_string(old_disk_bytes)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moteur_natif_affiche_ferrovisor() {
        let t = firmware(true, false, Some("edk2-stable202411"), false, None);
        assert_eq!(t, "Ferrovisor (edk2-stable202411) · Secure Boot inactif");
        assert!(engine(true).contains("fv-vmm"));
    }

    #[test]
    fn moteur_natif_secure_boot_actif() {
        // Secure Boot enrôlé sous le natif : « actif » (phase 13).
        assert_eq!(
            firmware(true, true, Some("v1"), true, Some(true)),
            "Ferrovisor (v1) · Secure Boot actif"
        );
        // Sans rapport du cœur : l'état configuré fait foi.
        assert_eq!(
            firmware(true, true, None, true, None),
            "Ferrovisor · Secure Boot actif"
        );
        // Clés non enrôlées dans les variables : inactif, quel que soit le moteur.
        assert_eq!(
            firmware(true, true, None, true, Some(false)),
            "Ferrovisor · Secure Boot inactif"
        );
    }

    #[test]
    fn vm_a_migrer_garde_son_firmware() {
        assert_eq!(
            firmware(false, false, None, false, None),
            "EDK2 de Homebrew · Secure Boot inactif"
        );
        assert_eq!(
            firmware(false, true, Some("v1"), true, Some(true)),
            "Ferrovisor (v1) · Secure Boot actif"
        );
        assert!(engine(false).contains("À migrer"));
    }

    /// Étape 17h : une VM de l'ancien moteur est présentée « à migrer », sans mot de passe de
    /// l'ancien moteur dans les textes de l'app.
    #[test]
    fn vm_a_migrer_est_annoncee() {
        assert_eq!(legacy_tag(false), Some("à migrer"));
        assert_eq!(legacy_tag(true), None);
        assert!(LEGACY_BANNER.contains("Convertissez-la"));
        assert!(engine_section_text(false).contains("conversion vers le moteur natif"));
        assert!(engine_section_text(true).contains("natif"));
        for t in [
            engine(false),
            engine(true),
            LEGACY_BANNER,
            engine_section_text(false),
            engine_section_text(true),
            REVERT_MESSAGE,
        ] {
            assert!(!t.to_lowercase().contains("qemu"), "{t}");
        }
    }

    #[test]
    fn conversion() {
        assert_eq!(CONVERT_BUTTON_TITLE, "Convertir vers le moteur natif…");
        let (w, u, c) = (
            vec!["w".to_string()],
            vec!["NVMe".to_string()],
            vec!["TPM".to_string()],
        );
        let plan = PlanFacts {
            source_bytes: 40 * 1_073_741_824,
            unchanged: &u,
            changed: &c,
            warnings: &w,
            blockers: &[],
        };
        let m = convert_message("win", &plan);
        assert!(
            m.contains("natif (fv-vmm)") && m.contains("qcow2 vers brut") && !m.contains("QEMU")
        );
        assert!(
            m.contains("Identique : NVMe")
                && m.contains("Change : TPM")
                && m.contains("À noter : w")
        );
        assert!(m.contains("40.0 Gio"));
        let b = vec!["disque".to_string()];
        let refused = PlanFacts {
            source_bytes: 0,
            unchanged: &[],
            changed: &[],
            warnings: &[],
            blockers: &b,
        };
        assert_eq!(
            convert_refusal(&refused),
            "Conversion impossible :\n• disque"
        );
        let s = vec!["2 instantanés : --drop-snapshots ou --keep-snapshot".to_string()];
        let snaps = PlanFacts {
            blockers: &s,
            ..refused
        };
        assert!(convert_refusal(&snaps).contains("fvctl convert-backend"));
        let line = backup_line(false, true, 2 * 1_073_741_824);
        assert!(line.contains("ancien moteur") && line.contains("2.0 Gio"));
        assert!(backup_line(true, false, 0).contains("interrompue"));
        assert!(discard_message(2 * 1_073_741_824).contains("2.0 Gio"));
        assert!(REVERT_MESSAGE.contains("perdu"));
    }
}
