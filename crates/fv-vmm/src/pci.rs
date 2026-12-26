//! Hôte PCI Express générique (ECAM) : espace de configuration, BAR et routage MMIO des fenêtres.
//!
//! Un seul bus (0), fonction 0 seulement, une ligne d'interruption INTx par emplacement
//! (swizzle du device tree : SPI 3 + emplacement mod 4). L'ECAM et les fenêtres MMIO 32 et 64 bits
//! sont trois entrées du bus qui partagent le même [`PciHost`] ; les BAR sont donc dynamiques sans
//! toucher à la table d'adresses.

use std::sync::{Arc, Mutex};

use crate::bus::MmioDevice;
use crate::snap::{SnapReader, SnapResult, SnapWriter};

pub const VENDOR_NONE: u32 = 0xffff_ffff;

/// Périphérique PCI : un espace de configuration et des accès aux régions de ses BAR.
pub trait PciDevice: Send {
    fn config(&self) -> &ConfigSpace;
    fn config_mut(&mut self) -> &mut ConfigSpace;
    fn bar_read(&mut self, bar: usize, offset: u64, size: usize) -> u64;
    fn bar_write(&mut self, bar: usize, offset: u64, size: usize, value: u64);
    /// Appelé après chaque écriture de l'invité dans l'espace de configuration (le périphérique
    /// y relit, par exemple, l'activation de MSI-X).
    fn config_written(&mut self) {}
    /// Nom stable du type de périphérique (nom de section d'état : `pci:<emplacement>:<nom>`).
    fn state_name(&self) -> &'static str {
        "pci"
    }
    /// Version de la disposition de l'état propre au périphérique (hors espace de configuration).
    fn state_version(&self) -> u32 {
        1
    }
    /// Sérialise l'état propre au périphérique (l'espace de configuration est écrit par l'hôte).
    fn save_state(&self, _w: &mut SnapWriter) {}
    fn load_state(&mut self, _r: &mut SnapReader) -> SnapResult<()> {
        Ok(())
    }
    /// Après la restauration du GIC : ré-affirme les lignes d'interruption selon l'état relu.
    fn restore_irq(&mut self) {}
}

#[derive(Debug, Clone, Copy, Default)]
struct Bar {
    /// Taille en octets (puissance de 2), 0 si le BAR n'existe pas.
    size: u64,
    is64: bool,
    prefetchable: bool,
    /// Valeur courante de l'adresse (bits de poids faible forcés à 0).
    value: u64,
    /// Seconde moitié d'un BAR 64 bits.
    upper_half: bool,
}

/// Espace de configuration PCI de type 0 (256 octets) avec BAR et liste de capacités.
pub struct ConfigSpace {
    data: [u8; 256],
    bars: [Bar; 6],
    next_cap: usize,
    last_cap_next_ptr: Option<usize>,
    /// Bits que l'invité peut écrire hors BAR/commande (ex. contrôle de message MSI-X).
    wmask: [u8; 256],
}

const REG_COMMAND: usize = 0x04;
const REG_STATUS: usize = 0x06;
const REG_BAR0: usize = 0x10;
const REG_CAP_PTR: usize = 0x34;
const STATUS_CAP_LIST: u16 = 1 << 4;
pub const CMD_MEMORY: u16 = 1 << 1;
/// Commande PCI, bit 10 : l'interruption INTx du périphérique est coupée.
pub const CMD_INTX_DISABLE: u16 = 1 << 10;

impl ConfigSpace {
    /// `class` = classe de base << 16 | sous-classe << 8 | interface de programmation.
    pub fn new(vendor: u16, device: u16, class: u32, revision: u8, subsystem: (u16, u16)) -> Self {
        let mut d = [0u8; 256];
        d[0..2].copy_from_slice(&vendor.to_le_bytes());
        d[2..4].copy_from_slice(&device.to_le_bytes());
        d[8] = revision;
        d[9] = class as u8;
        d[10] = (class >> 8) as u8;
        d[11] = (class >> 16) as u8;
        d[0x2c..0x2e].copy_from_slice(&subsystem.0.to_le_bytes());
        d[0x2e..0x30].copy_from_slice(&subsystem.1.to_le_bytes());
        d[0x3d] = 1; // broche d'interruption : INTA#
        Self {
            data: d,
            bars: [Bar::default(); 6],
            next_cap: 0x40,
            last_cap_next_ptr: None,
            wmask: [0; 256],
        }
    }

