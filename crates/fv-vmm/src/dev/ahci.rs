//! Contrôleur AHCI avec lecteurs de CD-ROM ATAPI (phase 12, jalon 10m).
//!
//! Windows PE ne monte l'image ISO d'installation (système de fichiers UDF) que sur un lecteur
//! de CD-ROM : présentée comme un disque NVMe, elle n'est pas lue par Setup (« un pilote
//! multimédia dont votre ordinateur a besoin est manquant »). `storahci` (pilote de la boîte)
//! et `AtaAtapiPassThru` (EDK2, pour « Press any key to boot from CD ») savent lire un lecteur
//! ATAPI derrière un HBA AHCI : c'est ce que ce module émule, sans pilote supplémentaire.
//!
//! Modèle : HBA de type ICH9 (8086:2922, classe 0x010601, BAR5 de 4 Kio), 1 à 6 ports, un
//! lecteur de CD-ROM en lecture seule par port (blocs de 2048 octets). Les commandes sont
//! exécutées de façon synchrone dans le thread du vCPU qui écrit `PxCI` (une lecture d'ISO est
//! un `pread` du fichier hôte). Interruption INTx niveau (pas de MSI : `storahci` retombe sur
//! la ligne). Commandes ATA : IDENTIFY PACKET DEVICE, PACKET, DEVICE RESET, SET FEATURES et
//! quelques commandes d'alimentation ; commandes SCSI (MMC) : TEST UNIT READY, REQUEST SENSE,
//! INQUIRY, MODE SENSE (6/10), START STOP UNIT, PREVENT/ALLOW, READ CAPACITY, READ (10/12),
//! READ TOC, GET CONFIGURATION, GET EVENT STATUS NOTIFICATION, READ DISC INFORMATION.
//! Pas de NCQ, pas de multiplicateur de ports, pas d'écriture (support en lecture seule).

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::Arc;

use crate::bus::IrqLine;
use crate::mem::GuestMemory;
use crate::pci::{ConfigSpace, PciDevice, CMD_INTX_DISABLE};
use crate::snap::{SnapReader, SnapResult, SnapWriter};

/// Taille de secteur d'un CD-ROM de données.
pub const CD_SECTOR: u64 = 2048;
/// Nombre maximal de ports (un lecteur chacun).
pub const MAX_PORTS: usize = 6;

const BAR5_SIZE: u64 = 0x1000;
const PORT_BASE: u64 = 0x100;
const PORT_STRIDE: u64 = 0x80;

// Registres généraux du HBA.
const REG_CAP: u64 = 0x00;
const REG_GHC: u64 = 0x04;
const REG_IS: u64 = 0x08;
const REG_PI: u64 = 0x0c;
const REG_VS: u64 = 0x10;
const REG_CCC_CTL: u64 = 0x14;
const REG_CCC_PORTS: u64 = 0x18;
const REG_EM_LOC: u64 = 0x1c;
const REG_EM_CTL: u64 = 0x20;
const REG_CAP2: u64 = 0x24;
const REG_BOHC: u64 = 0x28;

const GHC_HR: u32 = 1;
const GHC_IE: u32 = 1 << 1;
const GHC_AE: u32 = 1 << 31;

// CAP : 64 bits (S64A), AHCI seul (SAM), 32 emplacements de commande, 3 Gbit/s.
const CAP_FIXED: u32 = 1 << 31 | 1 << 18 | 31 << 8 | 2 << 20;

// Registres d'un port.
const P_CLB: u64 = 0x00;
const P_CLBU: u64 = 0x04;
const P_FB: u64 = 0x08;
const P_FBU: u64 = 0x0c;
const P_IS: u64 = 0x10;
const P_IE: u64 = 0x14;
const P_CMD: u64 = 0x18;
const P_TFD: u64 = 0x20;
const P_SIG: u64 = 0x24;
const P_SSTS: u64 = 0x28;
const P_SCTL: u64 = 0x2c;
const P_SERR: u64 = 0x30;
const P_SACT: u64 = 0x34;
const P_CI: u64 = 0x38;
const P_SNTF: u64 = 0x3c;
const P_FBS: u64 = 0x40;

const CMD_ST: u32 = 1;
const CMD_SUD: u32 = 1 << 1;
const CMD_POD: u32 = 1 << 2;
const CMD_CLO: u32 = 1 << 3;
const CMD_FRE: u32 = 1 << 4;
const CMD_FR: u32 = 1 << 14;
const CMD_CR: u32 = 1 << 15;

// PxIS.
const IS_DHRS: u32 = 1;
const IS_PSS: u32 = 1 << 1;
const IS_DPS: u32 = 1 << 5;
const IS_TFES: u32 = 1 << 30;

const SIG_ATAPI: u32 = 0xeb14_0101;
const SIG_NONE: u32 = 0xffff_ffff;
const SSTS_PRESENT: u32 = 0x113;
/// Statut ATA : DRDY | DSC.
const ST_READY: u8 = 0x50;
const ST_ERR: u8 = 0x01;
const ST_DRQ: u8 = 0x08;

/// Clé de sens SCSI : ILLEGAL REQUEST.
const SK_ILLEGAL: u8 = 5;

/// Un lecteur de CD-ROM : un fichier ISO en lecture seule.
pub struct Cd {
    file: Arc<File>,
    pub blocks: u64,
}

impl Cd {
    pub fn new(file: File) -> std::io::Result<Self> {
        let len = file.metadata()?.len();
        Ok(Self {
            file: Arc::new(file),
            blocks: len / CD_SECTOR,
        })
    }

    /// Zone du fichier occupée par `count` blocs à partir de `lba` ; `None` hors du disque. Les
    /// octets sont lus par blocs au moment du transfert : rien n'est alloué à cette taille.
    fn extent(&self, lba: u64, count: u64) -> Option<(Arc<File>, u64, u64)> {
        if lba >= self.blocks || count > self.blocks - lba {
            return None;
        }
        Some((self.file.clone(), lba * CD_SECTOR, count * CD_SECTOR))
    }
}

/// Taille maximale d'un tampon de transfert.
const CHUNK: usize = 1 << 20;

/// Résultat de l'exécution d'une commande.
struct Outcome {
    /// Octets à transférer vers l'invité.
    data: Vec<u8>,
    /// Ou bien zone du disque à transférer : fichier, décalage, longueur (bornée par le PRDT).
    disc: Option<(Arc<File>, u64, usize)>,
    /// Statut ATA et registre d'erreur du FIS D2H final.
    status: u8,
    error: u8,
    /// Transfert PIO (FIS PIO Setup) plutôt que DMA.
    pio: bool,
}

