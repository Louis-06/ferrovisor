//! Interface `fw_cfg` de QEMU (variante MMIO), attendue par le firmware ArmVirtQemu.
//!
//! Registres : données à +0x00 (flux d'octets), sélecteur à +0x08 (16 bits grand-boutiste),
//! adresse DMA à +0x10 (64 bits grand-boutiste). Le firmware s'en sert pour les options de
//! plateforme, l'ordre de démarrage et, plus tard, les tables ACPI (`etc/table-loader`).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::bus::MmioDevice;
use crate::mem::GuestMemory;
use crate::snap::{SnapReader, SnapResult, SnapWriter};

pub const FW_CFG_SIGNATURE: u16 = 0x0000;
pub const FW_CFG_ID: u16 = 0x0001;
pub const FW_CFG_UUID: u16 = 0x0002;
pub const FW_CFG_RAM_SIZE: u16 = 0x0003;
pub const FW_CFG_NOGRAPHIC: u16 = 0x0004;
pub const FW_CFG_NB_CPUS: u16 = 0x0005;
pub const FW_CFG_FILE_DIR: u16 = 0x0019;
pub const FW_CFG_FILE_FIRST: u16 = 0x0020;

/// Bits de l'élément `ID` : interface traditionnelle + DMA.
const ID_VALUE: u32 = 0b11;

const DMA_ERROR: u32 = 1 << 0;
const DMA_READ: u32 = 1 << 1;
const DMA_SKIP: u32 = 1 << 2;
const DMA_SELECT: u32 = 1 << 3;
const DMA_WRITE: u32 = 1 << 4;

/// Taille de la fenêtre MMIO (data 8 + sélecteur 2 + 6 de réserve + DMA 8).
pub const FWCFG_SIZE: u64 = 0x18;

/// Fonction appelée quand l'invité écrit (DMA) dans un fichier inscriptible ; reçoit tout le contenu
/// du fichier après l'écriture.
pub type FileWriter = Box<dyn FnMut(&[u8]) + Send>;

/// Taille maximale d'un tampon de transfert DMA.
const DMA_CHUNK: usize = 1 << 20;

pub struct FwCfg {
    items: BTreeMap<u16, Vec<u8>>,
    writers: BTreeMap<u16, FileWriter>,
    trace: bool,
    files: Vec<(String, u16)>,
    next_file: u16,
    selector: u16,
    offset: usize,
    dma_hi: u32,
    mem: Arc<GuestMemory>,
}

impl FwCfg {
    pub fn new(mem: Arc<GuestMemory>) -> Self {
        let mut s = Self {
            items: BTreeMap::new(),
            writers: BTreeMap::new(),
            trace: std::env::var_os("FV_VMM_TRACE_FWCFG").is_some(),
            files: Vec::new(),
            next_file: FW_CFG_FILE_FIRST,
            selector: 0,
            offset: 0,
            dma_hi: 0,
            mem,
        };
        s.items.insert(FW_CFG_SIGNATURE, b"QEMU".to_vec());
        s.items.insert(FW_CFG_ID, ID_VALUE.to_le_bytes().to_vec());
        s.items.insert(FW_CFG_UUID, vec![0; 16]);
        s.items
            .insert(FW_CFG_NOGRAPHIC, 0u16.to_le_bytes().to_vec());
        s
    }

    /// Ajoute un élément numéroté (nombre de processeurs, taille de la RAM…).
    pub fn add_item(&mut self, key: u16, data: Vec<u8>) {
        self.items.insert(key, data);
    }

    /// Ajoute un fichier (`etc/…`) et renvoie son sélecteur.
    pub fn add_file(&mut self, name: &str, data: Vec<u8>) -> u16 {
        assert!(name.len() < 56, "nom de fichier fw_cfg trop long");
        let sel = self.next_file;
        self.next_file += 1;
        self.items.insert(sel, data);
        self.files.push((name.to_string(), sel));
        sel
    }

    /// Ajoute un fichier que l'invité peut écrire par DMA (ex. `etc/ramfb`) ; `writer` reçoit le
    /// contenu complet après chaque écriture.
    pub fn add_writable_file(&mut self, name: &str, data: Vec<u8>, writer: FileWriter) -> u16 {
        let sel = self.add_file(name, data);
        self.writers.insert(sel, writer);
        sel
    }