    /// Déclare un BAR mémoire de `size` octets (puissance de 2 ≥ 16).
    pub fn add_mem_bar(&mut self, index: usize, size: u64, is64: bool, prefetchable: bool) {
        assert!(size.is_power_of_two() && size >= 16);
        self.bars[index] = Bar {
            size,
            is64,
            prefetchable,
            value: 0,
            upper_half: false,
        };
        if is64 {
            self.bars[index + 1] = Bar {
                upper_half: true,
                ..Bar::default()
            };
        }
    }

    /// Ajoute une capacité (octets complets, l'identifiant en tête ; le pointeur « suivant » est
    /// renseigné ici).
    /// Renvoie le décalage de la capacité dans l'espace de configuration.
    pub fn add_capability(&mut self, cap: &[u8]) -> usize {
        let at = self.next_cap;
        assert!(at + cap.len() <= 256, "espace de configuration plein");
        self.data[at..at + cap.len()].copy_from_slice(cap);
        self.data[at + 1] = 0;
        match self.last_cap_next_ptr {
            Some(p) => self.data[p] = at as u8,
            None => {
                self.data[REG_CAP_PTR] = at as u8;
                self.data[REG_STATUS] |= STATUS_CAP_LIST as u8;
            }
        }
        self.last_cap_next_ptr = Some(at + 1);
        self.next_cap = (at + cap.len() + 3) & !3;
        at
    }

    /// Rend inscriptibles les bits `mask` de l'octet de configuration `off`.
    pub fn add_writable(&mut self, off: usize, mask: u8) {
        self.wmask[off] |= mask;
    }

    /// Remplace l'identifiant de sous-système.
    pub fn set_subsystem(&mut self, id: u16) {
        self.data[0x2e..0x30].copy_from_slice(&id.to_le_bytes());
    }

    /// Octet brut de la configuration (pour les périphériques : bits de capacités).
    pub fn raw_byte(&self, off: usize) -> u8 {
        self.data[off]
    }

    pub fn command(&self) -> u16 {
        u16::from_le_bytes([self.data[REG_COMMAND], self.data[REG_COMMAND + 1]])
    }

    fn bar_reg(&self, i: usize) -> u32 {
        let b = &self.bars[i];
        if b.upper_half {
            return (self.bars[i - 1].value >> 32) as u32;
        }
        if b.size == 0 {
            return 0;
        }
        let mut v = (b.value & 0xffff_fff0) as u32;
        if b.is64 {
            v |= 0x4;
        }
        if b.prefetchable {
            v |= 0x8;
        }
        v
    }

    fn bar_write(&mut self, i: usize, val: u32) {
        let b = self.bars[i];
        if b.upper_half {
            let lower = &mut self.bars[i - 1];
            let mask = !(lower.size - 1) >> 32;
            lower.value = (lower.value & 0xffff_ffff) | ((u64::from(val) & mask) << 32);
        } else if b.size != 0 {
            let mask = !(b.size - 1) & 0xffff_fff0;
            let bar = &mut self.bars[i];
            bar.value = (bar.value & !0xffff_ffff) | (u64::from(val) & mask);
        }
    }

    /// Sérialise l'espace de configuration (octets et adresses de BAR ; la structure — tailles,
    /// capacités, masques — est reconstruite par le constructeur du périphérique).
    pub fn save_state(&self, w: &mut SnapWriter) {
        w.raw(&self.data);
        for b in &self.bars {
            w.u64(b.value);
        }
    }

