//! Textes de la fiche VM qui dépendent du moteur : natif (`fv-vmm`) ou ancien moteur.
//! Descendu de Swift (`EngineSummary`, étape 19h lot 1).

/// Ligne « Moteur ».
pub fn engine(native: bool) -> &'static str {
    if native {
        "Natif (fv-vmm, Hypervisor.framework)"
    } else {
        "Ancien moteur : ne démarre plus"
    }
}

/// Mention ajoutée sous le nom d'une VM de l'ancien moteur dans la liste (`None` : VM native).
pub fn legacy_tag(native: bool) -> Option<&'static str> {
    (!native).then_some("ancien moteur")
}

/// Bandeau de la fiche d'une VM de l'ancien moteur : pourquoi elle ne démarre pas et quoi faire.
pub fn legacy_banner(vm: &str) -> String {
    format!(
        "Cette VM vient de l'ancien moteur, que Ferrovisor ne démarre plus. Pour la convertir, utilisez la version 1.0.0-alpha.1 de Ferrovisor : {}",
        fv_config::convert_command(vm)
    )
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
    fn vm_de_l_ancien_moteur_garde_son_firmware() {
        assert_eq!(
            firmware(false, false, None, false, None),
            "EDK2 de Homebrew · Secure Boot inactif"
        );
        assert_eq!(
            firmware(false, true, Some("v1"), true, Some(true)),
            "Ferrovisor (v1) · Secure Boot actif"
        );
        assert!(engine(false).contains("Ancien moteur"));
    }

    /// Une VM de l'ancien moteur est présentée comme telle, avec la version qui la convertit.
    #[test]
    fn vm_de_l_ancien_moteur_est_annoncee() {
        assert_eq!(legacy_tag(false), Some("ancien moteur"));
        assert_eq!(legacy_tag(true), None);
        let banner = legacy_banner("Ma VM");
        assert!(banner.contains("1.0.0-alpha.1"), "{banner}");
        assert!(
            banner.contains("fvctl convert-backend 'Ma VM' --to native"),
            "{banner}"
        );
        for t in [engine(false), engine(true), banner.as_str()] {
            assert!(!t.to_lowercase().contains("qemu"), "{t}");
        }
    }
}
