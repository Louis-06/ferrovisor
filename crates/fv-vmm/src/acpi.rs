//! Tables ACPI de la machine, fournies au firmware par fw_cfg comme le fait QEMU.
//!
//! EDK2 (`AcpiPlatformDxe`, une fois les ponts racine PCI connectés) lit `etc/table-loader`, un
//! petit programme qui demande d'allouer deux blobs (`etc/acpi/rsdp`, `etc/acpi/tables`), de
//! corriger des pointeurs (`ADD_POINTER` : le blob contient un décalage, le firmware y ajoute
//! l'adresse réelle) et de recalculer des sommes de contrôle (`ADD_CHECKSUM`), puis installe
//! chaque table repérée par ces pointeurs. Dès que `etc/table-loader` existe, le firmware n'expose
//! plus que l'ACPI à l'OS (pas de device tree) : c'est ce que Windows exige.
//!
//! Contenu (ACPI 6.3, matériel « HW-reduced » sans SCI ni FACS, PSCI par HVC) :
//! RSDP, XSDT, FADT, MADT (GICC par processeur, GICD v3, GICR en plage de découverte, trame MSI
//! GICv2m), GTDT (minuteurs), MCFG (ECAM), SPCR et DBG2 (PL011), PPTT (topologie) et DSDT
//! (PL011, hôte PCI `PNP0A08` avec `_PRT`, `_CRS`, `_OSC`, `_DSM`). Pas d'IORT : il n'y a ni ITS ni
//! SMMU à décrire (les MSI passent par la trame GICv2m, voir `machine.rs`).
//!
//! Les structures statiques sont écrites à la main (elles sont courtes et leurs champs sont
//! vérifiés par les tests et par `iasl`) ; le DSDT est construit avec le crate `acpi_tables`.

use acpi_tables::aml::{
    self, AddressSpace, AddressSpaceCacheable, Arg, Device, EISAName, Equal, If, Interrupt, Local,
    Memory32Fixed, Method, Name, NotEqual, Package, ResourceTemplate, Return, Scope, Store, Uuid,
};
use acpi_tables::aml::{
    And, Field, FieldAccessType, FieldEntry, FieldLockRule, FieldUpdateRule, Notify, OpRegion,
    OpRegionSpace,
};
use acpi_tables::{Aml, AmlSink};

use crate::machine::*;
use crate::mem::GuestMemory;

/// Masque du bit « bouton d'alimentation » du registre du GED.
const EVT_MASK_POWER: u8 = 2;

const OEM_ID: [u8; 6] = *b"FERROV";
const OEM_TABLE_ID: [u8; 8] = *b"FVVIRT  ";
const CREATOR_ID: [u8; 4] = *b"FVVM";

/// Noms des fichiers fw_cfg.
pub const FILE_RSDP: &str = "etc/acpi/rsdp";
pub const FILE_TABLES: &str = "etc/acpi/tables";
pub const FILE_LOADER: &str = "etc/table-loader";

const LOADER_ENTRY_SIZE: usize = 128;
const CMD_ALLOCATE: u32 = 1;
const CMD_ADD_POINTER: u32 = 2;
const CMD_ADD_CHECKSUM: u32 = 3;
const ZONE_HIGH: u8 = 1;
const ZONE_FSEG: u8 = 2;

/// GSIV des minuteurs ARM (PPI 13, 14, 11, 10 + 16 ; EL2 virtuel = PPI 12).
const GSIV_TIMER_SECURE: u32 = 29;
const GSIV_TIMER_NONSECURE: u32 = 30;
const GSIV_TIMER_VIRTUAL: u32 = 27;
const GSIV_TIMER_HYP: u32 = 26;
const GSIV_TIMER_VIRTUAL_EL2: u32 = 28;
/// Interruption de maintenance du GIC virtuel (PPI 9).
const GSIV_VGIC_MAINTENANCE: u32 = 25;

/// Paramètres des tables (tirés de la carte machine ; surchargeables dans les tests).
#[derive(Debug, Clone)]
pub struct AcpiParams {
    pub cpus: u32,
    pub gicr_len_per_cpu: u32,
    /// Périphérique TPM 2.0 CRB (`MSFT0101`) dans le DSDT.
    pub tpm: bool,
    /// PSCI par SMC : avec EL2, c'est l'invité qui reçoit ses propres HVC.
    pub psci_smc: bool,
}

impl AcpiParams {
    pub fn new(cpus: u32) -> Self {
        Self {
            cpus,
            // Chaque redistributeur occupe 128 Kio (deux trames de 64 Kio) : c'est l'espacement
            // d'Hypervisor.framework, la plage de découverte ne couvre que les processeurs réels.
            gicr_len_per_cpu: 0x2_0000,
            tpm: false,
            psci_smc: false,
        }
    }
}

/// Les trois fichiers fw_cfg produits.
pub struct AcpiBlobs {
    pub rsdp: Vec<u8>,
    pub tables: Vec<u8>,
    pub loader: Vec<u8>,
}

/// Table ACPI en construction : en-tête de 36 octets puis le corps.
struct Table {
    buf: Vec<u8>,
}

impl Table {
    fn new(sig: &[u8; 4], revision: u8) -> Self {
        let mut buf = Vec::with_capacity(256);
        buf.extend_from_slice(sig);
        buf.extend_from_slice(&0u32.to_le_bytes()); // longueur, fixée par finish()
        buf.push(revision);
        buf.push(0); // somme de contrôle
        buf.extend_from_slice(&OEM_ID);
        buf.extend_from_slice(&OEM_TABLE_ID);
        buf.extend_from_slice(&1u32.to_le_bytes()); // révision OEM
        buf.extend_from_slice(&CREATOR_ID);
        buf.extend_from_slice(&1u32.to_le_bytes()); // révision du créateur
        Self { buf }
    }

    fn u8(&mut self, v: u8) -> &mut Self {
        self.buf.push(v);
        self
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn zeros(&mut self, n: usize) -> &mut Self {
        self.buf.resize(self.buf.len() + n, 0);
        self
    }
    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(b);
        self
    }
    /// Structure d'adresse générique (GAS) : mémoire système, largeur/accès donnés.
    fn gas_mmio(&mut self, width: u8, access: u8, addr: u64) -> &mut Self {
        self.u8(0).u8(width).u8(0).u8(access).u64(addr)
    }
    fn len(&self) -> usize {
        self.buf.len()
    }

    /// Fixe la longueur. La somme de contrôle reste à 0 : le firmware la calcule par `ADD_CHECKSUM`
    /// (comme QEMU) en sommant *toute* la plage, octet de résultat compris, donc l'octet doit
    /// valoir 0 au départ.
    fn finish(mut self) -> Vec<u8> {
        let len = self.buf.len() as u32;
        self.buf[4..8].copy_from_slice(&len.to_le_bytes());
        self.buf
    }
}

/// Octet à placer pour que la somme des octets soit nulle (la case valant 0 au calcul).
pub fn checksum_byte(data: &[u8]) -> u8 {
    0u8.wrapping_sub(data.iter().fold(0u8, |a, b| a.wrapping_add(*b)))
}