    pub fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        let mut data = [0u8; 256];
        r.raw_into(&mut data)?;
        // L'identité (fabricant, modèle, classe) ne change jamais : garde-fou contre un
        // instantané d'un autre périphérique au même emplacement.
        if data[0..4] != self.data[0..4] || data[8..12] != self.data[8..12] {
            return crate::snap::err("configuration PCI : identité du périphérique différente");
        }
        self.data = data;
        for b in &mut self.bars {
            b.value = r.u64()?;
        }
        Ok(())
    }

    pub fn read(&self, off: usize, size: usize) -> u32 {
        if off + size > 256 {
            return 0;
        }
        let mut bytes = [0u8; 4];
        for (k, b) in bytes.iter_mut().enumerate().take(size) {
            let o = off + k;
            *b = if (REG_BAR0..REG_BAR0 + 24).contains(&o) {
                let i = (o - REG_BAR0) / 4;
                (self.bar_reg(i) >> (8 * ((o - REG_BAR0) % 4))) as u8
            } else {
                self.data[o]
            };
        }
        u32::from_le_bytes(bytes)
    }

    pub fn write(&mut self, off: usize, size: usize, val: u32) {
        // Espace étendu (0x100 et plus) : absent, comme en lecture.
        if off + size > self.data.len() {
            return;
        }
        for k in 0..size {
            let o = off + k;
            let byte = (val >> (8 * k)) as u8;
            match o {
                // Commande : tous les bits sauf les réservés.
                REG_COMMAND | 5 => self.data[o] = byte,
                // Statut : bits en « écriture de 1 pour effacer » ignorés ici.
                0x3c => self.data[o] = byte, // ligne d'interruption
                REG_BAR0..=0x27 => {
                    // Les BAR s'écrivent par mots de 32 bits : on reconstitue le mot.
                    if k == 0 && size == 4 {
                        self.bar_write((o - REG_BAR0) / 4, val);
                    }
                }
                _ => {
                    let m = self.wmask[o];
                    if m != 0 {
                        self.data[o] = self.data[o] & !m | byte & m;
                    }
                }
            }
        }
    }

    /// Adresse programmée du BAR `i` (début de la région), si la mémoire est activée.
    pub fn bar_base(&self, i: usize) -> Option<(u64, u64)> {
        let b = &self.bars[i];
        if b.size == 0 || b.upper_half || self.command() & CMD_MEMORY == 0 || b.value == 0 {
            return None;
        }
        Some((b.value, b.size))
    }
}

/// Pont hôte : emplacement 0, périphériques aux emplacements suivants.
pub struct PciHost {
    slots: Vec<Option<Box<dyn PciDevice>>>,
}

impl PciHost {
    pub fn new() -> Self {
        let mut slots: Vec<Option<Box<dyn PciDevice>>> = Vec::new();
        slots.resize_with(32, || None);
        slots[0] = Some(Box::new(HostBridge::new()));
        Self { slots }
    }

    /// Prochain emplacement libre (celui qu'obtiendra `add_device`) : permet de câbler l'INTx
    /// avant de construire le périphérique.
    pub fn next_slot(&self) -> usize {
        (1..32)
            .find(|s| self.slots[*s].is_none())
            .expect("bus PCI plein")
    }

    /// Ajoute un périphérique au premier emplacement libre ; renvoie son numéro (INTx = SPI 3 +
    /// emplacement mod 4).
    pub fn add_device(&mut self, dev: Box<dyn PciDevice>) -> usize {
        let slot = self.next_slot();
        self.slots[slot] = Some(dev);
        slot
    }

    /// Sections d'état des périphériques : `(nom, version, octets)`, un par emplacement occupé.
    pub fn save_states(&self) -> Vec<(String, u32, SnapWriter)> {
        let mut out = Vec::new();
        for (slot, d) in self.slots.iter().enumerate() {
            let Some(d) = d else { continue };
            let mut w = SnapWriter::new();
            d.config().save_state(&mut w);
            d.save_state(&mut w);
            out.push((
                format!("pci:{slot}:{}", d.state_name()),
                d.state_version(),
                w,
            ));
        }
        out
    }

