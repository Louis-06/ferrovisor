//! `fv-vmm` : hyperviseur Ferrovisor sur Hypervisor.framework (phase 10, jalon 10a).
//!
//! Les périphériques (`dev`), le bus, la carte mémoire, le device tree et PSCI sont indépendants
//! du framework et testés unitairement ; `hvf` et `vm` (macOS/Apple Silicon uniquement)
//! assemblent la machine. Voir `docs/phase-10.md`.

pub mod acpi;
pub mod audio;
pub mod bus;
pub mod console;
pub mod ctl;
pub mod dev;
pub mod direct;
pub mod diskfull;
pub mod esr;
pub mod fdt;
pub mod glctx;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod glproc;
pub mod hostmem;
pub mod insn;
pub mod keymap;
pub mod logguard;
pub mod machine;
pub mod mem;
pub mod msi;
pub mod pci;
pub mod psci;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod sandbox;
pub mod screen;
pub mod screens;
pub mod serial;
pub mod slirp;
pub mod snap;
pub mod virgl;
pub mod vmconsole;
pub mod vnc;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod hvf;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod usbhub;
pub mod vm;
pub mod vmsnap;