fn fadt(p: &AcpiParams) -> Vec<u8> {
    let mut t = Table::new(b"FACP", 6);
    t.u32(0); // FIRMWARE_CTRL (pas de FACS : matériel réduit)
    t.u32(0); // DSDT 32 bits (X_DSDT ci-dessous)
    t.u8(0); // réservé
    t.u8(0); // profil de gestion d'énergie : non précisé
    t.u16(0); // SCI_INT
    t.u32(0).u8(0).u8(0).u8(0).u8(0); // SMI_CMD, ACPI_ENABLE/DISABLE, S4BIOS, PSTATE_CNT
    t.zeros(8 * 4); // PM1a/b EVT, PM1a/b CNT, PM2_CNT, PM_TMR, GPE0/1 (8 mots)
    t.zeros(8); // longueurs de blocs (PM1_EVT_LEN … GPE1_BASE) et CST_CNT
    t.u16(0).u16(0); // P_LVL2_LAT, P_LVL3_LAT
    t.u16(0).u16(0); // FLUSH_SIZE, FLUSH_STRIDE
    t.u8(0).u8(0).u8(0).u8(0).u8(0); // DUTY_OFFSET, DUTY_WIDTH, DAY_ALRM, MON_ALRM, CENTURY
    t.u16(0); // IAPC_BOOT_ARCH
    t.u8(0); // réservé
             // Indicateurs : bouton d'alimentation et de veille gérés par méthode de contrôle (bits 4 et 5,
             // PWRB dans le DSDT), HW_REDUCED_ACPI (bit 20).
    t.u32(1 << 20 | 1 << 5 | 1 << 4);
    debug_assert_eq!(t.len(), 116);
    t.zeros(12); // RESET_REG
    t.u8(0); // RESET_VALUE
             // ARM_BOOT_ARCH : PSCI conforme, conduit HVC (bit 1) ou SMC.
    t.u16(if p.psci_smc { 0b01 } else { 0b11 });
    t.u8(3); // FADT minor version (ACPI 6.3)
    t.u64(0); // X_FIRMWARE_CTRL
    debug_assert_eq!(t.len(), 140);
    t.u64(0); // X_DSDT : renseigné par ADD_POINTER
    t.zeros(12 * 8); // X_PM1a/b EVT/CNT, X_PM2_CNT, X_PM_TMR, X_GPE0/1
    debug_assert_eq!(t.len(), 244);
    t.zeros(12); // SLEEP_CONTROL_REG
    t.zeros(12); // SLEEP_STATUS_REG
    t.bytes(b"FVVMHYP\0"); // identité de l'hyperviseur
    debug_assert_eq!(t.len(), 276);
    t.finish()
}

/// Décalage de `X_DSDT` dans la FADT.
const FADT_X_DSDT: u32 = 140;

fn madt(p: &AcpiParams) -> Vec<u8> {
    let mut t = Table::new(b"APIC", 5);
    t.u32(0); // adresse du contrôleur local (inutilisée en GIC)
    t.u32(0); // indicateurs
    for i in 0..p.cpus {
        // GICC (type 0xB, 80 octets) : interface par registres système (adresses nulles).
        t.u8(0x0b).u8(80).u16(0);
        t.u32(i); // numéro d'interface CPU
        t.u32(i); // identifiant de processeur ACPI (UID)
        t.u32(1); // activé
        t.u32(0); // version du protocole de parcage
        t.u32(0); // interruption de performance (pas de PMU virtuel)
        t.u64(0); // adresse de parcage
        t.u64(0); // base physique (GICv3 : registres système)
        t.u64(0).u64(0); // GICV, GICH
        t.u32(GSIV_VGIC_MAINTENANCE);
        t.u64(0); // base du redistributeur (voir la structure GICR)
        t.u64(u64::from(i)); // MPIDR (champs d'affinité seulement)
        t.u8(0).u8(0).u16(0); // classe d'efficacité, réservé, SPE
    }
    // GICD (type 0xC, 24 octets), version 3.
    t.u8(0x0c).u8(24).u16(0);
    t.u32(0); // identifiant du GIC
    t.u64(GICD_BASE);
    t.u32(0); // base des vecteurs système
    t.u8(3).zeros(3);
    // GICR (type 0xE, 16 octets) : plage de découverte des redistributeurs.
    t.u8(0x0e).u8(16).u16(0);
    t.u64(GICR_BASE);
    t.u32(p.cpus * p.gicr_len_per_cpu);
    // Trame MSI GICv2m (type 0xD, 24 octets) : plage de SPI valide.
    t.u8(0x0d).u8(24).u16(0);
    t.u32(0); // identifiant de trame
    t.u64(GICM_BASE);
    t.u32(1); // le nombre et la base de SPI sont renseignés
    t.u16(MSI_INTID_COUNT as u16);
    t.u16(MSI_INTID_BASE as u16);
    t.finish()
}

fn gtdt() -> Vec<u8> {
    let mut t = Table::new(b"GTDT", 3);
    t.u64(u64::MAX); // base de contrôle du compteur : absente
    t.u32(0);
    // Indicateurs : niveau, actif haut, toujours allumé (bit 2).
    for gsiv in [
        GSIV_TIMER_SECURE,
        GSIV_TIMER_NONSECURE,
        GSIV_TIMER_VIRTUAL,
        GSIV_TIMER_HYP,
    ] {
        t.u32(gsiv).u32(4);
    }
    t.u64(u64::MAX); // base de lecture du compteur : absente
    t.u32(0); // minuteurs de plate-forme (watchdogs) : aucun
    t.u32(0);
    t.u32(GSIV_TIMER_VIRTUAL_EL2).u32(4);
    debug_assert_eq!(t.len(), 104);
    t.finish()
}

fn mcfg() -> Vec<u8> {
    let mut t = Table::new(b"MCFG", 1);
    t.u64(0); // réservé
    t.u64(PCI_ECAM_BASE).u16(0).u8(0).u8(255).u32(0);
    t.finish()
}

fn spcr() -> Vec<u8> {
    let mut t = Table::new(b"SPCR", 4);
    t.u8(0x03).zeros(3); // interface : ARM PL011
    t.gas_mmio(8, 1, UART_BASE);
    t.u8(0x08); // type d'interruption : GIC
    t.u8(0); // IRQ PC-AT
    t.u32(SPI_BASE + SPI_UART); // GSIV
    t.u8(7); // débit 115200
    t.u8(0).u8(1).u8(0); // parité, bits d'arrêt, contrôle de flux
    t.u8(0); // type de terminal : VT100
    t.u8(0); // langue
    t.u16(0xffff).u16(0xffff); // périphérique PCI : aucun
    t.u8(0).u8(0).u8(0).u32(0).u8(0); // bus, dev, fonction, indicateurs, segment
    t.u32(24_000_000); // fréquence de l'horloge UART (apb-pclk du device tree)
    t.u32(115_200); // débit précis
    t.u16(2).u16(88); // chaîne d'espace de noms : longueur, décalage
    debug_assert_eq!(t.len(), 88);
    t.bytes(b".\0"); // espace de noms vide (racine)
    t.finish()
}