    /// Noms et versions des sections attendues par la machine courante.
    pub fn state_names(&self) -> Vec<(String, u32)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(slot, d)| {
                d.as_ref()
                    .map(|d| (format!("pci:{slot}:{}", d.state_name()), d.state_version()))
            })
            .collect()
    }

    /// Relit la section `slot` (configuration puis état propre).
    pub fn load_state(&mut self, slot: usize, r: &mut SnapReader) -> SnapResult<()> {
        let d = self
            .slots
            .get_mut(slot)
            .and_then(Option::as_mut)
            .ok_or_else(|| crate::snap::SnapError(format!("emplacement PCI {slot} vide")))?;
        d.config_mut().load_state(r)?;
        d.load_state(r)?;
        r.finish(d.state_name())
    }

    pub fn restore_irq(&mut self) {
        for d in self.slots.iter_mut().flatten() {
            d.restore_irq();
        }
    }

    fn decode(offset: u64) -> (u64, usize, usize, usize) {
        (
            offset >> 20,
            ((offset >> 15) & 0x1f) as usize,
            ((offset >> 12) & 7) as usize,
            (offset & 0xfff) as usize,
        )
    }

    pub fn ecam_read(&mut self, offset: u64, size: usize) -> u64 {
        // Les registres font 32 bits : un accès plus large en lit deux.
        if size == 8 {
            return self.ecam_read(offset, 4) | self.ecam_read(offset + 4, 4) << 32;
        }
        let (bus, dev, func, reg) = Self::decode(offset);
        if bus != 0 || func != 0 {
            return u64::from(VENDOR_NONE);
        }
        match self.slots[dev].as_ref() {
            Some(d) => u64::from(d.config().read(reg, size)),
            None => u64::from(VENDOR_NONE) & ((1u64 << (8 * size.min(4))) - 1),
        }
    }

    pub fn ecam_write(&mut self, offset: u64, size: usize, value: u64) {
        if size == 8 {
            self.ecam_write(offset, 4, value);
            self.ecam_write(offset + 4, 4, value >> 32);
            return;
        }
        let (bus, dev, func, reg) = Self::decode(offset);
        if bus != 0 || func != 0 {
            return;
        }
        if let Some(d) = self.slots[dev].as_mut() {
            d.config_mut().write(reg, size, value as u32);
            d.config_written();
        }
    }

    fn find_bar(&self, addr: u64) -> Option<(usize, usize, u64)> {
        for (s, d) in self.slots.iter().enumerate() {
            let Some(d) = d else { continue };
            for i in 0..6 {
                if let Some((base, size)) = d.config().bar_base(i) {
                    if addr >= base && addr < base + size {
                        return Some((s, i, addr - base));
                    }
                }
            }
        }
        None
    }

    /// Diagnostic : quel BAR sert `addr` aujourd'hui (et l'état des BAR mémoire des périphériques
    /// de l'emplacement concerné), pour les messages d'erreur fatale.
    pub fn describe_addr(&self, addr: u64) -> String {
        match self.find_bar(addr) {
            Some((s, bar, off)) => {
                format!("servie par le BAR {bar} de l'emplacement {s} (+{off:#x})")
            }
            None => {
                let mut bars = Vec::new();
                for (s, d) in self.slots.iter().enumerate() {
                    let Some(d) = d else { continue };
                    for i in 0..6 {
                        if let Some((b, sz)) = d.config().bar_base(i) {
                            bars.push(format!("emplacement {s} BAR {i} @{b:#x}+{sz:#x}"));
                        }
                    }
                }
                format!("aucun BAR ne la sert ; BAR actifs : [{}]", bars.join(", "))
            }
        }
    }

    /// Un BAR actif sert-il `addr` ?
    pub fn serves(&self, addr: u64) -> bool {
        self.find_bar(addr).is_some()
    }

    /// Lecture dans une fenêtre MMIO : adresse physique absolue de l'invité. Comme sur du vrai
    /// matériel, une adresse qu'aucun BAR ne sert (BAR désactivé ou déplacé) lit des 1.
    pub fn mmio_read(&mut self, addr: u64, size: usize) -> u64 {
        match self.find_bar(addr) {
            Some((s, bar, off)) => self.slots[s].as_mut().unwrap().bar_read(bar, off, size),
            None => {
                log_unserved("lecture", addr, size);
                u64::MAX
            }
        }
    }

    /// Écriture dans une fenêtre MMIO ; ignorée si aucun BAR ne sert l'adresse.
    pub fn mmio_write(&mut self, addr: u64, size: usize, value: u64) {
        match self.find_bar(addr) {
            Some((s, bar, off)) => self.slots[s]
                .as_mut()
                .unwrap()
                .bar_write(bar, off, size, value),
            None => log_unserved("écriture", addr, size),
        }
    }
}

/// Journalise (les premières fois seulement) un accès de l'invité à une adresse de fenêtre PCI que
/// plus aucun BAR ne sert.
fn log_unserved(what: &str, addr: u64, size: usize) {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if n < 20 {
        eprintln!(
            "fv-vmm: pci {} : {what} de {size} o à {addr:#x} sans BAR actif : absorbée{}",
            crate::logguard::stamp(),
            if n == 19 { " (journal suspendu)" } else { "" }
        );
    }
}