impl Outcome {
    fn ok(data: Vec<u8>, pio: bool) -> Self {
        Self {
            data,
            disc: None,
            status: ST_READY,
            error: 0,
            pio,
        }
    }
    fn abort() -> Self {
        Self {
            data: Vec::new(),
            disc: None,
            status: ST_READY | ST_ERR,
            error: 0x04,
            pio: false,
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Sense {
    key: u8,
    asc: u8,
    ascq: u8,
}

struct Port {
    cd: Option<Cd>,
    clb: u64,
    fb: u64,
    is: u32,
    ie: u32,
    cmd: u32,
    tfd: u32,
    sig: u32,
    ssts: u32,
    sctl: u32,
    serr: u32,
    ci: u32,
    sense: Sense,
}

impl Port {
    fn new(cd: Option<Cd>) -> Self {
        let mut p = Self {
            cd,
            clb: 0,
            fb: 0,
            is: 0,
            ie: 0,
            cmd: 0,
            tfd: 0,
            sig: 0,
            ssts: 0,
            sctl: 0,
            serr: 0,
            ci: 0,
            sense: Sense::default(),
        };
        p.reset();
        p
    }

    /// Réinitialisation du port (reset du HBA, COMRESET) : état d'un lecteur qui vient de
    /// s'annoncer (signature ATAPI dans le FIS D2H reçu).
    fn reset(&mut self) {
        self.clb = 0;
        self.fb = 0;
        self.is = 0;
        self.ie = 0;
        self.cmd = CMD_SUD | CMD_POD;
        self.sctl = 0;
        self.serr = 0;
        self.ci = 0;
        self.sense = Sense::default();
        self.dev_reset();
    }

    fn dev_reset(&mut self) {
        if self.cd.is_some() {
            self.tfd = 0x0100 | u32::from(ST_READY);
            self.sig = SIG_ATAPI;
            self.ssts = SSTS_PRESENT;
        } else {
            self.tfd = 0x7f;
            self.sig = SIG_NONE;
            self.ssts = 0;
        }
    }

    fn cmd_reg(&self) -> u32 {
        let mut v = self.cmd & (CMD_ST | CMD_SUD | CMD_POD | CMD_FRE);
        if v & CMD_ST != 0 {
            v |= CMD_CR;
        }
        if v & CMD_FRE != 0 {
            v |= CMD_FR;
        }
        v
    }
}

/// Contrôleur AHCI PCI.
pub struct Ahci {
    cfg: ConfigSpace,
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    ghc: u32,
    ports: Vec<Port>,
    intx_disabled: bool,
}

impl Ahci {
    /// Un port par lecteur (de 1 à [`MAX_PORTS`]).
    pub fn new(cds: Vec<Cd>, mem: Arc<GuestMemory>, irq: Arc<dyn IrqLine>) -> Self {
        assert!(!cds.is_empty() && cds.len() <= MAX_PORTS);
        let mut cfg = ConfigSpace::new(0x8086, 0x2922, 0x01_0601, 2, (0x1af4, 0x1100));
        cfg.add_mem_bar(5, BAR5_SIZE, false, false);
        Self {
            cfg,
            mem,
            irq,
            ghc: GHC_AE,
            ports: cds.into_iter().map(|c| Port::new(Some(c))).collect(),
            intx_disabled: false,
        }
    }

    fn cap(&self) -> u32 {
        CAP_FIXED | (self.ports.len() as u32 - 1)
    }

    fn pi(&self) -> u32 {
        (1u32 << self.ports.len()) - 1
    }

    /// Bits de `IS` du HBA : un par port dont `PxIS & PxIE` n'est pas nul.
    fn hba_is(&self) -> u32 {
        self.ports
            .iter()
            .enumerate()
            .filter(|(_, p)| p.is & p.ie != 0)
            .fold(0, |a, (i, _)| a | 1 << i)
    }

    fn refresh_irq(&self) {
        let level = self.ghc & GHC_IE != 0 && self.hba_is() != 0 && !self.intx_disabled;
        self.irq.set_level(level);
    }

    fn hba_reset(&mut self) {
        self.ghc = GHC_AE;
        for p in &mut self.ports {
            p.reset();
        }
        self.refresh_irq();
    }

    fn reg_read32(&self, off: u64) -> u32 {
        if off >= PORT_BASE {
            let n = ((off - PORT_BASE) / PORT_STRIDE) as usize;
            let r = (off - PORT_BASE) % PORT_STRIDE;
            return self.ports.get(n).map_or(0, |p| match r {
                P_CLB => p.clb as u32,
                P_CLBU => (p.clb >> 32) as u32,
                P_FB => p.fb as u32,
                P_FBU => (p.fb >> 32) as u32,
                P_IS => p.is,
                P_IE => p.ie,
                P_CMD => p.cmd_reg(),
                P_TFD => p.tfd,
                P_SIG => p.sig,
                P_SSTS => p.ssts,
                P_SCTL => p.sctl,
                P_SERR => p.serr,
                P_SACT | P_SNTF | P_FBS => 0,
                P_CI => p.ci,
                _ => 0,
            });
        }
        match off {
            REG_CAP => self.cap(),
            REG_GHC => self.ghc,
            REG_IS => self.hba_is(),
            REG_PI => self.pi(),
            REG_VS => 0x0001_0100,
            REG_CCC_CTL | REG_CCC_PORTS | REG_EM_LOC | REG_EM_CTL | REG_CAP2 | REG_BOHC => 0,
            _ => 0,
        }
    }

    fn reg_write32(&mut self, off: u64, v: u32) {
        if off >= PORT_BASE {
            let n = ((off - PORT_BASE) / PORT_STRIDE) as usize;
            let r = (off - PORT_BASE) % PORT_STRIDE;
            if n < self.ports.len() {
                self.port_write(n, r, v);
            }
            return;
        }
        match off {
            REG_GHC => {
                if v & GHC_HR != 0 {
                    self.hba_reset();
                } else {
                    self.ghc = GHC_AE | (v & GHC_IE);
                }
                self.refresh_irq();
            }
            // IS du HBA : écriture de 1 = acquittement des ports concernés (PxIS à effacer
            // d'abord ; ici le bit se recalcule depuis PxIS, on efface donc PxIS).
            REG_IS => {
                for (i, p) in self.ports.iter_mut().enumerate() {
                    if v & (1 << i) != 0 {
                        p.is &= !p.ie;
                    }
                }
                self.refresh_irq();
            }
            _ => {}
        }
    }

    fn port_write(&mut self, n: usize, r: u64, v: u32) {
        let p = &mut self.ports[n];
        match r {
            P_CLB => p.clb = (p.clb & !0xffff_ffff) | u64::from(v & !0x3ff),
            P_CLBU => p.clb = (p.clb & 0xffff_ffff) | u64::from(v) << 32,
            P_FB => p.fb = (p.fb & !0xffff_ffff) | u64::from(v & !0xff),
            P_FBU => p.fb = (p.fb & 0xffff_ffff) | u64::from(v) << 32,
            P_IS => {
                p.is &= !v;
                self.refresh_irq();
            }
            P_IE => {
                p.ie = v;
                self.refresh_irq();
            }
            P_CMD => {
                let was_st = p.cmd & CMD_ST != 0;
                p.cmd = v & (CMD_ST | CMD_SUD | CMD_POD | CMD_FRE);
                if v & CMD_CLO != 0 {
                    // Annule le « occupé » du périphérique (PxTFD.BSY/DRQ).
                    p.tfd &= !u32::from(0x80 | ST_DRQ);
                }
                if was_st && v & CMD_ST == 0 {
                    p.ci = 0;
                }
                if !was_st && v & CMD_ST != 0 && p.ci != 0 {
                    self.run_commands(n);
                }
            }
            P_SCTL => {
                // DET = 1 : COMRESET, le lecteur se ré-annonce (signature dans PxSIG).
                if v & 0xf == 1 {
                    p.dev_reset();
                    if p.cd.is_some() {
                        p.serr |= 1 << 26; // DIAG.X : FIS D2H reçu après COMRESET
                    }
                }
                p.sctl = v;
            }
            P_SERR => p.serr &= !v,
            P_CI => {
                p.ci |= v;
                if p.cmd & CMD_ST != 0 {
                    self.run_commands(n);
                }
            }
            _ => {}
        }
    }

    fn write_gpa(&self, gpa: u64, data: &[u8]) {
        let _ = self.mem.write(gpa, data);
    }

    /// Exécute les emplacements en attente du port `n` (du plus bas au plus haut).
    fn run_commands(&mut self, n: usize) {
        while let Some(slot) = (0..32).find(|s| self.ports[n].ci & (1 << s) != 0) {
            self.run_slot(n, slot);
            self.ports[n].ci &= !(1 << slot);
        }
        self.refresh_irq();
    }

    fn run_slot(&mut self, n: usize, slot: usize) {
        let (clb, fb, fre) = {
            let p = &self.ports[n];
            (p.clb, p.fb, p.cmd & CMD_FRE != 0)
        };
        let mut hdr = [0u8; 32];
        let ok = clb != 0 && self.mem.read(clb + 32 * slot as u64, &mut hdr);
        if !ok {
            // Liste de commandes illisible : erreur fatale du port (HBA : HBFS, bit 29).
            self.ports[n].is |= 1 << 29;
            return;
        }
        let dw0 = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let prdtl = (dw0 >> 16) as usize;
        let write = dw0 & (1 << 6) != 0;
        let ctba = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
        let mut table = [0u8; 0x80];
        if !self.mem.read(ctba, &mut table) {
            self.ports[n].is |= 1 << 29;
            return;
        }
        let cfis = &table[0..20];
        let acmd: [u8; 16] = table[0x40..0x50].try_into().unwrap();
        // PRDT : adresse, longueur (bits 21:0 + 1), interruption (bit 31).
        let mut prds: Vec<(u64, usize, bool)> = Vec::new();
        for i in 0..prdtl.min(65535) {
            let mut e = [0u8; 16];
            if !self.mem.read(ctba + 0x80 + 16 * i as u64, &mut e) {
                break;
            }
            let dba = u64::from_le_bytes(e[0..8].try_into().unwrap());
            let dbc = u32::from_le_bytes(e[12..16].try_into().unwrap());
            prds.push((dba, (dbc & 0x3f_ffff) as usize + 1, dbc & (1 << 31) != 0));
        }
        let capacity: usize = prds.iter().map(|p| p.1).sum();
        let is_command = cfis[0] == 0x27 && cfis[1] & 0x80 != 0;
        let features = cfis[3];
        let mut out = if !is_command {
            // FIS de contrôle (SRST) : remise à zéro logicielle du lecteur.
            if cfis[0] == 0x27 && cfis[15] & 0x04 != 0 {
                self.ports[n].dev_reset();
            }
            Outcome::ok(Vec::new(), false)
        } else if write {
            Outcome::abort() // support en lecture seule
        } else {
            self.ata_command(n, cfis[2], features, &acmd, capacity)
        };
        // Transfert vers la mémoire de l'invité, PRD par PRD.
        let total = out.disc.as_ref().map_or(out.data.len(), |d| d.2);
        let mut done = 0usize;
        let mut prd_irq = false;
        let mut buf = Vec::new();
        let mut unreadable = false;
        'prd: for (dba, len, irq) in &prds {
            if done >= total {
                break;
            }
            let take = (*len).min(total - done);
            if let Some((file, at, _)) = &out.disc {
                let mut k = 0;
                while k < take {
                    buf.resize((take - k).min(CHUNK), 0);
                    if file
                        .read_exact_at(&mut buf, at + (done + k) as u64)
                        .is_err()
                    {
                        unreadable = true;
                        break 'prd;
                    }
                    self.write_gpa(dba.wrapping_add(k as u64), &buf);
                    k += buf.len();
                }
            } else {
                self.write_gpa(*dba, &out.data[done..done + take]);
            }
            done += take;
            prd_irq |= *irq;
        }
        if unreadable {
            let failed = self.check_condition(n, SK_ILLEGAL, 0x21, 0);
            (out.status, out.error) = (failed.status, failed.error);
        }
        self.write_gpa(clb + 32 * slot as u64 + 4, &(done as u32).to_le_bytes());
        // FIS reçus : PIO Setup (0x20) et D2H Register (0x40).
        let p = &mut self.ports[n];
        let mut is = IS_DHRS;
        if fre && fb != 0 {
            if out.pio && total != 0 {
                let mut f = [0u8; 20];
                f[0] = 0x5f;
                f[1] = 1 << 6 | 1 << 5; // I, D (vers l'hôte)
                f[2] = ST_READY | ST_DRQ;
                f[3] = out.error;
                f[12] = 3; // raison d'interruption : I/O + C/D
                f[15] = out.status;
                f[16..18].copy_from_slice(&(done as u16).to_le_bytes());
                self.mem.write(fb + 0x20, &f);
            }
            let mut f = [0u8; 20];
            f[0] = 0x34;
            f[1] = 1 << 6; // I : interruption
            f[2] = out.status;
            f[3] = out.error;
            f[12] = 3;
            self.mem.write(fb + 0x40, &f);
        }
        if out.pio && total != 0 {
            is |= IS_PSS;
        }
        if prd_irq {
            is |= IS_DPS;
        }
        if out.status & ST_ERR != 0 {
            is |= IS_TFES;
        }
        let p = &mut *p;
        p.tfd = u32::from(out.error) << 8 | u32::from(out.status);
        p.cmd = (p.cmd & !0x1f00) | ((slot as u32) << 8) & 0x1f00;
        p.is |= is;
    }

    /// Commande ATA/ATAPI du lecteur du port `n`.
    fn ata_command(
        &mut self,
        n: usize,
        cmd: u8,
        features: u8,
        acmd: &[u8; 16],
        cap: usize,
    ) -> Outcome {
        match cmd {
            // IDENTIFY PACKET DEVICE
            0xa1 => Outcome::ok(identify_packet().to_vec(), true),
            // PACKET
            0xa0 => {
                let dma = features & 1 != 0;
                self.scsi(n, acmd, cap, !dma)
            }
            // DEVICE RESET (ATAPI) : signature de nouveau disponible.
            0x08 => {
                self.ports[n].dev_reset();
                Outcome::ok(Vec::new(), false)
            }
            // SET FEATURES, STANDBY IMMEDIATE, IDLE IMMEDIATE, CHECK POWER MODE, FLUSH CACHE,
            // EXECUTE DEVICE DIAGNOSTIC, NOP : acceptés sans effet.
            0xef | 0xe0 | 0xe1 | 0xe5 | 0xe7 | 0x90 | 0x00 => Outcome::ok(Vec::new(), false),
            // IDENTIFY DEVICE sur un lecteur ATAPI : abandon (le reste ne s'applique pas).
            _ => Outcome::abort(),
        }
    }

    fn check_condition(&mut self, n: usize, key: u8, asc: u8, ascq: u8) -> Outcome {
        self.ports[n].sense = Sense { key, asc, ascq };
        Outcome {
            data: Vec::new(),
            disc: None,
            status: ST_READY | ST_ERR,
            error: key << 4,
            pio: false,
        }
    }

    /// Commande SCSI (MMC) d'un CDB de 12 octets. `cap` : octets que l'invité a préparés.
    fn scsi(&mut self, n: usize, cdb: &[u8; 16], cap: usize, pio: bool) -> Outcome {
        let blocks = self.ports[n].cd.as_ref().map_or(0, |c| c.blocks);
        let reply = |this: &mut Self, mut data: Vec<u8>, alloc: usize| {
            this.ports[n].sense = Sense::default();
            data.truncate(alloc.min(cap));
            Outcome::ok(data, pio)
        };
        match cdb[0] {
            // TEST UNIT READY, START STOP UNIT, PREVENT ALLOW MEDIUM REMOVAL
            0x00 | 0x1b | 0x1e => reply(self, Vec::new(), 0),
            // REQUEST SENSE
            0x03 => {
                let s = self.ports[n].sense;
                let mut d = vec![0u8; 18];
                d[0] = 0x70;
                d[2] = s.key;
                d[7] = 10;
                d[12] = s.asc;
                d[13] = s.ascq;
                self.ports[n].sense = Sense::default();
                Outcome::ok(
                    d.into_iter().take(usize::from(cdb[4]).min(cap)).collect(),
                    pio,
                )
            }
            // INQUIRY
            0x12 => {
                let mut d = vec![0u8; 36];
                d[0] = 0x05; // CD-ROM
                d[1] = 0x80; // amovible
                d[2] = 5; // SPC-3
                d[3] = 0x02;
                d[4] = 31;
                d[8..16].copy_from_slice(b"Ferrovis");
                d[16..32].copy_from_slice(b"Virtual CD-ROM  ");
                d[32..36].copy_from_slice(b"1.0 ");
                reply(self, d, usize::from(cdb[4]))
            }
            // MODE SENSE (6)
            0x1a => {
                let mut d = vec![0u8; 8];
                d[0] = 7;
                d[1] = 0x05; // type de média : DVD-ROM / CD de données
                d[2] = 0x80; // protégé en écriture
                reply(self, d, usize::from(cdb[4]))
            }
            // MODE SENSE (10)
            0x5a => {
                let mut d = vec![0u8; 8];
                d[1] = 6;
                d[2] = 0x05;
                d[3] = 0x80;
                reply(self, d, usize::from(u16::from_be_bytes([cdb[7], cdb[8]])))
            }
            // READ CAPACITY (10)
            0x25 => {
                let mut d = Vec::with_capacity(8);
                d.extend_from_slice(&(blocks.saturating_sub(1) as u32).to_be_bytes());
                d.extend_from_slice(&(CD_SECTOR as u32).to_be_bytes());
                reply(self, d, 8)
            }
            // READ (10) et READ (12)
            0x28 | 0xa8 => {
                let lba = u64::from(u32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]]));
                let count = if cdb[0] == 0x28 {
                    u64::from(u16::from_be_bytes([cdb[7], cdb[8]]))
                } else {
                    u64::from(u32::from_be_bytes([cdb[6], cdb[7], cdb[8], cdb[9]]))
                };
                if count == 0 {
                    return reply(self, Vec::new(), 0);
                }
                match self.ports[n].cd.as_ref().and_then(|c| c.extent(lba, count)) {
                    Some((file, at, len)) => {
                        let mut out = reply(self, Vec::new(), 0);
                        out.disc = Some((file, at, len.min(cap as u64) as usize));
                        out
                    }
                    // LOGICAL BLOCK ADDRESS OUT OF RANGE
                    None => self.check_condition(n, SK_ILLEGAL, 0x21, 0),
                }
            }
            // READ TOC/PMA/ATIP
            0x43 => {
                let msf = cdb[1] & 2 != 0;
                let format = cdb[2] & 0x0f;
                let alloc = usize::from(u16::from_be_bytes([cdb[7], cdb[8]]));
                match format {
                    0 => reply(self, toc(blocks, msf), alloc),
                    1 => {
                        // Multisession : première session, piste 1, début en 0.
                        let mut d = vec![0, 10, 1, 1, 0, 0x14, 1, 0, 0, 0, 0, 0];
                        if msf {
                            d[8..12].copy_from_slice(&[0, 0, 2, 0]);
                        }
                        reply(self, d, alloc)
                    }
                    _ => self.check_condition(n, SK_ILLEGAL, 0x24, 0),
                }
            }
            // GET CONFIGURATION : profil courant DVD-ROM (0x0010), sans fonctionnalités.
            0x46 => {
                let mut d = vec![0u8; 8];
                d[0..4].copy_from_slice(&8u32.to_be_bytes());
                d[6..8].copy_from_slice(&0x0010u16.to_be_bytes());
                reply(self, d, usize::from(u16::from_be_bytes([cdb[7], cdb[8]])))
            }
            // GET EVENT STATUS NOTIFICATION : classe « média », aucun événement, média présent.
            0x4a => {
                let mut d = vec![0u8; 8];
                d[1] = 6;
                d[2] = 4; // classe de notification : média
                d[3] = 0x10; // classes prises en charge : média seulement
                d[5] = 2; // média présent
                reply(self, d, usize::from(u16::from_be_bytes([cdb[7], cdb[8]])))
            }
            // READ DISC INFORMATION : disque fini, une session, une piste.
            0x51 => {
                let mut d = vec![0u8; 34];
                d[1] = 32;
                d[2] = 0x0e; // disque fini, session finie
                d[3] = 1;
                d[4] = 1;
                d[5] = 1;
                d[6] = 1;
                reply(self, d, usize::from(u16::from_be_bytes([cdb[7], cdb[8]])))
            }
            // Le reste (READ DVD STRUCTURE, READ CD, MECHANISM STATUS, ...) : commande invalide.
            _ => self.check_condition(n, SK_ILLEGAL, 0x20, 0),
        }
    }
}