    fn file_dir(&self) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&(self.files.len() as u32).to_be_bytes());
        for (name, sel) in &self.files {
            let size = self.items[sel].len() as u32;
            v.extend_from_slice(&size.to_be_bytes());
            v.extend_from_slice(&sel.to_be_bytes());
            v.extend_from_slice(&[0, 0]);
            let mut n = [0u8; 56];
            n[..name.len()].copy_from_slice(name.as_bytes());
            v.extend_from_slice(&n);
        }
        v
    }

    fn select(&mut self, key: u16) {
        if self.trace {
            let name = self
                .files
                .iter()
                .find(|(_, s)| *s == key)
                .map_or("-", |(n, _)| n.as_str());
            eprintln!("[fw_cfg] sélection {key:#06x} {name}");
        }
        self.selector = key;
        self.offset = 0;
    }

    fn item(&self, key: u16) -> Option<Cow<'_, [u8]>> {
        if key == FW_CFG_FILE_DIR {
            Some(Cow::Owned(self.file_dir()))
        } else {
            self.items.get(&key).map(|v| Cow::Borrowed(v.as_slice()))
        }
    }

    /// Lit `n` octets de l'élément courant (zéros si l'élément n'existe pas ou est épuisé).
    fn read_bytes(&mut self, n: usize) -> Vec<u8> {
        let mut out = vec![0u8; n];
        if let Some(d) = self.item(self.selector) {
            if let Some(rest) = d.get(self.offset..) {
                let k = rest.len().min(n);
                out[..k].copy_from_slice(&rest[..k]);
            }
        }
        self.offset = self.offset.saturating_add(n);
        out
    }

    fn dma(&mut self, addr: u64) {
        let (Some(control), Some(length), Some(address)) = (
            self.mem.read_u32(addr).map(u32::from_be),
            self.mem.read_u32(addr + 4).map(u32::from_be),
            self.mem.read_u64(addr + 8).map(u64::from_be),
        ) else {
            return;
        };
        let mut ctl = control;
        if ctl & DMA_SELECT != 0 {
            self.select((ctl >> 16) as u16);
        }
        let len = length as usize;
        let mut error = false;
        if ctl & DMA_READ != 0 {
            // Un élément inexistant se lit comme des zéros, sans erreur (comme QEMU).
            // Par blocs : `len` vient de l'invité (jusqu'à 4 Gio).
            let (mut at, mut left) = (address, len);
            while left > 0 {
                let n = left.min(DMA_CHUNK);
                let data = self.read_bytes(n);
                if !self.mem.write(at, &data) {
                    error = true;
                    break;
                }
                at = at.wrapping_add(n as u64);
                left -= n;
            }
        } else if ctl & DMA_SKIP != 0 {
            self.offset = self.offset.saturating_add(len);
        } else if ctl & DMA_WRITE != 0 {
            // Seuls les fichiers déclarés inscriptibles acceptent une écriture ; l'écriture ne
            // peut pas déborder la taille du fichier.
            let sel = self.selector;
            let size = self.items.get(&sel).map_or(0, Vec::len);
            if self.writers.contains_key(&sel) && self.offset.saturating_add(len) <= size {
                let mut data = vec![0u8; len];
                if self.mem.read(address, &mut data) {
                    let off = self.offset;
                    let item = self.items.get_mut(&sel).unwrap();
                    item[off..off + len].copy_from_slice(&data);
                    let full = item.clone();
                    self.offset += len;
                    if let Some(w) = self.writers.get_mut(&sel) {
                        w(&full);
                    }
                } else {
                    error = true;
                }
            } else {
                error = true;
            }
        }
        ctl = if error { DMA_ERROR } else { 0 };
        self.mem.write_u32(addr, ctl.to_be());
    }
}