impl Default for PciHost {
    fn default() -> Self {
        Self::new()
    }
}

/// Pont hôte-PCI (classe 0x0600), vendeur « Red Hat/QEMU » 1b36:0008 comme sur la carte virt.
struct HostBridge {
    cfg: ConfigSpace,
}

impl HostBridge {
    fn new() -> Self {
        Self {
            cfg: ConfigSpace::new(0x1b36, 0x0008, 0x06_0000, 0, (0x1af4, 0x1100)),
        }
    }
}

impl PciDevice for HostBridge {
    fn config(&self) -> &ConfigSpace {
        &self.cfg
    }
    fn config_mut(&mut self) -> &mut ConfigSpace {
        &mut self.cfg
    }
    fn bar_read(&mut self, _: usize, _: u64, _: usize) -> u64 {
        0
    }
    fn bar_write(&mut self, _: usize, _: u64, _: usize, _: u64) {}
}

/// Vue « ECAM » du pont (une entrée du bus).
pub struct EcamWindow(pub Arc<Mutex<PciHost>>);

impl MmioDevice for EcamWindow {
    fn read(&mut self, offset: u64, size: usize) -> u64 {
        self.0.lock().unwrap().ecam_read(offset, size)
    }
    fn write(&mut self, offset: u64, size: usize, value: u64) {
        self.0.lock().unwrap().ecam_write(offset, size, value);
    }
}

/// Vue « fenêtre mémoire » du pont : `base` = adresse physique de début de la fenêtre.
pub struct MmioWindow {
    pub host: Arc<Mutex<PciHost>>,
    pub base: u64,
}

