//! Contrôleur NVMe (spécification 1.3) sur PCI : un espace de noms, files d'administration et
//! d'E/S, Identify, Read/Write/Flush, MSI-X ou INTx, E/S dans un thread dédié.
//!
//! Pourquoi NVMe : EDK2 (`NvmExpressDxe`) et Windows (`stornvme`, présent dans l'installation)
//! le gèrent sans pilote supplémentaire, contrairement à virtio. L'espace de noms peut avoir des
//! blocs de 512 octets (disque) ou de 2048 octets en lecture seule (image ISO : c'est la taille
//! de secteur d'un CD, nécessaire pour que le pilote UDF de Windows monte le volume).
//!
//! Répartition des rôles : les accès MMIO (registres, sonnettes) sont traités dans le thread du
//! vCPU en quelques instructions et réveillent le thread d'E/S ; celui-ci retire les commandes des
//! files de soumission, exécute les lectures/écritures sur le fichier hôte, puis publie les
//! complétions et lève l'interruption. Les commandes d'administration (rares) sont exécutées sous
//! le verrou d'état.
//!
//! Un vidage (Flush, ou écriture FUA une fois faite) attend le support du Mac plusieurs millisecondes :
//! un second fil s'en charge, pour que les lectures et écritures suivantes n'attendent pas. Un seul
//! appel au système sert toutes les demandes reçues avant lui.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use crate::bus::IrqLine;
use crate::mem::GuestMemory;
use crate::msi::{msix_capability, MsiSink, MsiX, MSIX_ENABLE, MSIX_FUNCTION_MASK};
use crate::pci::{ConfigSpace, PciDevice};
use crate::snap::{self, SnapReader, SnapResult, SnapWriter};

const PAGE: u64 = 4096;
/// Nombre maximal de paires de files d'E/S et d'entrées par file.
const MAX_IO_QUEUES: usize = 64;
const MQES: u16 = 0x7ff;
/// MDTS = 5 : transfert maximal de 2^5 pages de 4 Kio = 128 Kio.
/// Bloc du système de fichiers du Mac (APFS), le plus petit morceau de disque qui se libère.
const HOLE: u64 = 4096;
const MDTS: u8 = 5;
const MAX_TRANSFER: usize = (PAGE as usize) << MDTS;

// Mise en page du BAR0 (16 Kio) : registres, sonnettes, table MSI-X, PBA.
const BAR0_SIZE: u64 = 0x4000;
const DOORBELL_OFF: u64 = 0x1000;
const DOORBELL_END: u64 = DOORBELL_OFF + (MAX_IO_QUEUES as u64 + 1) * 8;
const MSIX_TABLE_OFF: u64 = 0x2000;
const MSIX_PBA_OFF: u64 = 0x3000;
pub const MSIX_VECTORS: usize = 16;

// Registres.
const REG_CAP: u64 = 0x00;
const REG_VS: u64 = 0x08;
const REG_INTMS: u64 = 0x0c;
const REG_INTMC: u64 = 0x10;
const REG_CC: u64 = 0x14;
const REG_CSTS: u64 = 0x1c;
const REG_NSSR: u64 = 0x20;
const REG_AQA: u64 = 0x24;
const REG_ASQ: u64 = 0x28;
const REG_ACQ: u64 = 0x30;

const CC_EN: u32 = 1;
/// Écriture à garantir sur le support avant sa complétion (Force Unit Access).
const CDW12_FUA: u32 = 1 << 30;
const CSTS_RDY: u32 = 1;
const CSTS_SHST_COMPLETE: u32 = 2 << 2;

/// CAP : MQES, CQR (files contiguës), TO = 20 x 500 ms, DSTRD = 0, CSS = NVM, MPSMIN = MPSMAX = 4 Kio.
const CAP: u64 = MQES as u64 | 1 << 16 | 20 << 24 | 1 << 37;
/// Version 1.3.0.
const VS: u32 = 0x0001_0300;

// Codes de statut (type, code).
const SC_OK: u16 = 0;
const SC_INVALID_OPCODE: u16 = 0x01;
const SC_INVALID_FIELD: u16 = 0x02;
const SC_DATA_TRANSFER: u16 = 0x04;
const SC_INVALID_NS: u16 = 0x0b;
const SC_LBA_RANGE: u16 = 0x80;
const SC_READ_ONLY: u16 = 0x82;
const SC_PRP_OFFSET: u16 = 0x13;
const SCT_CMD_SPECIFIC: u16 = 1;
const SC_INVALID_QID: u16 = 0x01;
const SC_INVALID_QSIZE: u16 = 0x02;
const SC_INVALID_CQ: u16 = 0x00;
const SC_INVALID_VECTOR: u16 = 0x08;
const SC_Q_EXISTS: u16 = 0x0a; // "invalid queue deletion" réutilisé pour la création en double

fn status(sct: u16, sc: u16) -> u16 {
    // DNR (bit 14 du champ de statut) : inutile de réessayer.
    sc | sct << 8 | if sc != 0 || sct != 0 { 1 << 14 } else { 0 }
}

/// Un espace de noms : un fichier hôte et la taille de bloc présentée à l'invité.
pub struct Namespace {
    file: File,
    pub readonly: bool,
    pub block_size: u32,
    pub blocks: u64,
}

impl Namespace {
    /// `block_size` : 512, 2048 ou 4096.
    pub fn new(file: File, readonly: bool, block_size: u32) -> std::io::Result<Self> {
        assert!(matches!(block_size, 512 | 2048 | 4096));
        let len = file.metadata()?.len();
        Ok(Self {
            file,
            readonly,
            block_size,
            blocks: len / u64::from(block_size),
        })
    }
}

#[derive(Clone, Copy, Default)]
struct Sq {
    base: u64,
    size: u16,
    cqid: u16,
    head: u16,
    tail: u16,
}

#[derive(Clone, Copy, Default)]
struct Cq {
    base: u64,
    size: u16,
    head: u16,
    tail: u16,
    phase: bool,
    vector: u16,
    ien: bool,
}

#[derive(Clone, Copy)]
struct Command {
    opcode: u8,
    cid: u16,
    nsid: u32,
    prp1: u64,
    prp2: u64,
    cdw10: u32,
    cdw11: u32,
    cdw12: u32,
}

impl Command {
    fn parse(raw: &[u8; 64]) -> Self {
        let d = |o: usize| u32::from_le_bytes(raw[o..o + 4].try_into().unwrap());
        let q = |o: usize| u64::from_le_bytes(raw[o..o + 8].try_into().unwrap());
        Self {
            opcode: raw[0],
            cid: u16::from_le_bytes([raw[2], raw[3]]),
            nsid: d(4),
            prp1: q(24),
            prp2: q(32),
            cdw10: d(40),
            cdw11: d(44),
            cdw12: d(48),
        }
    }
}

/// Le disque du Mac n'a plus de place : la commande devra être rejouée.
#[derive(Debug)]
struct HostFull;

/// Vidage demandé, pas encore terminé.
struct PendingFlush {
    cqid: u16,
    sqid: u16,
    cid: u16,
    generation: u64,
    /// Retient un instantané jusqu'à la complétion ; absent quand le disque du Mac est plein.
    hold: Option<snap::GateHold>,
}

/// Registres et files (protégés par un verrou).
struct Ctrl {
    cc: u32,
    csts: u32,
    intms: u32,
    aqa: u32,
    asq: u64,
    acq: u64,
    sqs: Vec<Option<Sq>>,
    cqs: Vec<Option<Cq>>,
    /// Nombre de files d'E/S accordées par Set Features (0 = pas encore négocié).
    queues_granted: u16,
    /// Dernière valeur écrite pour la coalescence d'interruptions (renvoyée telle quelle).
    coalescing: u32,
    /// Change à chaque remise à zéro : une complétion d'avant ne va pas dans les files d'après.
    generation: u64,
    /// File de soumission de la commande en cours dans le fil d'E/S.
    busy: Option<u16>,
    /// Vidages en attente ou en cours, dans l'ordre des demandes.
    flushes: Vec<PendingFlush>,
    /// Le dernier vidage a manqué de place sur le Mac : plus aucun ne retient le portail.
    flush_full: bool,
    /// Le pilote a coupé le contrôleur pendant cette commande : RDY tombera à sa fin.
    closing: bool,
}

impl Ctrl {
    fn new() -> Self {
        Self {
            cc: 0,
            csts: 0,
            intms: 0,
            aqa: 0,
            asq: 0,
            acq: 0,
            sqs: vec![None; MAX_IO_QUEUES + 1],
            cqs: vec![None; MAX_IO_QUEUES + 1],
            queues_granted: 0,
            coalescing: 0,
            generation: 0,
            busy: None,
            flushes: Vec::new(),
            flush_full: false,
            closing: false,
        }
    }

    fn enabled(&self) -> bool {
        self.cc & CC_EN != 0
    }

    /// La file `cqid` peut-elle recevoir une complétion de plus que celles déjà promises ?
    fn has_room(&self, cqid: u16) -> bool {
        let Some(cq) = self.cqs.get(cqid as usize).copied().flatten() else {
            return false;
        };
        let used = usize::from((cq.tail + cq.size - cq.head) % cq.size);
        let promised = self
            .flushes
            .iter()
            .filter(|f| f.cqid == cqid && f.generation == self.generation)
            .count();
        used + promised + 1 < usize::from(cq.size)
    }

    /// Tête à annoncer pour la file `sqid` : la commande en cours garde sa place, elle peut y revenir
    /// (disque du Mac plein).
    fn sq_head(&self, sqid: u16) -> u16 {
        match self.sqs.get(sqid as usize).copied().flatten() {
            Some(q) if self.busy == Some(sqid) => (q.head + q.size - 1) % q.size,
            Some(q) => q.head,
            None => 0,
        }
    }

    fn reset_queues(&mut self) {
        self.sqs.iter_mut().for_each(|q| *q = None);
        self.cqs.iter_mut().for_each(|q| *q = None);
        self.queues_granted = 0;
        self.coalescing = 0;
        self.generation += 1;
    }
}

struct Inner {
    mem: Arc<GuestMemory>,
    ns: Namespace,
    ctrl: Mutex<Ctrl>,
    wake: Condvar,
    flush_wake: Condvar,
    /// Les vidages passent par leur propre fil (absent dans les tests sans fil).
    deferred: bool,
    stop: AtomicBool,
    irq: Arc<dyn IrqLine>,
    msix: Mutex<MsiX>,
    serial: String,
}

/// Contrôleur NVMe PCI.
pub struct Nvme {
    cfg: ConfigSpace,
    inner: Arc<Inner>,
    workers: Vec<JoinHandle<()>>,
    msix_cap: usize,
}

impl Nvme {
    /// Crée le contrôleur et démarre son thread d'E/S. `serial` : numéro de série présenté.
    pub fn new(
        ns: Namespace,
        mem: Arc<GuestMemory>,
        irq: Arc<dyn IrqLine>,
        msi: Arc<dyn MsiSink>,
        serial: &str,
    ) -> Self {
        Self::build(ns, mem, irq, msi, serial, true)
    }

