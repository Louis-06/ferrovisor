//! Device tree de la machine, au format attendu par ArmVirtQemu (et par Linux).

use vm_fdt::{Error, FdtWriter};

use crate::machine::*;

const GIC_PHANDLE: u32 = 1;
const CLOCK_PHANDLE: u32 = 2;

/// Paramètres du device tree.
#[derive(Debug, Clone)]
pub struct DtSpec {
    /// PSCI par SMC au lieu de HVC (virtualisation imbriquée).
    pub psci_smc: bool,
    pub cpus: u32,
    pub ram_size: u64,
    /// Taille de la région des redistributeurs du GIC (fixée par le framework).
    pub gicr_size: u64,
    /// Ligne de commande du noyau (`/chosen/bootargs`), facultative.
    pub bootargs: Option<String>,
    /// Graine d'aléa (`/chosen/rng-seed`), facultative.
    pub rng_seed: Option<[u8; 32]>,
    /// Présence d'un hôte PCI (ECAM).
    pub pci: bool,
    /// Présence du TPM (CRB) : le firmware le découvre par ce nœud (`tcg,tpm-tis-mmio`) puis
    /// reconnaît l'interface CRB par son registre d'identification.
    pub tpm: bool,
}

const IRQ_SPI: u32 = 0;
const IRQ_PPI: u32 = 1;
const IRQ_LEVEL_HI: u32 = 4;

fn reg2(w: &mut FdtWriter, items: &[(u64, u64)]) -> Result<(), Error> {
    let mut v = Vec::new();
    for (a, s) in items {
        v.extend_from_slice(&[(a >> 32) as u32, *a as u32, (s >> 32) as u32, *s as u32]);
    }
    w.property_array_u32("reg", &v)
}