/// Table des matières : piste 1 (données) et zone de sortie (0xAA).
fn toc(blocks: u64, msf: bool) -> Vec<u8> {
    let addr = |lba: u64| -> [u8; 4] {
        if msf {
            let f = lba + 150;
            [
                0,
                (f / (75 * 60)) as u8,
                (f / 75 % 60) as u8,
                (f % 75) as u8,
            ]
        } else {
            (lba as u32).to_be_bytes()
        }
    };
    let mut d = vec![0u8; 20];
    d[0..2].copy_from_slice(&18u16.to_be_bytes());
    d[2] = 1;
    d[3] = 1;
    d[5] = 0x14; // ADR 1, contrôle : données
    d[6] = 1;
    d[8..12].copy_from_slice(&addr(0));
    d[13] = 0x14;
    d[14] = 0xaa;
    d[16..20].copy_from_slice(&addr(blocks));
    d
}

fn put_str(dst: &mut [u8], s: &str) {
    // Les chaînes ATA sont stockées par mots, octet de poids fort en premier.
    let mut bytes = s.as_bytes().to_vec();
    bytes.resize(dst.len(), b' ');
    for (i, pair) in bytes.chunks(2).enumerate() {
        dst[2 * i] = pair[1];
        dst[2 * i + 1] = pair[0];
    }
}

