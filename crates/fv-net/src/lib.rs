//! Réseau virtuel de Ferrovisor (étape 15a) : bibliothèque pure, testable sans VM.
pub mod analyze;
pub mod capfilter;
pub mod capture;
pub mod client;
pub mod daemon;
pub mod def;
pub mod dhcp;
pub mod dns;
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
pub mod testkit;
pub mod testproxy;
pub mod tunnel;
pub mod uplink;

/// Dossier de données par défaut (`$FV_HOME`, sinon `~/Library/Application Support/Ferrovisor`).
pub fn default_home() -> std::path::PathBuf {
    if let Some(d) = std::env::var_os("FV_HOME").filter(|v| !v.is_empty()) {
        return d.into();
    }
    std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
        .join("Library/Application Support/Ferrovisor")
}