    /// Variante sans thread : les tests appellent [`Nvme::process_pending`] eux-mêmes.
    pub fn without_worker(
        ns: Namespace,
        mem: Arc<GuestMemory>,
        irq: Arc<dyn IrqLine>,
        msi: Arc<dyn MsiSink>,
    ) -> Self {
        Self::build(ns, mem, irq, msi, "FVTEST0001", false)
    }

    fn build(
        ns: Namespace,
        mem: Arc<GuestMemory>,
        irq: Arc<dyn IrqLine>,
        msi: Arc<dyn MsiSink>,
        serial: &str,
        spawn: bool,
    ) -> Self {
        // 1b36:0010 est l'identifiant « NVMe » de QEMU (pilotes génériques de toute façon).
        let mut cfg = ConfigSpace::new(0x1b36, 0x0010, 0x01_0802, 2, (0x1af4, 0x1100));
        cfg.add_mem_bar(0, BAR0_SIZE, true, false);
        let msix_cap = cfg.add_capability(&msix_capability(
            MSIX_VECTORS,
            0,
            MSIX_TABLE_OFF as u32,
            MSIX_PBA_OFF as u32,
        ));
        // Octet haut du contrôle de message : bit 7 = activation, bit 6 = masque de fonction.
        cfg.add_writable(msix_cap + 3, 0xc0);
        let inner = Arc::new(Inner {
            mem,
            ns,
            ctrl: Mutex::new(Ctrl::new()),
            wake: Condvar::new(),
            flush_wake: Condvar::new(),
            deferred: spawn,
            stop: AtomicBool::new(false),
            irq,
            msix: Mutex::new(MsiX::new(MSIX_VECTORS, msi)),
            serial: serial.to_string(),
        });
        let mut workers = Vec::new();
        if spawn {
            for (name, main) in [
                ("nvme-io", worker_main as fn(&Inner)),
                ("nvme-flush", flush_main),
            ] {
                let w = inner.clone();
                let t = std::thread::Builder::new()
                    .name(name.into())
                    .spawn(move || main(&w));
                workers.push(t.expect("thread d'E/S NVMe"));
            }
        }
        Self {
            cfg,
            inner,
            workers,
            msix_cap,
        }
    }

    /// Sérialise registres, files d'administration et d'E/S (adresses, têtes, queues, phase),
    /// MSI-X et paramètres négociés.
    fn save_ctrl(&self, w: &mut SnapWriter) {
        let c = self.inner.ctrl.lock().unwrap();
        for v in [c.cc, c.csts, c.intms, c.aqa] {
            w.u32(v);
        }
        w.u64(c.asq);
        w.u64(c.acq);
        w.u16(c.queues_granted);
        w.u32(c.coalescing);
        w.u32(c.sqs.len() as u32);
        for q in &c.sqs {
            w.bool(q.is_some());
            if let Some(q) = q {
                w.u64(q.base);
                w.u16(q.size);
                w.u16(q.cqid);
                w.u16(q.head);
                w.u16(q.tail);
            }
        }
        w.u32(c.cqs.len() as u32);
        for q in &c.cqs {
            w.bool(q.is_some());
            if let Some(q) = q {
                w.u64(q.base);
                w.u16(q.size);
                w.u16(q.head);
                w.u16(q.tail);
                w.bool(q.phase);
                w.u16(q.vector);
                w.bool(q.ien);
            }
        }
        drop(c);
        self.inner.msix.lock().unwrap().save_state(w);
    }

    fn load_ctrl(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        let mut c = self.inner.ctrl.lock().unwrap();
        c.generation += 1;
        c.cc = r.u32()?;
        c.csts = r.u32()?;
        c.intms = r.u32()?;
        c.aqa = r.u32()?;
        c.asq = r.u64()?;
        c.acq = r.u64()?;
        c.queues_granted = r.u16()?;
        c.coalescing = r.u32()?;
        let n = r.u32()? as usize;
        if n != c.sqs.len() {
            return snap::err("NVMe : nombre de files de soumission différent");
        }
        for q in c.sqs.iter_mut() {
            *q = if r.bool()? {
                let q = Sq {
                    base: r.u64()?,
                    size: r.u16()?,
                    cqid: r.u16()?,
                    head: r.u16()?,
                    tail: r.u16()?,
                };
                if q.size == 0 || q.head >= q.size || q.tail >= q.size {
                    return snap::err("NVMe : indices d'une file de soumission invalides");
                }
                Some(q)
            } else {
                None
            };
        }
        let n = r.u32()? as usize;
        if n != c.cqs.len() {
            return snap::err("NVMe : nombre de files de complétion différent");
        }
        for q in c.cqs.iter_mut() {
            *q = if r.bool()? {
                let q = Cq {
                    base: r.u64()?,
                    size: r.u16()?,
                    head: r.u16()?,
                    tail: r.u16()?,
                    phase: r.bool()?,
                    vector: r.u16()?,
                    ien: r.bool()?,
                };
                if q.size == 0 || q.head >= q.size || q.tail >= q.size {
                    return snap::err("NVMe : indices d'une file de complétion invalides");
                }
                Some(q)
            } else {
                None
            };
        }
        drop(c);
        self.inner.msix.lock().unwrap().load_state(r)?;
        // Des commandes peuvent être en attente (portail fermé avant leur retrait).
        self.inner.wake.notify_all();
        Ok(())
    }

    /// Traite toutes les commandes en attente (appelé par le thread d'E/S ; direct dans les tests).
    pub fn process_pending(&self) {
        self.inner.process_pending();
    }

    /// Registre de 32 bits à `off` (multiple de 4).
    fn reg32(c: &Ctrl, off: u64) -> u32 {
        match off {
            REG_CAP => CAP as u32,
            0x04 => (CAP >> 32) as u32,
            REG_VS => VS,
            REG_INTMS | REG_INTMC => c.intms,
            REG_CC => c.cc,
            REG_CSTS => c.csts,
            REG_AQA => c.aqa,
            REG_ASQ => c.asq as u32,
            0x2c => (c.asq >> 32) as u32,
            REG_ACQ => c.acq as u32,
            0x34 => (c.acq >> 32) as u32,
            _ => 0,
        }
    }

    fn reg_read(&self, off: u64, size: usize) -> u64 {
        let c = self.inner.ctrl.lock().unwrap();
        let base = off & !3;
        let v = u64::from(Self::reg32(&c, base)) | u64::from(Self::reg32(&c, base + 4)) << 32;
        let shifted = v >> (8 * (off & 3));
        if size >= 8 {
            shifted
        } else {
            shifted & ((1u64 << (size * 8)) - 1)
        }
    }

    fn reg_write(&self, off: u64, size: usize, val: u64) {
        let inner = &self.inner;
        let mut c = inner.ctrl.lock().unwrap();
        let v32 = val as u32;
        // Les écritures de 8 octets sur ASQ/ACQ sont décomposées en deux mots.
        let mut refresh = true;
        match (off, size) {
            (REG_INTMS, _) => c.intms |= v32,
            (REG_INTMC, _) => c.intms &= !v32,
            (REG_CC, _) => {
                let was = c.enabled();
                c.cc = v32 & 0x00ff_fff1;
                let now = c.enabled();
                if !was && now {
                    inner.enable(&mut c);
                } else if was && !now {
                    inner.disable(&mut c);
                }
                // Arrêt normal demandé : les E/S sont terminées de façon synchrone, on l'annonce.
                if now && (v32 >> 14) & 3 != 0 {
                    c.csts |= CSTS_SHST_COMPLETE;
                } else {
                    c.csts &= !CSTS_SHST_COMPLETE;
                }
            }
            (REG_NSSR, _) => {} // pas de sous-système réinitialisable (CAP.NSSRS = 0)
            (REG_AQA, _) if !c.enabled() => c.aqa = v32,
            (REG_ASQ, 8) if !c.enabled() => c.asq = val & !0xfff,
            (REG_ASQ, _) if !c.enabled() => {
                c.asq = c.asq & !0xffff_ffff | u64::from(v32 & !0xfff);
            }
            (0x2c, _) if !c.enabled() => c.asq = c.asq & 0xffff_ffff | u64::from(v32) << 32,
            (REG_ACQ, 8) if !c.enabled() => c.acq = val & !0xfff,
            (REG_ACQ, _) if !c.enabled() => {
                c.acq = c.acq & !0xffff_ffff | u64::from(v32 & !0xfff);
            }
            (0x34, _) if !c.enabled() => c.acq = c.acq & 0xffff_ffff | u64::from(v32) << 32,
            (o, _) if (DOORBELL_OFF..DOORBELL_END).contains(&o) => {
                let idx = ((o - DOORBELL_OFF) / 4) as usize;
                let (qid, is_cq) = (idx / 2, idx % 2 == 1);
                let value = (v32 & 0xffff) as u16;
                if is_cq {
                    if let Some(Some(q)) = c.cqs.get_mut(qid) {
                        if value < q.size {
                            q.head = value;
                        }
                    }
                } else if let Some(Some(q)) = c.sqs.get_mut(qid) {
                    if value < q.size {
                        q.tail = value;
                    }
                }
            }
            _ => refresh = false,
        }
        drop(c);
        if refresh {
            inner.refresh_intx();
            inner.wake.notify_all();
        }
    }
}

impl Drop for Nvme {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        // Prend le verrou pour ne pas perdre le réveil d'un thread sur le point d'attendre.
        drop(self.inner.ctrl.lock().unwrap());
        self.inner.wake.notify_all();
        self.inner.flush_wake.notify_all();
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
        self.inner.irq.set_level(false);
    }
}

impl PciDevice for Nvme {
    fn state_name(&self) -> &'static str {
        "nvme"
    }
    fn save_state(&self, w: &mut SnapWriter) {
        w.u64(self.inner.ns.blocks);
        w.u32(self.inner.ns.block_size);
        self.save_ctrl(w);
    }
    fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        let (blocks, bs) = (r.u64()?, r.u32()?);
        if blocks != self.inner.ns.blocks || bs != self.inner.ns.block_size {
            return snap::err(format!(
                "NVMe : le disque a changé (instantané : {blocks} blocs de {bs} octets ; \
                 disque : {} blocs de {} octets)",
                self.inner.ns.blocks, self.inner.ns.block_size
            ));
        }
        self.load_ctrl(r)
    }
    fn restore_irq(&mut self) {
        self.inner.refresh_intx();
    }
    fn config(&self) -> &ConfigSpace {
        &self.cfg
    }
    fn config_mut(&mut self) -> &mut ConfigSpace {
        &mut self.cfg
    }

    fn config_written(&mut self) {
        let hi = self.cfg.raw_byte(self.msix_cap + 3);
        let ctl = u16::from(hi) << 8;
        let mut m = self.inner.msix.lock().unwrap();
        let was = m.is_enabled();
        m.set_control(ctl & (MSIX_ENABLE | MSIX_FUNCTION_MASK));
        let now = m.is_enabled();
        drop(m);
        if was != now {
            // Bascule MSI-X <-> INTx : recalcule la ligne.
            self.inner.refresh_intx();
        }
    }

    fn bar_read(&mut self, bar: usize, off: u64, size: usize) -> u64 {
        if bar != 0 {
            return 0;
        }
        match off {
            o if o < DOORBELL_OFF => self.reg_read(o, size),
            o if (MSIX_TABLE_OFF..MSIX_TABLE_OFF + 16 * MSIX_VECTORS as u64).contains(&o) => self
                .inner
                .msix
                .lock()
                .unwrap()
                .table_read(o - MSIX_TABLE_OFF, size),
            o if (MSIX_PBA_OFF..MSIX_PBA_OFF + 8).contains(&o) => self
                .inner
                .msix
                .lock()
                .unwrap()
                .pba_read(o - MSIX_PBA_OFF, size),
            _ => 0,
        }
    }

    fn bar_write(&mut self, bar: usize, off: u64, size: usize, value: u64) {
        if bar != 0 {
            return;
        }
        match off {
            o if o < MSIX_TABLE_OFF => self.reg_write(o, size, value),
            o if (MSIX_TABLE_OFF..MSIX_TABLE_OFF + 16 * MSIX_VECTORS as u64).contains(&o) => self
                .inner
                .msix
                .lock()
                .unwrap()
                .table_write(o - MSIX_TABLE_OFF, size, value),
            _ => {}
        }
    }
}