/// Bloc IDENTIFY PACKET DEVICE (512 octets).
fn identify_packet() -> [u8; 512] {
    let mut d = [0u8; 512];
    let w =
        |d: &mut [u8; 512], i: usize, v: u16| d[2 * i..2 * i + 2].copy_from_slice(&v.to_le_bytes());
    w(&mut d, 0, 0x85c0); // ATAPI, CD-ROM, amovible, DRQ à 50 µs, CDB de 12 octets
    put_str(&mut d[20..40], "FVCD0000000000000001");
    put_str(&mut d[46..54], "1.0");
    put_str(&mut d[54..94], "Ferrovisor Virtual CD-ROM");
    w(&mut d, 49, 1 << 9 | 1 << 8); // LBA, DMA
    w(&mut d, 53, 0x0007);
    w(&mut d, 63, 0x0007);
    w(&mut d, 64, 0x0003);
    w(&mut d, 65, 0x00b4);
    w(&mut d, 66, 0x00b4);
    w(&mut d, 67, 0x0078);
    w(&mut d, 68, 0x0078);
    w(&mut d, 80, 0x001e);
    w(&mut d, 82, 1 << 4); // jeu de commandes PACKET
    w(&mut d, 83, 1 << 14);
    w(&mut d, 84, 1 << 14);
    w(&mut d, 85, 1 << 4);
    w(&mut d, 86, 0);
    w(&mut d, 87, 1 << 14);
    w(&mut d, 88, 0x003f);
    d
}