impl MmioDevice for MmioWindow {
    fn read(&mut self, offset: u64, size: usize) -> u64 {
        self.host
            .lock()
            .unwrap()
            .mmio_read(self.base + offset, size)
    }
    fn write(&mut self, offset: u64, size: usize, value: u64) {
        self.host
            .lock()
            .unwrap()
            .mmio_write(self.base + offset, size, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dummy {
        cfg: ConfigSpace,
        last: Option<(usize, u64, u64)>,
    }
    impl Dummy {
        fn new() -> Self {
            let mut cfg = ConfigSpace::new(0x1234, 0x5678, 0x01_0802, 1, (0x1af4, 2));
            cfg.add_mem_bar(0, 0x1000, false, false);
            cfg.add_mem_bar(4, 0x4000, true, true);
            cfg.add_capability(&[0x09, 0, 16, 1, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0x40, 0, 0]);
            cfg.add_capability(&[0x09, 0, 16, 2, 4, 0, 0, 0, 0, 0x10, 0, 0, 0, 0x10, 0, 0]);
            Self { cfg, last: None }
        }
    }
    impl PciDevice for Dummy {
        fn config(&self) -> &ConfigSpace {
            &self.cfg
        }
        fn config_mut(&mut self) -> &mut ConfigSpace {
            &mut self.cfg
        }
        fn bar_read(&mut self, bar: usize, off: u64, _: usize) -> u64 {
            0x1000 * bar as u64 + off
        }
        fn bar_write(&mut self, bar: usize, off: u64, _: usize, v: u64) {
            self.last = Some((bar, off, v));
        }
    }

    fn ecam(slot: u64, reg: u64) -> u64 {
        slot << 15 | reg
    }

    #[test]
    fn enumeration_et_absents() {
        let mut h = PciHost::new();
        let s = h.add_device(Box::new(Dummy::new()));
        assert_eq!(s, 1);
        // Pont hôte en 00:00.0, périphérique en 00:01.0, rien ailleurs ni en fonction 1.
        assert_eq!(h.ecam_read(ecam(0, 0), 4), 0x0008_1b36);
        assert_eq!(h.ecam_read(ecam(1, 0), 4), 0x5678_1234);
        assert_eq!(h.ecam_read(ecam(2, 0), 4), 0xffff_ffff);
        assert_eq!(h.ecam_read(ecam(1, 0) | 1 << 12, 4), 0xffff_ffff);
        assert_eq!(h.ecam_read(ecam(1, 0) | 1 << 20, 4), 0xffff_ffff, "bus 1");
        assert_eq!(h.ecam_read(ecam(1, 8), 4) >> 8, 0x01_0802);
        assert_eq!(h.ecam_read(ecam(1, 0), 2), 0x1234, "lecture 16 bits");
    }

    #[test]
    fn dimensionnement_et_assignation_des_bar() {
        let mut h = PciHost::new();
        h.add_device(Box::new(Dummy::new()));
        // BAR0 32 bits 4 Kio : sonde puis affectation.
        h.ecam_write(ecam(1, 0x100), 4, 1);
        h.ecam_write(ecam(1, 0xff), 4, 1);
        h.ecam_write(ecam(1, 0x10), 4, 0xffff_ffff);
        assert_eq!(h.ecam_read(ecam(1, 0x10), 4), 0xffff_f000);
        // BAR4 64 bits préchargeable 16 Kio (moitiés basse et haute).
        h.ecam_write(ecam(1, 0x20), 4, 0xffff_ffff);
        h.ecam_write(ecam(1, 0x24), 4, 0xffff_ffff);
        assert_eq!(h.ecam_read(ecam(1, 0x20), 4), 0xffff_c00c);
        assert_eq!(h.ecam_read(ecam(1, 0x24), 4), 0xffff_ffff);
        h.ecam_write(ecam(1, 0x10), 4, 0x1000_0000);
        h.ecam_write(ecam(1, 0x20), 4, 0x0000_0000);
        h.ecam_write(ecam(1, 0x24), 4, 0x80);
        assert_eq!(h.ecam_read(ecam(1, 0x10), 4), 0x1000_0000);
        assert_eq!(h.ecam_read(ecam(1, 0x24), 4), 0x80);
        // Tant que la mémoire n'est pas activée, la fenêtre ne répond pas.
        assert_eq!(h.mmio_read(0x1000_0010, 4), u64::MAX);
        h.ecam_write(ecam(1, 0x04), 2, u64::from(CMD_MEMORY));
        assert_eq!(h.mmio_read(0x1000_0010, 4), 0x10);
        assert_eq!(h.mmio_read(0x80_0000_0000 + 0x20, 4), 0x4000 + 0x20);
        h.mmio_write(0x80_0000_0000 + 0x3000, 4, 7);
        assert_eq!(h.mmio_read(0x1000_1000, 4), u64::MAX, "hors BAR");
    }

    #[test]
    fn decodage_coupe_ou_bar_deplace_absorbe_les_acces() {
        let mut h = PciHost::new();
        h.add_device(Box::new(Dummy::new()));
        h.ecam_write(ecam(1, 0x20), 4, 0);
        h.ecam_write(ecam(1, 0x24), 4, 0xbf);
        h.ecam_write(ecam(1, 0x04), 2, u64::from(CMD_MEMORY));
        let a = 0xbf_0000_0100;
        assert!(h.serves(a));
        assert_eq!(h.mmio_read(a, 8), 0x4000 + 0x100);
        // Windows coupe le décodage (redémarrage du périphérique) : plus rien ne sert l'adresse,
        // écriture perdue, lecture à 1, sans erreur.
        h.ecam_write(ecam(1, 0x04), 2, 0);
        assert!(!h.serves(a));
        h.mmio_write(a, 4, 5);
        assert_eq!(h.mmio_read(a, 8), u64::MAX);
        assert!(h.describe_addr(a).contains("aucun BAR"));
        // BAR déplacé : l'ancienne adresse n'est plus servie, la nouvelle l'est.
        h.ecam_write(ecam(1, 0x24), 4, 0xc0);
        h.ecam_write(ecam(1, 0x04), 2, u64::from(CMD_MEMORY));
        assert!(!h.serves(a));
        assert!(h.serves(0xc0_0000_0100));
    }

    #[test]
    fn bits_inscriptibles_des_capacites() {
        let mut h = PciHost::new();
        let mut d = Dummy::new();
        let at = d
            .cfg
            .add_capability(&[0x11, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        d.cfg.add_writable(at + 3, 0xc0);
        h.add_device(Box::new(d));
        // Écriture 16 bits du contrôle : seuls les bits 15 et 14 changent.
        h.ecam_write(ecam(1, at as u64 + 2), 2, 0xffff);
        assert_eq!(
            h.ecam_read(ecam(1, at as u64 + 2), 2),
            0xc003,
            "taille 3 conservée"
        );
        h.ecam_write(ecam(1, at as u64 + 2), 2, 0x0000);
        assert_eq!(h.ecam_read(ecam(1, at as u64 + 2), 2), 0x0003);
        assert_eq!(h.next_slot(), 2);
    }

    #[test]
    fn acces_de_64_bits() {
        let mut h = PciHost::new();
        h.add_device(Box::new(Dummy::new()));
        let id = h.ecam_read(ecam(1, 0), 4) | h.ecam_read(ecam(1, 4), 4) << 32;
        assert_eq!(h.ecam_read(ecam(1, 0), 8), id);
        h.ecam_write(ecam(1, 0x20), 8, 0xbf_0000_0000);
        h.ecam_write(ecam(1, 0x04), 2, u64::from(CMD_MEMORY));
        assert!(h.serves(0xbf_0000_0100));
        h.ecam_write(ecam(1, 0xfc), 8, u64::MAX);
    }

    #[test]
    fn liste_de_capacites() {
        let mut h = PciHost::new();
        h.add_device(Box::new(Dummy::new()));
        assert_eq!(
            h.ecam_read(ecam(1, 6), 2) & 0x10,
            0x10,
            "bit liste de capacités"
        );
        let first = h.ecam_read(ecam(1, 0x34), 1);
        assert_eq!(first, 0x40);
        let second = h.ecam_read(ecam(1, first + 1), 1);
        assert_eq!(second, 0x50);
        assert_eq!(h.ecam_read(ecam(1, second + 1), 1), 0, "fin de liste");
        assert_eq!(h.ecam_read(ecam(1, second), 1), 0x09);
    }

    #[test]
    fn fenetres_du_bus() {
        let host = Arc::new(Mutex::new(PciHost::new()));
        host.lock().unwrap().add_device(Box::new(Dummy::new()));
        let mut ecam_win = EcamWindow(host.clone());
        assert_eq!(ecam_win.read(ecam(1, 0), 4), 0x5678_1234);
        ecam_win.write(ecam(1, 0x10), 4, 0x2000_0000);
        ecam_win.write(ecam(1, 4), 2, 2);
        let mut win = MmioWindow {
            host,
            base: 0x1000_0000,
        };
        assert_eq!(win.read(0x1000_0004, 4), 4);
    }

    #[test]
    fn etat_configuration_aller_retour() {
        let mut a = PciHost::new();
        a.add_device(Box::new(Dummy::new()));
        a.ecam_write(ecam(1, 0x10), 4, 0x1000_0000);
        a.ecam_write(ecam(1, 0x20), 4, 0x0);
        a.ecam_write(ecam(1, 0x24), 4, 0x80);
        a.ecam_write(ecam(1, 0x04), 2, u64::from(CMD_MEMORY));
        a.ecam_write(ecam(1, 0x3c), 1, 0x2a);
        let secs = a.save_states();
        assert_eq!(secs.len(), 2, "pont hôte + périphérique");
        assert_eq!(secs[0].0, "pci:0:pci");
        let names = a.state_names();
        let mut b = PciHost::new();
        b.add_device(Box::new(Dummy::new()));
        assert_eq!(b.state_names(), names);
        for (name, _, w) in secs {
            let slot: usize = name.split(':').nth(1).unwrap().parse().unwrap();
            let bytes = w.into_bytes();
            b.load_state(slot, &mut SnapReader::new(&bytes)).unwrap();
        }
        assert_eq!(b.ecam_read(ecam(1, 0x10), 4), 0x1000_0000);
        assert_eq!(b.ecam_read(ecam(1, 0x24), 4), 0x80);
        assert_eq!(b.ecam_read(ecam(1, 0x3c), 1), 0x2a);
        assert_eq!(b.mmio_read(0x1000_0010, 4), 0x10, "fenêtre BAR active");
        // Identité différente à l'emplacement : refus.
        let mut c = PciHost::new();
        let mut d = Dummy::new();
        d.cfg = ConfigSpace::new(0x9999, 0x5678, 0x01_0802, 1, (0x1af4, 2));
        c.add_device(Box::new(d));
        let mut w = SnapWriter::new();
        a.slots[1].as_ref().unwrap().config().save_state(&mut w);
        let bytes = w.into_bytes();
        assert!(c.load_state(1, &mut SnapReader::new(&bytes)).is_err());
    }
}