impl MmioDevice for FwCfg {
    fn save_state(&self, w: &mut SnapWriter) -> SnapResult<()> {
        w.u16(self.selector);
        w.u64(self.offset as u64);
        w.u32(self.dma_hi);
        // Fichiers inscriptibles (ramfb) : leur contenu est écrit par l'invité.
        w.u32(self.writers.len() as u32);
        for sel in self.writers.keys() {
            w.u16(*sel);
            w.bytes(self.items.get(sel).map_or(&[][..], Vec::as_slice));
        }
        Ok(())
    }

    fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        self.selector = r.u16()?;
        self.offset = r.u64()? as usize;
        self.dma_hi = r.u32()?;
        let n = r.u32()?;
        for _ in 0..n {
            let sel = r.u16()?;
            let data = r.bytes()?.to_vec();
            match self.items.get(&sel) {
                Some(cur) if self.writers.contains_key(&sel) && cur.len() == data.len() => {}
                _ => {
                    return crate::snap::err(format!(
                        "fw_cfg : fichier inscriptible {sel:#x} absent ou de taille différente"
                    ))
                }
            }
            self.items.insert(sel, data.clone());
            if let Some(w) = self.writers.get_mut(&sel) {
                w(&data);
            }
        }
        r.finish("fw_cfg")
    }

    fn read(&mut self, offset: u64, size: usize) -> u64 {
        match offset {
            0x00..=0x07 => {
                let bytes = self.read_bytes(size.min(8));
                bytes
                    .iter()
                    .enumerate()
                    .fold(0u64, |acc, (i, b)| acc | u64::from(*b) << (8 * i))
            }
            // Registre DMA en lecture : la signature « QEMU CFG ».
            0x10 if size == 8 => u64::from_be_bytes(*b"QEMU CFG"),
            0x10 if size == 4 => u64::from(u32::from_be_bytes(*b"QEMU")),
            0x14 if size == 4 => u64::from(u32::from_be_bytes(*b" CFG")),
            _ => 0,
        }
    }

    fn write(&mut self, offset: u64, size: usize, value: u64) {
        match (offset, size) {
            (0x08, 2) => self.select((value as u16).swap_bytes()),
            (0x10, 8) => self.dma(value.swap_bytes()),
            (0x10, 4) => self.dma_hi = (value as u32).swap_bytes(),
            (0x14, 4) => {
                let lo = (value as u32).swap_bytes();
                self.dma(u64::from(self.dma_hi) << 32 | u64::from(lo));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const RAM: u64 = 0x4000_0000;

    fn cfg() -> (FwCfg, Arc<GuestMemory>) {
        let mem = Arc::new(GuestMemory::new(RAM, 1 << 20).unwrap());
        (FwCfg::new(mem.clone()), mem)
    }

    fn select(c: &mut FwCfg, key: u16) {
        c.write(0x08, 2, u64::from(key.swap_bytes()));
    }

    #[test]
    fn signature_et_identifiant() {
        let (mut c, _) = cfg();
        select(&mut c, FW_CFG_SIGNATURE);
        let v: Vec<u8> = (0..4).map(|_| c.read(0, 1) as u8).collect();
        assert_eq!(v, b"QEMU");
        select(&mut c, FW_CFG_ID);
        assert_eq!(c.read(0, 4), 3, "traditionnel + DMA");
        select(&mut c, FW_CFG_SIGNATURE);
        assert_eq!(c.read(0, 4), u64::from(u32::from_le_bytes(*b"QEMU")));
    }

    #[test]
    fn repertoire_de_fichiers() {
        let (mut c, _) = cfg();
        let sel = c.add_file("etc/test", vec![1, 2, 3]);
        assert_eq!(sel, FW_CFG_FILE_FIRST);
        select(&mut c, FW_CFG_FILE_DIR);
        let n: Vec<u8> = (0..4).map(|_| c.read(0, 1) as u8).collect();
        assert_eq!(u32::from_be_bytes(n.try_into().unwrap()), 1);
        let entry: Vec<u8> = (0..64).map(|_| c.read(0, 1) as u8).collect();
        assert_eq!(u32::from_be_bytes(entry[0..4].try_into().unwrap()), 3);
        assert_eq!(u16::from_be_bytes(entry[4..6].try_into().unwrap()), sel);
        assert_eq!(&entry[8..16], b"etc/test");
        assert_eq!(entry[16], 0);
        select(&mut c, sel);
        assert_eq!(c.read(0, 1), 1);
        assert_eq!(c.read(0, 2), 0x0302);
        assert_eq!(c.read(0, 1), 0, "épuisé : zéros");
    }

    #[test]
    fn element_inexistant_vide() {
        let (mut c, _) = cfg();
        select(&mut c, 0x0008);
        assert_eq!(c.read(0, 4), 0);
    }

    #[test]
    fn dma_lecture_selection_et_saut() {
        let (mut c, mem) = cfg();
        let sel = c.add_file("etc/x", b"0123456789".to_vec());
        let access = RAM + 0x100;
        let dest = RAM + 0x200;
        // SELECT + SKIP 2 puis READ 4 dans la foulée.
        mem.write_u32(
            access,
            ((u32::from(sel) << 16) | DMA_SELECT | DMA_SKIP).to_be(),
        );
        mem.write(access + 4, &2u32.to_be_bytes());
        mem.write(access + 8, &0u64.to_be_bytes());
        c.write(0x10, 8, access.swap_bytes());
        assert_eq!(mem.read_u32(access), Some(0), "terminé sans erreur");
        mem.write_u32(access, DMA_READ.to_be());
        mem.write(access + 4, &4u32.to_be_bytes());
        mem.write(access + 8, &dest.to_be_bytes());
        c.write(0x10, 4, u64::from(((access >> 32) as u32).swap_bytes()));
        c.write(0x14, 4, u64::from((access as u32).swap_bytes()));
        let mut b = [0u8; 4];
        mem.read(dest, &mut b);
        assert_eq!(&b, b"2345");
        assert_eq!(mem.read_u32(access), Some(0));
    }

    #[test]
    fn dma_lecture_en_plusieurs_blocs_et_longueur_enorme() {
        let mem = Arc::new(GuestMemory::new(RAM, 4 << 20).unwrap());
        let mut c = FwCfg::new(mem.clone());
        let data: Vec<u8> = (0..3 * DMA_CHUNK / 2).map(|i| (i % 251) as u8).collect();
        let sel = c.add_file("etc/gros", data.clone());
        let access = RAM + 0x100;
        let dest = RAM + 0x1000;
        let read = |c: &mut FwCfg, len: u32| {
            let ctl = (u32::from(sel) << 16) | DMA_SELECT | DMA_READ;
            mem.write_u32(access, ctl.to_be());
            mem.write(access + 4, &len.to_be_bytes());
            mem.write(access + 8, &dest.to_be_bytes());
            c.write(0x10, 8, access.swap_bytes());
            mem.read_u32(access)
        };
        assert_eq!(read(&mut c, data.len() as u32), Some(0));
        let mut back = vec![0; data.len()];
        mem.read(dest, &mut back);
        assert_eq!(back, data);
        // 4 Gio demandés : erreur au premier bloc hors de la RAM, sans tout allouer.
        assert_eq!(read(&mut c, u32::MAX), Some(DMA_ERROR.to_be()));
    }

    #[test]
    fn dma_element_inexistant_lit_des_zeros() {
        let (mut c, mem) = cfg();
        let access = RAM + 0x100;
        let dest = RAM + 0x200;
        mem.write(dest, &[0xaa; 4]);
        mem.write_u32(access, ((0x17u32 << 16) | DMA_SELECT | DMA_READ).to_be());
        mem.write(access + 4, &4u32.to_be_bytes());
        mem.write(access + 8, &dest.to_be_bytes());
        c.write(0x10, 8, access.swap_bytes());
        assert_eq!(mem.read_u32(access), Some(0), "pas d'erreur");
        assert_eq!(mem.read_u32(dest), Some(0));
    }

    #[test]
    fn dma_erreur_adresse_invalide() {
        let (mut c, mem) = cfg();
        let access = RAM + 0x100;
        mem.write_u32(access, (DMA_READ | DMA_SELECT).to_be()); // sélecteur 0 : signature
        mem.write(access + 4, &4u32.to_be_bytes());
        mem.write(access + 8, &0xdead_0000u64.to_be_bytes()); // hors RAM
        c.write(0x10, 8, access.swap_bytes());
        assert_eq!(mem.read_u32(access), Some(DMA_ERROR.to_be()));
    }

    #[test]
    fn dma_ecriture_fichier_inscriptible() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (mut c, mem) = cfg();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        let (s2, c2) = (seen.clone(), calls.clone());
        let sel = c.add_writable_file(
            "etc/ramfb",
            vec![0; 8],
            Box::new(move |d| {
                *s2.lock().unwrap() = d.to_vec();
                c2.fetch_add(1, Ordering::SeqCst);
            }),
        );
        let access = RAM + 0x100;
        let src = RAM + 0x200;
        mem.write(src, &[1, 2, 3, 4, 5, 6, 7, 8]);
        mem.write_u32(
            access,
            ((u32::from(sel) << 16) | DMA_SELECT | DMA_WRITE).to_be(),
        );
        mem.write(access + 4, &8u32.to_be_bytes());
        mem.write(access + 8, &src.to_be_bytes());
        c.write(0x10, 8, access.swap_bytes());
        assert_eq!(mem.read_u32(access), Some(0));
        assert_eq!(*seen.lock().unwrap(), vec![1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Débordement : erreur, pas d'appel.
        mem.write_u32(
            access,
            ((u32::from(sel) << 16) | DMA_SELECT | DMA_WRITE).to_be(),
        );
        mem.write(access + 4, &9u32.to_be_bytes());
        c.write(0x10, 8, access.swap_bytes());
        assert_eq!(mem.read_u32(access), Some(DMA_ERROR.to_be()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Fichier non inscriptible : erreur.
        let ro = c.add_file("etc/ro", vec![0; 4]);
        mem.write_u32(
            access,
            ((u32::from(ro) << 16) | DMA_SELECT | DMA_WRITE).to_be(),
        );
        mem.write(access + 4, &4u32.to_be_bytes());
        c.write(0x10, 8, access.swap_bytes());
        assert_eq!(mem.read_u32(access), Some(DMA_ERROR.to_be()));
    }

    #[test]
    fn signature_dma() {
        let (mut c, _) = cfg();
        assert_eq!(c.read(0x10, 8).to_be_bytes(), *b"QEMU CFG");
    }

    #[test]
    fn etat_aller_retour_fichier_inscriptible_rejoue() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (mut a, mem) = cfg();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let sel = a.add_writable_file(
            "etc/w",
            vec![0; 4],
            Box::new(move |d| s.lock().unwrap().push(d.to_vec())),
        );
        // L'invité écrit 4 octets par DMA.
        let access = RAM + 0x100;
        mem.write(RAM + 0x300, &[9, 8, 7, 6]);
        mem.write_u32(
            access,
            ((u32::from(sel) << 16) | DMA_SELECT | DMA_WRITE).to_be(),
        );
        mem.write(access + 4, &4u32.to_be_bytes());
        mem.write(access + 8, &(RAM + 0x300).to_be_bytes());
        a.write(0x10, 8, access.swap_bytes());
        select(&mut a, sel);
        a.read(0, 1);
        let mut w = SnapWriter::new();
        a.save_state(&mut w).unwrap();
        let bytes = w.into_bytes();
        // Nouveau fw_cfg : le contenu est relu et l'écrivain (ramfb) est rejoué.
        let (mut b, _) = cfg();
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        let sel_b = b.add_writable_file(
            "etc/w",
            vec![0; 4],
            Box::new(move |d| {
                assert_eq!(d, [9, 8, 7, 6]);
                n2.fetch_add(1, Ordering::SeqCst);
            }),
        );
        assert_eq!(sel_b, sel);
        b.load_state(&mut SnapReader::new(&bytes)).unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 1);
        assert_eq!(b.read(0, 1), 8, "sélection et décalage conservés");
        // Fichier de taille différente : refus.
        let (mut c, _) = cfg();
        c.add_writable_file("etc/w", vec![0; 8], Box::new(|_| {}));
        assert!(c.load_state(&mut SnapReader::new(&bytes)).is_err());
    }
}