impl PciDevice for Ahci {
    fn state_name(&self) -> &'static str {
        "ahci"
    }
    /// État du HBA et de chaque port (registres, dernier « sens » SCSI) : les commandes sont
    /// exécutées de façon synchrone dans le vCPU, aucune n'est en vol quand la machine est en
    /// pause. Le contenu des ISO n'est pas sauvegardé (fichiers de l'hôte) ; seule leur taille est
    /// vérifiée au chargement, pour ne pas reprendre un état sur un autre média.
    fn save_state(&self, w: &mut SnapWriter) {
        w.u32(self.ports.len() as u32);
        w.u32(self.ghc);
        w.bool(self.intx_disabled);
        for p in &self.ports {
            w.u64(p.cd.as_ref().map_or(0, |c| c.blocks));
            w.u64(p.clb);
            w.u64(p.fb);
            for v in [
                p.is, p.ie, p.cmd, p.tfd, p.sig, p.ssts, p.sctl, p.serr, p.ci,
            ] {
                w.u32(v);
            }
            w.u8(p.sense.key);
            w.u8(p.sense.asc);
            w.u8(p.sense.ascq);
        }
    }
    fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        let n = r.u32()? as usize;
        if n != self.ports.len() {
            return crate::snap::err("AHCI : nombre de lecteurs différent");
        }
        let ghc = r.u32()?;
        let intx_disabled = r.bool()?;
        // Tout est lu avant d'être appliqué : un état tronqué ne laisse rien à moitié changé.
        let mut loaded = Vec::with_capacity(n);
        for (i, p) in self.ports.iter().enumerate() {
            let blocks = r.u64()?;
            let have = p.cd.as_ref().map_or(0, |c| c.blocks);
            if blocks != have {
                return crate::snap::err(format!(
                    "AHCI : le CD-ROM du port {i} n'est plus le même ({blocks} blocs enregistrés, {have} maintenant)"
                ));
            }
            let (clb, fb) = (r.u64()?, r.u64()?);
            let mut v = [0u32; 9];
            for x in &mut v {
                *x = r.u32()?;
            }
            let sense = Sense {
                key: r.u8()?,
                asc: r.u8()?,
                ascq: r.u8()?,
            };
            loaded.push((clb, fb, v, sense));
        }
        self.ghc = ghc;
        self.intx_disabled = intx_disabled;
        for (p, (clb, fb, v, sense)) in self.ports.iter_mut().zip(loaded) {
            p.clb = clb;
            p.fb = fb;
            [
                p.is, p.ie, p.cmd, p.tfd, p.sig, p.ssts, p.sctl, p.serr, p.ci,
            ] = v;
            p.sense = sense;
        }
        Ok(())
    }
    fn restore_irq(&mut self) {
        self.refresh_irq();
    }
    fn config(&self) -> &ConfigSpace {
        &self.cfg
    }
    fn config_mut(&mut self) -> &mut ConfigSpace {
        &mut self.cfg
    }

    fn config_written(&mut self) {
        let off = self.cfg.command() & CMD_INTX_DISABLE != 0;
        if off != self.intx_disabled {
            self.intx_disabled = off;
            self.refresh_irq();
        }
    }

    fn bar_read(&mut self, bar: usize, off: u64, size: usize) -> u64 {
        if bar != 5 || off >= BAR5_SIZE {
            return 0;
        }
        let base = off & !3;
        let v = u64::from(self.reg_read32(base)) | u64::from(self.reg_read32(base + 4)) << 32;
        let shifted = v >> (8 * (off & 3));
        if size >= 8 {
            shifted
        } else {
            shifted & ((1u64 << (size * 8)) - 1)
        }
    }

    fn bar_write(&mut self, bar: usize, off: u64, size: usize, value: u64) {
        if bar != 5 || off >= BAR5_SIZE {
            return;
        }
        if size >= 8 {
            self.reg_write32(off, value as u32);
            self.reg_write32(off + 4, (value >> 32) as u32);
        } else if size == 4 {
            self.reg_write32(off, value as u32);
        } else {
            // Écriture partielle : fusionne avec la valeur courante du registre de 32 bits.
            let base = off & !3;
            let shift = 8 * (off & 3);
            let mask = ((1u64 << (size * 8)) - 1) << shift;
            let cur = u64::from(self.reg_read32(base));
            let merged = (cur & !mask) | ((value << shift) & mask);
            self.reg_write32(base, merged as u32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::GuestMemory;
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Line(AtomicBool);
    impl IrqLine for Line {
        fn set_level(&self, level: bool) {
            self.0.store(level, Ordering::SeqCst);
        }
    }

    const RAM: u64 = 0x4000_0000;
    const CLB: u64 = RAM + 0x1000;
    const FIS: u64 = RAM + 0x2000;
    const CT: u64 = RAM + 0x3000;
    const BUF: u64 = RAM + 0x10000;

    fn iso(blocks: u64) -> File {
        let mut f = tempfile::tempfile().unwrap();
        for b in 0..blocks {
            let mut s = vec![0u8; CD_SECTOR as usize];
            s[0..8].copy_from_slice(&b.to_le_bytes());
            f.write_all(&s).unwrap();
        }
        f
    }

    fn setup(blocks: u64) -> (Ahci, Arc<GuestMemory>, Arc<Line>) {
        let mem = Arc::new(GuestMemory::new(RAM, 1 << 20).unwrap());
        let line = Arc::new(Line(AtomicBool::new(false)));
        let a = Ahci::new(
            vec![Cd::new(iso(blocks)).unwrap()],
            mem.clone(),
            line.clone(),
        );
        (a, mem, line)
    }

    fn rd(a: &mut Ahci, off: u64) -> u32 {
        a.bar_read(5, off, 4) as u32
    }
    fn wr(a: &mut Ahci, off: u64, v: u32) {
        a.bar_write(5, off, 4, u64::from(v));
    }

    /// Démarre le port 0 comme le fait un pilote : base des listes, ST, FRE, interruptions.
    fn start(a: &mut Ahci) {
        wr(a, REG_GHC, GHC_AE | GHC_IE);
        wr(a, PORT_BASE + P_CLB, CLB as u32);
        wr(a, PORT_BASE + P_CLBU, (CLB >> 32) as u32);
        wr(a, PORT_BASE + P_FB, FIS as u32);
        wr(a, PORT_BASE + P_FBU, (FIS >> 32) as u32);
        wr(a, PORT_BASE + P_IE, 0xffff_ffff);
        wr(a, PORT_BASE + P_CMD, CMD_ST | CMD_FRE | CMD_SUD | CMD_POD);
    }

    /// Soumet une commande ATA/PACKET dans l'emplacement 0 et renvoie PRDBC.
    fn issue(
        a: &mut Ahci,
        mem: &GuestMemory,
        cmd: u8,
        features: u8,
        cdb: Option<[u8; 12]>,
        len: usize,
    ) -> u32 {
        let mut hdr = [0u8; 32];
        let prdtl = 1u32;
        let flags = 5 | if cdb.is_some() { 1 << 5 } else { 0 };
        hdr[0..4].copy_from_slice(&(flags | prdtl << 16).to_le_bytes());
        hdr[8..16].copy_from_slice(&CT.to_le_bytes());
        assert!(mem.write(CLB, &hdr));
        let mut table = [0u8; 0x90];
        table[0] = 0x27;
        table[1] = 0x80;
        table[2] = cmd;
        table[3] = features;
        if let Some(c) = cdb {
            table[0x40..0x4c].copy_from_slice(&c);
        }
        table[0x80..0x88].copy_from_slice(&BUF.to_le_bytes());
        table[0x8c..0x90].copy_from_slice(&((len as u32 - 1) | 1 << 31).to_le_bytes());
        assert!(mem.write(CT, &table));
        wr(a, PORT_BASE + P_CI, 1);
        assert_eq!(rd(a, PORT_BASE + P_CI), 0, "commande terminée");
        let mut b = [0u8; 4];
        assert!(mem.read(CLB + 4, &mut b));
        u32::from_le_bytes(b)
    }

    #[test]
    fn etat_sauvegarde_et_restaure_aller_retour() {
        let (mut a, mem, line) = setup(4);
        start(&mut a);
        // Une lecture hors limites laisse un « sens » SCSI et une interruption en attente.
        let cdb = cdb(&[0x28, 0, 0, 0, 0, 99, 0, 0, 1, 0]).unwrap();
        issue(&mut a, &mem, 0xA0, 0, Some(cdb), 2048);
        let mut w = SnapWriter::new();
        a.save_state(&mut w);
        let bytes = w.into_bytes();
        // Une machine neuve (même ISO), puis l'état rechargé : mêmes registres, même ligne d'IRQ.
        let (mut b, _, line_b) = setup(4);
        let mut r = SnapReader::new(&bytes);
        b.load_state(&mut r).unwrap();
        r.finish("ahci").unwrap();
        b.restore_irq();
        for off in [
            REG_GHC,
            REG_IS,
            PORT_BASE + P_CLB,
            PORT_BASE + P_FB,
            PORT_BASE + P_IS,
            PORT_BASE + P_IE,
            PORT_BASE + P_CMD,
            PORT_BASE + P_TFD,
            PORT_BASE + P_SIG,
            PORT_BASE + P_SSTS,
            PORT_BASE + P_CI,
        ] {
            assert_eq!(rd(&mut a, off), rd(&mut b, off), "registre {off:#x}");
        }
        assert_eq!(
            line.0.load(Ordering::SeqCst),
            line_b.0.load(Ordering::SeqCst),
            "ligne d'interruption ré-affirmée"
        );
        assert_eq!(a.ports[0].sense.key, b.ports[0].sense.key);
        assert_ne!(b.ports[0].sense.key, 0, "le sens SCSI survit");
        // Un autre média, un autre nombre de lecteurs ou un état tronqué sont refusés.
        let (mut c, _, _) = setup(8);
        let e = c.load_state(&mut SnapReader::new(&bytes)).unwrap_err();
        assert!(e.0.contains("n'est plus le même"), "{e}");
        assert!(b
            .load_state(&mut SnapReader::new(&bytes[..bytes.len() - 3]))
            .is_err());
        let mut deux = Ahci::new(
            vec![Cd::new(iso(4)).unwrap(), Cd::new(iso(4)).unwrap()],
            mem,
            Arc::new(Line(AtomicBool::new(false))),
        );
        assert!(deux.load_state(&mut SnapReader::new(&bytes)).is_err());
    }

    #[test]
    fn lecture_bornee_par_le_prdt_et_en_plusieurs_blocs() {
        let mem = Arc::new(GuestMemory::new(RAM, 4 << 20).unwrap());
        let line = Arc::new(Line(AtomicBool::new(false)));
        let mut a = Ahci::new(vec![Cd::new(iso(1200)).unwrap()], mem.clone(), line.clone());
        start(&mut a);
        // READ (12) de tout le disque (2,3 Mio) dans un tampon de 1,5 Mio.
        let c = cdb(&[0xa8, 0, 0, 0, 0, 0, 0, 0, 0x04, 0xb0]).unwrap();
        let len = 3 << 19;
        assert_eq!(issue(&mut a, &mem, 0xa0, 1, Some(c), len), len as u32);
        let mut b = [0u8; 8];
        // Secteur 700 : au-delà du premier bloc de 1 Mio.
        assert!(mem.read(BUF + 700 * CD_SECTOR, &mut b));
        assert_eq!(u64::from_le_bytes(b), 700);
        assert!(mem.read(BUF + len as u64, &mut b));
        assert_eq!(b, [0; 8], "rien après le tampon");
    }

    #[test]
    fn identification_du_controleur() {
        let (mut a, _, _) = setup(4);
        assert_eq!(a.config().raw_byte(10), 0x06);
        assert_eq!(a.config().raw_byte(11), 0x01);
        assert_eq!(a.config().raw_byte(9), 0x01);
        let cap = rd(&mut a, REG_CAP);
        assert_eq!(cap & 0x1f, 0, "un seul port");
        assert_ne!(cap & 1 << 31, 0, "adressage 64 bits");
        assert_eq!((cap >> 8) & 0x1f, 31);
        assert_eq!(rd(&mut a, REG_PI), 1);
        assert_eq!(rd(&mut a, REG_VS), 0x0001_0100);
        assert_ne!(rd(&mut a, REG_GHC) & GHC_AE, 0);
        // Lecteur présent : liaison établie et signature ATAPI.
        assert_eq!(rd(&mut a, PORT_BASE + P_SSTS) & 0xf, 3);
        assert_eq!(rd(&mut a, PORT_BASE + P_SIG), SIG_ATAPI);
        assert_eq!(rd(&mut a, PORT_BASE + P_TFD) & 0x88, 0, "ni BSY ni DRQ");
    }

    #[test]
    fn identify_packet_device() {
        let (mut a, mem, line) = setup(4);
        start(&mut a);
        let n = issue(&mut a, &mem, 0xa1, 0, None, 512);
        assert_eq!(n, 512);
        let mut d = [0u8; 512];
        assert!(mem.read(BUF, &mut d));
        assert_eq!(u16::from_le_bytes([d[0], d[1]]), 0x85c0);
        // Le modèle est stocké par mots (octets échangés).
        assert_eq!(&d[54..58], b"eFrr");
        // FIS D2H écrit, interruption demandée.
        let mut f = [0u8; 20];
        assert!(mem.read(FIS + 0x40, &mut f));
        assert_eq!((f[0], f[2]), (0x34, ST_READY));
        assert!(line.0.load(Ordering::SeqCst));
        let is = rd(&mut a, PORT_BASE + P_IS);
        assert_ne!(is & IS_DHRS, 0);
        assert_ne!(is & IS_PSS, 0);
        assert_eq!(rd(&mut a, REG_IS), 1);
        // Acquittement : la ligne retombe.
        wr(&mut a, PORT_BASE + P_IS, is);
        assert!(!line.0.load(Ordering::SeqCst));
    }

    fn cdb(b: &[u8]) -> Option<[u8; 12]> {
        let mut c = [0u8; 12];
        c[..b.len()].copy_from_slice(b);
        Some(c)
    }

    #[test]
    fn lecture_capacite_et_secteurs() {
        let (mut a, mem, _) = setup(8);
        start(&mut a);
        assert_eq!(issue(&mut a, &mem, 0xa0, 0, cdb(&[0x25]), 8), 8);
        let mut d = [0u8; 8];
        assert!(mem.read(BUF, &mut d));
        assert_eq!(u32::from_be_bytes(d[0..4].try_into().unwrap()), 7);
        assert_eq!(u32::from_be_bytes(d[4..8].try_into().unwrap()), 2048);
        // READ (10) de 2 secteurs depuis le 3 : DMA (feature 1).
        let n = issue(
            &mut a,
            &mem,
            0xa0,
            1,
            cdb(&[0x28, 0, 0, 0, 0, 3, 0, 0, 2]),
            4096,
        );
        assert_eq!(n, 4096);
        let mut s = [0u8; 8];
        assert!(mem.read(BUF, &mut s));
        assert_eq!(u64::from_le_bytes(s), 3);
        assert!(mem.read(BUF + 2048, &mut s));
        assert_eq!(u64::from_le_bytes(s), 4);
        // READ (12) du dernier secteur.
        assert_eq!(
            issue(
                &mut a,
                &mem,
                0xa0,
                0,
                cdb(&[0xa8, 0, 0, 0, 0, 7, 0, 0, 0, 1]),
                2048
            ),
            2048
        );
    }

    #[test]
    fn lecture_hors_limites_donne_un_sens() {
        let (mut a, mem, _) = setup(4);
        start(&mut a);
        let n = issue(
            &mut a,
            &mem,
            0xa0,
            0,
            cdb(&[0x28, 0, 0, 0, 0, 3, 0, 0, 2]),
            4096,
        );
        assert_eq!(n, 0);
        let tfd = rd(&mut a, PORT_BASE + P_TFD);
        assert_eq!(tfd & u32::from(ST_ERR), 1);
        assert_ne!(rd(&mut a, PORT_BASE + P_IS) & IS_TFES, 0);
        // REQUEST SENSE : ILLEGAL REQUEST, LBA OUT OF RANGE.
        issue(&mut a, &mem, 0xa0, 0, cdb(&[0x03, 0, 0, 0, 18]), 18);
        let mut d = [0u8; 18];
        assert!(mem.read(BUF, &mut d));
        assert_eq!((d[2], d[12], d[13]), (SK_ILLEGAL, 0x21, 0));
        // Le sens est effacé après lecture.
        issue(&mut a, &mem, 0xa0, 0, cdb(&[0x03, 0, 0, 0, 18]), 18);
        assert!(mem.read(BUF, &mut d));
        assert_eq!(d[2], 0);
    }

    #[test]
    fn inquiry_toc_et_evenements() {
        let (mut a, mem, _) = setup(1000);
        start(&mut a);
        issue(&mut a, &mem, 0xa0, 0, cdb(&[0x12, 0, 0, 0, 36]), 36);
        let mut d = [0u8; 36];
        assert!(mem.read(BUF, &mut d));
        assert_eq!(d[0], 5);
        assert_eq!(d[1] & 0x80, 0x80);
        // TOC en LBA : piste 1 en 0, sortie au bloc 1000.
        issue(
            &mut a,
            &mem,
            0xa0,
            0,
            cdb(&[0x43, 0, 0, 0, 0, 0, 1, 0, 20]),
            20,
        );
        let mut t = [0u8; 20];
        assert!(mem.read(BUF, &mut t));
        assert_eq!((t[2], t[3], t[5]), (1, 1, 0x14));
        assert_eq!(u32::from_be_bytes(t[16..20].try_into().unwrap()), 1000);
        // Événement média : présent, aucun changement.
        issue(
            &mut a,
            &mem,
            0xa0,
            0,
            cdb(&[0x4a, 1, 0, 0, 0x10, 0, 0, 0, 8]),
            8,
        );
        let mut e = [0u8; 8];
        assert!(mem.read(BUF, &mut e));
        assert_eq!((e[2], e[4], e[5]), (4, 0, 2));
        // Commande inconnue : ILLEGAL REQUEST.
        let n = issue(&mut a, &mem, 0xa0, 0, cdb(&[0xff]), 8);
        assert_eq!(n, 0);
        assert_eq!(rd(&mut a, PORT_BASE + P_TFD) & 1, 1);
    }

    #[test]
    fn reset_comreset_et_ecriture_refusee() {
        let (mut a, mem, _) = setup(4);
        start(&mut a);
        // COMRESET : DET = 1 puis 0.
        wr(&mut a, PORT_BASE + P_SCTL, 1);
        wr(&mut a, PORT_BASE + P_SCTL, 0);
        assert_eq!(rd(&mut a, PORT_BASE + P_SIG), SIG_ATAPI);
        assert_eq!(rd(&mut a, PORT_BASE + P_SSTS) & 0xf, 3);
        assert_ne!(rd(&mut a, PORT_BASE + P_SERR) & 1 << 26, 0);
        wr(&mut a, PORT_BASE + P_SERR, 0xffff_ffff);
        assert_eq!(rd(&mut a, PORT_BASE + P_SERR), 0);
        // IDENTIFY DEVICE (ATA) sur un lecteur ATAPI : abandon.
        let n = issue(&mut a, &mem, 0xec, 0, None, 512);
        assert_eq!(n, 0);
        assert_eq!(rd(&mut a, PORT_BASE + P_TFD) >> 8 & 0x04, 4);
        // Reset du HBA : tout revient à zéro, AE reste.
        wr(&mut a, REG_GHC, GHC_HR);
        assert_eq!(rd(&mut a, PORT_BASE + P_CMD) & CMD_ST, 0);
        assert_eq!(rd(&mut a, PORT_BASE + P_CLB), 0);
        assert_ne!(rd(&mut a, REG_GHC) & GHC_AE, 0);
    }

    #[test]
    fn plusieurs_lecteurs_et_acces_partiels() {
        let mem = Arc::new(GuestMemory::new(RAM, 1 << 20).unwrap());
        let line = Arc::new(Line(AtomicBool::new(false)));
        let mut a = Ahci::new(
            vec![Cd::new(iso(2)).unwrap(), Cd::new(iso(3)).unwrap()],
            mem,
            line,
        );
        assert_eq!(rd(&mut a, REG_PI), 3);
        assert_eq!(rd(&mut a, REG_CAP) & 0x1f, 1);
        assert_eq!(rd(&mut a, PORT_BASE + PORT_STRIDE + P_SIG), SIG_ATAPI);
        // Lecture sur 2 octets d'un registre de 32 bits, écriture d'un octet de PxIE.
        assert_eq!(a.bar_read(5, REG_PI, 2), 3);
        a.bar_write(5, PORT_BASE + P_IE + 1, 1, 0x12);
        assert_eq!(rd(&mut a, PORT_BASE + P_IE), 0x1200);
    }

    #[test]
    fn interruption_masquee_par_ghc_et_commande_pci() {
        let (mut a, mem, line) = setup(4);
        start(&mut a);
        wr(&mut a, REG_GHC, GHC_AE); // IE retiré
        issue(&mut a, &mem, 0xa0, 0, cdb(&[0x00]), 1);
        assert!(!line.0.load(Ordering::SeqCst));
        wr(&mut a, REG_GHC, GHC_AE | GHC_IE);
        assert!(line.0.load(Ordering::SeqCst));
        // INTx désactivée dans la commande PCI : la ligne retombe.
        let cmd = a.cfg.command() | CMD_INTX_DISABLE;
        a.cfg.write(0x04, 2, u32::from(cmd));
        a.config_written();
        assert!(!line.0.load(Ordering::SeqCst));
    }
}