/// Construit le blob FDT.
pub fn build(spec: &DtSpec) -> Result<Vec<u8>, Error> {
    let mut w = FdtWriter::new()?;
    let root = w.begin_node("")?;
    w.property_string("compatible", "linux,dummy-virt")?;
    w.property_u32("#address-cells", 2)?;
    w.property_u32("#size-cells", 2)?;
    w.property_u32("interrupt-parent", GIC_PHANDLE)?;

    // /chosen
    let chosen = w.begin_node("chosen")?;
    w.property_string("stdout-path", &format!("/pl011@{UART_BASE:x}"))?;
    if let Some(a) = &spec.bootargs {
        w.property_string("bootargs", a)?;
    }
    if let Some(seed) = &spec.rng_seed {
        w.property("rng-seed", seed)?;
    }
    w.end_node(chosen)?;

    // Mémoire
    let mem = w.begin_node(&format!("memory@{RAM_BASE:x}"))?;
    w.property_string("device_type", "memory")?;
    reg2(&mut w, &[(RAM_BASE, spec.ram_size)])?;
    w.end_node(mem)?;

    // Processeurs
    let cpus = w.begin_node("cpus")?;
    w.property_u32("#address-cells", 1)?;
    w.property_u32("#size-cells", 0)?;
    for i in 0..spec.cpus {
        let c = w.begin_node(&format!("cpu@{i}"))?;
        w.property_string("device_type", "cpu")?;
        w.property_string("compatible", "arm,arm-v8")?;
        w.property_string("enable-method", "psci")?;
        w.property_u32("reg", i)?;
        w.end_node(c)?;
    }
    w.end_node(cpus)?;

    // PSCI
    let psci = w.begin_node("psci")?;
    w.property_string_list(
        "compatible",
        vec![
            "arm,psci-1.0".into(),
            "arm,psci-0.2".into(),
            "arm,psci".into(),
        ],
    )?;
    w.property_string("method", if spec.psci_smc { "smc" } else { "hvc" })?;
    w.end_node(psci)?;

    // Horloge d'amorçage des PrimeCell
    let clk = w.begin_node("apb-pclk")?;
    w.property_string("compatible", "fixed-clock")?;
    w.property_u32("#clock-cells", 0)?;
    w.property_u32("clock-frequency", 24_000_000)?;
    w.property_string("clock-output-names", "clk24mhz")?;
    w.property_u32("phandle", CLOCK_PHANDLE)?;
    w.end_node(clk)?;

    // Contrôleur d'interruptions GICv3 (+ trame MSI de style GICv2m gérée par le framework)
    let gic = w.begin_node(&format!("intc@{GICD_BASE:x}"))?;
    w.property_string("compatible", "arm,gic-v3")?;
    w.property_u32("#interrupt-cells", 3)?;
    w.property_u32("#address-cells", 2)?;
    w.property_u32("#size-cells", 2)?;
    w.property_null("ranges")?;
    w.property_null("interrupt-controller")?;
    reg2(
        &mut w,
        &[(GICD_BASE, GICD_SIZE), (GICR_BASE, spec.gicr_size)],
    )?;
    w.property_array_u32("interrupts", &[IRQ_PPI, 9, IRQ_LEVEL_HI])?;
    w.property_u32("phandle", GIC_PHANDLE)?;
    let v2m = w.begin_node(&format!("v2m@{GICM_BASE:x}"))?;
    w.property_string("compatible", "arm,gic-v2m-frame")?;
    w.property_null("msi-controller")?;
    reg2(&mut w, &[(GICM_BASE, GICM_SIZE)])?;
    w.property_u32("arm,msi-base-spi", MSI_INTID_BASE)?;
    w.property_u32("arm,msi-num-spis", MSI_INTID_COUNT)?;
    w.property_u32("phandle", 3)?;
    w.end_node(v2m)?;
    w.end_node(gic)?;

    // Temporisateur (PPI 13 sécurisé, 14 non sécurisé, 11 virtuel, 10 hyperviseur)
    let timer = w.begin_node("timer")?;
    w.property_string_list(
        "compatible",
        vec!["arm,armv8-timer".into(), "arm,armv7-timer".into()],
    )?;
    w.property_null("always-on")?;
    let mut irqs = Vec::new();
    for ppi in [13, 14, 11, 10] {
        irqs.extend_from_slice(&[IRQ_PPI, ppi, IRQ_LEVEL_HI]);
    }
    w.property_array_u32("interrupts", &irqs)?;
    w.end_node(timer)?;

    // UART PL011
    let uart = w.begin_node(&format!("pl011@{UART_BASE:x}"))?;
    w.property_string_list(
        "compatible",
        vec!["arm,pl011".into(), "arm,primecell".into()],
    )?;
    reg2(&mut w, &[(UART_BASE, UART_SIZE)])?;
    w.property_array_u32("interrupts", &[IRQ_SPI, SPI_UART, IRQ_LEVEL_HI])?;
    w.property_array_u32("clocks", &[CLOCK_PHANDLE, CLOCK_PHANDLE])?;
    w.property_string_list("clock-names", vec!["uartclk".into(), "apb_pclk".into()])?;
    w.end_node(uart)?;

    // RTC PL031
    let rtc = w.begin_node(&format!("pl031@{RTC_BASE:x}"))?;
    w.property_string_list(
        "compatible",
        vec!["arm,pl031".into(), "arm,primecell".into()],
    )?;
    reg2(&mut w, &[(RTC_BASE, RTC_SIZE)])?;
    w.property_array_u32("interrupts", &[IRQ_SPI, SPI_RTC, IRQ_LEVEL_HI])?;
    w.property_u32("clocks", CLOCK_PHANDLE)?;
    w.property_string("clock-names", "apb_pclk")?;
    w.end_node(rtc)?;

    // fw_cfg
    let fw = w.begin_node(&format!("fw-cfg@{FWCFG_BASE:x}"))?;
    w.property_string("compatible", "qemu,fw-cfg-mmio")?;
    reg2(&mut w, &[(FWCFG_BASE, 0x18)])?;
    w.property_null("dma-coherent")?;
    w.end_node(fw)?;

    // Flash CFI : CODE puis VARS (la seconde porte les variables UEFI)
    let flash = w.begin_node(&format!("flash@{FLASH_CODE_BASE:x}"))?;
    w.property_string("compatible", "cfi-flash")?;
    reg2(
        &mut w,
        &[(FLASH_CODE_BASE, FLASH_SIZE), (FLASH_VARS_BASE, FLASH_SIZE)],
    )?;
    w.property_u32("bank-width", 4)?;
    w.end_node(flash)?;

    if spec.tpm {
        let tpm = w.begin_node(&format!("tpm@{TPM_BASE:x}"))?;
        w.property_string("compatible", "tcg,tpm-tis-mmio")?;
        reg2(&mut w, &[(TPM_BASE, TPM_SIZE)])?;
        w.end_node(tpm)?;
    }
    if spec.pci {
        let pci = w.begin_node(&format!("pcie@{PCI_ECAM_BASE:x}"))?;
        w.property_string("compatible", "pci-host-ecam-generic")?;
        w.property_string("device_type", "pci")?;
        w.property_u32("#address-cells", 3)?;
        w.property_u32("#size-cells", 2)?;
        w.property_array_u32("bus-range", &[0, 255])?;
        w.property_null("dma-coherent")?;
        reg2(&mut w, &[(PCI_ECAM_BASE, PCI_ECAM_SIZE)])?;
        // Fenêtres : PIO (0x01000000), MMIO 32 bits (0x02000000), MMIO 64 bits (0x03000000).
        let mut ranges = Vec::new();
        for (space, pci_addr, cpu_addr, size) in [
            (0x0100_0000u32, 0u64, PCI_PIO_BASE, PCI_PIO_SIZE),
            (
                0x0200_0000,
                PCI_MMIO32_BASE,
                PCI_MMIO32_BASE,
                PCI_MMIO32_SIZE,
            ),
            (
                0x0300_0000,
                PCI_MMIO64_BASE,
                PCI_MMIO64_BASE,
                PCI_MMIO64_SIZE,
            ),
        ] {
            ranges.extend_from_slice(&[
                space,
                (pci_addr >> 32) as u32,
                pci_addr as u32,
                (cpu_addr >> 32) as u32,
                cpu_addr as u32,
                (size >> 32) as u32,
                size as u32,
            ]);
        }
        w.property_array_u32("ranges", &ranges)?;
        w.property_u32("msi-parent", 3)?;
        // interrupt-map : INTx A..D des 4 emplacements (0..3), swizzle standard.
        w.property_array_u32("interrupt-map-mask", &[0x1800, 0, 0, 7])?;
        let mut map = Vec::new();
        for slot in 0..4u32 {
            for pin in 0..4u32 {
                let spi = SPI_PCI_INTX + (slot + pin) % 4;
                map.extend_from_slice(&[
                    slot << 11,
                    0,
                    0,
                    pin + 1,
                    GIC_PHANDLE,
                    0,
                    0,
                    IRQ_SPI,
                    spi,
                    IRQ_LEVEL_HI,
                ]);
            }
        }
        w.property_array_u32("interrupt-map", &map)?;
        w.end_node(pci)?;
    }

    w.end_node(root)?;
    w.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> DtSpec {
        DtSpec {
            psci_smc: false,
            cpus: 2,
            ram_size: 2 << 30,
            gicr_size: 0x200_0000,
            bootargs: None,
            rng_seed: None,
            pci: false,
            tpm: false,
        }
    }

    fn contains(blob: &[u8], needle: &str) -> bool {
        blob.windows(needle.len()).any(|w| w == needle.as_bytes())
    }

    #[test]
    fn en_tete_valide() {
        let b = build(&spec()).unwrap();
        assert_eq!(&b[0..4], &[0xd0, 0x0d, 0xfe, 0xed]);
        let total = u32::from_be_bytes(b[4..8].try_into().unwrap()) as usize;
        assert_eq!(total, b.len());
        assert!(b.len() < 0x4000, "tient dans la première page de la RAM");
    }

    #[test]
    fn noeuds_requis_par_edk2() {
        let b = build(&spec()).unwrap();
        for s in [
            "arm,pl011",
            "qemu,fw-cfg-mmio",
            "cfi-flash",
            "arm,gic-v3",
            "arm,armv8-timer",
            "arm,pl031",
            "psci",
            "hvc",
            "cpu@1",
            "memory@40000000",
        ] {
            assert!(contains(&b, s), "manque {s}");
        }
        assert!(!contains(&b, "cpu@2"));
        assert!(!contains(&b, "pci-host-ecam-generic"));
    }

    #[test]
    fn pci_et_bootargs_facultatifs() {
        let mut s = spec();
        s.pci = true;
        s.bootargs = Some("console=ttyAMA0".into());
        let b = build(&s).unwrap();
        assert!(contains(&b, "pci-host-ecam-generic"));
        assert!(contains(&b, "console=ttyAMA0"));
    }
}