/// Vidages : jamais dans le fil d'E/S, qu'ils bloqueraient.
fn flush_main(inner: &Inner) {
    let mut c = inner.ctrl.lock().unwrap();
    loop {
        if inner.stop.load(Ordering::SeqCst) {
            return;
        }
        if c.flushes.is_empty() {
            c = inner.flush_wake.wait(c).unwrap();
            continue;
        }
        // Un vidage couvre toutes les écritures terminées avant lui, donc toutes ces demandes.
        let n = c.flushes.len();
        let retry = c.flush_full;
        drop(c);
        // Sans témoin (disque plein), le portail peut être fermé : on attend la reprise.
        let gate = retry.then(|| snap::gate().enter());
        match inner.sync() {
            Ok(st) => {
                let done: Vec<PendingFlush> = {
                    let mut c = inner.ctrl.lock().unwrap();
                    c.flush_full = false;
                    c.flushes.drain(..n).collect()
                };
                if retry {
                    crate::diskfull::set_waiting(false);
                }
                for f in done {
                    inner.post(f.cqid, f.sqid, f.cid, st, 0, f.generation, false);
                    drop(f.hold);
                }
            }
            Err(HostFull) => {
                crate::diskfull::set_waiting(true);
                {
                    let mut c = inner.ctrl.lock().unwrap();
                    c.flush_full = true;
                    c.flushes.iter_mut().for_each(|f| f.hold = None);
                }
                drop(gate);
                crate::diskfull::report();
                std::thread::sleep(crate::diskfull::RETRY);
            }
        }
        c = inner.ctrl.lock().unwrap();
    }
}

fn worker_main(inner: &Inner) {
    loop {
        {
            let mut c = inner.ctrl.lock().unwrap();
            loop {
                if inner.stop.load(Ordering::SeqCst) {
                    return;
                }
                if inner.has_work(&c) {
                    break;
                }
                c = inner.wake.wait(c).unwrap();
            }
        }
        inner.process_pending();
    }
}

impl Inner {
    fn has_work(&self, c: &Ctrl) -> bool {
        c.enabled()
            && c.sqs
                .iter()
                .flatten()
                .any(|sq| sq.head != sq.tail && c.has_room(sq.cqid))
    }

    fn enable(&self, c: &mut Ctrl) {
        let asqs = (c.aqa & 0xfff) as u16 + 1;
        let acqs = ((c.aqa >> 16) & 0xfff) as u16 + 1;
        if c.asq == 0 || c.acq == 0 || asqs < 2 || acqs < 2 {
            c.csts |= 1 << 1; // CFS : défaut du contrôleur
            return;
        }
        c.reset_queues();
        c.sqs[0] = Some(Sq {
            base: c.asq,
            size: asqs,
            cqid: 0,
            head: 0,
            tail: 0,
        });
        c.cqs[0] = Some(Cq {
            base: c.acq,
            size: acqs,
            head: 0,
            tail: 0,
            phase: true,
            vector: 0,
            ien: true,
        });
        c.csts = CSTS_RDY;
        c.closing = false;
    }

    fn disable(&self, c: &mut Ctrl) {
        c.reset_queues();
        // Le pilote attend RDY = 0 avant de réutiliser ses tampons : la commande en cours doit
        // avoir fini d'y écrire.
        c.closing = c.busy.is_some();
        c.csts = if c.closing { CSTS_RDY } else { 0 };
        c.intms = 0;
    }

    /// Niveau de la ligne INTx : une file avec interruptions activées a des entrées non lues et
    /// le vecteur 0 n'est pas masqué. Sans objet quand MSI-X est actif.
    fn refresh_intx(&self) {
        let msix_on = self.msix.lock().unwrap().is_enabled();
        let level = if msix_on {
            false
        } else {
            let c = self.ctrl.lock().unwrap();
            let level =
                c.intms & 1 == 0 && c.cqs.iter().flatten().any(|q| q.ien && q.head != q.tail);
            // Sous le verrou : sinon un niveau plus ancien pourrait écraser celui-ci.
            self.irq.set_level(level);
            return;
        };
        self.irq.set_level(level);
    }

    fn notify(&self, vector: u16) {
        let sent = self.msix.lock().unwrap().trigger(vector as usize);
        if !sent {
            self.refresh_intx();
        }
    }

    /// Exécute toutes les commandes prêtes.
    fn process_pending(&self) {
        loop {
            if self.stop.load(Ordering::SeqCst) {
                return;
            }
            // Une commande (retrait, E/S, complétion) est un travail indivisible pour un
            // instantané : le portail attend sa fin et retient la suivante.
            let _gate = snap::gate().enter();
            // Retire une commande (la file doit pouvoir accueillir sa complétion).
            let (sqid, cmd, sq_head, cq, generation) = {
                let mut c = self.ctrl.lock().unwrap();
                if !c.enabled() {
                    return;
                }
                let mut found = None;
                for qid in 0..c.sqs.len() {
                    let Some(sq) = c.sqs[qid] else { continue };
                    if sq.head == sq.tail {
                        continue;
                    }
                    if !c.has_room(sq.cqid) {
                        continue; // file de complétion pleine : on attend la sonnette
                    }
                    let mut raw = [0u8; 64];
                    let ok = self.mem.read(sq.base + u64::from(sq.head) * 64, &mut raw);
                    let new_head = (sq.head + 1) % sq.size;
                    c.sqs[qid].as_mut().unwrap().head = new_head;
                    found = Some((
                        qid as u16,
                        ok.then(|| Command::parse(&raw)),
                        new_head,
                        sq.cqid,
                        c.generation,
                    ));
                    c.busy = Some(qid as u16);
                    break;
                }
                match found {
                    Some(f) => f,
                    None => return,
                }
            };
            let Some(cmd) = cmd else {
                // Entrée illisible : on la complète en erreur de transfert.
                self.complete(cq, sqid, 0, status(0, SC_DATA_TRANSFER), 0, generation);
                continue;
            };
            let (st, result) = if sqid == 0 {
                let mut c = self.ctrl.lock().unwrap();
                match self.admin(&mut c, &cmd) {
                    Some(r) => r,
                    None => {
                        Self::idle(&mut c);
                        continue;
                    }
                }
            } else {
                match self.io(&cmd) {
                    Ok(SC_OK) if self.wants_sync(&cmd) => {
                        if self.deferred {
                            let mut c = self.ctrl.lock().unwrap();
                            let hold = (!c.flush_full).then(|| snap::gate().hold());
                            c.flushes.push(PendingFlush {
                                cqid: cq,
                                sqid,
                                cid: cmd.cid,
                                generation,
                                hold,
                            });
                            Self::idle(&mut c);
                            self.flush_wake.notify_one();
                            continue;
                        }
                        let st = self.sync();
                        (st.unwrap_or(status(0, SC_DATA_TRANSFER)), 0)
                    }
                    Ok(st) => (st, 0),
                    Err(HostFull) => {
                        // La commande reprend sa place dans la file : rien n'est perdu, ni pour
                        // l'invité ni pour un instantané. La machine est mise en pause.
                        let mut c = self.ctrl.lock().unwrap();
                        if c.generation == generation {
                            if let Some(q) = c.sqs[sqid as usize].as_mut() {
                                q.head = (sq_head + q.size - 1) % q.size;
                            }
                        }
                        Self::idle(&mut c);
                        drop(c);
                        drop(_gate);
                        crate::diskfull::report();
                        std::thread::sleep(crate::diskfull::RETRY);
                        continue;
                    }
                }
            };
            self.complete(cq, sqid, cmd.cid, st, result, generation);
        }
    }

    /// La commande en cours est finie.
    fn idle(c: &mut Ctrl) {
        c.busy = None;
        if std::mem::take(&mut c.closing) {
            c.csts &= !CSTS_RDY;
        }
    }

    /// Termine la commande en cours du fil d'E/S.
    fn complete(&self, cqid: u16, sqid: u16, cid: u16, st: u16, result: u32, generation: u64) {
        self.post(cqid, sqid, cid, st, result, generation, true);
    }

    /// Publie une entrée de complétion et signale l'interruption. `current` : c'est la commande en
    /// cours du fil d'E/S (sinon un vidage).
    #[allow(clippy::too_many_arguments)]
    fn post(
        &self,
        cqid: u16,
        sqid: u16,
        cid: u16,
        st: u16,
        result: u32,
        generation: u64,
        current: bool,
    ) {
        let vector = {
            let mut c = self.ctrl.lock().unwrap();
            if current {
                Self::idle(&mut c);
            }
            if c.generation != generation {
                return;
            }
            let sq_head = c.sq_head(sqid);
            let Some(cq) = c.cqs.get_mut(cqid as usize).and_then(Option::as_mut) else {
                return;
            };
            let mut e = [0u8; 16];
            e[0..4].copy_from_slice(&result.to_le_bytes());
            e[8..10].copy_from_slice(&sq_head.to_le_bytes());
            e[10..12].copy_from_slice(&sqid.to_le_bytes());
            e[12..14].copy_from_slice(&cid.to_le_bytes());
            let sw = st << 1 | u16::from(cq.phase);
            e[14..16].copy_from_slice(&sw.to_le_bytes());
            self.mem.write(cq.base + u64::from(cq.tail) * 16, &e);
            cq.tail += 1;
            if cq.tail == cq.size {
                cq.tail = 0;
                cq.phase = !cq.phase;
            }
            cq.ien.then_some(cq.vector)
        };
        if let Some(v) = vector {
            self.notify(v);
        }
    }

    // ---- Administration -------------------------------------------------------------------

