//! Disque virtio-blk sur PCI, transport « moderne » (virtio 1.x, BAR4 64 bits), anneaux « split ».
//!
//! Les requêtes sont traitées de façon synchrone dans le thread du vCPU qui a écrit dans le
//! registre de notification (suffisant pour le démarrage d'EDK2 ; un thread d'E/S dédié viendra
//! avec les performances, jalon 10c). Sans MSI-X : interruption INTx niveau, effacée par la
//! lecture du registre ISR.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::Arc;

use crate::bus::IrqLine;
use crate::mem::GuestMemory;
use crate::pci::{ConfigSpace, PciDevice};

pub const SECTOR: u64 = 512;
const VIRTIO_VENDOR: u16 = 0x1af4;
/// Identifiant PCI moderne : 0x1040 + type de périphérique (2 = bloc).
const DEVICE_ID: u16 = 0x1042;
const BAR: usize = 4;
const BAR_SIZE: u64 = 0x4000;

const COMMON_OFF: u64 = 0x0000;
const COMMON_LEN: u64 = 0x38;
const NOTIFY_OFF: u64 = 0x1000;
const NOTIFY_LEN: u64 = 0x1000;
const ISR_OFF: u64 = 0x2000;
const ISR_LEN: u64 = 0x1000;
const DEVICE_OFF: u64 = 0x3000;
const DEVICE_LEN: u64 = 0x1000;

const F_VERSION_1: u64 = 1 << 32;
const F_RO: u64 = 1 << 5;
const F_BLK_SIZE: u64 = 1 << 6;
const F_FLUSH: u64 = 1 << 9;

const STATUS_FEATURES_OK: u8 = 8;

const QUEUE_MAX: u16 = 256;

const T_IN: u32 = 0;
const T_OUT: u32 = 1;
const T_FLUSH: u32 = 4;
const T_GET_ID: u32 = 8;
const S_OK: u8 = 0;
const S_IOERR: u8 = 1;
const S_UNSUPP: u8 = 2;

const DESC_F_NEXT: u16 = 1;
const DESC_F_WRITE: u16 = 2;

#[derive(Default)]
struct Queue {
    size: u16,
    ready: bool,
    desc: u64,
    avail: u64,
    used: u64,
    last_avail: u16,
}

#[derive(Clone, Copy)]
struct Desc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

pub struct VirtioBlk {
    cfg: ConfigSpace,
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    disk: File,
    capacity: u64,
    readonly: bool,
    device_status: u8,
    feature_sel: u32,
    driver_feature_sel: u32,
    driver_features: u64,
    queue_sel: u16,
    msix_config: u16,
    queue: Queue,
    isr: u8,
    config_generation: u8,
}

/// Taille maximale d'un tampon de transfert.
const CHUNK: usize = 1 << 20;

