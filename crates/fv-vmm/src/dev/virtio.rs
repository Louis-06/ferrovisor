//! Transport virtio sur PCI « moderne » (virtio 1.x, BAR4 64 bits) à files multiples, avec
//! anneaux « split ». Les périphériques (clavier, tablette, GPU) n'implémentent que
//! [`VirtioBackend`] : le transport gère la négociation, les files, l'ISR et l'interruption INTx
//! (niveau, acquittée par la lecture de l'ISR).
//!
//! Le cœur ([`VirtioCore`]) est partagé (`Arc<Mutex<…>>`) entre le bus PCI (accès de l'invité) et
//! des poignées extérieures (entrées VNC, demande de redimensionnement). Ordre des verrous : le
//! pont PCI d'abord, le cœur ensuite ; les poignées ne prennent que le cœur.

use std::sync::atomic::{fence, Ordering};
use std::sync::{Arc, Mutex};

use crate::bus::IrqLine;
use crate::mem::GuestMemory;
use crate::msi::{msix_capability, MsiSink, MsiX, MSIX_ENABLE, MSIX_FUNCTION_MASK};
use crate::pci::{ConfigSpace, PciDevice, CMD_INTX_DISABLE};
use crate::snap::{self, SnapReader, SnapResult, SnapWriter};

const VIRTIO_VENDOR: u16 = 0x1af4;
const BAR: usize = 4;
const BAR_SIZE: u64 = 0x8000;
/// Table MSI-X et PBA dans le BAR du périphérique.
const MSIX_TABLE_OFF: u64 = 0x4000;
const MSIX_PBA_OFF: u64 = 0x5000;
/// Valeur « aucun vecteur » de `msix_config` et `queue_msix_vector`.
const NO_VECTOR: u16 = 0xffff;

const COMMON_OFF: u64 = 0x0000;
const COMMON_LEN: u64 = 0x38;
const NOTIFY_OFF: u64 = 0x1000;
const NOTIFY_LEN: u64 = 0x1000;
/// Multiplicateur de notification : l'adresse de la file `q` est `NOTIFY_OFF + 4 q`.
const NOTIFY_MULT: u64 = 4;
const ISR_OFF: u64 = 0x2000;
const ISR_LEN: u64 = 0x1000;
const DEVICE_OFF: u64 = 0x3000;
const DEVICE_LEN: u64 = 0x1000;

pub const F_VERSION_1: u64 = 1 << 32;

const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FEATURES_OK: u8 = 8;

pub const QUEUE_MAX: u16 = 256;

pub const DESC_F_NEXT: u16 = 1;
pub const DESC_F_WRITE: u16 = 2;

/// Plafond des données d'une chaîne lue d'un coup (garde-fou).
const MAX_CHAIN_BYTES: usize = 64 * 1024 * 1024;

#[derive(Default, Clone)]
pub struct Queue {
    pub size: u16,
    pub ready: bool,
    pub desc: u64,
    pub avail: u64,
    pub used: u64,
    pub last_avail: u16,
    /// Vecteur MSI-X de la file (`NO_VECTOR` : interruption INTx/ISR).
    pub msix_vector: u16,
}