fn dbg2() -> Vec<u8> {
    let ns = b"\\_SB.COM0\0";
    let mut t = Table::new(b"DBG2", 0);
    t.u32(44); // décalage de la première information de périphérique
    t.u32(1);
    // Information de périphérique : 22 octets fixes, GAS (12), taille (4), espace de noms.
    let dev_start = t.len();
    t.u8(0); // révision
    t.u16((22 + 12 + 4 + ns.len()) as u16);
    t.u8(1); // nombre de registres d'adresse génériques
    t.u16(ns.len() as u16);
    t.u16(22 + 12 + 4); // décalage de l'espace de noms
    t.u16(0).u16(0); // données OEM : aucune
    t.u16(0x8000); // type de port : série
    t.u16(0x0003); // sous-type : ARM PL011
    t.u16(0);
    t.u16(22); // décalage du GAS
    t.u16(22 + 12); // décalage de la taille d'adresse
    t.gas_mmio(8, 1, UART_BASE);
    t.u32(UART_SIZE as u32);
    t.bytes(ns);
    debug_assert_eq!(t.len() - dev_start, 22 + 12 + 4 + ns.len());
    t.finish()
}

fn pptt(p: &AcpiParams) -> Vec<u8> {
    let mut t = Table::new(b"PPTT", 2);
    // Nœud 0 : paquet physique. Nœuds suivants : un cœur feuille par processeur (UID = indice).
    let pkg = t.len() as u32;
    t.u8(0).u8(20).u16(0); // type 0 (processeur), longueur, réservé
    t.u32(1); // indicateurs : paquet physique
    t.u32(0); // parent : aucun
    t.u32(0); // identifiant de processeur (non valide)
    t.u32(0); // ressources privées
    for i in 0..p.cpus {
        t.u8(0).u8(20).u16(0);
        t.u32(1 << 1 | 1 << 3 | 1 << 4); // identifiant valide, feuille, implémentation identique
        t.u32(pkg);
        t.u32(i);
        t.u32(0);
    }
    t.finish()
}

/// Table TPM2 : interface CRB (méthode de démarrage 7) ; la zone de contrôle commence à `TPM_BASE + 0x40`.
fn tpm2() -> Vec<u8> {
    let mut t = Table::new(b"TPM2", 3);
    t.u16(0); // classe de plateforme : client
    t.u16(0); // réservé
    t.u64(TPM_BASE + 0x40);
    t.u32(7); // méthode de démarrage : CRB
    t.finish()
}

fn xsdt(entries: &[u64]) -> (Vec<u8>, u32) {
    let mut t = Table::new(b"XSDT", 1);
    let first = t.len() as u32;
    for e in entries {
        t.u64(*e);
    }
    (t.finish(), first)
}

// ---- DSDT (AML) -------------------------------------------------------------------------

/// Octets AML déjà encodés.
struct Raw(Vec<u8>);

impl Aml for Raw {
    fn to_aml_bytes(&self, sink: &mut dyn AmlSink) {
        sink.vec(&self.0);
    }
}

fn bufstr(s: &str) -> Raw {
    // Chaîne AML : 0x0D, octets, 0.
    let mut v = vec![0x0d];
    v.extend_from_slice(s.as_bytes());
    v.push(0);
    Raw(v)
}

/// `_OSC` de l'hôte PCI : n'accepte que l'UUID « PCI Express native » et masque les capacités
/// au sous-ensemble 0x1F (comme le DSDT de QEMU).
fn osc_method() -> Vec<u8> {
    let cdw1 = aml::Path::new("CDW1");
    let cdw2 = aml::Path::new("CDW2");
    let cdw3 = aml::Path::new("CDW3");
    let uuid = Uuid::new("33DB4D5B-1FF7-401C-9657-7441C03DD766");
    let a0 = Arg(0);
    let a1 = Arg(1);
    let a3 = Arg(3);
    let l0 = Local(0);
    let create1 = aml::CreateDWordField::new(&cdw1, &a3, &0u8);
    let is_pcie = Equal::new(&a0, &uuid);
    let create2 = aml::CreateDWordField::new(&cdw2, &a3, &4u8);
    let create3 = aml::CreateDWordField::new(&cdw3, &a3, &8u8);
    let st1 = Store::new(&l0, &cdw3);
    let mask = aml::And::new(&l0, &l0, &0x1fu8);
    let rev_bad = NotEqual::new(&a1, &1u8);
    let set_rev = aml::Or::new(&cdw1, &cdw1, &0x08u8);
    let if_rev = If::new(&rev_bad, vec![&set_rev]);
    let masked = NotEqual::new(&cdw3, &l0);
    let set_mask = aml::Or::new(&cdw1, &cdw1, &0x10u8);
    let if_mask = If::new(&masked, vec![&set_mask]);
    let st2 = Store::new(&cdw3, &l0);
    let if_ok = If::new(
        &is_pcie,
        vec![&create2, &create3, &st1, &mask, &if_rev, &if_mask, &st2],
    );
    let set_uuid = aml::Or::new(&cdw1, &cdw1, &0x04u8);
    let else_ = aml::Else::new(vec![&set_uuid]);
    let ret = Return::new(&a3);
    let m = Method::new(
        "_OSC".into(),
        4,
        false,
        vec![&create1, &if_ok, &else_, &ret],
    );
    let mut out = Vec::new();
    m.to_aml_bytes(&mut out);
    out
}

/// `_DSM` « PCI Firmware » : fonction 0 (fonctions prises en charge : 0 et 5), fonction 5 : 0 =
/// l'OS conserve l'affectation des BAR faite par le firmware.
fn dsm_method() -> Vec<u8> {
    let uuid = Uuid::new("E5C937D0-3553-4D7A-9117-EA4D19C3434D");
    let a0 = Arg(0);
    let a2 = Arg(2);
    let is_pci = Equal::new(&a0, &uuid);
    let f0 = Equal::new(&a2, &0u8);
    // Buffer (1) { 0x21 }
    let supported = Raw(vec![0x11, 0x04, 0x0a, 0x01, 0x21]);
    let ret_supported = Return::new(&supported);
    let if_f0 = If::new(&f0, vec![&ret_supported]);
    let f5 = Equal::new(&a2, &5u8);
    let ret0 = Return::new(&0u8);
    let if_f5 = If::new(&f5, vec![&ret0]);
    let if_pci = If::new(&is_pci, vec![&if_f0, &if_f5]);
    let none = Raw(vec![0x11, 0x04, 0x0a, 0x01, 0x00]);
    let ret_none = Return::new(&none);
    let m = Method::new("_DSM".into(), 4, false, vec![&if_pci, &ret_none]);
    let mut out = Vec::new();
    m.to_aml_bytes(&mut out);
    out
}

/// `_DSM` du TPM : interface « présence physique » (PPI) 1.3, que Windows interroge à chaque démarrage. Elle répond
/// qu'aucune opération n'est en attente et refuse les nouvelles : le firmware ne sait pas les exécuter.
fn ppi_method() -> Vec<u8> {
    let uuid = Uuid::new("3DDDFAA6-361B-4EB4-A424-8D10089D1653");
    let (a0, a2) = (Arg(0), Arg(2));
    let supported = aml::BufferData::new(vec![0xff, 0x01]); // fonctions 0 à 8
    let version = bufstr("1.3");
    let pending = Package::new(vec![&0u8 as &dyn Aml, &0u8]);
    let last = Package::new(vec![&0u8 as &dyn Aml, &0u8, &0u8]);
    let answers: [&dyn Aml; 9] = [
        &supported, // 0 : fonctions prises en charge
        &version,   // 1 : version de l'interface
        &1u8,       // 2 : demande d'opération : échec
        &pending,   // 3 : opération en attente : aucune
        &0u8,       // 4 : action nécessaire pour appliquer : aucune
        &last,      // 5 : dernière opération : aucune
        &3u8,       // 6 : langue préférée : non prise en charge
        &1u8,       // 7 : demande d'opération : non prise en charge
        &0u8,       // 8 : confirmation d'une opération : non prise en charge
    ];
    let numbers: Vec<u8> = (0..answers.len() as u8).collect();
    let tests: Vec<Equal> = numbers.iter().map(|n| Equal::new(&a2, n)).collect();
    let returns: Vec<Return> = answers.into_iter().map(Return::new).collect();
    let cases: Vec<If> = tests
        .iter()
        .zip(&returns)
        .map(|(t, r)| If::new(t, vec![r]))
        .collect();
    let is_ppi = Equal::new(&a0, &uuid);
    let if_ppi = If::new(&is_ppi, cases.iter().map(|c| c as &dyn Aml).collect());
    let none = aml::BufferData::new(vec![0]);
    let ret_none = Return::new(&none);
    let m = Method::new("_DSM".into(), 4, true, vec![&if_ppi, &ret_none]);
    let mut out = Vec::new();
    m.to_aml_bytes(&mut out);
    out
}