    /// `None` : la commande ne se termine pas (Async Event Request reste en attente).
    fn admin(&self, c: &mut Ctrl, cmd: &Command) -> Option<(u16, u32)> {
        Some(match cmd.opcode {
            0x00 => self.delete_sq(c, cmd),
            0x01 => self.create_sq(c, cmd),
            0x02 => self.get_log_page(cmd),
            0x04 => self.delete_cq(c, cmd),
            0x05 => self.create_cq(c, cmd),
            0x06 => self.identify(cmd),
            0x08 => (SC_OK, 1), // Abort : rien à interrompre (résultat 1 = non abandonnée)
            0x09 => self.set_features(c, cmd),
            0x0a => self.get_features(c, cmd),
            0x0c => return None, // Async Event Request : aucun événement à signaler
            _ => (status(0, SC_INVALID_OPCODE), 0),
        })
    }

    fn create_cq(&self, c: &mut Ctrl, cmd: &Command) -> (u16, u32) {
        let qid = (cmd.cdw10 & 0xffff) as usize;
        let qsize = ((cmd.cdw10 >> 16) & 0xffff) + 1;
        let (pc, ien, iv) = (cmd.cdw11 & 1, cmd.cdw11 >> 1 & 1, (cmd.cdw11 >> 16) as u16);
        if qid == 0 || qid > MAX_IO_QUEUES {
            return (status(SCT_CMD_SPECIFIC, SC_INVALID_QID), 0);
        }
        if c.cqs[qid].is_some() {
            return (status(SCT_CMD_SPECIFIC, SC_INVALID_QID), 0);
        }
        if !(2..=u32::from(MQES) + 1).contains(&qsize) {
            return (status(SCT_CMD_SPECIFIC, SC_INVALID_QSIZE), 0);
        }
        if pc == 0 || cmd.prp1 & (PAGE - 1) != 0 {
            return (status(0, SC_INVALID_FIELD), 0);
        }
        if usize::from(iv) >= MSIX_VECTORS {
            return (status(SCT_CMD_SPECIFIC, SC_INVALID_VECTOR), 0);
        }
        c.cqs[qid] = Some(Cq {
            base: cmd.prp1,
            size: qsize as u16,
            head: 0,
            tail: 0,
            phase: true,
            vector: iv,
            ien: ien != 0,
        });
        (SC_OK, 0)
    }

    fn create_sq(&self, c: &mut Ctrl, cmd: &Command) -> (u16, u32) {
        let qid = (cmd.cdw10 & 0xffff) as usize;
        let qsize = ((cmd.cdw10 >> 16) & 0xffff) + 1;
        let (pc, cqid) = (cmd.cdw11 & 1, (cmd.cdw11 >> 16) as usize);
        if qid == 0 || qid > MAX_IO_QUEUES || c.sqs[qid].is_some() {
            return (status(SCT_CMD_SPECIFIC, SC_INVALID_QID), 0);
        }
        if cqid == 0 || cqid > MAX_IO_QUEUES || c.cqs[cqid].is_none() {
            return (status(SCT_CMD_SPECIFIC, SC_INVALID_CQ), 0);
        }
        if !(2..=u32::from(MQES) + 1).contains(&qsize) {
            return (status(SCT_CMD_SPECIFIC, SC_INVALID_QSIZE), 0);
        }
        if pc == 0 || cmd.prp1 & (PAGE - 1) != 0 {
            return (status(0, SC_INVALID_FIELD), 0);
        }
        c.sqs[qid] = Some(Sq {
            base: cmd.prp1,
            size: qsize as u16,
            cqid: cqid as u16,
            head: 0,
            tail: 0,
        });
        (SC_OK, 0)
    }

    fn delete_sq(&self, c: &mut Ctrl, cmd: &Command) -> (u16, u32) {
        let qid = (cmd.cdw10 & 0xffff) as usize;
        if qid == 0 || qid > MAX_IO_QUEUES || c.sqs[qid].is_none() {
            return (status(SCT_CMD_SPECIFIC, SC_INVALID_QID), 0);
        }
        c.sqs[qid] = None;
        // Ses vidages en attente n'ont plus de demandeur.
        for f in c.flushes.iter_mut().filter(|f| f.sqid as usize == qid) {
            f.generation = u64::MAX;
        }
        (SC_OK, 0)
    }

    fn delete_cq(&self, c: &mut Ctrl, cmd: &Command) -> (u16, u32) {
        let qid = (cmd.cdw10 & 0xffff) as usize;
        if qid == 0 || qid > MAX_IO_QUEUES || c.cqs[qid].is_none() {
            return (status(SCT_CMD_SPECIFIC, SC_INVALID_QID), 0);
        }
        if c.sqs.iter().flatten().any(|s| s.cqid as usize == qid) {
            return (status(SCT_CMD_SPECIFIC, SC_Q_EXISTS), 0); // encore utilisée
        }
        c.cqs[qid] = None;
        (SC_OK, 0)
    }

    fn get_log_page(&self, cmd: &Command) -> (u16, u32) {
        // Journaux (erreurs, SMART, microprogramme) : contenu vide, valide.
        let numd = (cmd.cdw10 >> 16) & 0xfff | (cmd.cdw11 & 0xffff) << 12;
        let len = ((numd as usize + 1) * 4).min(MAX_TRANSFER);
        let zeros = vec![0u8; len];
        if self.write_prp(cmd.prp1, cmd.prp2, &zeros).is_err() {
            return (status(0, SC_DATA_TRANSFER), 0);
        }
        (SC_OK, 0)
    }

    fn identify(&self, cmd: &Command) -> (u16, u32) {
        let mut d = vec![0u8; 4096];
        match cmd.cdw10 & 0xff {
            0 => {
                if cmd.nsid != 1 {
                    return (status(0, SC_INVALID_NS), 0);
                }
                self.identify_ns(&mut d);
            }
            1 => self.identify_ctrl(&mut d),
            2 => {
                // Liste des espaces de noms actifs dont l'identifiant dépasse `nsid`.
                if cmd.nsid < 1 {
                    d[0..4].copy_from_slice(&1u32.to_le_bytes());
                }
            }
            3 => {
                if cmd.nsid != 1 {
                    return (status(0, SC_INVALID_NS), 0);
                }
                // Descripteur NIDT = 3 (UUID) : dérivé du numéro de série, stable.
                d[0] = 3;
                d[1] = 16;
                for (i, b) in self.serial.bytes().cycle().take(16).enumerate() {
                    d[4 + i] = b;
                }
            }
            _ => return (status(0, SC_INVALID_FIELD), 0),
        }
        if self.write_prp(cmd.prp1, cmd.prp2, &d).is_err() {
            return (status(0, SC_DATA_TRANSFER), 0);
        }
        (SC_OK, 0)
    }

    fn identify_ns(&self, d: &mut [u8]) {
        let ns = &self.ns;
        d[0..8].copy_from_slice(&ns.blocks.to_le_bytes()); // NSZE
        d[8..16].copy_from_slice(&ns.blocks.to_le_bytes()); // NCAP
        d[16..24].copy_from_slice(&ns.blocks.to_le_bytes()); // NUSE
        d[25] = 0; // NLBAF : un seul format
        d[26] = 0; // FLBAS : format 0
        d[24] = 1 << 4; // NSFEAT : NPDG et NPDA ci-dessous sont valides
        d[33] = 1 | 1 << 3; // DLFEAT : un bloc libéré se relit à zéro ; Write Zeroes sait libérer
        let grain = (HOLE / u64::from(ns.block_size)).max(1) as u16 - 1;
        for o in [64, 66, 68, 70] {
            d[o..o + 2].copy_from_slice(&grain.to_le_bytes()); // NPWG, NPWA, NPDG, NPDA
        }
        // LBAF0 : MS = 0, LBADS = log2(taille de bloc), RP = 0 (meilleure performance).
        d[128 + 2] = ns.block_size.trailing_zeros() as u8;
        // Identifiant unique de l'espace de noms (NGUID) : octets 104..120 (dérivé du numéro de série).
        for (i, b) in self.serial.bytes().cycle().take(16).enumerate() {
            d[104 + i] = b;
        }
    }

    fn identify_ctrl(&self, d: &mut [u8]) {
        d[0..2].copy_from_slice(&0x1b36u16.to_le_bytes()); // VID
        d[2..4].copy_from_slice(&0x1af4u16.to_le_bytes()); // SSVID
        put_ascii(&mut d[4..24], &self.serial); // SN
        put_ascii(&mut d[24..64], "Ferrovisor NVMe Controller"); // MN
        put_ascii(&mut d[64..72], "1.0"); // FR
        d[72] = 6; // RAB
        d[77] = MDTS;
        d[80..84].copy_from_slice(&VS.to_le_bytes()); // VER
        d[256..258].copy_from_slice(&0u16.to_le_bytes()); // OACS
        d[258] = 3; // ACL
        d[259] = 3; // AERL
        d[260] = 1 << 1; // FRMW : un seul logement, en lecture seule
        d[261] = 0; // LPA
        d[262] = 0; // ELPE : 1 entrée du journal d'erreurs
        d[263] = 0; // NPSS : 1 état d'alimentation
        d[512] = 0x66; // SQES : 64 octets
        d[513] = 0x44; // CQES : 16 octets
        d[514..516].copy_from_slice(&0u16.to_le_bytes()); // MAXCMD
        d[516..520].copy_from_slice(&1u32.to_le_bytes()); // NN
        d[520..522].copy_from_slice(&(1u16 << 2 | 1 << 3).to_le_bytes()); // ONCS : Dataset Management, Write Zeroes
        d[525] = 1; // VWC : cache d'écriture volatil (Flush utile)
                    // État d'alimentation 0 (32 octets à partir de l'octet 2048) : 25 W max.
        d[2048..2050].copy_from_slice(&2500u16.to_le_bytes());
        // SUBNQN
        put_ascii(
            &mut d[768..1024],
            &format!("nqn.2026-12.org.ferrovisor:{}", self.serial),
        );
    }

    fn features_value(&self, c: &Ctrl, fid: u8) -> Option<u32> {
        Some(match fid {
            0x01 => 0,      // arbitrage
            0x02 => 0,      // gestion d'alimentation
            0x04 => 0x0157, // seuil de température (343 K)
            0x05 => 0,      // récupération d'erreurs
            0x06 => 1,      // cache d'écriture volatil activé
            0x07 => {
                // Files accordées (base 0) ; avant négociation, le maximum.
                let n = if c.queues_granted == 0 {
                    MAX_IO_QUEUES as u32 - 1
                } else {
                    u32::from(c.queues_granted) - 1
                };
                n | n << 16
            }
            0x08 => c.coalescing,
            0x09 => 0,
            0x0b => 0,
            0x0c => 0,
            _ => return None,
        })
    }

    fn get_features(&self, c: &mut Ctrl, cmd: &Command) -> (u16, u32) {
        match self.features_value(c, (cmd.cdw10 & 0xff) as u8) {
            Some(v) => (SC_OK, v),
            None => (status(0, SC_INVALID_FIELD), 0),
        }
    }