impl Queue {
    fn fresh() -> Self {
        Self {
            size: QUEUE_MAX,
            msix_vector: NO_VECTOR,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Desc {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
    pub next: u16,
}

/// Chaîne de descripteurs tirée d'une file.
#[derive(Clone, Debug)]
pub struct Chain {
    pub head: u16,
    pub descs: Vec<Desc>,
}

impl Chain {
    pub fn readable(&self) -> impl Iterator<Item = &Desc> {
        self.descs.iter().filter(|d| d.flags & DESC_F_WRITE == 0)
    }
    pub fn writable(&self) -> impl Iterator<Item = &Desc> {
        self.descs.iter().filter(|d| d.flags & DESC_F_WRITE != 0)
    }
    pub fn writable_len(&self) -> usize {
        self.writable().map(|d| d.len as usize).sum()
    }
}

/// Accès d'un périphérique aux files et à la mémoire de l'invité pendant un traitement.
pub struct Io<'a> {
    pub mem: &'a GuestMemory,
    queues: &'a mut [Queue],
    driver_ok: bool,
    /// Files dont au moins une chaîne a été rendue pendant ce traitement.
    used_mask: u64,
    config_changed: bool,
    /// Chaînes encore permises pendant ce traitement : un anneau « used » posé sur l'anneau
    /// « avail » se remplirait à mesure qu'on le vide, sans fin et verrou tenu. Un pilote normal
    /// notifie après chaque ajout : rien n'est oublié.
    budget: u32,
}

const CHAINS_PER_PASS: u32 = 16 * QUEUE_MAX as u32;

impl Io<'_> {
    /// Retire la prochaine chaîne disponible de la file `q`.
    pub fn pop(&mut self, q: usize) -> Option<Chain> {
        if !self.driver_ok {
            return None;
        }
        let queue = self.queues.get_mut(q)?;
        if !queue.ready {
            return None;
        }
        let avail_idx = self.mem.read_u16(queue.avail + 2)?;
        let size = queue.size.max(1);
        // Plus d'entrées disponibles que la file n'en contient : index incohérent, la file ne sert
        // plus rien tant que le pilote ne l'a pas remis d'aplomb (ou réinitialisé).
        let waiting = avail_idx.wrapping_sub(queue.last_avail);
        if waiting == 0 || waiting > size {
            return None;
        }
        // Les entrées de l'anneau ne se lisent qu'après l'index (le pilote les écrit avant).
        fence(Ordering::Acquire);
        self.budget = self.budget.checked_sub(1)?;
        let slot = u64::from(queue.last_avail % size);
        let head = self.mem.read_u16(queue.avail + 4 + 2 * slot)?;
        queue.last_avail = queue.last_avail.wrapping_add(1);
        let mut descs = Vec::new();
        let mut idx = head;
        for _ in 0..size {
            let a = queue.desc + u64::from(idx) * 16;
            let (Some(addr), Some(len), Some(flags), Some(next)) = (
                self.mem.read_u64(a),
                self.mem.read_u32(a + 8),
                self.mem.read_u16(a + 12),
                self.mem.read_u16(a + 14),
            ) else {
                break;
            };
            descs.push(Desc {
                addr,
                len,
                flags,
                next,
            });
            if flags & DESC_F_NEXT == 0 {
                break;
            }
            idx = next;
        }
        Some(Chain { head, descs })
    }

    /// Taille de la file `q` choisie par le pilote.
    pub fn queue_size(&self, q: usize) -> usize {
        self.queues.get(q).map_or(1, |x| usize::from(x.size.max(1)))
    }

    /// Rend la chaîne à l'invité : `written` octets écrits dans ses descripteurs inscriptibles.
    pub fn complete(&mut self, q: usize, chain: &Chain, written: u32) {
        let Some(queue) = self.queues.get_mut(q) else {
            return;
        };
        let size = queue.size.max(1);
        let Some(used_idx) = self.mem.read_u16(queue.used + 2) else {
            return;
        };
        let e = queue.used + 4 + 8 * u64::from(used_idx % size);
        self.mem.write_u32(e, u32::from(chain.head));
        self.mem.write_u32(e + 4, written);
        fence(Ordering::Release);
        self.mem.write_u16(queue.used + 2, used_idx.wrapping_add(1));
        self.used_mask |= 1u64 << (q & 63);
    }

    /// Données des descripteurs en lecture, mises bout à bout.
    pub fn read_chain(&self, chain: &Chain) -> Vec<u8> {
        let total: usize = chain.readable().map(|d| d.len as usize).sum();
        let mut out = vec![0u8; total.min(MAX_CHAIN_BYTES)];
        let mut at = 0;
        for d in chain.readable() {
            let n = (d.len as usize).min(out.len() - at);
            if n == 0 {
                break;
            }
            if !self.mem.read(d.addr, &mut out[at..at + n]) {
                out.truncate(at);
                break;
            }
            at += n;
        }
        out
    }

    /// Comme [`Io::read_chain`], mais ne lit jamais plus de `max` octets (requêtes d'un invité
    /// non fiable : les longueurs de descripteurs peuvent mentir).
    pub fn read_chain_max(&self, chain: &Chain, max: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for d in chain.readable() {
            let n = (d.len as usize).min(max - out.len());
            if n == 0 {
                break;
            }
            let at = out.len();
            out.resize(at + n, 0);
            if !self.mem.read(d.addr, &mut out[at..]) {
                out.truncate(at);
                break;
            }
        }
        out
    }

    /// Écrit `data` dans les descripteurs inscriptibles ; renvoie le nombre d'octets écrits.
    pub fn write_chain(&self, chain: &Chain, data: &[u8]) -> usize {
        let mut at = 0;
        for d in chain.writable() {
            if at >= data.len() {
                break;
            }
            let n = (d.len as usize).min(data.len() - at);
            if !self.mem.write(d.addr, &data[at..at + n]) {
                break;
            }
            at += n;
        }
        at
    }

    /// Signale à l'invité un changement de configuration du périphérique.
    pub fn config_changed(&mut self) {
        self.config_changed = true;
    }
}

/// Logique propre à un type de périphérique virtio.
pub trait VirtioBackend: Send {
    /// Fonctions du périphérique (sans `VERSION_1`, ajouté par le transport).
    fn features(&self) -> u64;
    fn num_queues(&self) -> usize;
    /// Lecture de la configuration du périphérique à `off` (`size` = 1, 2, 4 ou 8 octets).
    fn config_read(&self, off: u64, size: usize) -> u64;
    fn config_write(&mut self, _off: u64, _size: usize, _value: u64) {}
    /// L'invité a notifié la file `q`.
    fn notify(&mut self, io: &mut Io, q: usize);
    /// Événement extérieur (poignée) : le périphérique peut avoir du travail à pousser.
    fn poll(&mut self, _io: &mut Io) {}
    /// Réinitialisation demandée par l'invité (état 0).
    fn reset(&mut self) {}
    /// Version de la disposition de l'état propre au périphérique (instantanés à chaud).
    fn state_version(&self) -> u32 {
        1
    }
    /// Sérialise l'état propre au périphérique (hors files et registres du transport).
    fn save_state(&self, _w: &mut SnapWriter) {}
    fn load_state(&mut self, _r: &mut SnapReader) -> SnapResult<()> {
        Ok(())
    }
}

/// Registres communs et files d'un périphérique virtio.
/// Traces des interruptions et de la réinitialisation (`FV_VMM_TRACE_IRQ`), lues une seule fois.
fn trace_irq() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var_os("FV_VMM_TRACE_IRQ").is_some())
}

/// Traces des changements d'état (`FV_VMM_TRACE_VIRTIO`), lues une seule fois.
fn trace_virtio() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var_os("FV_VMM_TRACE_VIRTIO").is_some())
}

pub struct VirtioCore {
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    backend: Box<dyn VirtioBackend>,
    queues: Vec<Queue>,
    device_status: u8,
    feature_sel: u32,
    driver_feature_sel: u32,
    driver_features: u64,
    queue_sel: u16,
    msix_config: u16,
    isr: u8,
    config_generation: u8,
    /// Bit « INTx Disable » de la commande PCI : l'OS coupe l'interruption (arrêt du pilote,
    /// D3) ; la ligne reste basse même si l'ISR est non nul, comme sur un vrai périphérique.
    intx_disabled: bool,
    /// MSI-X (table, PBA, vecteurs) si le périphérique en offre.
    msix: Option<MsiX>,
}

impl VirtioCore {
    pub fn new(
        mem: Arc<GuestMemory>,
        irq: Arc<dyn IrqLine>,
        backend: Box<dyn VirtioBackend>,
    ) -> Self {
        let n = backend.num_queues();
        Self {
            mem,
            irq,
            backend,
            queues: (0..n).map(|_| Queue::fresh()).collect(),
            device_status: 0,
            feature_sel: 0,
            driver_feature_sel: 0,
            driver_features: 0,
            queue_sel: 0,
            msix_config: 0xffff,
            isr: 0,
            config_generation: 0,
            intx_disabled: false,
            msix: None,
        }
    }

    /// Sérialise registres du transport, files (adresses, indices), MSI-X et état du périphérique.
    pub fn save_state(&self, w: &mut SnapWriter) {
        w.u32(self.queues.len() as u32);
        for q in &self.queues {
            w.u16(q.size);
            w.bool(q.ready);
            w.u64(q.desc);
            w.u64(q.avail);
            w.u64(q.used);
            w.u16(q.last_avail);
            w.u16(q.msix_vector);
        }
        w.u8(self.device_status);
        w.u32(self.feature_sel);
        w.u32(self.driver_feature_sel);
        w.u64(self.driver_features);
        w.u16(self.queue_sel);
        w.u16(self.msix_config);
        w.u8(self.isr);
        w.u8(self.config_generation);
        w.bool(self.intx_disabled);
        w.bool(self.msix.is_some());
        if let Some(m) = &self.msix {
            m.save_state(w);
        }
        w.u32(self.backend.state_version());
        self.backend.save_state(w);
    }