/// Table de routage des interruptions : INTx A..D de chaque emplacement, même brassage que le
/// device tree (SPI 3 + (emplacement + broche) mod 4).
fn prt() -> Vec<u8> {
    let rows: Vec<[u32; 4]> = (0..32u32)
        .flat_map(|slot| {
            (0..4u32).map(move |pin| {
                [
                    slot << 16 | 0xffff,
                    pin,
                    0,
                    SPI_BASE + SPI_PCI_INTX + (slot + pin) % 4,
                ]
            })
        })
        .collect();
    let pkgs: Vec<Package> = rows
        .iter()
        .map(|r| Package::new(vec![&r[0] as &dyn Aml, &r[1], &r[2], &r[3]]))
        .collect();
    let outer = Package::new(pkgs.iter().map(|p| p as &dyn Aml).collect());
    let name = Name::new("_PRT".into(), &outer);
    let mut out = Vec::new();
    name.to_aml_bytes(&mut out);
    out
}

/// Un processeur (`ACPI0007`), dont l'UID est celui de sa structure GICC. Linux 6.11 et suivants n'enregistrent un cœur
/// que s'il a cet appareil : sans lui, `/sys/devices/system/cpu/cpuN` n'existe pas.
fn cpu_device(i: u32) -> Raw {
    let hid_v = bufstr("ACPI0007");
    let hid = Name::new("_HID".into(), &hid_v);
    let uid = Name::new("_UID".into(), &i);
    let mut out = Vec::new();
    Device::new(format!("C{i:03X}").as_str().into(), vec![&hid, &uid]).to_aml_bytes(&mut out);
    Raw(out)
}

fn dsdt(cpus: u32, tpm: bool) -> Vec<u8> {
    // UART PL011
    let uart_mem = Memory32Fixed::new(true, UART_BASE as u32, UART_SIZE as u32);
    let uart_irq = Interrupt::new(true, false, false, false, SPI_BASE + SPI_UART);
    let uart_crs = ResourceTemplate::new(vec![&uart_mem, &uart_irq]);
    let hid = bufstr("ARMH0011");
    let uart_hid = Name::new("_HID".into(), &hid);
    let uart_uid = Name::new("_UID".into(), &0u8);
    let uart_name = Name::new("_CRS".into(), &uart_crs);
    let com0 = Device::new("COM0".into(), vec![&uart_hid, &uart_uid, &uart_name]);

    // Hôte PCI
    let pci_hid_v = EISAName::new("PNP0A08");
    let pci_cid_v = EISAName::new("PNP0A03");
    let pci_hid = Name::new("_HID".into(), &pci_hid_v);
    let pci_cid = Name::new("_CID".into(), &pci_cid_v);
    let seg = Name::new("_SEG".into(), &0u8);
    let bbn = Name::new("_BBN".into(), &0u8);
    let uid = Name::new("_UID".into(), &0u8);
    let cca = Name::new("_CCA".into(), &1u8);
    let buses = AddressSpace::<u16>::new_bus_number(0, 255);
    let io = AddressSpace::<u32>::new_io(0, (PCI_PIO_SIZE - 1) as u32, Some(PCI_PIO_BASE as u32));
    let mem32 = AddressSpace::<u32>::new_memory(
        AddressSpaceCacheable::NotCacheable,
        true,
        PCI_MMIO32_BASE as u32,
        (PCI_MMIO32_BASE + PCI_MMIO32_SIZE - 1) as u32,
        None,
    );
    let mem64 = AddressSpace::<u64>::new_memory(
        AddressSpaceCacheable::NotCacheable,
        true,
        PCI_MMIO64_BASE,
        PCI_MMIO64_BASE + PCI_MMIO64_SIZE - 1,
        None,
    );
    let crs_t = ResourceTemplate::new(vec![&buses, &io, &mem32, &mem64]);
    let crs = Name::new("_CRS".into(), &crs_t);
    let prt = Raw(prt());
    let osc = Raw(osc_method());
    let dsm = Raw(dsm_method());
    let pci0 = Device::new(
        "PCI0".into(),
        vec![
            &pci_hid, &pci_cid, &seg, &bbn, &uid, &cca, &prt, &crs, &osc, &dsm,
        ],
    );

    // Événements ACPI : GED (`ACPI0013`) et bouton d'alimentation `PWRB` (`PNP0C0C`). La méthode
    // `_EVT` lit le registre d'événements (qui l'acquitte) ; le bit 1 envoie Notify(PWRB, 0x80).
    let ged_hid_v = bufstr("ACPI0013");
    let ged_hid = Name::new("_HID".into(), &ged_hid_v);
    let ged_uid = Name::new("_UID".into(), &0u8);
    let ged_irq = Interrupt::new(true, false, false, false, SPI_BASE + SPI_GED);
    let ged_crs_t = ResourceTemplate::new(vec![&ged_irq]);
    let ged_crs = Name::new("_CRS".into(), &ged_crs_t);
    let ged_off = GED_BASE;
    let ged_len = 4u8;
    let ged_reg = OpRegion::new(
        "EREG".into(),
        OpRegionSpace::SystemMemory,
        &ged_off,
        &ged_len,
    );
    let ged_field = Field::new(
        "EREG".into(),
        FieldAccessType::DWord,
        FieldLockRule::NoLock,
        FieldUpdateRule::WriteAsZeroes,
        vec![FieldEntry::Named(*b"ESEL", 32)],
    );
    let l0 = Local(0);
    let l1 = Local(1);
    let esel = aml::Path::new("ESEL");
    let rd = Store::new(&l0, &esel);
    let mask = And::new(&l1, &l0, &EVT_MASK_POWER);
    let is_pwr = NotEqual::new(&l1, &0u8);
    let pwrb_path = aml::Path::new("\\_SB_.PWRB");
    let notify = Notify::new(&pwrb_path, &0x80u8);
    let if_pwr = If::new(&is_pwr, vec![&notify]);
    let evt = Method::new("_EVT".into(), 1, true, vec![&rd, &mask, &if_pwr]);
    let ged = Device::new(
        "GED0".into(),
        vec![&ged_hid, &ged_uid, &ged_crs, &ged_reg, &ged_field, &evt],
    );
    let pwrb_hid_v = EISAName::new("PNP0C0C");
    let pwrb_hid = Name::new("_HID".into(), &pwrb_hid_v);
    let pwrb_uid = Name::new("_UID".into(), &0u8);
    let pwrb = Device::new("PWRB".into(), vec![&pwrb_hid, &pwrb_uid]);

    // TPM 2.0 à interface CRB : Windows lie `tpm.sys` à `MSFT0101` et lit l'adresse des registres
    // dans `_CRS` (la table TPM2 donne la zone de contrôle et la méthode de démarrage).
    let tpm_hid_v = bufstr("MSFT0101");
    let tpm_hid = Name::new("_HID".into(), &tpm_hid_v);
    let tpm_uid = Name::new("_UID".into(), &0u8);
    let tpm_mem = Memory32Fixed::new(true, TPM_BASE as u32, TPM_SIZE as u32);
    let tpm_crs_t = ResourceTemplate::new(vec![&tpm_mem]);
    let tpm_crs = Name::new("_CRS".into(), &tpm_crs_t);
    let tpm_dsm = Raw(ppi_method());
    let tpm_dev = Device::new("TPM0".into(), vec![&tpm_hid, &tpm_uid, &tpm_crs, &tpm_dsm]);

    let processors: Vec<Raw> = (0..cpus).map(cpu_device).collect();
    let mut devices: Vec<&dyn Aml> = processors.iter().map(|c| c as &dyn Aml).collect();
    devices.extend([&com0 as &dyn Aml, &pci0, &ged, &pwrb]);
    if tpm {
        devices.push(&tpm_dev);
    }
    let sb = Scope::new("\\_SB_".into(), devices);
    let mut body = Vec::new();
    sb.to_aml_bytes(&mut body);
    let mut t = Table::new(b"DSDT", 2);
    t.bytes(&body);
    t.finish()
}

