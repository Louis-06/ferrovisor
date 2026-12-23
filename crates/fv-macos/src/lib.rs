//! Lectures du système macOS par API directes (étape 19c du plan « Rust maximum »).
//!
//! Remplace des programmes lancés jusque-là : `defaults` (→ [`prefs`], CoreFoundation),
//! `networksetup -listallhardwareports` (→ [`netif::hardware_ports`], SystemConfiguration),
//! `route -n get default` (→ [`netif::default_route_interface`], table de routage par `sysctl`),
//! `ps -p <pid> -o args=` (→ [`proc::process_args`], `KERN_PROCARGS2`) et
//! `codesign -d --entitlements -` (→ [`codesign`], lecture du bloc de signature du Mach-O).
//!
//! **Lecture seule** : aucune fonction ne modifie un réglage, une route ou un fichier. Les
//! analyseurs (table de routage, arguments d'un processus, Mach-O) sont du Rust pur, testés sur des
//! données forgées ; seules les fonctions d'accès au système sont propres à macOS.

pub mod codesign;
pub mod netif;
pub mod proc;
pub mod routes;

#[cfg(target_os = "macos")]
pub mod cf;
pub mod prefs;
