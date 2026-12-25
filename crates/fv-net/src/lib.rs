//! Réseau virtuel de Ferrovisor (étape 15a) : bibliothèque pure, testable sans VM.
pub mod analyze;
pub mod capfilter;
pub mod capture;
pub mod client;
pub mod daemon;
pub mod def;
pub mod dhcp;
pub mod dns;
pub mod editlock;
pub mod egress;
pub mod firewall;
pub mod gateway;
pub mod nat;
pub mod pcapng;
pub mod pkt;
pub mod portfwd;
pub mod proto;
pub mod secret;
pub mod shaping;
pub mod smbreap;
pub mod switch;
mod tcpsend;
pub mod testkit;
pub mod testproxy;
pub mod tunnel;
pub mod uplink;

/// Dossier de développement : `$FV_DEV_DIR`, sinon `~/.ferrovisor`. Il ne sert qu'en repli (binaires
/// construits à la main, firmware, pile 3D) : une app installée utilise d'abord ses propres
/// composants (`Contents/MacOS`, `Contents/Resources`). Définir `FV_DEV_DIR` sur un dossier vide
/// masque `~/.ferrovisor` (essais « app seule »).
pub fn dev_dir() -> Option<std::path::PathBuf> {
    dev_dir_from(std::env::var_os("FV_DEV_DIR"), std::env::var_os("HOME"))
}

/// Cœur de [`dev_dir`] : valeurs de `FV_DEV_DIR` et de `HOME` données.
pub fn dev_dir_from(
    fv_dev_dir: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    if let Some(d) = fv_dev_dir.filter(|v| !v.is_empty()) {
        return Some(d.into());
    }
    home.filter(|h| !h.is_empty())
        .map(|h| std::path::PathBuf::from(h).join(".ferrovisor"))
}

/// Dossier de données par défaut (`$FV_HOME`, sinon `~/Library/Application Support/Ferrovisor`).
pub fn default_home() -> std::path::PathBuf {
    if let Some(d) = std::env::var_os("FV_HOME").filter(|v| !v.is_empty()) {
        return d.into();
    }
    std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
        .join("Library/Application Support/Ferrovisor")
}

#[cfg(test)]
mod dev_dir_tests {
    use super::dev_dir_from;
    use std::path::PathBuf;

    #[test]
    fn la_variable_masque_le_dossier_personnel() {
        assert_eq!(
            dev_dir_from(Some("/x/vide".into()), Some("/h".into())),
            Some(PathBuf::from("/x/vide"))
        );
        assert_eq!(
            dev_dir_from(None, Some("/h".into())),
            Some(PathBuf::from("/h/.ferrovisor"))
        );
        assert_eq!(
            dev_dir_from(Some("".into()), Some("/h".into())),
            Some(PathBuf::from("/h/.ferrovisor"))
        );
        assert_eq!(dev_dir_from(None, None), None);
    }
}