    pub fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        let n = r.u32()? as usize;
        if n != self.queues.len() {
            return snap::err(format!(
                "virtio : {n} files dans l'état, {} dans la machine",
                self.queues.len()
            ));
        }
        for q in &mut self.queues {
            q.size = r.u16()?;
            if !q.size.is_power_of_two() || q.size > QUEUE_MAX {
                return snap::err("virtio : taille de file invalide");
            }
            q.ready = r.bool()?;
            q.desc = r.u64()?;
            q.avail = r.u64()?;
            q.used = r.u64()?;
            q.last_avail = r.u16()?;
            q.msix_vector = r.u16()?;
        }
        self.device_status = r.u8()?;
        self.feature_sel = r.u32()?;
        self.driver_feature_sel = r.u32()?;
        self.driver_features = r.u64()?;
        self.queue_sel = r.u16()?;
        self.msix_config = r.u16()?;
        self.isr = r.u8()?;
        self.config_generation = r.u8()?;
        self.intx_disabled = r.bool()?;
        let has_msix = r.bool()?;
        match (&mut self.msix, has_msix) {
            (Some(m), true) => m.load_state(r)?,
            (None, false) => {}
            _ => return snap::err("virtio : présence de MSI-X différente"),
        }
        let v = r.u32()?;
        if v != self.backend.state_version() {
            return snap::err(format!(
                "virtio : état du périphérique en version {v} (attendue {})",
                self.backend.state_version()
            ));
        }
        self.backend.load_state(r)
    }

    /// Ré-affirme la ligne INTx selon l'ISR relu.
    pub fn restore_irq(&self) {
        self.update_line();
    }

    /// Active MSI-X : un vecteur de configuration et un par file (`files + 1` entrées).
    pub fn with_msix(mut self, sink: Arc<dyn MsiSink>) -> Self {
        self.msix = Some(MsiX::new(self.queues.len() + 1, sink));
        self
    }

    /// Recalcule la ligne INTx : haute si l'ISR est non nul et que l'OS n'a pas coupé INTx.
    fn update_line(&self) {
        self.irq.set_level(self.isr != 0 && !self.intx_disabled);
    }

    /// Écriture de la commande PCI par l'invité (bit 10 : INTx Disable).
    pub fn set_intx_disabled(&mut self, disabled: bool) {
        if self.intx_disabled != disabled {
            if trace_irq() {
                eprintln!(
                    "[fv-vmm] virtio : INTx {}",
                    if disabled { "coupé" } else { "rétabli" }
                );
            }
            self.intx_disabled = disabled;
            self.update_line();
        }
    }

    fn device_features(&self) -> u64 {
        F_VERSION_1 | self.backend.features()
    }

    fn reset(&mut self) {
        self.device_status = 0;
        self.driver_features = 0;
        self.feature_sel = 0;
        self.driver_feature_sel = 0;
        self.queue_sel = 0;
        for q in &mut self.queues {
            *q = Queue::fresh();
        }
        self.isr = 0;
        self.msix_config = NO_VECTOR;
        self.irq.set_level(false);
        self.backend.reset();
    }

    fn with_io(&mut self, f: impl FnOnce(&mut dyn VirtioBackend, &mut Io)) {
        let Self {
            mem,
            backend,
            queues,
            device_status,
            ..
        } = self;
        let mut io = Io {
            mem,
            queues,
            driver_ok: *device_status & STATUS_DRIVER_OK != 0,
            used_mask: 0,
            config_changed: false,
            budget: CHAINS_PER_PASS,
        };
        f(backend.as_mut(), &mut io);
        let (used_mask, cfg) = (io.used_mask, io.config_changed);
        let mut intx = false;
        for q in 0..self.queues.len().min(64) {
            if used_mask & (1u64 << q) == 0 {
                continue;
            }
            // MSI-X : un message par file (ou en attente si masqué) ; sinon bit 0 de l'ISR.
            let v = self.queues[q].msix_vector;
            let sent = v != NO_VECTOR
                && self
                    .msix
                    .as_mut()
                    .is_some_and(|m| m.trigger(usize::from(v)));
            if sent {
                if trace_irq() {
                    eprintln!("[fv-vmm] virtio : MSI-X vecteur {v} (file {q})");
                }
            } else {
                self.isr |= 1;
                intx = true;
            }
        }
        if cfg {
            self.config_generation = self.config_generation.wrapping_add(1);
            let v = self.msix_config;
            if trace_irq() {
                eprintln!(
                    "[fv-vmm] virtio : changement de configuration (vecteur {v:#x}, MSI-X {})",
                    self.msix.as_ref().is_some_and(|m| m.is_enabled())
                );
            }
            let sent = v != NO_VECTOR
                && self
                    .msix
                    .as_mut()
                    .is_some_and(|m| m.trigger(usize::from(v)));
            if !sent {
                self.isr |= 2;
                intx = true;
            }
        }
        if intx {
            if trace_irq() {
                eprintln!("[fv-vmm] virtio : IRQ levée (isr {:#x})", self.isr);
            }
            self.update_line();
        }
    }

    /// L'invité a écrit dans le registre de notification de la file `q`.
    pub fn notify_queue(&mut self, q: usize) {
        self.with_io(|b, io| b.notify(io, q));
    }

    /// Réveille le périphérique après un événement extérieur (entrée, redimensionnement…).
    pub fn poll(&mut self) {
        if self.device_status & STATUS_DRIVER_OK != 0 {
            self.with_io(|b, io| b.poll(io));
        }
    }

    /// Lève l'interruption de changement de configuration, sauf avant `DRIVER_OK` (interdit par la norme) : sans pilote,
    /// personne n'acquitte la ligne INTx partagée et l'invité se fige. Le pilote lira la configuration à jour en démarrant.
    pub fn config_changed(&mut self) {
        if self.device_status & STATUS_DRIVER_OK != 0 {
            self.with_io(|_, io| io.config_changed());
        } else {
            self.config_generation = self.config_generation.wrapping_add(1);
        }
    }

    fn queue(&self) -> Option<&Queue> {
        self.queues.get(usize::from(self.queue_sel))
    }

    fn common_read(&mut self, off: u64, size: usize) -> u64 {
        let q = self.queue();
        let dword = |o: u64| -> u32 {
            match o {
                0x00 => self.feature_sel,
                0x04 => {
                    let f = self.device_features();
                    match self.feature_sel {
                        0 => f as u32,
                        1 => (f >> 32) as u32,
                        _ => 0,
                    }
                }
                0x08 => self.driver_feature_sel,
                0x0c => match self.driver_feature_sel {
                    0 => self.driver_features as u32,
                    1 => (self.driver_features >> 32) as u32,
                    _ => 0,
                },
                0x10 => u32::from(self.msix_config) | (self.queues.len() as u32) << 16,
                0x14 => {
                    u32::from(self.device_status)
                        | u32::from(self.config_generation) << 8
                        | u32::from(self.queue_sel) << 16
                }
                0x18 => q.map_or(0, |q| u32::from(q.size) | u32::from(q.msix_vector) << 16),
                0x1c => q.map_or(0, |q| u32::from(q.ready)) | u32::from(self.queue_sel) << 16,
                0x20 => q.map_or(0, |q| q.desc as u32),
                0x24 => q.map_or(0, |q| (q.desc >> 32) as u32),
                0x28 => q.map_or(0, |q| q.avail as u32),
                0x2c => q.map_or(0, |q| (q.avail >> 32) as u32),
                0x30 => q.map_or(0, |q| q.used as u32),
                0x34 => q.map_or(0, |q| (q.used >> 32) as u32),
                _ => 0,
            }
        };
        let base = off & !3;
        let shifted = u64::from(dword(base)) >> (8 * (off & 3));
        match size {
            1 => shifted & 0xff,
            2 => shifted & 0xffff,
            4 => shifted & 0xffff_ffff,
            _ => u64::from(dword(base)) | u64::from(dword(base + 4)) << 32,
        }
    }

    fn common_write(&mut self, off: u64, size: usize, val: u64) {
        let v32 = val as u32;
        let sel = usize::from(self.queue_sel);
        match (off, size) {
            (0x00, _) => self.feature_sel = v32,
            (0x08, _) => self.driver_feature_sel = v32,
            (0x0c, _) => match self.driver_feature_sel {
                0 => self.driver_features = self.driver_features & !0xffff_ffff | u64::from(v32),
                1 => {
                    self.driver_features =
                        self.driver_features & 0xffff_ffff | u64::from(v32) << 32;
                }
                _ => {}
            },
            (0x10, 2 | 4) => {
                if trace_irq() {
                    eprintln!(
                        "[fv-vmm] virtio : vecteur de configuration demandé {:#x}",
                        val as u16
                    );
                }
                self.msix_config = self.valid_vector(val as u16)
            }
            (0x1a, 2) => {
                if trace_irq() {
                    eprintln!(
                        "[fv-vmm] virtio : file {sel} vecteur demandé {:#x}",
                        val as u16
                    );
                }
                let v = self.valid_vector(val as u16);
                if let Some(q) = self.queues.get_mut(sel) {
                    q.msix_vector = v;
                }
            }
            (0x14, 1) => self.write_status(val as u8),
            (0x16, 2) => self.queue_sel = val as u16,
            (0x18, 2) => {
                if let Some(q) = self.queues.get_mut(sel) {
                    let s = val as u16;
                    if !q.ready && s.is_power_of_two() && s <= QUEUE_MAX {
                        q.size = s;
                    }
                }
            }
            (0x1c, 2) => {
                if let Some(q) = self.queues.get_mut(sel) {
                    q.ready = val & 1 != 0;
                    if q.ready {
                        q.last_avail = 0;
                    }
                }
            }
            (0x20..=0x34, 4 | 8) => {
                let Some(q) = self.queues.get_mut(sel) else {
                    return;
                };
                let field = match off & !7 {
                    0x20 => &mut q.desc,
                    0x28 => &mut q.avail,
                    _ => &mut q.used,
                };
                match (off & 7, size) {
                    (0, 8) => *field = val,
                    (0, _) => *field = *field & !0xffff_ffff | u64::from(v32),
                    (4, _) => *field = *field & 0xffff_ffff | u64::from(v32) << 32,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Un vecteur doit exister dans la table MSI-X, sinon `NO_VECTOR` (relu par le pilote).
    fn valid_vector(&self, v: u16) -> u16 {
        match &self.msix {
            Some(m) if usize::from(v) < m.vectors() => v,
            _ => NO_VECTOR,
        }
    }

    /// Contrôle de message MSI-X écrit par l'invité (activation, masque de fonction).
    pub fn set_msix_control(&mut self, control: u16) {
        if let Some(m) = &mut self.msix {
            m.set_control(control & (MSIX_ENABLE | MSIX_FUNCTION_MASK));
        }
    }

    fn write_status(&mut self, v: u8) {
        if v == 0 {
            if trace_irq() {
                eprintln!(
                    "[fv-vmm] virtio : réinitialisation par le pilote (fonctions {:#x})",
                    self.device_features()
                );
            }
            self.reset();
            return;
        }
        let mut s = v;
        if s & STATUS_FEATURES_OK != 0 {
            let ok = self.driver_features & F_VERSION_1 != 0
                && self.driver_features & !self.device_features() == 0;
            if !ok {
                s &= !STATUS_FEATURES_OK;
            }
        }
        if trace_virtio() {
            eprintln!(
                "[fv-vmm] virtio : état {s:#x} (pilote {v:#x}) fonctions {:#x} files {}",
                self.device_features(),
                self.queues.len()
            );
        }
        self.device_status = s;
    }

    fn bar_read(&mut self, off: u64, size: usize) -> u64 {
        match off {
            o if o < COMMON_OFF + COMMON_LEN => self.common_read(o - COMMON_OFF, size),
            o if (ISR_OFF..ISR_OFF + ISR_LEN).contains(&o) => {
                let v = self.isr;
                self.isr = 0;
                if trace_irq() {
                    eprintln!("[fv-vmm] virtio : ISR lu {v:#x}, IRQ abaissée");
                }
                self.irq.set_level(false);
                u64::from(v)
            }
            o if (DEVICE_OFF..DEVICE_OFF + DEVICE_LEN).contains(&o) => {
                self.backend.config_read(o - DEVICE_OFF, size)
            }
            o if (MSIX_TABLE_OFF..MSIX_PBA_OFF).contains(&o) => self
                .msix
                .as_ref()
                .map_or(0, |m| m.table_read(o - MSIX_TABLE_OFF, size)),
            o if (MSIX_PBA_OFF..MSIX_PBA_OFF + 0x1000).contains(&o) => self
                .msix
                .as_ref()
                .map_or(0, |m| m.pba_read(o - MSIX_PBA_OFF, size)),
            _ => 0,
        }
    }

    fn bar_write(&mut self, off: u64, size: usize, value: u64) {
        match off {
            o if o < COMMON_OFF + COMMON_LEN => self.common_write(o - COMMON_OFF, size, value),
            o if (NOTIFY_OFF..NOTIFY_OFF + NOTIFY_LEN).contains(&o) => {
                let q = ((o - NOTIFY_OFF) / NOTIFY_MULT) as usize;
                self.notify_queue(q);
            }
            o if (DEVICE_OFF..DEVICE_OFF + DEVICE_LEN).contains(&o) => {
                self.backend.config_write(o - DEVICE_OFF, size, value);
            }
            o if (MSIX_TABLE_OFF..MSIX_PBA_OFF).contains(&o) => {
                if let Some(m) = &mut self.msix {
                    m.table_write(o - MSIX_TABLE_OFF, size, value);
                }
            }
            _ => {}
        }
    }
}

/// Poignée partagée vers le cœur d'un périphérique.
#[derive(Clone)]
pub struct VirtioHandle(pub Arc<Mutex<VirtioCore>>);

impl VirtioHandle {
    pub fn poll(&self) {
        // Travail asynchrone (entrées VNC, NAT, console) : touche la RAM et les files.
        let _g = snap::gate().enter();
        self.0.lock().unwrap().poll();
    }
    pub fn config_changed(&self) {
        let _g = snap::gate().enter();
        self.0.lock().unwrap().config_changed();
    }
}

fn vendor_cap(bar: usize, cfg_type: u8, offset: u64, len: u64, extra: Option<u32>) -> Vec<u8> {
    let mut v = vec![
        0x09,
        0,
        if extra.is_some() { 20 } else { 16 },
        cfg_type,
        bar as u8,
        0,
        0,
        0,
    ];
    v.extend_from_slice(&(offset as u32).to_le_bytes());
    v.extend_from_slice(&(len as u32).to_le_bytes());
    if let Some(e) = extra {
        v.extend_from_slice(&e.to_le_bytes());
    }
    v
}

/// Capacité « mémoire partagée » (type 8, `virtio_pci_cap64`) : fenêtre `[0, len)` du BAR `bar`.
fn shm_cap(bar: u8, id: u8, len: u64) -> Vec<u8> {
    let mut v = vec![0x09, 0, 24, 8, bar, id, 0, 0];
    v.extend_from_slice(&0u32.to_le_bytes()); // offset (bas)
    v.extend_from_slice(&(len as u32).to_le_bytes()); // longueur (bas)
    v.extend_from_slice(&0u32.to_le_bytes()); // offset (haut)
    v.extend_from_slice(&((len >> 32) as u32).to_le_bytes()); // longueur (haut)
    v
}

/// Avertit de l'adresse d'un BAR mémoire partagée (`None` : mémoire désactivée).
pub type BarHook = Arc<dyn Fn(Option<u64>) + Send + Sync>;

/// Périphérique PCI virtio : espace de configuration + cœur partagé.
pub struct VirtioPci {
    /// Type virtio (nom de la section d'état).
    device_type: u16,
    /// BAR des registres virtio.
    bar: usize,
    /// BAR de mémoire partagée : indice, dernière adresse signalée et rappel.
    shm: Option<(usize, Option<u64>, BarHook)>,
    last_cmd: u16,
    /// Derniers registres de BAR vus (journal de diagnostic des périphériques à mémoire partagée).
    last_bars: [u32; 6],
    /// Décalage de la capacité MSI-X dans l'espace de configuration (0 : sans MSI-X).
    msix_cap: usize,
    cfg: ConfigSpace,
    core: Arc<Mutex<VirtioCore>>,
}

impl VirtioPci {
    /// Autre identifiant de sous-système que celui de QEMU : Windows distingue ainsi deux cartes du même type.
    pub fn set_subsystem(&mut self, id: u16) {
        self.cfg.set_subsystem(id);
    }

    /// BAR mémoire 64 bits supplémentaire (sans contenu : lectures à 0, écritures ignorées).
    pub fn add_unused_bar(&mut self, index: usize, size: u64) {
        self.cfg.add_mem_bar(index, size, true, false);
    }

    /// Région de mémoire partagée (capacité virtio `SHARED_MEMORY_CFG`) dans un BAR 64 bits
    /// préchargeable de `size` octets (puissance de 2). `hook` reçoit l'adresse programmée par
    /// l'invité chaque fois qu'elle change (mappage HVF des blobs, voir `hostmem`).
    pub fn add_shared_memory(&mut self, bar: usize, size: u64, shm_id: u8, hook: BarHook) {
        self.cfg.add_mem_bar(bar, size, true, true);
        self.cfg.add_capability(&shm_cap(bar as u8, shm_id, size));
        self.shm = Some((bar, None, hook));
    }

    /// `device_type` : type virtio (1 réseau, 2 bloc, 16 GPU, 18 entrée) ; `class` : classe PCI.
    pub fn new(device_type: u16, class: u32, core: VirtioCore) -> (Self, VirtioHandle) {
        Self::new_at(BAR, device_type, class, core)
    }

    /// Comme [`Self::new`], registres virtio dans le BAR `bar`. Le firmware (EDK2) numérote les BAR
    /// en comptant chaque BAR 64 bits pour un seul : si un autre BAR 64 bits précède celui des
    /// registres, il ne trouve pas le périphérique.
    pub fn new_at(
        bar: usize,
        device_type: u16,
        class: u32,
        core: VirtioCore,
    ) -> (Self, VirtioHandle) {
        let device_id = 0x1040 + device_type;
        // Sous-système 1af4:1100 comme QEMU : les INF de virtio-win l'exigent (SUBSYS_11001AF4).
        let mut cfg = ConfigSpace::new(VIRTIO_VENDOR, device_id, class, 1, (0x1af4, 0x1100));
        cfg.add_mem_bar(bar, BAR_SIZE, true, true);
        cfg.add_capability(&vendor_cap(bar, 1, COMMON_OFF, COMMON_LEN, None));
        cfg.add_capability(&vendor_cap(
            bar,
            2,
            NOTIFY_OFF,
            NOTIFY_LEN,
            Some(NOTIFY_MULT as u32),
        ));
        cfg.add_capability(&vendor_cap(bar, 3, ISR_OFF, ISR_LEN, None));
        cfg.add_capability(&vendor_cap(bar, 4, DEVICE_OFF, DEVICE_LEN, None));
        let mut msix_cap = 0;
        if let Some(m) = &core.msix {
            msix_cap = cfg.add_capability(&msix_capability(
                m.vectors(),
                bar as u8,
                MSIX_TABLE_OFF as u32,
                MSIX_PBA_OFF as u32,
            ));
            // Octet haut du contrôle de message : activation (bit 7) et masque de fonction (bit 6).
            cfg.add_writable(msix_cap + 3, 0xc0);
        }
        let core = Arc::new(Mutex::new(core));
        (
            Self {
                device_type,
                bar,
                shm: None,
                last_cmd: 0,
                last_bars: [0; 6],
                msix_cap,
                cfg,
                core: core.clone(),
            },
            VirtioHandle(core),
        )
    }
}

impl PciDevice for VirtioPci {
    fn state_name(&self) -> &'static str {
        match self.device_type {
            1 => "virtio-net",
            2 => "virtio-blk",
            3 => "virtio-console",
            16 => "virtio-gpu",
            18 => "virtio-input",
            26 => "virtio-fs",
            _ => "virtio",
        }
    }
    fn save_state(&self, w: &mut SnapWriter) {
        w.u16(self.last_cmd);
        self.core.lock().unwrap().save_state(w);
    }
    fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        if self.shm.is_some() {
            return snap::err("virtio : mémoire partagée (3D) non prise en charge");
        }
        self.last_cmd = r.u16()?;
        self.core.lock().unwrap().load_state(r)
    }
    fn restore_irq(&mut self) {
        self.core.lock().unwrap().restore_irq();
    }
    fn config_written(&mut self) {
        if self.msix_cap != 0 {
            let ctl = u16::from(self.cfg.raw_byte(self.msix_cap + 3)) << 8;
            let mut c = self.core.lock().unwrap();
            let was = c.msix.as_ref().is_some_and(MsiX::is_enabled);
            c.set_msix_control(ctl);
            if trace_irq() && was != c.msix.as_ref().is_some_and(MsiX::is_enabled) {
                eprintln!("[fv-vmm] virtio : MSI-X {:#x}", ctl);
            }
        }
        let cmd = self.cfg.command();
        if self.shm.is_some() {
            // Diagnostic permanent (sobre) : le BAR de mémoire partagée du GPU 3D ne bouge que
            // lors d'un dimensionnement ou d'une réaffectation par Windows.
            let bars: [u32; 6] = std::array::from_fn(|i| self.cfg.read(0x10 + 4 * i, 4));
            if cmd != self.last_cmd || bars != self.last_bars {
                eprintln!(
                    "fv-vmm: pci gpu3d {} : commande {:#06x} -> {cmd:#06x}, BAR {:x?} -> {:x?}",
                    crate::logguard::stamp(),
                    self.last_cmd,
                    self.last_bars,
                    bars
                );
                self.last_bars = bars;
            }
        }
        if cmd != self.last_cmd && trace_irq() {
            eprintln!(
                "[fv-vmm] virtio : commande PCI {:#x} -> {cmd:#x}",
                self.last_cmd
            );
        }
        self.last_cmd = cmd;
        let off = cmd & CMD_INTX_DISABLE != 0;
        self.core.lock().unwrap().set_intx_disabled(off);
        if let Some((bar, last, hook)) = &mut self.shm {
            let now = self.cfg.bar_base(*bar).map(|(b, _)| b);
            if now != *last {
                *last = now;
                hook(now);
            }
        }
    }
    fn config(&self) -> &ConfigSpace {
        &self.cfg
    }
    fn config_mut(&mut self) -> &mut ConfigSpace {
        &mut self.cfg
    }
    fn bar_read(&mut self, bar: usize, offset: u64, size: usize) -> u64 {
        if bar != self.bar {
            return 0;
        }
        self.core.lock().unwrap().bar_read(offset, size)
    }
    fn bar_write(&mut self, bar: usize, offset: u64, size: usize, value: u64) {
        if bar == self.bar {
            self.core.lock().unwrap().bar_write(offset, size, value);
        }
    }
}

#[cfg(test)]
pub mod testutil {
    //! Pilote virtio minimal pour les tests : négocie, configure les files, poste des tampons.

    use super::*;
    use crate::bus::TestIrq;

    pub const RAM: u64 = 0x4000_0000;

    pub struct Rig {
        pub mem: Arc<GuestMemory>,
        pub irq: Arc<TestIrq>,
        pub core: Arc<Mutex<VirtioCore>>,
        /// Prochain indice « disponible » écrit par file.
        pub avail_idx: Vec<u16>,
        pub used_seen: Vec<u16>,
    }

    pub fn q_desc(q: usize) -> u64 {
        RAM + 0x10000 * q as u64
    }
    pub fn q_avail(q: usize) -> u64 {
        q_desc(q) + 0x2000
    }
    pub fn q_used(q: usize) -> u64 {
        q_desc(q) + 0x3000
    }
    /// Zone de données de la file `q`.
    pub fn q_data(q: usize) -> u64 {
        q_desc(q) + 0x4000
    }

    impl Rig {
        pub fn new(backend: Box<dyn VirtioBackend>) -> Self {
            let mem = Arc::new(GuestMemory::new(RAM, 8 * 1024 * 1024).unwrap());
            Self::with_memory(mem, Arc::new(TestIrq::default()), backend)
        }

        pub fn with_memory(
            mem: Arc<GuestMemory>,
            irq: Arc<TestIrq>,
            backend: Box<dyn VirtioBackend>,
        ) -> Self {
            Self::with_memory_msix(mem, irq, backend, None)
        }

        pub fn with_memory_msix(
            mem: Arc<GuestMemory>,
            irq: Arc<TestIrq>,
            backend: Box<dyn VirtioBackend>,
            msi: Option<Arc<dyn MsiSink>>,
        ) -> Self {
            let nq = backend.num_queues();
            let mut c = VirtioCore::new(mem.clone(), irq.clone(), backend);
            if let Some(m) = msi {
                c = c.with_msix(m);
            }
            let core = Arc::new(Mutex::new(c));
            let mut rig = Self {
                mem,
                irq,
                core,
                avail_idx: vec![0; nq],
                used_seen: vec![0; nq],
            };
            // Négociation : ACK | DRIVER, fonctions, FEATURES_OK, files, DRIVER_OK.
            rig.write(0x14, 1, 1);
            rig.write(0x14, 1, 3);
            let f = rig.device_features();
            rig.write(0x08, 4, 0);
            rig.write(0x0c, 4, f & 0xffff_ffff);
            rig.write(0x08, 4, 1);
            rig.write(0x0c, 4, f >> 32);
            rig.write(0x14, 1, 0xb);
            assert_eq!(rig.read(0x14, 1) & 8, 8, "FEATURES_OK accepté");
            for q in 0..nq {
                rig.write(0x16, 2, q as u64);
                rig.write(0x18, 2, 64);
                rig.write(0x20, 8, q_desc(q));
                rig.write(0x28, 8, q_avail(q));
                rig.write(0x30, 8, q_used(q));
                rig.write(0x1c, 2, 1);
            }
            rig.write(0x14, 1, 0xf);
            rig
        }

        pub fn device_features(&mut self) -> u64 {
            self.write(0x00, 4, 0);
            let lo = self.read(0x04, 4);
            self.write(0x00, 4, 1);
            let hi = self.read(0x04, 4);
            hi << 32 | lo
        }

        pub fn read(&self, off: u64, size: usize) -> u64 {
            self.core.lock().unwrap().bar_read(COMMON_OFF + off, size)
        }
        pub fn write(&self, off: u64, size: usize, v: u64) {
            self.core
                .lock()
                .unwrap()
                .bar_write(COMMON_OFF + off, size, v);
        }
        pub fn dev_read(&self, off: u64, size: usize) -> u64 {
            self.core.lock().unwrap().bar_read(DEVICE_OFF + off, size)
        }
        pub fn dev_write(&self, off: u64, size: usize, v: u64) {
            self.core
                .lock()
                .unwrap()
                .bar_write(DEVICE_OFF + off, size, v);
        }
        pub fn isr(&self) -> u64 {
            self.core.lock().unwrap().bar_read(ISR_OFF, 1)
        }

        /// Poste une chaîne de descripteurs `(adresse, longueur, inscriptible)` ; renvoie la tête.
        pub fn post(&mut self, q: usize, bufs: &[(u64, u32, bool)], first_desc: u16) -> u16 {
            for (i, (addr, len, w)) in bufs.iter().enumerate() {
                let d = q_desc(q) + 16 * u64::from(first_desc + i as u16);
                self.mem.write(d, &addr.to_le_bytes());
                self.mem.write_u32(d + 8, *len);
                let mut flags = if *w { DESC_F_WRITE } else { 0 };
                if i + 1 < bufs.len() {
                    flags |= DESC_F_NEXT;
                }
                self.mem.write_u16(d + 12, flags);
                self.mem.write_u16(d + 14, first_desc + i as u16 + 1);
            }
            let slot = u64::from(self.avail_idx[q] % 64);
            self.mem.write_u16(q_avail(q) + 4 + 2 * slot, first_desc);
            self.avail_idx[q] = self.avail_idx[q].wrapping_add(1);
            self.mem.write_u16(q_avail(q) + 2, self.avail_idx[q]);
            first_desc
        }

        pub fn kick(&self, q: usize) {
            self.core
                .lock()
                .unwrap()
                .bar_write(NOTIFY_OFF + NOTIFY_MULT * q as u64, 2, q as u64);
        }

        /// Éléments « utilisés » apparus depuis le dernier appel : `(tête, octets écrits)`.
        pub fn take_used(&mut self, q: usize) -> Vec<(u16, u32)> {
            let idx = self.mem.read_u16(q_used(q) + 2).unwrap();
            let mut out = Vec::new();
            while self.used_seen[q] != idx {
                let e = q_used(q) + 4 + 8 * u64::from(self.used_seen[q] % 64);
                out.push((
                    self.mem.read_u32(e).unwrap() as u16,
                    self.mem.read_u32(e + 4).unwrap(),
                ));
                self.used_seen[q] = self.used_seen[q].wrapping_add(1);
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;

    /// Périphérique d'essai : écho de la file 0 (copie le tampon lisible dans l'inscriptible).
    struct Echo {
        resets: u32,
    }

    impl VirtioBackend for Echo {
        fn features(&self) -> u64 {
            1 << 3
        }
        fn num_queues(&self) -> usize {
            2
        }
        fn config_read(&self, off: u64, size: usize) -> u64 {
            (0x1122_3344_5566_7788u64 >> (8 * off)) & (u64::MAX >> (64 - 8 * size as u32))
        }
        fn notify(&mut self, io: &mut Io, q: usize) {
            while let Some(c) = io.pop(q) {
                let data = io.read_chain(&c);
                let n = io.write_chain(&c, &data);
                io.complete(q, &c, n as u32);
            }
        }
        fn reset(&mut self) {
            self.resets += 1;
        }
    }

    /// Anneaux superposés : chaque chaîne rendue en annonce une nouvelle. Le traitement finit.
    #[test]
    fn anneaux_superposes_sans_boucle_infinie() {
        let mem = GuestMemory::new(0x4000_0000, 0x1_0000).unwrap();
        let mut queues = [Queue {
            size: 8,
            ready: true,
            desc: 0x4000_0000,
            avail: 0x4000_1000,
            used: 0x4000_1000,
            ..Queue::default()
        }];
        mem.write_u16(0x4000_1002, 1);
        let mut io = Io {
            mem: &mem,
            queues: &mut queues,
            driver_ok: true,
            used_mask: 0,
            config_changed: false,
            budget: CHAINS_PER_PASS,
        };
        Echo { resets: 0 }.notify(&mut io, 0);
        assert_eq!(io.budget, 0);
    }

    #[test]
    fn negociation_files_et_echo() {
        let mut r = Rig::new(Box::new(Echo { resets: 0 }));
        assert_eq!(r.device_features(), F_VERSION_1 | 1 << 3);
        assert_eq!(r.read(0x10, 4) >> 16, 2, "nombre de files");
        r.write(0x16, 2, 1);
        assert_eq!(r.read(0x18, 2), 64, "taille choisie par le pilote");
        assert_eq!(r.read(0x1c, 2) & 1, 1);
        r.write(0x16, 2, 5);
        assert_eq!(r.read(0x1c, 2) & 1, 0, "file inexistante");
        // Écho sur la file 1.
        r.mem.write(q_data(1), b"salut");
        r.post(
            1,
            &[(q_data(1), 5, false), (q_data(1) + 0x100, 16, true)],
            0,
        );
        r.kick(1);
        assert_eq!(r.take_used(1), vec![(0, 5)]);
        let mut b = [0u8; 5];
        r.mem.read(q_data(1) + 0x100, &mut b);
        assert_eq!(&b, b"salut");
        assert!(r.irq.level());
        assert_eq!(r.isr(), 1, "ISR : file");
        assert!(!r.irq.level(), "lecture de l'ISR = acquittement");
        assert_eq!(r.isr(), 0);
    }

    #[test]
    fn etat_du_transport_aller_retour_files_et_indices() {
        let mut a = Rig::new(Box::new(Echo { resets: 0 }));
        a.write(0x16, 2, 1);
        // Un échange pour avancer les indices avail/used de la file 1.
        a.mem.write(q_data(1), b"salut");
        a.post(
            1,
            &[(q_data(1), 5, false), (q_data(1) + 0x100, 16, true)],
            0,
        );
        a.kick(1);
        assert_eq!(a.take_used(1), vec![(0, 5)]);
        let mut w = SnapWriter::new();
        a.core.lock().unwrap().save_state(&mut w);
        let bytes = w.into_bytes();
        // Restauration dans un transport neuf, avec la même mémoire invité.
        let mut raw = vec![0u8; 8 << 20];
        a.mem.read(RAM, &mut raw);
        let mut b = Rig::new(Box::new(Echo { resets: 0 }));
        b.mem.write(RAM, &raw);
        b.core
            .lock()
            .unwrap()
            .load_state(&mut SnapReader::new(&bytes))
            .unwrap();
        b.avail_idx = a.avail_idx.clone();
        b.used_seen = a.used_seen.clone();
        assert_eq!(a.read(0x14, 4), b.read(0x14, 4), "statut");
        b.write(0x16, 2, 1);
        assert_eq!(b.read(0x18, 2), 64, "taille de file conservée");
        // La file continue sans rejouer l'échange déjà consommé.
        b.mem.write(q_data(1), b"encore");
        b.post(
            1,
            &[(q_data(1), 6, false), (q_data(1) + 0x100, 16, true)],
            1,
        );
        b.kick(1);
        assert_eq!(b.take_used(1), vec![(1, 6)]);
    }

    #[derive(Default)]
    struct Rec(Mutex<Vec<(u64, u32)>>);
    impl MsiSink for Rec {
        fn send(&self, a: u64, d: u32) {
            self.0.lock().unwrap().push((a, d));
        }
    }

    #[test]
    fn msix_vecteurs_par_file_et_repli_intx() {
        let rec = Arc::new(Rec::default());
        let mem = Arc::new(GuestMemory::new(RAM, 8 * 1024 * 1024).unwrap());
        let mut r = Rig::with_memory_msix(
            mem,
            Arc::new(crate::bus::TestIrq::default()),
            Box::new(Echo { resets: 0 }),
            Some(rec.clone()),
        );
        // Les vecteurs n'existent que si la table les décrit : 2 files + configuration = 3.
        r.write(0x10, 2, 7);
        assert_eq!(r.read(0x10, 2), 0xffff, "vecteur de configuration invalide");
        r.write(0x10, 2, 2);
        assert_eq!(r.read(0x10, 2), 2);
        r.write(0x16, 2, 1);
        assert_eq!(r.read(0x18, 4) >> 16, 0xffff, "pas de vecteur par défaut");
        r.write(0x1a, 2, 1);
        assert_eq!(r.read(0x18, 4) >> 16, 1);
        // Table : vecteur 1 -> (adresse, donnée), démasqué ; MSI-X activé.
        {
            let mut c = r.core.lock().unwrap();
            c.bar_write(MSIX_TABLE_OFF + 16, 8, 0x0801_0040);
            c.bar_write(MSIX_TABLE_OFF + 24, 4, 930);
            c.bar_write(MSIX_TABLE_OFF + 28, 4, 0);
            c.set_msix_control(MSIX_ENABLE);
        }
        r.mem.write(q_data(1), b"salut");
        r.post(
            1,
            &[(q_data(1), 5, false), (q_data(1) + 0x100, 16, true)],
            0,
        );
        r.kick(1);
        assert_eq!(*rec.0.lock().unwrap(), vec![(0x0801_0040, 930)]);
        assert!(!r.irq.level(), "MSI-X : pas de ligne INTx");
        assert_eq!(r.isr(), 0);
        // File sans vecteur : retombe sur l'ISR et la ligne INTx.
        r.write(0x16, 2, 0);
        r.mem.write(q_data(0), b"x");
        r.post(0, &[(q_data(0), 1, false), (q_data(0) + 0x100, 4, true)], 0);
        r.kick(0);
        assert!(r.irq.level());
        assert_eq!(r.isr(), 1);
        // Changement de configuration : vecteur 2, encore masqué dans la table : en attente (PBA).
        r.core.lock().unwrap().config_changed();
        assert_eq!(rec.0.lock().unwrap().len(), 1);
        assert_eq!(r.core.lock().unwrap().bar_read(MSIX_PBA_OFF, 8), 1 << 2);
    }

    #[test]
    fn intx_coupe_par_la_commande_pci() {
        let mut r = Rig::new(Box::new(Echo { resets: 0 }));
        r.mem.write(q_data(1), b"a");
        r.post(1, &[(q_data(1), 1, false), (q_data(1) + 0x100, 4, true)], 0);
        r.kick(1);
        assert!(r.irq.level());
        r.core.lock().unwrap().set_intx_disabled(true);
        assert!(!r.irq.level(), "INTx Disable abaisse la ligne");
        r.core.lock().unwrap().set_intx_disabled(false);
        assert!(r.irq.level(), "rétablie si l'ISR est toujours non nul");
        assert_eq!(r.isr(), 1);
        assert!(!r.irq.level());
    }

    #[test]
    fn configuration_du_peripherique_et_champs_etroits() {
        let r = Rig::new(Box::new(Echo { resets: 0 }));
        assert_eq!(r.dev_read(0, 8), 0x1122_3344_5566_7788);
        assert_eq!(r.dev_read(1, 1), 0x77);
        assert_eq!(r.dev_read(4, 4), 0x1122_3344);
        // Écriture d'adresses en deux moitiés de 32 bits.
        r.write(0x16, 2, 0);
        r.write(0x20, 4, 0x1234_0000);
        r.write(0x24, 4, 0x1);
        assert_eq!(r.read(0x20, 4), 0x1234_0000);
        assert_eq!(r.read(0x24, 4), 1);
    }

    #[test]
    fn fonctions_inconnues_refusees_et_reinitialisation() {
        let mut r = Rig::new(Box::new(Echo { resets: 0 }));
        r.write(0x14, 1, 0); // reset
        assert_eq!(r.read(0x14, 1), 0);
        r.write(0x14, 1, 3);
        r.write(0x08, 4, 0);
        r.write(0x0c, 4, 1 << 7); // fonction que le périphérique n'offre pas
        r.write(0x08, 4, 1);
        r.write(0x0c, 4, 1); // VERSION_1
        r.write(0x14, 1, 0xb);
        assert_eq!(r.read(0x14, 1) & 8, 0, "FEATURES_OK refusé");
        // Sans DRIVER_OK, aucune chaîne n'est traitée.
        r.write(0x16, 2, 0);
        r.post(0, &[(q_data(0), 4, false)], 0);
        r.kick(0);
        assert!(r.take_used(0).is_empty());
    }

    #[test]
    fn changement_de_configuration_leve_isr_bit_1() {
        let r = Rig::new(Box::new(Echo { resets: 0 }));
        let generation = || r.read(0x14, 4) >> 8 & 0xff;
        let gen0 = generation();
        r.core.lock().unwrap().config_changed();
        assert!(r.irq.level());
        assert_eq!(r.isr(), 2);
        assert_eq!(generation(), gen0 + 1, "génération de config");
        r.write(0x14, 1, 0);
        r.core.lock().unwrap().config_changed();
        assert!(!r.irq.level(), "pas d'interruption sans pilote");
        assert_eq!(r.isr(), 0);
        assert_eq!(generation(), gen0 + 2);
    }
}