// ---- Assemblage -------------------------------------------------------------------------

fn align8(v: &mut Vec<u8>) {
    while v.len() % 8 != 0 {
        v.push(0);
    }
}

fn name56(name: &str) -> [u8; 56] {
    let mut n = [0u8; 56];
    n[..name.len()].copy_from_slice(name.as_bytes());
    n
}

struct Loader(Vec<u8>);

impl Loader {
    fn entry(&mut self, cmd: u32, body: &[u8]) {
        let start = self.0.len();
        self.0.extend_from_slice(&cmd.to_le_bytes());
        self.0.extend_from_slice(body);
        self.0.resize(start + LOADER_ENTRY_SIZE, 0);
    }
    fn allocate(&mut self, file: &str, align: u32, zone: u8) {
        let mut b = name56(file).to_vec();
        b.extend_from_slice(&align.to_le_bytes());
        b.push(zone);
        self.entry(CMD_ALLOCATE, &b);
    }
    fn add_pointer(&mut self, ptr_file: &str, target: &str, offset: u32, size: u8) {
        let mut b = name56(ptr_file).to_vec();
        b.extend_from_slice(&name56(target));
        b.extend_from_slice(&offset.to_le_bytes());
        b.push(size);
        self.entry(CMD_ADD_POINTER, &b);
    }
    fn add_checksum(&mut self, file: &str, result: u32, start: u32, length: u32) {
        let mut b = name56(file).to_vec();
        b.extend_from_slice(&result.to_le_bytes());
        b.extend_from_slice(&start.to_le_bytes());
        b.extend_from_slice(&length.to_le_bytes());
        self.entry(CMD_ADD_CHECKSUM, &b);
    }
}

/// Construit les trois blobs fw_cfg.
pub fn build(p: &AcpiParams) -> AcpiBlobs {
    let mut tables: Vec<u8> = Vec::new();
    let mut loader = Loader(Vec::new());
    // (décalage, longueur) de chaque table dans le blob, pour les sommes de contrôle.
    let mut spans: Vec<(u32, u32)> = Vec::new();
    let mut push = |tables: &mut Vec<u8>, t: Vec<u8>| -> u32 {
        align8(tables);
        let off = tables.len() as u32;
        spans.push((off, t.len() as u32));
        tables.extend_from_slice(&t);
        off
    };
    let dsdt_off = push(&mut tables, dsdt(p.cpus, p.tpm));
    let fadt_off = push(&mut tables, fadt(p));
    let madt_off = push(&mut tables, madt(p));
    let gtdt_off = push(&mut tables, gtdt());
    let mcfg_off = push(&mut tables, mcfg());
    let spcr_off = push(&mut tables, spcr());
    let dbg2_off = push(&mut tables, dbg2());
    let pptt_off = push(&mut tables, pptt(p));
    let mut entries = vec![
        fadt_off, madt_off, gtdt_off, mcfg_off, spcr_off, dbg2_off, pptt_off,
    ];
    if p.tpm {
        entries.push(push(&mut tables, tpm2()));
    }
    let entries_u64: Vec<u64> = entries.iter().map(|e| u64::from(*e)).collect();
    let (x, first) = xsdt(&entries_u64);
    let xsdt_off = push(&mut tables, x);

    // X_DSDT de la FADT : contient d'abord le décalage du DSDT.
    let p_dsdt = (fadt_off + FADT_X_DSDT) as usize;
    tables[p_dsdt..p_dsdt + 8].copy_from_slice(&u64::from(dsdt_off).to_le_bytes());
    // Entrées de l'XSDT : décalages des tables.
    let xsdt_entries: Vec<u32> = entries.to_vec();
    for (i, off) in xsdt_entries.iter().enumerate() {
        let at = (xsdt_off + first) as usize + i * 8;
        tables[at..at + 8].copy_from_slice(&u64::from(*off).to_le_bytes());
    }

    // RSDP (ACPI 2.0+, 36 octets) : l'adresse de l'XSDT est un décalage dans `etc/acpi/tables`.
    let mut rsdp = Vec::with_capacity(36);
    rsdp.extend_from_slice(b"RSD PTR ");
    rsdp.push(0); // somme de contrôle (20 premiers octets)
    rsdp.extend_from_slice(&OEM_ID);
    rsdp.push(2); // révision
    rsdp.extend_from_slice(&0u32.to_le_bytes()); // RSDT : absente
    rsdp.extend_from_slice(&36u32.to_le_bytes()); // longueur
    rsdp.extend_from_slice(&u64::from(xsdt_off).to_le_bytes());
    rsdp.push(0); // somme de contrôle étendue
    rsdp.extend_from_slice(&[0, 0, 0]);

    loader.allocate(FILE_RSDP, 16, ZONE_FSEG);
    loader.allocate(FILE_TABLES, 64, ZONE_HIGH);
    loader.add_pointer(FILE_TABLES, FILE_TABLES, fadt_off + FADT_X_DSDT, 8);
    for i in 0..entries.len() as u32 {
        loader.add_pointer(FILE_TABLES, FILE_TABLES, xsdt_off + first + i * 8, 8);
    }
    loader.add_pointer(FILE_RSDP, FILE_TABLES, 24, 8);
    for (off, len) in &spans {
        loader.add_checksum(FILE_TABLES, off + 9, *off, *len);
    }
    loader.add_checksum(FILE_RSDP, 8, 0, 20);
    loader.add_checksum(FILE_RSDP, 32, 0, 36);

    AcpiBlobs {
        rsdp,
        tables,
        loader: loader.0,
    }
}

