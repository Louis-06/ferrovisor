//! Textes et règles de la fenêtre « Instantanés » et du clonage. Descendu de Swift
//! (`SnapshotLogic`, étape 19h lot 1).

pub use super::text::snapshot_size_text as size_text;

/// Nature de l'instantané, pour la liste.
pub fn kind_text(is_live: bool, while_running: bool, vm_state_bytes: u64) -> String {
    if while_running {
        return "Disque seul, VM en marche".into();
    }
    if !is_live {
        return "À froid".into();
    }
    let size = size_text(vm_state_bytes);
    if size == "—" {
        "Avec mémoire".into()
    } else {
        format!("Avec mémoire ({size})")
    }
}

/// Ce que fera « Prendre un instantané » selon l'état de la VM ; `None` : impossible.
pub fn take_description(running: bool, stopped: bool) -> Option<&'static str> {
    if running {
        Some("VM en marche : l'instantané inclura la mémoire (retour sans redémarrer le système).")
    } else if stopped {
        Some("VM arrêtée : instantané à froid (disque, UEFI et TPM).")
    } else {
        None
    }
}

/// Raison pour laquelle on ne peut pas revenir à cet instantané maintenant ; `None` : possible.
pub fn restore_block(
    running: bool,
    stopped: bool,
    is_live: bool,
    disk_present: bool,
) -> Option<&'static str> {
    if !disk_present {
        Some("L'instantané n'existe plus dans le disque : supprimez-le de la liste.")
    } else if running && !is_live {
        Some("Instantané à froid : arrêtez la VM d'abord.")
    } else if !running && !stopped {
        Some("La VM est en cours de démarrage ou d'arrêt.")
    } else {
        None
    }
}

/// Texte de confirmation avant de revenir à un instantané.
pub fn restore_confirmation(running: bool, is_live: bool) -> String {
    let mut text = String::from("L'état actuel non sauvegardé de la VM sera perdu.");
    if is_live && !running {
        text.push_str(" La VM démarrera dans l'état exact de l'instantané (mémoire rechargée).");
    } else if is_live {
        text.push_str(" La VM sera arrêtée puis relancée dans l'état de l'instantané : le système reprendra là où il en était, sans redémarrer.");
    }
    text
}

/// Confirmation de la restauration « disque seul » d'un instantané avec mémoire : jamais
/// proposée sans que l'utilisateur l'accepte explicitement.
pub const DISK_ONLY_CONFIRMATION: &str = "Seul le disque sera restauré : le système redémarrera comme après une coupure de courant (la mémoire de l'instantané ne sera pas rechargée) et peut signaler un arrêt incorrect.";

/// Texte de confirmation avant de supprimer un instantané.
pub const DELETE_CONFIRMATION: &str = "L'instantané sera supprimé. La place n'est pas toujours rendue tout de suite au Mac : le disque de la VM la réutilise.";

/// Avertissement du clonage quand le TPM est réinitialisé.
pub const FRESH_TPM_WARNING: &str = "Si Windows a activé le chiffrement de l'appareil (BitLocker), un TPM neuf lui fera demander la clé de récupération au premier démarrage.";

pub const CLONE_DUPLICATE_NOTE: &str = "Windows reçoit un nom d'ordinateur à lui, visible après le premier redémarrage du clone. Son identifiant (SID) reste celui de l'original : sans conséquence pour un usage personnel, à éviter sur un même domaine.";

/// Clone d'une VM Linux (étape 16h) : identité renouvelée par l'agent invité.
pub const CLONE_LINUX_NOTE: &str = "Au premier démarrage, le clone prend son propre nom d'hôte (dérivé de son nom), un nouvel identifiant machine et de nouvelles clés SSH ; sa carte réseau reçoit une nouvelle adresse MAC. Le compte et son mot de passe ne changent pas. L'agent invité doit être installé et à jour.";

/// Refus d'un instantané avec la mémoire : titre du bouton de repli selon le système.
pub fn shutdown_offer_button(linux: bool) -> &'static str {
    if linux {
        "Arrêter la VM et prendre l'instantané"
    } else {
        "Arrêter Windows et prendre l'instantané"
    }
}

/// Texte du repli : arrêt propre, instantané à froid, redémarrage.
pub fn shutdown_offer_explanation(linux: bool) -> String {
    format!(
        "{} sera arrêté proprement, l'instantané pris à froid, puis la VM redémarrée.",
        if linux { "Linux" } else { "Windows" }
    )
}

/// Texte du disque seul, proposé quand la mémoire ne peut pas être enregistrée.
pub const RUNNING_DISK_EXPLANATION: &str =
    "« Disque seul » garde la VM en marche : elle se fige quelques secondes. Si vous revenez à cet \
     instantané, le système démarrera comme après une coupure de courant : enregistrez d'abord votre travail.";

