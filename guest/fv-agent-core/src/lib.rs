//! Logique commune aux agents invités (Windows et Linux) : aucune dépendance au système, testée
//! sur l'hôte. Les parties propres à un système (service, tube ou port, installation) restent
//! dans `guest/fv-agent` et `guest/fv-agent-linux`.

pub mod absent;
pub mod exec;
pub mod linux;
pub mod png;
pub mod update;

/// Hexadécimal minuscule.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