    fn set_features(&self, c: &mut Ctrl, cmd: &Command) -> (u16, u32) {
        let fid = (cmd.cdw10 & 0xff) as u8;
        match fid {
            0x07 => {
                // Nombre de files : 0-based, chaque champ limité à 64. 0xffff est interdit.
                if cmd.cdw11 & 0xffff == 0xffff || cmd.cdw11 >> 16 == 0xffff {
                    return (status(0, SC_INVALID_FIELD), 0);
                }
                let n =
                    ((cmd.cdw11 & 0xffff).min(cmd.cdw11 >> 16) as usize).min(MAX_IO_QUEUES - 1) + 1;
                c.queues_granted = n as u16;
                let v = (n - 1) as u32;
                (SC_OK, v | v << 16)
            }
            0x08 => {
                c.coalescing = cmd.cdw11;
                (SC_OK, 0)
            }
            0x01 | 0x02 | 0x04 | 0x05 | 0x06 | 0x09 | 0x0b | 0x0c => (SC_OK, 0),
            _ => (status(0, SC_INVALID_FIELD), 0),
        }
    }

    // ---- E/S ------------------------------------------------------------------------------

    /// La commande doit-elle attendre que ses données soient sur le support ? Flush, ou écriture FUA.
    fn wants_sync(&self, cmd: &Command) -> bool {
        !self.ns.readonly
            && (cmd.opcode == 0x00 || cmd.opcode == 0x01 && cmd.cdw12 & CDW12_FUA != 0)
    }

    /// Vide le cache du disque (`F_FULLFSYNC` : jusqu'au support, pas seulement jusqu'à son cache).
    fn sync(&self) -> Result<u16, HostFull> {
        self.outcome(0x00, self.ns.file.sync_data().map(|()| SC_OK))
    }

    /// Exécute une lecture ou une écriture ; `Err` : le disque du Mac est plein.
    fn io(&self, cmd: &Command) -> Result<u16, HostFull> {
        self.outcome(cmd.opcode, self.transfer(cmd))
    }

    fn outcome(&self, opcode: u8, r: std::io::Result<u16>) -> Result<u16, HostFull> {
        match r {
            Ok(st) => Ok(st),
            Err(e) if crate::diskfull::is_full(&e) => Err(HostFull),
            Err(e) => {
                // Bornée : un disque en panne échoue à chaque commande.
                static SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if SEEN.fetch_add(1, Ordering::Relaxed) < 20 {
                    eprintln!("fv-vmm : erreur du disque virtuel (commande {opcode:#x}) : {e}");
                }
                Ok(status(0, SC_DATA_TRANSFER))
            }
        }
    }

    fn transfer(&self, cmd: &Command) -> std::io::Result<u16> {
        if cmd.nsid != 1 && cmd.nsid != 0xffff_ffff {
            return Ok(status(0, SC_INVALID_NS));
        }
        let bs = u64::from(self.ns.block_size);
        match cmd.opcode {
            0x00 => Ok(SC_OK), // Flush : fait ensuite (`wants_sync`)
            0x01 | 0x02 => {
                let slba = u64::from(cmd.cdw10) | u64::from(cmd.cdw11) << 32;
                let nlb = u64::from(cmd.cdw12 & 0xffff) + 1;
                if slba.checked_add(nlb).map_or(true, |e| e > self.ns.blocks) {
                    return Ok(status(0, SC_LBA_RANGE));
                }
                let len = (nlb * bs) as usize;
                if len > MAX_TRANSFER {
                    return Ok(status(0, SC_INVALID_FIELD));
                }
                if cmd.opcode == 0x01 {
                    if self.ns.readonly {
                        return Ok(status(0, SC_READ_ONLY));
                    }
                    let mut buf = vec![0u8; len];
                    if let Err(sc) = self.read_prp(cmd.prp1, cmd.prp2, &mut buf) {
                        return Ok(status(0, sc));
                    }
                    self.ns.file.write_all_at(&buf, slba * bs)?;
                    Ok(0)
                } else {
                    let mut buf = vec![0u8; len];
                    // Une lecture au-delà de la fin réelle du fichier donne des zéros.
                    let mut done = 0;
                    while done < len {
                        match self
                            .ns
                            .file
                            .read_at(&mut buf[done..], slba * bs + done as u64)
                        {
                            Ok(0) => break,
                            Ok(n) => done += n,
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                            Err(e) => return Err(e),
                        }
                    }
                    match self.write_prp(cmd.prp1, cmd.prp2, &buf) {
                        Ok(()) => Ok(0),
                        Err(sc) => Ok(status(0, sc)),
                    }
                }
            }
            0x08 | 0x09 if self.ns.readonly => Ok(status(0, SC_READ_ONLY)),
            // Write Zeroes
            0x08 => {
                let slba = u64::from(cmd.cdw10) | u64::from(cmd.cdw11) << 32;
                let nlb = u64::from(cmd.cdw12 & 0xffff) + 1;
                if slba.checked_add(nlb).map_or(true, |e| e > self.ns.blocks) {
                    return Ok(status(0, SC_LBA_RANGE));
                }
                // DEAC (bit 25) : l'invité préfère libérer la place ; sinon il compte écrire bientôt.
                if cmd.cdw12 >> 25 & 1 == 1 {
                    clear(&self.ns.file, slba * bs, nlb * bs, true)?;
                } else {
                    write_zeros(&self.ns.file, slba * bs, nlb * bs)?;
                }
                Ok(SC_OK)
            }
            // Dataset Management : seul « Deallocate » (TRIM) compte, le reste n'est qu'un conseil.
            0x09 => {
                if cmd.cdw11 >> 2 & 1 == 0 {
                    return Ok(SC_OK);
                }
                let mut list = vec![0u8; ((cmd.cdw10 & 0xff) as usize + 1) * 16];
                if let Err(sc) = self.read_prp(cmd.prp1, cmd.prp2, &mut list) {
                    return Ok(status(0, sc));
                }
                let mut ranges = Vec::new();
                for r in list.chunks_exact(16) {
                    let nlb = u64::from(u32::from_le_bytes(r[4..8].try_into().unwrap()));
                    let slba = u64::from_le_bytes(r[8..].try_into().unwrap());
                    if slba.checked_add(nlb).map_or(true, |e| e > self.ns.blocks) {
                        return Ok(status(0, SC_LBA_RANGE));
                    }
                    ranges.push((slba * bs, (slba + nlb) * bs));
                }
                for (start, end) in merge(ranges) {
                    clear(&self.ns.file, start, end - start, false)?;
                }
                Ok(SC_OK)
            }
            _ => Ok(status(0, SC_INVALID_OPCODE)),
        }
    }

    /// Découpe un transfert de `len` octets en segments de mémoire invité (PRP1/PRP2/liste).
    fn prp_segments(&self, prp1: u64, prp2: u64, len: usize) -> Result<Vec<(u64, usize)>, u16> {
        let mut segs = Vec::new();
        let first = ((PAGE - (prp1 & (PAGE - 1))) as usize).min(len);
        segs.push((prp1, first));
        let mut rem = len - first;
        if rem == 0 {
            return Ok(segs);
        }
        if rem <= PAGE as usize {
            if prp2 & (PAGE - 1) != 0 {
                return Err(SC_PRP_OFFSET);
            }
            segs.push((prp2, rem));
            return Ok(segs);
        }
        // PRP2 pointe une liste ; le dernier élément d'une page de liste chaîne vers la suivante.
        let mut list = prp2;
        if list & 7 != 0 {
            return Err(SC_PRP_OFFSET);
        }
        // Pages de liste que la longueur justifie (511 entrées utiles par page, plus une première
        // page entamée) : une chaîne qui boucle sur elle-même s'arrête là.
        let mut pages = rem.div_ceil(PAGE as usize) / (PAGE as usize / 8 - 1) + 2;
        'pages: loop {
            if pages == 0 {
                return Err(SC_DATA_TRANSFER);
            }
            pages -= 1;
            let n = ((PAGE - (list & (PAGE - 1))) / 8) as usize;
            for i in 0..n {
                let Some(entry) = self.mem.read_u64(list + i as u64 * 8) else {
                    return Err(SC_DATA_TRANSFER);
                };
                if i == n - 1 && rem > PAGE as usize {
                    if entry & 7 != 0 {
                        return Err(SC_PRP_OFFSET);
                    }
                    list = entry;
                    continue 'pages;
                }
                if entry & (PAGE - 1) != 0 {
                    return Err(SC_PRP_OFFSET);
                }
                let l = rem.min(PAGE as usize);
                segs.push((entry, l));
                rem -= l;
                if rem == 0 {
                    return Ok(segs);
                }
            }
            return Err(SC_DATA_TRANSFER);
        }
    }

    fn read_prp(&self, prp1: u64, prp2: u64, buf: &mut [u8]) -> Result<(), u16> {
        let mut at = 0;
        for (addr, l) in self.prp_segments(prp1, prp2, buf.len())? {
            if !self.mem.read(addr, &mut buf[at..at + l]) {
                return Err(SC_DATA_TRANSFER);
            }
            at += l;
        }
        Ok(())
    }

    fn write_prp(&self, prp1: u64, prp2: u64, data: &[u8]) -> Result<(), u16> {
        let mut at = 0;
        for (addr, l) in self.prp_segments(prp1, prp2, data.len())? {
            if !self.mem.write(addr, &data[at..at + l]) {
                return Err(SC_DATA_TRANSFER);
            }
            at += l;
        }
        Ok(())
    }
}