/// Un nom de VM valide : 1 à 64 caractères parmi A-Z a-z 0-9 espace _ - (règle de `fv-config`,
/// la même que celle de `fvctl`).
pub fn is_valid_vm_name(name: &str) -> bool {
    fv_config::validate_new_name(name).is_ok()
}

/// Nom proposé pour le clone : « <nom> copie », puis « <nom> copie 2 »…
pub fn suggest_clone_name(name: &str, existing: &[String]) -> String {
    clone_name_in(name, existing, fv_i18n::english())
}

fn clone_name_in(name: &str, existing: &[String], en: bool) -> String {
    let copy = if en { "copy" } else { "copie" };
    let mut candidate = format!("{name} {copy}");
    let mut n = 2;
    while existing.contains(&candidate) {
        candidate = format!("{name} {copy} {n}");
        n += 1;
    }
    candidate.chars().take(64).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nom_de_clone_anglais() {
        let taken = vec!["web copy".to_string()];
        assert_eq!(clone_name_in("web", &taken, true), "web copy 2");
    }

    #[test]
    fn tailles() {
        assert_eq!(size_text(0), "—");
        assert_eq!(size_text(106_954_752), "102 Mio");
        assert_eq!(size_text(1_610_612_736), "1,5 Gio");
    }

    #[test]
    fn nature() {
        assert_eq!(kind_text(false, false, 0), "À froid");
        assert_eq!(
            kind_text(true, false, 106_954_752),
            "Avec mémoire (102 Mio)"
        );
        assert_eq!(kind_text(true, false, 0), "Avec mémoire");
        assert_eq!(kind_text(false, true, 0), "Disque seul, VM en marche");
    }

    #[test]
    fn prise_selon_etat() {
        assert!(take_description(true, false).unwrap().contains("mémoire"));
        assert!(take_description(false, true).unwrap().contains("à froid"));
        assert_eq!(take_description(false, false), None);
    }

    #[test]
    fn textes_neutres_et_linux() {
        // Aucun texte commun à Linux et Windows ne cite Windows (étape 16h).
        let communs = [
            take_description(true, false).unwrap().to_string(),
            restore_confirmation(true, true),
            DISK_ONLY_CONFIRMATION.to_string(),
        ];
        for t in &communs {
            assert!(!t.contains("Windows"), "{t}");
        }
        assert_eq!(
            shutdown_offer_button(true),
            "Arrêter la VM et prendre l'instantané"
        );
        assert!(shutdown_offer_button(false).contains("Windows"));
        assert!(shutdown_offer_explanation(true).starts_with("Linux"));
        let note = CLONE_LINUX_NOTE;
        assert!(
            note.contains("nom d'hôte") && note.contains("MAC") && note.contains("mot de passe")
        );
        assert!(!note.contains("TPM") && !note.contains("SID"));
    }

    #[test]
    fn restauration_bloquee() {
        // À froid sur VM en marche : bloqué ; à chaud sur VM en marche ou arrêtée : permis.
        assert!(restore_block(true, false, false, true).is_some());
        assert!(restore_block(true, false, true, true).is_none());
        assert!(restore_block(false, true, false, true).is_none());
        assert!(restore_block(false, true, true, true).is_none());
        assert!(restore_block(false, false, true, true).is_some());
        assert!(restore_block(false, true, false, false).is_some());
    }

    #[test]
    fn confirmations() {
        assert!(restore_confirmation(true, true).contains("non sauvegardé"));
        assert!(restore_confirmation(true, true).contains("sans redémarrer"));
        assert!(restore_confirmation(false, true).contains("mémoire rechargée"));
        assert!(!restore_confirmation(false, false).contains("mémoire"));
        // Le disque seul d'un instantané avec mémoire n'est jamais silencieux.
        assert!(DISK_ONLY_CONFIRMATION.contains("coupure de courant"));
    }

    #[test]
    fn nom_de_vm() {
        assert!(is_valid_vm_name("Windows 11 copie"));
        assert!(!is_valid_vm_name(""));
        assert!(!is_valid_vm_name("../x"));
        assert!(!is_valid_vm_name("é"));
        assert!(!is_valid_vm_name(&"a".repeat(65)));
    }

    #[test]
    fn nom_du_clone() {
        assert_eq!(suggest_clone_name("win", &[]), "win copie");
        assert_eq!(
            suggest_clone_name("win", &["win copie".into()]),
            "win copie 2"
        );
        assert_eq!(
            suggest_clone_name("win", &["win copie".into(), "win copie 2".into()]),
            "win copie 3"
        );
        assert!(suggest_clone_name(&"a".repeat(64), &[]).chars().count() <= 64);
    }
}
