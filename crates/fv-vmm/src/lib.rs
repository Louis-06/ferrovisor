//! `fv-vmm` : hyperviseur Ferrovisor sur Hypervisor.framework (phase 10, jalon 10a).
//!
//! Les périphériques (`dev`), le bus, la carte mémoire, le device tree et PSCI sont indépendants
//! du framework et testés unitairement ; `hvf` et `vm` (macOS/Apple Silicon uniquement)
//! assemblent la machine. Voir `docs/phase-10.md`.

pub mod acpi;
pub mod bus;
pub mod dev;
pub mod esr;
pub mod fdt;
pub mod machine;
pub mod mem;
pub mod msi;
pub mod pci;
pub mod psci;
pub mod serial;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod hvf;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod vm;
