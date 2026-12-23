//! Carte mémoire et interruptions de la machine Ferrovisor « virt ».
//!
//! La carte reprend celle de la machine `virt` de QEMU (le firmware ArmVirtQemu en dépend :
//! flash CODE en 0, flash VARS en 0x0400_0000, RAM en 0x4000_0000, DTB au début de la RAM), sauf
//! pour le GIC : Hypervisor.framework impose une région de redistributeurs de 32 Mio (256 vCPU),
//! qui ne tient pas à l'adresse de QEMU (0x080A_0000) sans écraser l'UART ; elle est donc placée
//! en 0x0c00_0000. Tout le firmware lit ces adresses dans le device tree.

pub const FLASH_SIZE: u64 = 64 * 1024 * 1024;
pub const FLASH_CODE_BASE: u64 = 0x0000_0000;
pub const FLASH_VARS_BASE: u64 = 0x0400_0000;

pub const GICD_BASE: u64 = 0x0800_0000;
pub const GICD_SIZE: u64 = 0x1_0000;
/// Trame MSI du GIC (registre `SETSPI_NSR`, style GICv2m), gérée par le framework.
pub const GICM_BASE: u64 = 0x0801_0000;
pub const GICM_SIZE: u64 = 0x1_0000;
pub const GICR_BASE: u64 = 0x0c00_0000;
/// Première interruption SPI utilisable par message (MSI) et nombre de numéros réservés.
pub const MSI_INTID_BASE: u32 = 928;
pub const MSI_INTID_COUNT: u32 = 64;

pub const UART_BASE: u64 = 0x0900_0000;
pub const UART_SIZE: u64 = 0x1000;
pub const RTC_BASE: u64 = 0x0901_0000;
pub const RTC_SIZE: u64 = 0x1000;
pub const FWCFG_BASE: u64 = 0x0902_0000;
/// Périphérique d'événements ACPI générique (GED, `ACPI0013`) : bouton d'alimentation virtuel.
pub const GED_BASE: u64 = 0x0903_0000;
pub const GED_SIZE: u64 = 0x1000;
/// TPM 2.0, interface CRB (registres de la localité 0 + tampon commande/réponse).
pub const TPM_BASE: u64 = 0x0904_0000;
pub const TPM_SIZE: u64 = 0x1000;

/// Fenêtre PCI 32 bits (BAR en dessous de la RAM) et ports d'E/S.
pub const PCI_MMIO32_BASE: u64 = 0x1000_0000;
pub const PCI_MMIO32_SIZE: u64 = 0x2eff_0000;
pub const PCI_PIO_BASE: u64 = 0x3eff_0000;
pub const PCI_PIO_SIZE: u64 = 0x1_0000;
/// ECAM haute (256 bus) et fenêtre PCI 64 bits : exigent 40 bits d'adresses physiques.
pub const PCI_ECAM_BASE: u64 = 0x40_1000_0000;
pub const PCI_ECAM_SIZE: u64 = 0x1000_0000;
pub const PCI_MMIO64_BASE: u64 = 0x80_0000_0000;
pub const PCI_MMIO64_SIZE: u64 = 0x40_0000_0000;

pub const RAM_BASE: u64 = 0x4000_0000;
/// Bits d'adresse physique de l'invité.
pub const IPA_BITS: u32 = 40;

/// Numéros SPI (relatifs : intid = 32 + n).
pub const SPI_UART: u32 = 1;
pub const SPI_RTC: u32 = 2;
/// Événements ACPI (GED), niveau haut tant qu'un événement attend d'être lu.
pub const SPI_GED: u32 = 7;
/// INTx PCI A..D.
pub const SPI_PCI_INTX: u32 = 3;

pub const SPI_BASE: u32 = 32;

/// Valeurs à l'entrée du processeur de démarrage : le firmware commence en 0 (flash CODE), le
/// device tree est au début de la RAM.
pub const DTB_ADDR: u64 = RAM_BASE;
/// État du processeur à la mise sous tension : EL1h, interruptions masquées.
pub const RESET_CPSR: u64 = 0x3c5;
/// Même état au niveau hyperviseur (EL2h), pour la virtualisation imbriquée.
pub const RESET_CPSR_EL2: u64 = 0x3c9;
/// `SCTLR_EL2` au démarrage : bits réservés à 1, MMU et caches éteints.
pub const RESET_SCTLR_EL2: u64 = 0x30c5_0830;
/// `SCTLR_EL1` à la réinitialisation : bits réservés à 1, MMU et caches coupés.
pub const RESET_SCTLR_EL1: u64 = 0x30d0_0800;

/// MPIDR du processeur `index` (Aff0 = index, bit 31 réservé à 1).
pub fn mpidr(index: u32) -> u64 {
    0x8000_0000 | u64::from(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plages_disjointes() {
        // (nom, base, taille) des régions fixes ; le PCI 32 bits finit avant le PIO.
        let regs: [(&str, u64, u64); 14] = [
            ("code", FLASH_CODE_BASE, FLASH_SIZE),
            ("vars", FLASH_VARS_BASE, FLASH_SIZE),
            ("gicd", GICD_BASE, GICD_SIZE),
            ("gicm", GICM_BASE, GICM_SIZE),
            ("uart", UART_BASE, UART_SIZE),
            ("rtc", RTC_BASE, RTC_SIZE),
            ("fwcfg", FWCFG_BASE, 0x1000),
            ("ged", GED_BASE, GED_SIZE),
            ("tpm", TPM_BASE, TPM_SIZE),
            ("gicr", GICR_BASE, 0x200_0000),
            ("pci32", PCI_MMIO32_BASE, PCI_MMIO32_SIZE),
            ("pio", PCI_PIO_BASE, PCI_PIO_SIZE),
            ("ecam", PCI_ECAM_BASE, PCI_ECAM_SIZE),
            ("pci64", PCI_MMIO64_BASE, PCI_MMIO64_SIZE),
        ];
        for (i, a) in regs.iter().enumerate() {
            for b in &regs[i + 1..] {
                assert!(
                    a.1 + a.2 <= b.1 || b.1 + b.2 <= a.1,
                    "{} chevauche {}",
                    a.0,
                    b.0
                );
            }
            assert!(
                a.1 + a.2 <= RAM_BASE || a.1 >= RAM_BASE + (1 << 36),
                "{} sur la RAM",
                a.0
            );
        }
        let pci64_end = PCI_MMIO64_BASE + PCI_MMIO64_SIZE;
        assert!(pci64_end <= 1 << IPA_BITS);
        assert_eq!(mpidr(3), 0x8000_0003);
    }
}