/// Réunit les zones qui se touchent : une libération par zone, au lieu d'une par morceau de fichier.
fn merge(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.retain(|r| r.0 < r.1);
    ranges.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (start, end) in ranges {
        match out.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

fn write_zeros(file: &File, mut at: u64, mut len: u64) -> std::io::Result<()> {
    let zeros = vec![0u8; len.min(1 << 20) as usize];
    while len > 0 {
        let n = len.min(zeros.len() as u64);
        file.write_all_at(&zeros[..n as usize], at)?;
        at += n;
        len -= n;
    }
    Ok(())
}

/// Rend au Mac la place de `len` octets à partir de `at`, relus ensuite à zéro. Les bords plus petits qu'un bloc du Mac ne peuvent
/// pas être rendus : mis à zéro si `exact`, laissés tels quels sinon.
fn clear(file: &File, at: u64, len: u64, exact: bool) -> std::io::Result<()> {
    let end = at + len;
    let (first, last) = (at.next_multiple_of(HOLE), end / HOLE * HOLE);
    if first >= last {
        return if exact {
            write_zeros(file, at, len)
        } else {
            Ok(())
        };
    }
    if exact {
        write_zeros(file, at, first - at)?;
        write_zeros(file, last, end - last)?;
    }
    let hole = libc::fpunchhole_t {
        fp_flags: 0,
        reserved: 0,
        fp_offset: first as libc::off_t,
        fp_length: (last - first) as libc::off_t,
    };
    // SAFETY: descripteur valide, structure lue pendant l'appel.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PUNCHHOLE, &hole) } == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    // Disque du Mac sans fichiers à trous : la place n'est pas rendue, c'est tout.
    match e.raw_os_error() {
        Some(libc::ENOTSUP | libc::EINVAL | libc::ENOTTY) if exact => {
            write_zeros(file, first, last - first)
        }
        Some(libc::ENOTSUP | libc::EINVAL | libc::ENOTTY) => Ok(()),
        _ => Err(e),
    }
}

fn put_ascii(dst: &mut [u8], s: &str) {
    dst.fill(b' ');
    let b = s.as_bytes();
    let n = b.len().min(dst.len());
    dst[..n].copy_from_slice(&b[..n]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::AtomicUsize;

    const RAM: u64 = 0x4000_0000;

    #[derive(Default)]
    struct Line(AtomicBool);
    impl IrqLine for Line {
        fn set_level(&self, l: bool) {
            self.0.store(l, Ordering::SeqCst);
        }
    }

    #[derive(Default)]
    struct Sink {
        n: AtomicUsize,
        last: Mutex<Option<(u64, u32)>>,
    }
    impl MsiSink for Sink {
        fn send(&self, a: u64, d: u32) {
            self.n.fetch_add(1, Ordering::SeqCst);
            *self.last.lock().unwrap() = Some((a, d));
        }
    }

    struct Rig {
        dev: Nvme,
        mem: Arc<GuestMemory>,
        line: Arc<Line>,
        sink: Arc<Sink>,
        _dir: tempfile::TempDir,
    }

    const ASQ: u64 = RAM + 0x1_0000;
    const ACQ: u64 = RAM + 0x1_1000;
    const IOSQ: u64 = RAM + 0x2_0000;
    const IOCQ: u64 = RAM + 0x2_1000;
    const BUF: u64 = RAM + 0x10_0000;

    fn rig(readonly: bool, block: u32, sectors: u64) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("d.img");
        let mut f = std::fs::File::create(&p).unwrap();
        for i in 0..sectors * 512 / u64::from(block) {
            let mut b = vec![(i & 0xff) as u8; block as usize];
            b[0] = 0xa5;
            f.write_all(&b).unwrap();
        }
        drop(f);
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(!readonly)
            .open(&p)
            .unwrap();
        let mem = Arc::new(GuestMemory::new(RAM, 8 << 20).unwrap());
        let line = Arc::new(Line::default());
        let sink = Arc::new(Sink::default());
        let dev = Nvme::without_worker(
            Namespace::new(file, readonly, block).unwrap(),
            mem.clone(),
            line.clone(),
            sink.clone(),
        );
        Rig {
            dev,
            mem,
            line,
            sink,
            _dir: dir,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn cmd(
        op: u8,
        cid: u16,
        nsid: u32,
        prp1: u64,
        prp2: u64,
        d10: u32,
        d11: u32,
        d12: u32,
    ) -> [u8; 64] {
        let mut c = [0u8; 64];
        c[0] = op;
        c[2..4].copy_from_slice(&cid.to_le_bytes());
        c[4..8].copy_from_slice(&nsid.to_le_bytes());
        c[24..32].copy_from_slice(&prp1.to_le_bytes());
        c[32..40].copy_from_slice(&prp2.to_le_bytes());
        c[40..44].copy_from_slice(&d10.to_le_bytes());
        c[44..48].copy_from_slice(&d11.to_le_bytes());
        c[48..52].copy_from_slice(&d12.to_le_bytes());
        c
    }

    impl Rig {
        fn w(&mut self, off: u64, size: usize, v: u64) {
            self.dev.bar_write(0, off, size, v);
        }
        fn r(&mut self, off: u64, size: usize) -> u64 {
            self.dev.bar_read(0, off, size)
        }
        fn enable(&mut self) {
            self.w(REG_AQA, 4, 15 | 15 << 16);
            self.w(REG_ASQ, 8, ASQ);
            self.w(REG_ACQ, 8, ACQ);
            self.w(REG_CC, 4, u64::from(CC_EN | 6 << 16 | 4 << 20));
        }
        /// Soumet une commande d'administration et renvoie (statut sans phase, résultat).
        fn admin(&mut self, n: u16, c: [u8; 64]) -> (u16, u32) {
            self.mem.write(ASQ + u64::from(n) * 64, &c);
            self.w(DOORBELL_OFF, 4, u64::from(n) + 1);
            self.dev.process_pending();
            let e = ACQ + u64::from(n) * 16;
            let sw = self.mem.read_u16(e + 14).unwrap();
            assert_eq!(sw & 1, 1, "phase");
            assert_eq!(
                self.mem.read_u16(e + 12).unwrap(),
                c[2] as u16 | (c[3] as u16) << 8
            );
            self.w(DOORBELL_OFF + 4, 4, u64::from(n) + 1);
            (sw >> 1, self.mem.read_u32(e).unwrap())
        }
        fn io_queues(&mut self, vector: u16) {
            let (st, _) = self.admin(
                0,
                cmd(
                    0x05,
                    1,
                    0,
                    IOCQ,
                    0,
                    15 << 16 | 1,
                    u32::from(vector) << 16 | 3,
                    0,
                ),
            );
            assert_eq!(st, 0);
            let (st, _) = self.admin(1, cmd(0x01, 2, 0, IOSQ, 0, 15 << 16 | 1, 1 << 16 | 1, 0));
            assert_eq!(st, 0);
        }
        fn io(&mut self, slot: u16, c: [u8; 64]) -> u16 {
            self.mem.write(IOSQ + u64::from(slot) * 64, &c);
            self.w(DOORBELL_OFF + 8, 4, u64::from(slot) + 1);
            self.dev.process_pending();
            let sw = self.mem.read_u16(IOCQ + u64::from(slot) * 16 + 14).unwrap();
            self.w(DOORBELL_OFF + 12, 4, u64::from(slot) + 1);
            sw >> 1
        }
    }

    #[test]
    fn registres_et_activation() {
        let mut r = rig(false, 512, 128);
        assert_eq!(r.r(REG_CAP, 8) & 0xffff, u64::from(MQES));
        assert_eq!(r.r(REG_CAP, 8) >> 37 & 1, 1, "jeu de commandes NVM");
        assert_eq!(r.r(REG_VS, 4), u64::from(VS));
        assert_eq!(r.r(REG_CSTS, 4), 0);
        r.enable();
        assert_eq!(r.r(REG_CSTS, 4), 1, "RDY");
        // Désactivation : RDY retombe.
        r.w(REG_CC, 4, 0);
        assert_eq!(r.r(REG_CSTS, 4), 0);
        // Activation sans files d'administration : défaut du contrôleur.
        let mut r2 = rig(false, 512, 128);
        r2.w(REG_CC, 4, 1);
        assert_eq!(r2.r(REG_CSTS, 4) & 2, 2, "CFS");
    }

    #[test]
    fn identify() {
        let mut r = rig(false, 512, 128);
        r.enable();
        let (st, _) = r.admin(0, cmd(0x06, 7, 0, BUF, 0, 1, 0, 0));
        assert_eq!(st, 0);
        let mut d = vec![0u8; 4096];
        r.mem.read(BUF, &mut d);
        assert_eq!(&d[0..2], &0x1b36u16.to_le_bytes());
        assert_eq!(&d[4..14], b"FVTEST0001");
        assert_eq!(d[512], 0x66);
        assert_eq!(d[513], 0x44);
        assert_eq!(d[77], MDTS);
        assert_eq!(u32::from_le_bytes(d[516..520].try_into().unwrap()), 1, "NN");
        // Espace de noms 1 : 128 blocs de 512 octets.
        let (st, _) = r.admin(1, cmd(0x06, 8, 1, BUF, 0, 0, 0, 0));
        assert_eq!(st, 0);
        r.mem.read(BUF, &mut d);
        assert_eq!(u64::from_le_bytes(d[0..8].try_into().unwrap()), 128);
        assert_eq!(d[128 + 2], 9, "LBADS 2^9");
        // Liste des espaces actifs.
        r.admin(2, cmd(0x06, 9, 0, BUF, 0, 2, 0, 0));
        r.mem.read(BUF, &mut d);
        assert_eq!(u32::from_le_bytes(d[0..4].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(d[4..8].try_into().unwrap()), 0);
        // Espace de noms inexistant et CNS inconnu.
        let (st, _) = r.admin(3, cmd(0x06, 10, 5, BUF, 0, 0, 0, 0));
        assert_eq!(st & 0xff, SC_INVALID_NS);
        let (st, _) = r.admin(4, cmd(0x06, 11, 0, BUF, 0, 0x7f, 0, 0));
        assert_eq!(st & 0xff, SC_INVALID_FIELD);
        // Opcode inconnu.
        let (st, _) = r.admin(5, cmd(0x7f, 12, 0, 0, 0, 0, 0, 0));
        assert_eq!(st & 0xff, SC_INVALID_OPCODE);
    }

    #[test]
    fn blocs_de_2048_pour_une_iso() {
        let mut r = rig(true, 2048, 128);
        r.enable();
        r.admin(0, cmd(0x06, 1, 1, BUF, 0, 0, 0, 0));
        assert_eq!(r.mem.read_u64(BUF), Some(32), "128 x 512 = 32 x 2048");
        let mut d = [0u8; 1];
        r.mem.read(BUF + 128 + 2, &mut d);
        assert_eq!(d[0], 11, "LBADS 2^11");
    }

    #[test]
    fn features_et_files() {
        let mut r = rig(false, 512, 128);
        r.enable();
        // Nombre de files : 4 demandées (3 en base 0) -> 3 accordées.
        let (st, v) = r.admin(0, cmd(0x09, 1, 0, 0, 0, 7, 3 | 3 << 16, 0));
        assert_eq!((st, v), (0, 3 | 3 << 16));
        let (_, v) = r.admin(1, cmd(0x0a, 2, 0, 0, 0, 7, 0, 0));
        assert_eq!(v, 3 | 3 << 16);
        // Fonction inconnue.
        let (st, _) = r.admin(2, cmd(0x09, 3, 0, 0, 0, 0xee, 0, 0));
        assert_eq!(st & 0xff, SC_INVALID_FIELD);
        // File SQ avant CQ : refusée ; identifiants invalides.
        let (st, _) = r.admin(3, cmd(0x01, 4, 0, IOSQ, 0, 15 << 16 | 1, 1 << 16 | 1, 0));
        assert_eq!(st >> 8 & 3, 1, "type spécifique à la commande");
        assert_eq!(st & 0xff, SC_INVALID_CQ);
        let (st, _) = r.admin(4, cmd(0x05, 5, 0, IOCQ, 0, 15 << 16, 3, 0));
        assert_eq!(st & 0xff, SC_INVALID_QID, "qid 0");
        let (st, _) = r.admin(5, cmd(0x05, 6, 0, IOCQ, 0, 15 << 16 | 1, 99 << 16 | 3, 0));
        assert_eq!(st & 0xff, SC_INVALID_VECTOR);
        let (st, _) = r.admin(6, cmd(0x05, 7, 0, IOCQ, 0, 1 << 16 | 1, 3, 0));
        assert_eq!(st, 0, "2 entrées : valide");
        // Suppression : CQ encore utilisée -> refus après création d'une SQ.
        let (st, _) = r.admin(7, cmd(0x01, 8, 0, IOSQ, 0, 1 << 16 | 1, 1 << 16 | 1, 0));
        assert_eq!(st, 0);
        let (st, _) = r.admin(8, cmd(0x04, 9, 0, 0, 0, 1, 0, 0));
        assert_ne!(st, 0, "CQ utilisée par une SQ");
        let (st, _) = r.admin(9, cmd(0x00, 10, 0, 0, 0, 1, 0, 0));
        assert_eq!(st, 0);
        let (st, _) = r.admin(10, cmd(0x04, 11, 0, 0, 0, 1, 0, 0));
        assert_eq!(st, 0);
    }

    #[test]
    fn lecture_ecriture_flush_et_prp() {
        let mut r = rig(false, 512, 4096);
        r.enable();
        r.io_queues(0);
        // Lecture d'un bloc (LBA 3) : premier octet 0xa5, deuxième = numéro.
        assert_eq!(r.io(0, cmd(0x02, 1, 1, BUF, 0, 3, 0, 0)), 0);
        let mut b = [0u8; 2];
        r.mem.read(BUF, &mut b);
        assert_eq!(b, [0xa5, 3]);
        // Lecture de 8 blocs avec liste PRP (4 Kio = 8 blocs, 2 pages : PRP1 + PRP2 direct).
        assert_eq!(r.io(1, cmd(0x02, 2, 1, BUF, BUF + 0x1000, 8, 0, 15)), 0);
        let mut c = [0u8; 2];
        r.mem.read(BUF + 512 * 15, &mut c);
        assert_eq!(c, [0xa5, 23]);
        // Écriture de 2 blocs puis relecture (liste PRP : 3 pages = 12 Kio -> 24 blocs).
        let list = RAM + 0x20_0000;
        let pages = [RAM + 0x30_0000, RAM + 0x30_1000, RAM + 0x30_2000];
        r.mem.write_u32(pages[0], 0x1111_1111);
        r.mem.write_u32(pages[1], 0x2222_2222);
        r.mem.write_u32(pages[2], 0x3333_3333);
        r.mem.write(list, &pages[1].to_le_bytes());
        r.mem.write(list + 8, &pages[2].to_le_bytes());
        assert_eq!(r.io(2, cmd(0x01, 3, 1, pages[0], list, 100, 0, 23)), 0);
        assert_eq!(r.io(3, cmd(0x00, 4, 1, 0, 0, 0, 0, 0)), 0, "flush");
        assert_eq!(r.io(4, cmd(0x02, 5, 1, BUF, BUF + 0x1000, 108, 0, 7)), 0);
        assert_eq!(r.mem.read_u32(BUF), Some(0x2222_2222), "bloc 108 = page 1");
        // Hors limites et opcode invalide.
        assert_eq!(
            r.io(5, cmd(0x02, 6, 1, BUF, 0, 4096, 0, 0)) & 0xff,
            SC_LBA_RANGE
        );
        assert_eq!(
            r.io(6, cmd(0x7e, 7, 1, 0, 0, 0, 0, 0)) & 0xff,
            SC_INVALID_OPCODE
        );
        assert_eq!(
            r.io(7, cmd(0x02, 8, 9, BUF, 0, 0, 0, 0)) & 0xff,
            SC_INVALID_NS
        );
        // PRP2 non alignée.
        assert_eq!(
            r.io(8, cmd(0x02, 9, 1, BUF, BUF + 0x1004, 0, 0, 15)) & 0xff,
            SC_PRP_OFFSET
        );
    }

    #[test]
    fn prp_liste_qui_boucle_refusee() {
        let mut r = rig(false, 512, 4096);
        r.enable();
        r.io_queues(0);
        // Une entrée seule en fin de page, qui se désigne elle-même comme liste suivante.
        let list = RAM + 0x40_0ff8;
        r.mem.write(list, &list.to_le_bytes());
        assert_eq!(
            r.io(0, cmd(0x02, 1, 1, BUF, list, 0, 0, 255)) & 0xff,
            SC_DATA_TRANSFER
        );
    }

    #[test]
    fn prp_avec_chainage_de_listes() {
        let mut r = rig(false, 512, 4096);
        r.enable();
        r.io_queues(0);
        // 64 pages (256 Kio) dépassent MDTS : refus.
        assert_eq!(
            r.io(0, cmd(0x02, 1, 1, BUF, BUF + 0x1000, 0, 0, 511)) & 0xff,
            SC_INVALID_FIELD
        );
        // 32 pages (128 Kio) = 256 blocs, avec une liste décalée vers la fin d'une page
        // (3 entrées dans la première page, la dernière chaîne vers la page suivante).
        let list1 = RAM + 0x40_0000 + 0x1000 - 24;
        let list2 = RAM + 0x41_0000;
        let data: Vec<u64> = (0..32).map(|i| RAM + 0x50_0000 + i * 0x1000).collect();
        // PRP1 = data[0] ; liste : data[1], data[2], -> chaîne vers list2 ; list2 : data[3..32].
        r.mem.write(list1, &data[1].to_le_bytes());
        r.mem.write(list1 + 8, &data[2].to_le_bytes());
        r.mem.write(list1 + 16, &list2.to_le_bytes());
        for (i, d) in data[3..].iter().enumerate() {
            r.mem.write(list2 + i as u64 * 8, &d.to_le_bytes());
        }
        assert_eq!(r.io(1, cmd(0x02, 2, 1, data[0], list1, 0, 0, 255)), 0);
        for (i, d) in data.iter().enumerate() {
            let mut b = [0u8; 2];
            r.mem.read(*d, &mut b);
            assert_eq!(b, [0xa5, (i * 8) as u8], "page {i}");
        }
    }

    #[test]
    fn liberation_de_place() {
        use std::os::unix::fs::MetadataExt;
        // 4 Mio de données, blocs de 512 octets.
        let sectors = 8192u64;
        let mut r = rig(false, 512, sectors);
        r.enable();
        r.io_queues(0);
        let path = r._dir.path().join("d.img");
        let used = || std::fs::metadata(&path).unwrap().blocks() * 512;
        let data = || std::fs::read(&path).unwrap();
        let (before, full) = (data(), used());
        let trim = |r: &mut Rig, slot, ranges: &[(u64, u32)], ad: u32| {
            for (i, (slba, nlb)) in ranges.iter().enumerate() {
                let at = BUF + i as u64 * 16;
                r.mem.write_u32(at, 0);
                r.mem.write_u32(at + 4, *nlb);
                r.mem.write(at + 8, &slba.to_le_bytes());
            }
            r.io(
                slot,
                cmd(0x09, 9, 1, BUF, 0, ranges.len() as u32 - 1, ad, 0),
            )
        };
        // Sans l'attribut « Deallocate » : simple conseil, rien ne change.
        assert_eq!(trim(&mut r, 0, &[(0, 4096)], 0), 0);
        assert!(data() == before && used() == full);
        // Morceaux qui se touchent, dans le désordre et mal alignés : réunis, bords intacts.
        assert_eq!(trim(&mut r, 1, &[(2049, 2048), (5, 2044)], 4), 0);
        let d = data();
        assert_eq!(d.len() as u64, sectors * 512);
        assert!(d[8 * 512..4096 * 512].iter().all(|&b| b == 0));
        assert_eq!(d[..8 * 512], before[..8 * 512]);
        assert_eq!(d[4096 * 512..], before[4096 * 512..]);
        assert!(used() <= full - 2 * 1024 * 1024 + 8192, "{} {full}", used());
        // Hors du disque : refusé en entier.
        let st = trim(&mut r, 2, &[(4096, 8), (sectors - 1, 2)], 4);
        assert_eq!(st & 0xff, SC_LBA_RANGE);
        let st = trim(&mut r, 3, &[(u64::MAX, 2)], 4);
        assert_eq!(st & 0xff, SC_LBA_RANGE);
        assert!(data() == d);
        // Write Zeroes, avec puis sans libération : bords compris, voisins intacts.
        for (slot, at, deac) in [(4, 5000u32, 1 << 25), (5, 6000, 0)] {
            assert_eq!(r.io(slot, cmd(0x08, 10, 1, 0, 0, at, 0, 99 | deac)), 0);
            let (a, b) = (at as usize * 512, (at as usize + 100) * 512);
            let now = data();
            assert!(now[a..b].iter().all(|&x| x == 0));
            assert_eq!(now[a - 512..a], before[a - 512..a]);
            assert_eq!(now[b..b + 512], before[b..b + 512]);
        }
        let st = r.io(6, cmd(0x08, 10, 1, 0, 0, sectors as u32 - 1, 0, 1));
        assert_eq!(st & 0xff, SC_LBA_RANGE);
        // Disque en lecture seule.
        let mut ro = rig(true, 512, 64);
        ro.enable();
        ro.io_queues(0);
        assert_eq!(trim(&mut ro, 0, &[(0, 64)], 4), status(0, SC_READ_ONLY));
    }

    #[test]
    fn lecture_seule() {
        let mut r = rig(true, 2048, 4096);
        r.enable();
        r.io_queues(0);
        assert_eq!(r.io(0, cmd(0x02, 1, 1, BUF, 0, 1, 0, 0)), 0);
        let mut b = [0u8; 2];
        r.mem.read(BUF, &mut b);
        assert_eq!(b, [0xa5, 1], "bloc 1 de 2048");
        assert_eq!(
            r.io(1, cmd(0x01, 2, 1, BUF, 0, 1, 0, 0)) & 0xff,
            SC_READ_ONLY
        );
        assert_eq!(
            r.io(2, cmd(0x00, 3, 1, 0, 0, 0, 0, 0)),
            0,
            "flush sans effet"
        );
    }

    #[test]
    fn interruption_intx_niveau() {
        let mut r = rig(false, 512, 128);
        r.enable();
        r.io_queues(0);
        // Après les deux commandes d'administration, les têtes de CQ ont été avancées : ligne basse.
        assert!(!r.line.0.load(Ordering::SeqCst));
        r.mem.write(IOSQ, &cmd(0x02, 1, 1, BUF, 0, 0, 0, 0));
        r.w(DOORBELL_OFF + 8, 4, 1);
        r.dev.process_pending();
        assert!(
            r.line.0.load(Ordering::SeqCst),
            "complétion non lue : ligne haute"
        );
        // Masquée par INTMS.
        r.w(REG_INTMS, 4, 1);
        assert!(!r.line.0.load(Ordering::SeqCst));
        r.w(REG_INTMC, 4, 1);
        assert!(r.line.0.load(Ordering::SeqCst));
        // La tête de CQ rattrape la queue : retombe.
        r.w(DOORBELL_OFF + 12, 4, 1);
        assert!(!r.line.0.load(Ordering::SeqCst));
        assert_eq!(r.sink.n.load(Ordering::SeqCst), 0, "pas de MSI-X");
    }

    #[test]
    fn interruption_msix() {
        let mut r = rig(false, 512, 128);
        // Programme le vecteur 2 et active MSI-X par la configuration PCI.
        r.w(MSIX_TABLE_OFF + 2 * 16, 8, 0x0801_0040);
        r.w(MSIX_TABLE_OFF + 2 * 16 + 8, 4, 930);
        r.w(MSIX_TABLE_OFF + 2 * 16 + 12, 4, 0);
        r.dev
            .cfg
            .write(r.dev.msix_cap + 2, 2, 0x8000 | (MSIX_VECTORS as u32 - 1));
        r.dev.config_written();
        r.enable();
        r.io_queues(2);
        let before = r.sink.n.load(Ordering::SeqCst);
        r.mem.write(IOSQ, &cmd(0x02, 1, 1, BUF, 0, 0, 0, 0));
        r.w(DOORBELL_OFF + 8, 4, 1);
        r.dev.process_pending();
        assert_eq!(r.sink.n.load(Ordering::SeqCst), before + 1);
        assert_eq!(*r.sink.last.lock().unwrap(), Some((0x0801_0040, 930)));
        assert!(!r.line.0.load(Ordering::SeqCst), "INTx inactif en MSI-X");
    }

    #[test]
    fn file_de_completion_pleine_et_phase() {
        let mut r = rig(false, 512, 128);
        r.enable();
        // CQ de 2 entrées : une seule complétion en attente à la fois ; la phase s'inverse.
        let (st, _) = r.admin(0, cmd(0x05, 1, 0, IOCQ, 0, 1 << 16 | 1, 3, 0));
        assert_eq!(st, 0);
        r.admin(1, cmd(0x01, 2, 0, IOSQ, 0, 7 << 16 | 1, 1 << 16 | 1, 0));
        for i in 0..2u16 {
            r.mem.write(
                IOSQ + u64::from(i) * 64,
                &cmd(0x02, 10 + i, 1, BUF, 0, 0, 0, 0),
            );
        }
        r.w(DOORBELL_OFF + 8, 4, 2);
        r.dev.process_pending();
        // Une seule complétion publiée (taille 2 : pleine avec 1 entrée).
        assert_eq!(r.mem.read_u16(IOCQ + 12), Some(10));
        assert_eq!(
            r.mem.read_u16(IOCQ + 16 + 12),
            Some(0),
            "pas encore la seconde"
        );
        r.w(DOORBELL_OFF + 12, 4, 1); // tête = 1 : libère
        r.dev.process_pending();
        assert_eq!(r.mem.read_u16(IOCQ + 16 + 12), Some(11));
        // Troisième commande : la phase de la file a changé au tour suivant.
        r.w(DOORBELL_OFF + 12, 4, 0);
        r.mem
            .write(IOSQ + 2 * 64, &cmd(0x02, 12, 1, BUF, 0, 0, 0, 0));
        r.w(DOORBELL_OFF + 8, 4, 3);
        r.dev.process_pending();
        assert_eq!(r.mem.read_u16(IOCQ + 12), Some(12));
        assert_eq!(r.mem.read_u16(IOCQ + 14).unwrap() & 1, 0, "phase inversée");
    }

    #[test]
    fn configuration_pci() {
        let r = rig(false, 512, 128);
        assert_eq!(r.dev.cfg.read(0, 4), 0x0010_1b36);
        assert_eq!(r.dev.cfg.read(8, 4) >> 8, 0x01_0802, "classe NVMe");
        let cap = r.dev.cfg.read(0x34, 1) as usize;
        assert_eq!(r.dev.cfg.read(cap, 1), 0x11, "MSI-X");
        assert_eq!(r.dev.cfg.read(cap + 2, 2), MSIX_VECTORS as u32 - 1);
    }

    #[test]
    fn thread_d_es_reel() {
        // Avec le vrai thread : une écriture de sonnette suffit, la complétion apparaît seule.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("d.img");
        std::fs::write(&p, vec![7u8; 512 * 64]).unwrap();
        let file = std::fs::File::open(&p).unwrap();
        let mem = Arc::new(GuestMemory::new(RAM, 8 << 20).unwrap());
        let mut dev = Nvme::new(
            Namespace::new(file, true, 512).unwrap(),
            mem.clone(),
            Arc::new(Line::default()),
            Arc::new(Sink::default()),
            "THREADTEST",
        );
        dev.bar_write(0, REG_AQA, 4, 15 | 15 << 16);
        dev.bar_write(0, REG_ASQ, 8, ASQ);
        dev.bar_write(0, REG_ACQ, 8, ACQ);
        dev.bar_write(0, REG_CC, 4, 1);
        mem.write(ASQ, &cmd(0x06, 42, 1, BUF, 0, 0, 0, 0));
        dev.bar_write(0, DOORBELL_OFF, 4, 1);
        let t = std::time::Instant::now();
        while mem.read_u16(ACQ + 12) != Some(42) && t.elapsed().as_secs() < 5 {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(mem.read_u16(ACQ + 12), Some(42));
        assert_eq!(mem.read_u64(BUF), Some(64));
        drop(dev); // arrêt propre du thread
    }

    #[test]
    fn etat_aller_retour_files_phase_et_guichets() {
        use crate::pci::PciDevice;
        use crate::snap::{SnapReader, SnapWriter};
        let mut a = rig(false, 512, 128);
        a.enable();
        a.io_queues(0);
        // Une lecture d'E/S pour faire avancer files, guichets et phase.
        let st = a.io(0, cmd(0x02, 3, 1, BUF, 0, 3, 0, 0));
        assert_eq!(st, 0);
        let mut w = SnapWriter::new();
        PciDevice::save_state(&a.dev, &mut w);
        let bytes = w.into_bytes();
        let mut b = rig(false, 512, 128);
        PciDevice::load_state(&mut b.dev, &mut SnapReader::new(&bytes)).unwrap();
        for off in [REG_CC, REG_CSTS, REG_AQA, REG_ASQ, REG_ACQ] {
            assert_eq!(a.r(off, 8), b.r(off, 8), "registre {off:#x}");
        }
        // La seconde machine reprend là où la première s'est arrêtée : même mémoire invité.
        let mut raw = vec![0u8; 8 << 20];
        a.mem.read(RAM, &mut raw);
        b.mem.write(RAM, &raw);
        let st = b.io(1, cmd(0x02, 4, 1, BUF, 0, 1, 0, 0));
        assert_eq!(st, 0, "E/S après restauration");
        // Un état d'un autre disque est refusé.
        let mut c = rig(false, 512, 256);
        assert!(PciDevice::load_state(&mut c.dev, &mut SnapReader::new(&bytes)).is_err());
    }

    /// Le pilote coupe le contrôleur pendant une commande : RDY ne tombe qu'à la fin de celle-ci, et
    /// sa complétion n'atterrit pas dans les files de la séance suivante.
    #[test]
    fn coupure_pendant_une_commande() {
        let mut r = rig(false, 512, 64);
        r.enable();
        let old = {
            let mut c = r.dev.inner.ctrl.lock().unwrap();
            c.busy = Some(0);
            c.generation
        };
        r.w(REG_CC, 4, 0);
        assert_eq!(r.r(REG_CSTS, 4) & u64::from(CSTS_RDY), u64::from(CSTS_RDY));
        r.dev.inner.complete(0, 0, 7, 0, 0, old);
        assert_eq!(r.r(REG_CSTS, 4) & u64::from(CSTS_RDY), 0);
        r.enable();
        assert_eq!(r.r(REG_CSTS, 4) & u64::from(CSTS_RDY), u64::from(CSTS_RDY));
        r.dev.inner.complete(0, 0, 7, 0, 0, old);
        let c = r.dev.inner.ctrl.lock().unwrap();
        assert_eq!(c.cqs[0].unwrap().tail, 0, "complétion d'avant écartée");
    }

    /// Vidages en attente : la place de leurs complétions est réservée, et ceux d'une séance finie
    /// sont oubliés.
    #[test]
    fn vidages_en_attente() {
        let mut r = rig(false, 512, 64);
        r.enable();
        r.io_queues(0);
        let mut c = r.dev.inner.ctrl.lock().unwrap();
        let generation = c.generation;
        for cid in 0..15 {
            assert!(c.has_room(1), "{cid}");
            c.flushes.push(PendingFlush {
                cqid: 1,
                sqid: 1,
                cid,
                generation,
                hold: None,
            });
        }
        assert!(!c.has_room(1), "file de 16 entrées : 15 utilisables");
        c.sqs[1].as_mut().unwrap().head = 0;
        c.busy = Some(1);
        assert_eq!(c.sq_head(1), 15, "la commande en cours garde sa place");
        c.busy = None;
        assert_eq!(c.sq_head(1), 0);
        c.generation += 1;
        assert!(c.has_room(1));
    }

    /// Avec les vrais fils : écritures ordinaires, FUA et vidages mêlés sont tous complétés, une
    /// fois chacun, et le portail attend les vidages en vol.
    #[test]
    fn vidages_dans_leur_fil() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("d.img");
        std::fs::write(&p, vec![0u8; 512 * 256]).unwrap();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&p)
            .unwrap();
        let mem = Arc::new(GuestMemory::new(RAM, 8 << 20).unwrap());
        let mut dev = Nvme::new(
            Namespace::new(file, false, 512).unwrap(),
            mem.clone(),
            Arc::new(Line::default()),
            Arc::new(Sink::default()),
            "VIDAGES",
        );
        dev.bar_write(0, REG_AQA, 4, 15 | 15 << 16);
        dev.bar_write(0, REG_ASQ, 8, ASQ);
        dev.bar_write(0, REG_ACQ, 8, ACQ);
        dev.bar_write(0, REG_CC, 4, 1);
        let wait = |at: u64| {
            let t = std::time::Instant::now();
            while mem.read_u16(at + 14).unwrap() & 1 == 0 {
                assert!(t.elapsed().as_secs() < 10, "complétion absente");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        mem.write(ASQ, &cmd(0x05, 1, 0, IOCQ, 0, 63 << 16 | 1, 1, 0));
        mem.write(
            ASQ + 64,
            &cmd(0x01, 2, 0, IOSQ, 0, 63 << 16 | 1, 1 << 16 | 1, 0),
        );
        dev.bar_write(0, DOORBELL_OFF, 4, 2);
        wait(ACQ + 16);
        mem.write(BUF, &[0x5a; 512]);
        for i in 0..60u16 {
            let c = match i % 3 {
                0 => cmd(0x01, i, 1, BUF, 0, u32::from(i), 0, 0),
                1 => cmd(0x01, i, 1, BUF, 0, u32::from(i), 0, CDW12_FUA),
                _ => cmd(0x00, i, 1, 0, 0, 0, 0, 0),
            };
            mem.write(IOSQ + u64::from(i) * 64, &c);
        }
        dev.bar_write(0, DOORBELL_OFF + 8, 4, 60);
        wait(IOCQ + 59 * 16);
        let mut seen: Vec<u16> = (0..60)
            .map(|i| {
                let e = IOCQ + i * 16;
                assert_eq!(mem.read_u16(e + 14).unwrap() >> 1, 0, "statut");
                mem.read_u16(e + 12).unwrap()
            })
            .collect();
        seen.sort_unstable();
        assert_eq!(seen, (0..60).collect::<Vec<_>>());
        let disk = std::fs::read(&p).unwrap();
        for i in 0..60 {
            let want = if i % 3 == 2 { 0 } else { 0x5a };
            assert_eq!(disk[i * 512], want, "secteur {i}");
        }
        drop(dev); // arrêt propre des fils
    }
}