/// Retrouve dans la RAM invité le RSDP installé par le firmware et en extrait les tables (RSDP,
/// XSDT, chaque table de l'XSDT et le DSDT de la FADT) : `(nom de fichier, contenu)`. Sert au
/// diagnostic (`--dump-acpi`) : on valide ainsi ce que l'OS verra, avec `iasl`/`acpidump`.
pub fn dump_from_memory(mem: &GuestMemory) -> Option<Vec<(String, Vec<u8>)>> {
    const CHUNK: u64 = 1 << 20;
    let mut rsdp = None;
    let mut at = mem.base();
    let end = mem.base() + mem.size();
    let mut buf = vec![0u8; CHUNK as usize];
    'scan: while at < end {
        let n = CHUNK.min(end - at) as usize;
        if !mem.read(at, &mut buf[..n]) {
            break;
        }
        // Le RSDP installé par le firmware n'est pas toujours aligné sur 16 octets (8 seulement).
        for off in (0..n.saturating_sub(35)).step_by(8) {
            let c = &buf[off..off + 36];
            if &c[0..8] == b"RSD PTR "
                && c[15] >= 2
                && c[..20].iter().fold(0u8, |a, b| a.wrapping_add(*b)) == 0
                && c.iter().fold(0u8, |a, b| a.wrapping_add(*b)) == 0
            {
                rsdp = Some(c.to_vec());
                break 'scan;
            }
        }
        at += CHUNK;
    }
    let rsdp = rsdp?;
    let xsdt_addr = u64::from_le_bytes(rsdp[24..32].try_into().ok()?);
    let read_table = |addr: u64| -> Option<Vec<u8>> {
        let mut h = [0u8; 8];
        if !mem.read(addr, &mut h) {
            return None;
        }
        let len = u32::from_le_bytes(h[4..8].try_into().ok()?) as usize;
        if !(36..=(1 << 24)).contains(&len) {
            return None;
        }
        let mut t = vec![0u8; len];
        mem.read(addr, &mut t).then_some(t)
    };
    let mut out = vec![("RSDP.dat".to_string(), rsdp)];
    let xsdt = read_table(xsdt_addr)?;
    let push = |t: Vec<u8>, out: &mut Vec<(String, Vec<u8>)>| {
        let sig = String::from_utf8_lossy(&t[0..4]).to_string();
        let mut name = format!("{sig}.dat");
        let mut k = 1;
        while out.iter().any(|(n, _)| *n == name) {
            k += 1;
            name = format!("{sig}{k}.dat");
        }
        out.push((name, t));
    };
    let entries: Vec<u64> = xsdt[36..]
        .chunks_exact(8)
        // Table écrite par l'invité : une vraie machine en a une dizaine.
        .take(64)
        .map(|c| u64::from_le_bytes(c.try_into().unwrap()))
        .collect();
    push(xsdt, &mut out);
    for e in entries {
        let Some(t) = read_table(e) else { continue };
        if &t[0..4] == b"FACP" && t.len() >= 148 {
            let dsdt = u64::from_le_bytes(t[140..148].try_into().unwrap());
            let dsdt = if dsdt != 0 {
                dsdt
            } else {
                u64::from(u32::from_le_bytes(t[40..44].try_into().unwrap()))
            };
            if let Some(d) = read_table(dsdt) {
                push(d, &mut out);
            }
        }
        push(t, &mut out);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Interprète le programme du chargeur comme le firmware : place les blobs à des adresses
    /// factices, corrige les pointeurs et les sommes de contrôle.
    fn run_loader(b: &AcpiBlobs, tables_base: u64, rsdp_base: u64) -> (Vec<u8>, Vec<u8>) {
        let mut tables = b.tables.clone();
        let mut rsdp = b.rsdp.clone();
        assert_eq!(b.loader.len() % LOADER_ENTRY_SIZE, 0);
        let file_name = |raw: &[u8]| {
            let end = raw.iter().position(|c| *c == 0).unwrap();
            String::from_utf8(raw[..end].to_vec()).unwrap()
        };
        let mut allocated = Vec::new();
        for e in b.loader.chunks(LOADER_ENTRY_SIZE) {
            let cmd = u32::from_le_bytes(e[0..4].try_into().unwrap());
            let body = &e[4..];
            match cmd {
                CMD_ALLOCATE => {
                    let f = file_name(&body[..56]);
                    let align = u32::from_le_bytes(body[56..60].try_into().unwrap());
                    assert!(align.is_power_of_two());
                    let base = if f == FILE_RSDP {
                        rsdp_base
                    } else {
                        tables_base
                    };
                    assert_eq!(base % u64::from(align), 0, "{f} aligné sur {align}");
                    allocated.push(f);
                }
                CMD_ADD_POINTER => {
                    let (pf, tf) = (file_name(&body[..56]), file_name(&body[56..112]));
                    assert!(allocated.contains(&pf) && allocated.contains(&tf));
                    let off = u32::from_le_bytes(body[112..116].try_into().unwrap()) as usize;
                    let size = body[116] as usize;
                    assert_eq!(size, 8);
                    let target_base = if tf == FILE_RSDP {
                        rsdp_base
                    } else {
                        tables_base
                    };
                    let buf = if pf == FILE_RSDP {
                        &mut rsdp
                    } else {
                        &mut tables
                    };
                    let cur = u64::from_le_bytes(buf[off..off + 8].try_into().unwrap());
                    buf[off..off + 8].copy_from_slice(&(cur + target_base).to_le_bytes());
                }
                CMD_ADD_CHECKSUM => {
                    let f = file_name(&body[..56]);
                    let rd = |o: usize| u32::from_le_bytes(body[o..o + 4].try_into().unwrap());
                    let (res, start, len) = (rd(56) as usize, rd(60) as usize, rd(64) as usize);
                    let buf = if f == FILE_RSDP {
                        &mut rsdp
                    } else {
                        &mut tables
                    };
                    // Comme EDK2 : somme de toute la plage (octet de résultat compris).
                    buf[res] = checksum_byte(&buf[start..start + len]);
                }
                other => panic!("commande inconnue {other}"),
            }
        }
        (rsdp, tables)
    }

    fn sum(b: &[u8]) -> u8 {
        b.iter().fold(0u8, |a, x| a.wrapping_add(*x))
    }

    const TB: u64 = 0x4800_0000;
    const RB: u64 = 0x4700_0000;

    /// Table pointée par `ptr` (adresse absolue) dans le blob `tables`.
    fn table_at(tables: &[u8], ptr: u64) -> &[u8] {
        let off = (ptr - TB) as usize;
        let len = u32::from_le_bytes(tables[off + 4..off + 8].try_into().unwrap()) as usize;
        &tables[off..off + len]
    }

    #[test]
    fn rsdp_xsdt_et_sommes_de_controle() {
        let b = build(&AcpiParams::new(4));
        let (rsdp, tables) = run_loader(&b, TB, RB);
        assert_eq!(&rsdp[0..8], b"RSD PTR ");
        assert_eq!(sum(&rsdp[..20]), 0, "somme de contrôle de base");
        assert_eq!(sum(&rsdp[..36]), 0, "somme de contrôle étendue");
        assert_eq!(rsdp[15], 2, "révision 2");
        let xs_addr = u64::from_le_bytes(rsdp[24..32].try_into().unwrap());
        let x = table_at(&tables, xs_addr);
        assert_eq!(&x[0..4], b"XSDT");
        let n = (x.len() - 36) / 8;
        let mut sigs = Vec::new();
        for i in 0..n {
            let p = u64::from_le_bytes(x[36 + i * 8..44 + i * 8].try_into().unwrap());
            let t = table_at(&tables, p);
            sigs.push(String::from_utf8(t[0..4].to_vec()).unwrap());
        }
        assert_eq!(
            sigs,
            ["FACP", "APIC", "GTDT", "MCFG", "SPCR", "DBG2", "PPTT"]
        );
        // Toutes les tables (y compris DSDT, atteint par la FADT) ont une somme nulle.
        let mut off = 0;
        let mut seen = Vec::new();
        while off < tables.len() {
            if tables[off..off + 4]
                .iter()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
            {
                let len = u32::from_le_bytes(tables[off + 4..off + 8].try_into().unwrap()) as usize;
                assert_eq!(
                    sum(&tables[off..off + len]),
                    0,
                    "{:?}",
                    &tables[off..off + 4]
                );
                seen.push(String::from_utf8(tables[off..off + 4].to_vec()).unwrap());
                off += len;
                off = (off + 7) & !7;
            } else {
                panic!("octets inattendus en {off}");
            }
        }
        assert_eq!(seen[0], "DSDT");
        assert_eq!(seen.len(), 9);
    }

    #[test]
    fn fadt_materiel_reduit_et_dsdt_pointe() {
        let b = build(&AcpiParams::new(1));
        let (_, tables) = run_loader(&b, TB, RB);
        let (rsdp, _) = run_loader(&b, TB, RB);
        let x = table_at(
            &tables,
            u64::from_le_bytes(rsdp[24..32].try_into().unwrap()),
        );
        let fadt = table_at(&tables, u64::from_le_bytes(x[36..44].try_into().unwrap()));
        assert_eq!(&fadt[0..4], b"FACP");
        assert_eq!(fadt.len(), 276);
        assert_eq!(fadt[8], 6, "révision 6");
        let flags = u32::from_le_bytes(fadt[112..116].try_into().unwrap());
        assert_ne!(flags & 1 << 20, 0, "HW_REDUCED_ACPI");
        assert_eq!(
            flags & 0x30,
            0x30,
            "boutons d'alimentation/veille par méthode de contrôle"
        );
        assert_eq!(fadt[129] & 3, 3, "PSCI + HVC");
        let mut nested = AcpiParams::new(1);
        nested.psci_smc = true;
        assert_eq!(super::fadt(&nested)[129] & 3, 1, "PSCI + SMC");
        let dsdt = table_at(
            &tables,
            u64::from_le_bytes(fadt[140..148].try_into().unwrap()),
        );
        assert_eq!(&dsdt[0..4], b"DSDT");
        assert_eq!(&fadt[268..275], b"FVVMHYP");
    }

    #[test]
    fn madt_gic_v3() {
        let b = build(&AcpiParams::new(3));
        let (rsdp, tables) = run_loader(&b, TB, RB);
        let x = table_at(
            &tables,
            u64::from_le_bytes(rsdp[24..32].try_into().unwrap()),
        );
        let madt = table_at(&tables, u64::from_le_bytes(x[44..52].try_into().unwrap()));
        assert_eq!(&madt[0..4], b"APIC");
        let mut off = 44;
        let (mut gicc, mut gicd, mut gicr, mut msi) = (0, 0, 0, 0);
        while off < madt.len() {
            let (ty, len) = (madt[off], madt[off + 1] as usize);
            match ty {
                0x0b => {
                    assert_eq!(len, 80);
                    let uid = u32::from_le_bytes(madt[off + 8..off + 12].try_into().unwrap());
                    let mpidr = u64::from_le_bytes(madt[off + 68..off + 76].try_into().unwrap());
                    assert_eq!(uid, gicc);
                    assert_eq!(mpidr, u64::from(gicc), "affinité = indice");
                    assert_eq!(madt[off + 12], 1, "activé");
                    gicc += 1;
                }
                0x0c => {
                    assert_eq!(len, 24);
                    assert_eq!(
                        u64::from_le_bytes(madt[off + 8..off + 16].try_into().unwrap()),
                        GICD_BASE
                    );
                    assert_eq!(madt[off + 20], 3, "GICv3");
                    gicd += 1;
                }
                0x0e => {
                    assert_eq!(len, 16);
                    assert_eq!(
                        u64::from_le_bytes(madt[off + 4..off + 12].try_into().unwrap()),
                        GICR_BASE
                    );
                    assert_eq!(
                        u32::from_le_bytes(madt[off + 12..off + 16].try_into().unwrap()),
                        3 * 0x2_0000,
                        "3 redistributeurs de 128 Kio"
                    );
                    gicr += 1;
                }
                0x0d => {
                    assert_eq!(len, 24);
                    assert_eq!(
                        u64::from_le_bytes(madt[off + 8..off + 16].try_into().unwrap()),
                        GICM_BASE
                    );
                    assert_eq!(
                        u16::from_le_bytes(madt[off + 20..off + 22].try_into().unwrap()),
                        MSI_INTID_COUNT as u16
                    );
                    assert_eq!(
                        u16::from_le_bytes(madt[off + 22..off + 24].try_into().unwrap()),
                        MSI_INTID_BASE as u16
                    );
                    msi += 1;
                }
                other => panic!("structure MADT inattendue {other:#x}"),
            }
            off += len;
        }
        assert_eq!((gicc, gicd, gicr, msi), (3, 1, 1, 1));
        assert_eq!(off, madt.len());
    }

    #[test]
    fn gtdt_mcfg_spcr_dbg2_pptt() {
        let b = build(&AcpiParams::new(2));
        let (rsdp, tables) = run_loader(&b, TB, RB);
        let x = table_at(
            &tables,
            u64::from_le_bytes(rsdp[24..32].try_into().unwrap()),
        );
        let get = |i: usize| {
            table_at(
                &tables,
                u64::from_le_bytes(x[36 + i * 8..44 + i * 8].try_into().unwrap()),
            )
        };
        let gtdt = get(2);
        assert_eq!(gtdt.len(), 104);
        let rd32 = |t: &[u8], o: usize| u32::from_le_bytes(t[o..o + 4].try_into().unwrap());
        assert_eq!(rd32(gtdt, 48), 29, "EL1 sécurisé");
        assert_eq!(rd32(gtdt, 56), 30, "EL1 non sécurisé");
        assert_eq!(rd32(gtdt, 64), 27, "virtuel");
        assert_eq!(rd32(gtdt, 72), 26, "EL2");
        let mcfg = get(3);
        assert_eq!(mcfg.len(), 36 + 8 + 16);
        assert_eq!(
            u64::from_le_bytes(mcfg[44..52].try_into().unwrap()),
            PCI_ECAM_BASE
        );
        assert_eq!(mcfg[54], 0);
        assert_eq!(mcfg[55], 255);
        // L'ECAM tient dans la fenêtre : 256 bus x 1 Mio.
        assert_eq!(256u64 << 20, PCI_ECAM_SIZE);
        let spcr = get(4);
        assert_eq!(spcr.len(), 90);
        assert_eq!(spcr[8], 4, "révision 4");
        assert_eq!(spcr[36], 3, "PL011");
        assert_eq!(
            u64::from_le_bytes(spcr[44..52].try_into().unwrap()),
            UART_BASE
        );
        assert_eq!(rd32(spcr, 54), 33, "GSIV de l'UART = 32 + 1");
        let dbg2 = get(5);
        assert_eq!(rd32(dbg2, 36), 44);
        assert_eq!(rd32(dbg2, 40), 1);
        let dev = &dbg2[44..];
        assert_eq!(
            u16::from_le_bytes(dev[1..3].try_into().unwrap()) as usize,
            dev.len()
        );
        assert_eq!(&dev[38..47], b"\\_SB.COM0");
        let pptt = get(6);
        // 1 paquet + 2 cœurs de 20 octets.
        assert_eq!(pptt.len(), 36 + 3 * 20);
        assert_eq!(
            rd32(pptt, 36 + 20 + 8),
            36,
            "parent = paquet (décalage de la table)"
        );
        assert_eq!(rd32(pptt, 36 + 40 + 12), 1, "UID du second cœur");
    }

    #[test]
    fn dsdt_contient_les_peripheriques() {
        let d = dsdt(12, true);
        assert_eq!(&d[0..4], b"DSDT");
        let has = |needle: &[u8]| d.windows(needle.len()).any(|w| w == needle);
        assert!(has(b"ARMH0011"), "UART");
        assert!(has(b"PCI0"));
        assert!(has(b"ACPI0007"), "processeurs");
        assert!(has(b"C000") && has(b"C00B") && !has(b"C00C"), "un par cœur");
        assert!(has(b"ACPI0013"), "GED");
        assert!(has(b"GED0") && has(b"PWRB") && has(b"_EVT") && has(b"ESEL"));
        assert!(has(&[0x0c, 0x41, 0xd0, 0x0c, 0x0c]), "PNP0C0C");
        assert!(has(b"_PRT"));
        assert!(has(b"_OSC"));
        assert!(has(b"_DSM"));
        assert!(has(b"_CRS"));
        // EISA PNP0A08 encodé : 0x41 0xD0 0x0A 0x08.
        assert!(has(&[0x0c, 0x41, 0xd0, 0x0a, 0x08]));
        assert_eq!(d[9], 0, "somme de contrôle laissée à ADD_CHECKSUM");
    }

    #[test]
    fn prt_couvre_32_emplacements_et_4_broches() {
        let p = prt();
        // Compte les sous-paquets (opcode 0x12) à longueur fixe : 128 entrées.
        // Chaque entrée = Package(4) { DWord(adresse), Byte(broche), Zero, DWord ou Word(GSI) }.
        let gsi_a = (SPI_BASE + SPI_PCI_INTX) as u8; // 35 : Byte
        let needle = [0x0c, 0xff, 0xff, 0x01, 0x00]; // adresse de l'emplacement 1 : 0x0001ffff
        assert!(p.windows(needle.len()).any(|w| w == needle));
        assert!(p.contains(&gsi_a));
        assert_eq!(p[0], 0x08, "NameOp");
    }

    #[test]
    fn extraction_depuis_la_memoire_invite() {
        let mem = GuestMemory::new(0x4000_0000, 8 << 20).unwrap();
        assert!(dump_from_memory(&mem).is_none(), "pas de RSDP");
        let b = build(&AcpiParams::new(2));
        let (rsdp, tables) = run_loader(&b, 0x4040_0000, 0x4030_0000);
        mem.write(0x4040_0000, &tables);
        mem.write(0x4030_0000, &rsdp);
        let d = dump_from_memory(&mem).expect("RSDP trouvé");
        let names: Vec<&str> = d.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "RSDP.dat", "XSDT.dat", "DSDT.dat", "FACP.dat", "APIC.dat", "GTDT.dat", "MCFG.dat",
                "SPCR.dat", "DBG2.dat", "PPTT.dat"
            ]
        );
        assert_eq!(d[2].1[0..4], *b"DSDT");
        assert_eq!(sum(&d[3].1), 0);
    }

    #[test]
    fn programme_du_chargeur() {
        let b = build(&AcpiParams::new(1));
        let cmds: Vec<u32> = b
            .loader
            .chunks(LOADER_ENTRY_SIZE)
            .map(|e| u32::from_le_bytes(e[0..4].try_into().unwrap()))
            .collect();
        // 2 allocations, des pointeurs, puis les sommes (les sommes viennent après tous les pointeurs).
        assert_eq!(&cmds[..2], &[CMD_ALLOCATE, CMD_ALLOCATE]);
        let last_ptr = cmds.iter().rposition(|c| *c == CMD_ADD_POINTER).unwrap();
        let first_sum = cmds.iter().position(|c| *c == CMD_ADD_CHECKSUM).unwrap();
        assert!(
            last_ptr < first_sum,
            "sommes de contrôle après les pointeurs"
        );
        assert_eq!(
            cmds.iter().filter(|c| **c == CMD_ADD_POINTER).count(),
            1 + 7 + 1
        );
    }

    /// Désassemble chaque table avec `iasl` si l'outil est installé (Homebrew `acpica`) : aucune
    /// erreur ne doit être signalée. Ignoré silencieusement sinon.
    #[test]
    fn iasl_valide_les_tables() {
        let Ok(out) = std::process::Command::new("iasl").arg("-v").output() else {
            eprintln!("iasl absent : test ignoré");
            return;
        };
        if !out.status.success() {
            return;
        }
        let params = AcpiParams {
            tpm: true,
            ..AcpiParams::new(2)
        };
        let b = build(&params);
        let (_, tables) = run_loader(&b, TB, RB);
        let dir = tempfile::tempdir().unwrap();
        let mut off = 0;
        let mut n = 0;
        while off < tables.len() {
            let len = u32::from_le_bytes(tables[off + 4..off + 8].try_into().unwrap()) as usize;
            let sig = String::from_utf8(tables[off..off + 4].to_vec()).unwrap();
            let path = dir.path().join(format!("{sig}.dat"));
            std::fs::write(&path, &tables[off..off + len]).unwrap();
            if sig != "XSDT" {
                let r = std::process::Command::new("iasl")
                    .args(["-d"])
                    .arg(&path)
                    .current_dir(dir.path())
                    .output()
                    .unwrap();
                let text = String::from_utf8_lossy(&r.stdout).to_string()
                    + &String::from_utf8_lossy(&r.stderr);
                assert!(r.status.success(), "iasl -d {sig} : {text}");
                assert!(
                    !text.contains("Error") && !text.contains("error"),
                    "iasl {sig} : {text}"
                );
                let dsl = std::fs::read_to_string(dir.path().join(format!("{sig}.dsl"))).unwrap();
                assert!(
                    !dsl.contains("terminates in the middle") && !dsl.contains("Invalid"),
                    "{sig} mal formée selon iasl :\n{dsl}"
                );
                // Le DSDT (AML) doit en plus se recompiler sans erreur depuis son désassemblage.
                if sig == "DSDT" {
                    let r = std::process::Command::new("iasl")
                        .arg("DSDT.dsl")
                        .current_dir(dir.path())
                        .output()
                        .unwrap();
                    let text = String::from_utf8_lossy(&r.stdout).to_string()
                        + &String::from_utf8_lossy(&r.stderr);
                    assert!(
                        r.status.success() && text.contains("Compilation successful"),
                        "recompilation du DSDT : {text}"
                    );
                }
                n += 1;
            }
            off = (off + len + 7) & !7;
        }
        assert_eq!(n, 9);
    }
}