fn vendor_cap(cfg_type: u8, offset: u64, len: u64, extra: Option<u32>) -> Vec<u8> {
    let mut v = vec![
        0x09,
        0,
        if extra.is_some() { 20 } else { 16 },
        cfg_type,
        BAR as u8,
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

impl VirtioBlk {
    pub fn new(
        disk: File,
        readonly: bool,
        mem: Arc<GuestMemory>,
        irq: Arc<dyn IrqLine>,
    ) -> std::io::Result<Self> {
        let len = disk.metadata()?.len();
        let mut cfg = ConfigSpace::new(
            VIRTIO_VENDOR,
            DEVICE_ID,
            0x01_0000, // stockage de masse, SCSI/autre
            1,
            (0x1af4, DEVICE_ID),
        );
        cfg.add_mem_bar(BAR, BAR_SIZE, true, true);
        cfg.add_capability(&vendor_cap(1, COMMON_OFF, COMMON_LEN, None));
        cfg.add_capability(&vendor_cap(2, NOTIFY_OFF, NOTIFY_LEN, Some(4)));
        cfg.add_capability(&vendor_cap(3, ISR_OFF, ISR_LEN, None));
        cfg.add_capability(&vendor_cap(4, DEVICE_OFF, DEVICE_LEN, None));
        Ok(Self {
            cfg,
            mem,
            irq,
            disk,
            capacity: len / SECTOR,
            readonly,
            device_status: 0,
            feature_sel: 0,
            driver_feature_sel: 0,
            driver_features: 0,
            queue_sel: 0,
            msix_config: 0xffff,
            queue: Queue {
                size: QUEUE_MAX,
                ..Queue::default()
            },
            isr: 0,
            config_generation: 0,
        })
    }

    /// Capacité en secteurs de 512 octets.
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    fn device_features(&self) -> u64 {
        let mut f = F_VERSION_1 | F_BLK_SIZE | F_FLUSH;
        if self.readonly {
            f |= F_RO;
        }
        f
    }

    fn reset(&mut self) {
        self.device_status = 0;
        self.driver_features = 0;
        self.feature_sel = 0;
        self.driver_feature_sel = 0;
        self.queue = Queue {
            size: QUEUE_MAX,
            ..Queue::default()
        };
        self.isr = 0;
        self.irq.set_level(false);
    }

    /// Configuration du périphérique : capacité, taille de bloc.
    fn device_config(&self) -> [u8; 64] {
        let mut c = [0u8; 64];
        c[0..8].copy_from_slice(&self.capacity.to_le_bytes());
        c[8..12].copy_from_slice(&0u32.to_le_bytes()); // size_max (non annoncé)
        c[12..16].copy_from_slice(&126u32.to_le_bytes()); // seg_max
        c[20..24].copy_from_slice(&512u32.to_le_bytes()); // blk_size
        c
    }

    fn common_read(&mut self, off: u64, size: usize) -> u64 {
        let q = &self.queue;
        let dword = |o: u64| -> u32 {
            match o {
                0x00 => self.feature_sel,
                0x04 => {
                    let f = self.device_features();
                    if self.feature_sel == 0 {
                        f as u32
                    } else if self.feature_sel == 1 {
                        (f >> 32) as u32
                    } else {
                        0
                    }
                }
                0x08 => self.driver_feature_sel,
                0x0c => {
                    if self.driver_feature_sel == 0 {
                        self.driver_features as u32
                    } else if self.driver_feature_sel == 1 {
                        (self.driver_features >> 32) as u32
                    } else {
                        0
                    }
                }
                0x10 => u32::from(self.msix_config) | 1 << 16, // msix_config | num_queues = 1
                0x14 => {
                    u32::from(self.device_status)
                        | u32::from(self.config_generation) << 8
                        | u32::from(self.queue_sel) << 16
                }
                0x18 => {
                    if self.queue_sel == 0 {
                        u32::from(q.size) | 0xffff << 16 // queue_msix_vector = NO_VECTOR
                    } else {
                        0xffff << 16
                    }
                }
                0x1c => {
                    if self.queue_sel == 0 {
                        u32::from(q.ready) // queue_enable ; queue_notify_off = 0
                    } else {
                        0
                    }
                }
                0x20 => q.desc as u32,
                0x24 => (q.desc >> 32) as u32,
                0x28 => q.avail as u32,
                0x2c => (q.avail >> 32) as u32,
                0x30 => q.used as u32,
                0x34 => (q.used >> 32) as u32,
                _ => 0,
            }
        };
        let base = off & !3;
        let v = u64::from(dword(base));
        let shifted = v >> (8 * (off & 3));
        match size {
            1 => shifted & 0xff,
            2 => shifted & 0xffff,
            4 => shifted & 0xffff_ffff,
            _ => u64::from(dword(base)) | u64::from(dword(base + 4)) << 32,
        }
    }

    fn common_write(&mut self, off: u64, size: usize, val: u64) {
        let v32 = val as u32;
        match (off, size) {
            (0x00, _) => self.feature_sel = v32,
            (0x08, _) => self.driver_feature_sel = v32,
            (0x0c, _) => match self.driver_feature_sel {
                0 => {
                    self.driver_features = self.driver_features & !0xffff_ffff | u64::from(v32);
                }
                1 => {
                    self.driver_features =
                        self.driver_features & 0xffff_ffff | u64::from(v32) << 32;
                }
                _ => {}
            },
            (0x10, 2 | 4) => self.msix_config = val as u16,
            (0x14, 1) => self.write_status(val as u8),
            (0x16, 2) => self.queue_sel = val as u16,
            (0x18, 2) => {
                if self.queue_sel == 0 && !self.queue.ready {
                    let s = val as u16;
                    if s.is_power_of_two() && s <= QUEUE_MAX {
                        self.queue.size = s;
                    }
                }
            }
            (0x1c, 2) => {
                if self.queue_sel == 0 {
                    self.queue.ready = val & 1 != 0;
                    if self.queue.ready {
                        self.queue.last_avail = 0;
                    }
                }
            }
            (0x20, 8) => self.queue.desc = val,
            (0x20, 4) => self.queue.desc = self.queue.desc & !0xffff_ffff | u64::from(v32),
            (0x24, 4) => self.queue.desc = self.queue.desc & 0xffff_ffff | u64::from(v32) << 32,
            (0x28, 8) => self.queue.avail = val,
            (0x28, 4) => self.queue.avail = self.queue.avail & !0xffff_ffff | u64::from(v32),
            (0x2c, 4) => self.queue.avail = self.queue.avail & 0xffff_ffff | u64::from(v32) << 32,
            (0x30, 8) => self.queue.used = val,
            (0x30, 4) => self.queue.used = self.queue.used & !0xffff_ffff | u64::from(v32),
            (0x34, 4) => self.queue.used = self.queue.used & 0xffff_ffff | u64::from(v32) << 32,
            _ => {}
        }
    }

    fn write_status(&mut self, v: u8) {
        if v == 0 {
            self.reset();
            return;
        }
        let mut s = v;
        if s & STATUS_FEATURES_OK != 0 {
            let ok = self.driver_features & F_VERSION_1 != 0
                && self.driver_features & !self.device_features() == 0;
            if !ok {
                s &= !STATUS_FEATURES_OK;
                // Le pilote relit l'état et constate le refus (FEATURES_OK effacé).
            }
        }
        if std::env::var_os("FV_VMM_TRACE_VIRTIO").is_some() {
            eprintln!("[fv-vmm] virtio-blk : état {s:#x} (pilote {v:#x})");
        }
        self.device_status = s;
    }

    fn read_desc(&self, idx: u16) -> Option<Desc> {
        let a = self.queue.desc + u64::from(idx) * 16;
        Some(Desc {
            addr: self.mem.read_u64(a)?,
            len: self.mem.read_u32(a + 8)?,
            flags: self.mem.read_u16(a + 12)?,
            next: self.mem.read_u16(a + 14)?,
        })
    }

    /// Traite toutes les requêtes en attente dans l'anneau disponible.
    pub fn process_queue(&mut self) {
        if !self.queue.ready || self.device_status & 4 == 0 {
            return;
        }
        let Some(avail_idx) = self.mem.read_u16(self.queue.avail + 2) else {
            return;
        };
        let size = self.queue.size;
        // Index incohérent (plus d'entrées que la file) : comme les autres périphériques virtio.
        if avail_idx.wrapping_sub(self.queue.last_avail) > size {
            return;
        }
        let mut notified = false;
        while self.queue.last_avail != avail_idx {
            let slot = u64::from(self.queue.last_avail % size);
            let Some(head) = self.mem.read_u16(self.queue.avail + 4 + 2 * slot) else {
                break;
            };
            let written = self.handle_request(head);
            let Some(used_idx) = self.mem.read_u16(self.queue.used + 2) else {
                break;
            };
            let e = self.queue.used + 4 + 8 * u64::from(used_idx % size);
            self.mem.write_u32(e, u32::from(head));
            self.mem.write_u32(e + 4, written);
            self.mem
                .write_u16(self.queue.used + 2, used_idx.wrapping_add(1));
            self.queue.last_avail = self.queue.last_avail.wrapping_add(1);
            notified = true;
        }
        if notified {
            self.isr |= 1;
            self.irq.set_level(true);
        }
    }

    /// Exécute une requête ; renvoie le nombre d'octets écrits dans la mémoire de l'invité.
    fn handle_request(&mut self, head: u16) -> u32 {
        let mut chain = Vec::new();
        let mut idx = head;
        for _ in 0..self.queue.size {
            let Some(d) = self.read_desc(idx) else { break };
            chain.push(d);
            if d.flags & DESC_F_NEXT == 0 {
                break;
            }
            idx = d.next;
        }
        if chain.len() < 2 {
            return 0;
        }
        let status_desc = chain[chain.len() - 1];
        let header = chain[0];
        let (mut kind, mut sector) = (u32::MAX, 0u64);
        if header.len >= 16 && header.flags & DESC_F_WRITE == 0 {
            kind = self.mem.read_u32(header.addr).unwrap_or(u32::MAX);
            sector = self.mem.read_u64(header.addr + 8).unwrap_or(0);
        }
        let data = &chain[1..chain.len() - 1];
        let (status, written) = self.execute(kind, sector, data);
        let mut total = written;
        if status_desc.flags & DESC_F_WRITE != 0 && status_desc.len >= 1 {
            self.mem.write(status_desc.addr, &[status]);
            total = total.saturating_add(1);
        }
        total
    }

    fn execute(&mut self, kind: u32, sector: u64, data: &[Desc]) -> (u8, u32) {
        let mut offset = match sector.checked_mul(SECTOR) {
            Some(o) => o,
            None => return (S_IOERR, 0),
        };
        let total: u64 = data.iter().map(|d| u64::from(d.len)).sum();
        match kind {
            T_IN | T_OUT => {
                if offset.saturating_add(total) > self.capacity * SECTOR
                    || (kind == T_OUT && self.readonly)
                {
                    return (S_IOERR, 0);
                }
                let mut written = 0u32;
                // Par blocs : la longueur d'un descripteur vient de l'invité (jusqu'à 4 Gio).
                let mut buf = Vec::new();
                for d in data {
                    if (d.flags & DESC_F_WRITE != 0) != (kind == T_IN) {
                        return (S_IOERR, written);
                    }
                    let mut at = 0u64;
                    while at < u64::from(d.len) {
                        let n = (u64::from(d.len) - at).min(CHUNK as u64) as usize;
                        buf.resize(n, 0);
                        let addr = d.addr.wrapping_add(at);
                        let ok = if kind == T_IN {
                            self.disk.read_exact_at(&mut buf, offset).is_ok()
                                && self.mem.write(addr, &buf)
                        } else {
                            self.mem.read(addr, &mut buf)
                                && self.disk.write_all_at(&buf, offset).is_ok()
                        };
                        if !ok {
                            return (S_IOERR, written);
                        }
                        if kind == T_IN {
                            written = written.saturating_add(n as u32);
                        }
                        offset += n as u64;
                        at += n as u64;
                    }
                }
                (S_OK, written)
            }
            T_FLUSH => {
                if self.disk.sync_data().is_ok() {
                    (S_OK, 0)
                } else {
                    (S_IOERR, 0)
                }
            }
            T_GET_ID => {
                let mut id = [0u8; 20];
                id[..10].copy_from_slice(b"fv-vmm-blk");
                match data.first() {
                    Some(d) if d.flags & DESC_F_WRITE != 0 && d.len >= 20 => {
                        self.mem.write(d.addr, &id);
                        (S_OK, 20)
                    }
                    _ => (S_IOERR, 0),
                }
            }
            _ => (S_UNSUPP, 0),
        }
    }
}

impl PciDevice for VirtioBlk {
    fn config(&self) -> &ConfigSpace {
        &self.cfg
    }

    fn config_mut(&mut self) -> &mut ConfigSpace {
        &mut self.cfg
    }

    fn bar_read(&mut self, bar: usize, offset: u64, size: usize) -> u64 {
        if bar != BAR {
            return 0;
        }
        match offset {
            o if o < COMMON_OFF + COMMON_LEN => self.common_read(o - COMMON_OFF, size),
            o if (ISR_OFF..ISR_OFF + ISR_LEN).contains(&o) => {
                // Lecture = acquittement : l'interruption retombe.
                let v = self.isr;
                self.isr = 0;
                self.irq.set_level(false);
                u64::from(v)
            }
            o if (DEVICE_OFF..DEVICE_OFF + DEVICE_LEN).contains(&o) => {
                let c = self.device_config();
                let i = (o - DEVICE_OFF) as usize;
                let mut b = [0u8; 8];
                for (k, slot) in b.iter_mut().enumerate().take(size.min(8)) {
                    *slot = c.get(i + k).copied().unwrap_or(0);
                }
                u64::from_le_bytes(b)
            }
            _ => 0,
        }
    }

    fn bar_write(&mut self, bar: usize, offset: u64, size: usize, value: u64) {
        if bar != BAR {
            return;
        }
        match offset {
            o if o < COMMON_OFF + COMMON_LEN => self.common_write(o - COMMON_OFF, size, value),
            o if (NOTIFY_OFF..NOTIFY_OFF + NOTIFY_LEN).contains(&o) => self.process_queue(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::TestIrq;
    use std::io::Write;

    const RAM: u64 = 0x4000_0000;
    const DESC: u64 = RAM;
    const AVAIL: u64 = RAM + 0x1000;
    const USED: u64 = RAM + 0x2000;
    const BUF: u64 = RAM + 0x4000;

    struct Fixture {
        dev: VirtioBlk,
        mem: Arc<GuestMemory>,
        irq: Arc<TestIrq>,
        _dir: tempfile::TempDir,
        path: std::path::PathBuf,
    }

    fn setup(readonly: bool) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disk.img");
        let mut f = std::fs::File::create(&path).unwrap();
        let mut sectors = Vec::new();
        for s in 0..8u8 {
            sectors.extend(std::iter::repeat_n(0x10 + s, 512));
        }
        f.write_all(&sectors).unwrap();
        drop(f);
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(!readonly)
            .open(&path)
            .unwrap();
        let mem = Arc::new(GuestMemory::new(RAM, 1 << 20).unwrap());
        let irq = Arc::new(TestIrq::default());
        let dev = VirtioBlk::new(file, readonly, mem.clone(), irq.clone()).unwrap();
        Fixture {
            dev,
            mem,
            irq,
            _dir: dir,
            path,
        }
    }

    fn write_common(d: &mut VirtioBlk, off: u64, size: usize, v: u64) {
        d.bar_write(BAR, COMMON_OFF + off, size, v);
    }

    /// Négociation complète comme EDK2 : reset, ACK, DRIVER, fonctionnalités, FEATURES_OK, file, DRIVER_OK.
    fn init(d: &mut VirtioBlk) {
        write_common(d, 0x14, 1, 0);
        write_common(d, 0x14, 1, 1);
        write_common(d, 0x14, 1, 3);
        write_common(d, 0x08, 4, 1);
        write_common(d, 0x0c, 4, 1); // VERSION_1 (bit 32)
        write_common(d, 0x14, 1, 0xb);
        assert_eq!(
            d.bar_read(BAR, COMMON_OFF + 0x14, 1) & 8,
            8,
            "FEATURES_OK accepté"
        );
        write_common(d, 0x16, 2, 0);
        write_common(d, 0x18, 2, 8);
        write_common(d, 0x20, 8, DESC);
        write_common(d, 0x28, 8, AVAIL);
        write_common(d, 0x30, 8, USED);
        write_common(d, 0x1c, 2, 1);
        write_common(d, 0x14, 1, 0xf);
    }

    /// Place une requête (en-tête, données optionnelles, état) dans les anneaux.
    fn submit(f: &Fixture, slot: u16, kind: u32, sector: u64, data_len: u32, data_flags: u16) {
        let hdr = BUF + u64::from(slot) * 0x1000;
        let data = hdr + 0x100;
        let status = hdr + 0x80;
        f.mem.write_u32(hdr, kind);
        f.mem.write(hdr + 8, &sector.to_le_bytes());
        f.mem.write(status, &[0xaa]);
        let d = DESC + u64::from(slot) * 3 * 16;
        let desc = |i: u64, addr: u64, len: u32, flags: u16, next: u16| {
            let a = d + i * 16;
            f.mem.write(a, &addr.to_le_bytes());
            f.mem.write_u32(a + 8, len);
            f.mem.write_u16(a + 12, flags);
            f.mem.write_u16(a + 14, next);
        };
        let base = u16::try_from(u64::from(slot) * 3).unwrap();
        if data_len > 0 {
            desc(0, hdr, 16, DESC_F_NEXT, base + 1);
            desc(1, data, data_len, data_flags | DESC_F_NEXT, base + 2);
            desc(2, status, 1, DESC_F_WRITE, 0);
        } else {
            desc(0, hdr, 16, DESC_F_NEXT, base + 1);
            desc(1, status, 1, DESC_F_WRITE, 0);
        }
        f.mem.write_u16(AVAIL + 4 + 2 * u64::from(slot), base);
        f.mem.write_u16(AVAIL + 2, slot + 1);
    }

    fn notify(f: &mut Fixture) {
        f.dev.bar_write(BAR, NOTIFY_OFF, 2, 0);
    }

    fn status_of(f: &Fixture, slot: u16) -> u8 {
        let mut b = [0u8];
        f.mem.read(BUF + u64::from(slot) * 0x1000 + 0x80, &mut b);
        b[0]
    }

    #[test]
    fn identite_capacites_et_configuration() {
        let mut f = setup(false);
        let c = f.dev.config();
        assert_eq!(c.read(0, 4), 0x1042_1af4);
        assert_eq!(c.read(8, 4) & 0xff, 1, "révision 1 : non transitoire");
        // Quatre capacités vendeur dans l'ordre commun, notification, ISR, périphérique.
        let mut at = c.read(0x34, 1) as usize;
        let mut types = Vec::new();
        while at != 0 {
            assert_eq!(c.read(at, 1), 9);
            types.push(c.read(at + 3, 1));
            at = c.read(at + 1, 1) as usize;
        }
        assert_eq!(types, [1, 2, 3, 4]);
        // Configuration du périphérique : 8 secteurs de 512 octets.
        assert_eq!(f.dev.capacity(), 8);
        assert_eq!(f.dev.bar_read(BAR, DEVICE_OFF, 8), 8);
        assert_eq!(f.dev.bar_read(BAR, DEVICE_OFF + 0x14, 4), 512);
        // Caractéristiques : VERSION_1 en moitié haute.
        f.dev.bar_write(BAR, COMMON_OFF, 4, 1);
        assert_eq!(f.dev.bar_read(BAR, COMMON_OFF + 4, 4) & 1, 1);
        assert_eq!(f.dev.bar_read(BAR, COMMON_OFF + 0x12, 2), 1, "une file");
    }

    #[test]
    fn fonctionnalites_incompatibles_refusees() {
        let mut f = setup(false);
        write_common(&mut f.dev, 0x14, 1, 3);
        write_common(&mut f.dev, 0x08, 4, 0);
        write_common(&mut f.dev, 0x0c, 4, 1 << 30); // bit inconnu, sans VERSION_1
        write_common(&mut f.dev, 0x14, 1, 0xb);
        assert_eq!(f.dev.bar_read(BAR, COMMON_OFF + 0x14, 1) & 8, 0);
    }

    #[test]
    fn lecture_de_secteurs() {
        let mut f = setup(false);
        init(&mut f.dev);
        // Lecture de 2 secteurs à partir du secteur 3.
        submit(&f, 0, T_IN, 3, 1024, DESC_F_WRITE);
        notify(&mut f);
        assert_eq!(status_of(&f, 0), S_OK);
        let mut b = [0u8; 1024];
        f.mem.read(BUF + 0x100, &mut b);
        assert!(b[..512].iter().all(|x| *x == 0x13));
        assert!(b[512..].iter().all(|x| *x == 0x14));
        // Anneau utilisé : 1 élément, identifiant 0, longueur 1024 + 1.
        assert_eq!(f.mem.read_u16(USED + 2), Some(1));
        assert_eq!(f.mem.read_u32(USED + 4), Some(0));
        assert_eq!(f.mem.read_u32(USED + 8), Some(1025));
        // Interruption INTx montée puis acquittée par la lecture de l'ISR.
        assert!(f.irq.level());
        assert_eq!(f.dev.bar_read(BAR, ISR_OFF, 1), 1);
        assert!(!f.irq.level());
        assert_eq!(f.dev.bar_read(BAR, ISR_OFF, 1), 0);
    }

    #[test]
    fn descripteur_de_plusieurs_blocs_de_transfert() {
        // 1,5 Mio en un seul descripteur, écrit puis relu.
        const LEN: u32 = 3 << 19;
        let mut f = setup(false);
        // Disque de 2 Mio et mémoire invité de 8 Mio.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&f.path)
            .unwrap();
        file.set_len(2 << 20).unwrap();
        f.mem = Arc::new(GuestMemory::new(RAM, 8 << 20).unwrap());
        f.dev = VirtioBlk::new(file, false, f.mem.clone(), f.irq.clone()).unwrap();
        init(&mut f.dev);
        let data: Vec<u8> = (0..LEN).map(|i| (i / 4096) as u8).collect();
        f.mem.write(BUF + 0x100, &data);
        submit(&f, 0, T_OUT, 0, LEN, 0);
        notify(&mut f);
        assert_eq!(status_of(&f, 0), S_OK);
        f.mem.write(BUF + 0x100, &vec![0; LEN as usize]);
        submit(&f, 1, T_IN, 0, LEN, DESC_F_WRITE);
        notify(&mut f);
        assert_eq!(status_of(&f, 1), S_OK);
        let mut back = vec![0; LEN as usize];
        // Le tampon de la seconde requête commence un emplacement plus loin.
        f.mem.read(BUF + 0x1100, &mut back);
        assert_eq!(back, data);
    }

    #[test]
    fn ecriture_et_vidage() {
        let mut f = setup(false);
        init(&mut f.dev);
        f.mem.write(BUF + 0x100, &[0x77; 512]);
        submit(&f, 0, T_OUT, 1, 512, 0);
        notify(&mut f);
        assert_eq!(status_of(&f, 0), S_OK);
        let disk = std::fs::read(&f.path).unwrap();
        assert!(disk[512..1024].iter().all(|x| *x == 0x77));
        assert!(disk[1024..1536].iter().all(|x| *x == 0x12));
        submit(&f, 1, T_FLUSH, 0, 0, 0);
        notify(&mut f);
        assert_eq!(status_of(&f, 1), S_OK);
    }

    #[test]
    fn erreurs_hors_limites_lecture_seule_et_inconnu() {
        let mut f = setup(false);
        init(&mut f.dev);
        submit(&f, 0, T_IN, 8, 512, DESC_F_WRITE); // juste après la fin
        notify(&mut f);
        assert_eq!(status_of(&f, 0), S_IOERR);
        submit(&f, 1, 99, 0, 0, 0);
        notify(&mut f);
        assert_eq!(status_of(&f, 1), S_UNSUPP);
        let mut ro = setup(true);
        init(&mut ro.dev);
        submit(&ro, 0, T_OUT, 0, 512, 0);
        notify(&mut ro);
        assert_eq!(status_of(&ro, 0), S_IOERR);
        assert_eq!(
            ro.dev.bar_read(BAR, COMMON_OFF + 4, 4) & 0x20,
            0x20,
            "RO annoncé"
        );
    }

    #[test]
    fn get_id_et_reinitialisation() {
        let mut f = setup(false);
        init(&mut f.dev);
        submit(&f, 0, T_GET_ID, 0, 20, DESC_F_WRITE);
        notify(&mut f);
        let mut id = [0u8; 10];
        f.mem.read(BUF + 0x100, &mut id);
        assert_eq!(&id, b"fv-vmm-blk");
        write_common(&mut f.dev, 0x14, 1, 0);
        assert_eq!(f.dev.bar_read(BAR, COMMON_OFF + 0x14, 1), 0);
        assert_eq!(
            f.dev.bar_read(BAR, COMMON_OFF + 0x1c, 2),
            0,
            "file désactivée"
        );
        assert!(!f.irq.level());
    }

    #[test]
    fn notification_avant_driver_ok_ignoree() {
        let mut f = setup(false);
        submit(&f, 0, T_IN, 0, 512, DESC_F_WRITE);
        notify(&mut f);
        assert_eq!(status_of(&f, 0), 0xaa, "rien n'est traité");
    }
}
