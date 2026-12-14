//! MSI-X : table de vecteurs, tableau des interruptions en attente (PBA) et livraison.
//!
//! La table et le PBA vivent dans un BAR du périphérique (le périphérique y route les accès) ; la
//! capacité PCI (identifiant 0x11) est ajoutée à l'espace de configuration par
//! [`msix_capability`]. L'envoi d'un message passe par [`MsiSink`] : sur la machine, c'est
//! `hv_gic_send_msi` qui écrit dans la trame GICv2m (`SETSPI_NSR`), le numéro d'interruption étant la
//! donnée du message.

use std::sync::Arc;

use crate::snap::{SnapReader, SnapResult, SnapWriter};

/// Destinataire des messages d'interruption.
pub trait MsiSink: Send + Sync {
    fn send(&self, address: u64, data: u32);
}

/// Destinataire qui ignore les messages (tests).
pub struct NullMsi;

impl MsiSink for NullMsi {
    fn send(&self, _address: u64, _data: u32) {}
}

/// Identifiant de capacité PCI MSI-X.
pub const CAP_ID_MSIX: u8 = 0x11;
/// Bits du contrôle de message (octet haut du mot à `cap + 2`).
pub const MSIX_ENABLE: u16 = 1 << 15;
pub const MSIX_FUNCTION_MASK: u16 = 1 << 14;

/// Octets de la capacité MSI-X : table et PBA dans le BAR `bir`, aux décalages donnés.
pub fn msix_capability(vectors: usize, bir: u8, table_off: u32, pba_off: u32) -> Vec<u8> {
    assert!((1..=2048).contains(&vectors));
    assert!(table_off % 8 == 0 && pba_off % 8 == 0 && bir < 6);
    let mut v = vec![CAP_ID_MSIX, 0];
    v.extend_from_slice(&((vectors - 1) as u16).to_le_bytes());
    v.extend_from_slice(&(table_off | u32::from(bir)).to_le_bytes());
    v.extend_from_slice(&(pba_off | u32::from(bir)).to_le_bytes());
    v
}

#[derive(Clone, Copy, Default)]
struct Entry {
    addr: u64,
    data: u32,
    /// Bit 0 : vecteur masqué (masqué à la mise sous tension, comme le prescrit la spécification).
    ctrl: u32,
}

pub struct MsiX {
    entries: Vec<Entry>,
    pending: Vec<bool>,
    enabled: bool,
    function_mask: bool,
    sink: Arc<dyn MsiSink>,
}

impl MsiX {
    pub fn new(vectors: usize, sink: Arc<dyn MsiSink>) -> Self {
        Self {
            entries: vec![
                Entry {
                    ctrl: 1,
                    ..Entry::default()
                };
                vectors
            ],
            pending: vec![false; vectors],
            enabled: false,
            function_mask: false,
            sink,
        }
    }

    /// Table (adresse, donnée, contrôle), PBA, activation et masque de fonction.
    pub fn save_state(&self, w: &mut SnapWriter) {
        w.u32(self.entries.len() as u32);
        for (e, p) in self.entries.iter().zip(&self.pending) {
            w.u64(e.addr);
            w.u32(e.data);
            w.u32(e.ctrl);
            w.bool(*p);
        }
        w.bool(self.enabled);
        w.bool(self.function_mask);
    }

    pub fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        let n = r.u32()? as usize;
        if n != self.entries.len() {
            return crate::snap::err(format!(
                "MSI-X : {n} vecteurs dans l'état, {} dans la machine",
                self.entries.len()
            ));
        }
        for i in 0..n {
            self.entries[i] = Entry {
                addr: r.u64()?,
                data: r.u32()?,
                ctrl: r.u32()?,
            };
            self.pending[i] = r.bool()?;
        }
        self.enabled = r.bool()?;
        self.function_mask = r.bool()?;
        Ok(())
    }

    pub fn vectors(&self) -> usize {
        self.entries.len()
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Taille en octets de la table et du PBA (arrondi à 8).
    pub fn table_size(&self) -> u64 {
        self.entries.len() as u64 * 16
    }

    /// Met à jour activation et masque de fonction (écriture du contrôle de message) ; les
    /// interruptions en attente sont livrées dès qu'elles ne sont plus masquées.
    pub fn set_control(&mut self, control: u16) {
        self.enabled = control & MSIX_ENABLE != 0;
        self.function_mask = control & MSIX_FUNCTION_MASK != 0;
        self.flush();
    }

    pub fn table_read(&self, off: u64, size: usize) -> u64 {
        let (i, reg) = ((off / 16) as usize, (off % 16) as usize);
        let Some(e) = self.entries.get(i) else {
            return 0;
        };
        let mut raw = [0u8; 16];
        raw[0..4].copy_from_slice(&(e.addr as u32).to_le_bytes());
        raw[4..8].copy_from_slice(&((e.addr >> 32) as u32).to_le_bytes());
        raw[8..12].copy_from_slice(&e.data.to_le_bytes());
        raw[12..16].copy_from_slice(&e.ctrl.to_le_bytes());
        let n = size.min(8).min(16 - reg);
        let mut b = [0u8; 8];
        b[..n].copy_from_slice(&raw[reg..reg + n]);
        u64::from_le_bytes(b)
    }

    pub fn table_write(&mut self, off: u64, size: usize, value: u64) {
        let (i, reg) = ((off / 16) as usize, (off % 16) as usize);
        let Some(e) = self.entries.get_mut(i) else {
            return;
        };
        let mut raw = [0u8; 16];
        raw[0..4].copy_from_slice(&(e.addr as u32).to_le_bytes());
        raw[4..8].copy_from_slice(&((e.addr >> 32) as u32).to_le_bytes());
        raw[8..12].copy_from_slice(&e.data.to_le_bytes());
        raw[12..16].copy_from_slice(&e.ctrl.to_le_bytes());
        let n = size.min(8).min(16 - reg);
        raw[reg..reg + n].copy_from_slice(&value.to_le_bytes()[..n]);
        e.addr = u64::from(u32::from_le_bytes(raw[0..4].try_into().unwrap()))
            | u64::from(u32::from_le_bytes(raw[4..8].try_into().unwrap())) << 32;
        e.data = u32::from_le_bytes(raw[8..12].try_into().unwrap());
        e.ctrl = u32::from_le_bytes(raw[12..16].try_into().unwrap()) & 1;
        self.flush();
    }

    pub fn pba_read(&self, off: u64, size: usize) -> u64 {
        let mut bits = 0u64;
        let first = (off as usize / 8) * 64;
        for k in 0..64 {
            if self.pending.get(first + k).copied().unwrap_or(false) {
                bits |= 1 << k;
            }
        }
        let shift = (off % 8) * 8;
        let v = bits >> shift;
        if size >= 8 {
            v
        } else {
            v & ((1u64 << (size * 8)) - 1)
        }
    }

    /// Déclenche le vecteur `v` : envoi immédiat, ou mise en attente s'il est masqué. Renvoie
    /// `true` si MSI-X est activé (sinon l'appelant utilise la ligne INTx).
    pub fn trigger(&mut self, v: usize) -> bool {
        if !self.enabled {
            return false;
        }
        if v >= self.entries.len() {
            return true;
        }
        if self.function_mask || self.entries[v].ctrl & 1 != 0 {
            self.pending[v] = true;
        } else {
            self.sink.send(self.entries[v].addr, self.entries[v].data);
        }
        true
    }

    /// Livre les interruptions en attente devenues démasquées.
    fn flush(&mut self) {
        if !self.enabled || self.function_mask {
            return;
        }
        for i in 0..self.entries.len() {
            if self.pending[i] && self.entries[i].ctrl & 1 == 0 {
                self.pending[i] = false;
                self.sink.send(self.entries[i].addr, self.entries[i].data);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Rec(Mutex<Vec<(u64, u32)>>);
    impl MsiSink for Rec {
        fn send(&self, a: u64, d: u32) {
            self.0.lock().unwrap().push((a, d));
        }
    }

    fn setup() -> (MsiX, Arc<Rec>) {
        let r = Arc::new(Rec::default());
        (MsiX::new(4, r.clone()), r)
    }

    #[test]
    fn capacite() {
        let c = msix_capability(16, 0, 0x2000, 0x3000);
        assert_eq!(c.len(), 12);
        assert_eq!(c[0], 0x11);
        assert_eq!(u16::from_le_bytes([c[2], c[3]]), 15, "taille - 1");
        assert_eq!(u32::from_le_bytes(c[4..8].try_into().unwrap()), 0x2000);
        assert_eq!(u32::from_le_bytes(c[8..12].try_into().unwrap()), 0x3000);
        let c = msix_capability(2, 4, 0x1000, 0x2000);
        assert_eq!(c[4] & 7, 4, "BIR");
    }

    #[test]
    fn table_lecture_ecriture_et_masque_initial() {
        let (mut m, _) = setup();
        assert_eq!(m.table_read(12, 4), 1, "masqué au départ");
        m.table_write(16, 8, 0x0801_0040);
        m.table_write(24, 4, 0x3a0);
        m.table_write(28, 4, 0xffff_fffe);
        assert_eq!(m.table_read(16, 8), 0x0801_0040);
        assert_eq!(m.table_read(24, 4), 0x3a0);
        assert_eq!(
            m.table_read(28, 4),
            0,
            "seul le bit de masque est écrivable"
        );
        assert_eq!(m.table_read(16 * 9, 4), 0, "hors table");
    }

    #[test]
    fn envoi_attente_et_demasquage() {
        let (mut m, r) = setup();
        m.table_write(0, 8, 0x0801_0040);
        m.table_write(8, 4, 929);
        // Désactivé : l'appelant doit se rabattre sur INTx.
        assert!(!m.trigger(0));
        m.set_control(MSIX_ENABLE);
        // Vecteur encore masqué : en attente.
        assert!(m.trigger(0));
        assert!(r.0.lock().unwrap().is_empty());
        assert_eq!(m.pba_read(0, 4), 1);
        m.table_write(12, 4, 0); // démasque : livraison de l'attente
        assert_eq!(*r.0.lock().unwrap(), vec![(0x0801_0040, 929)]);
        assert_eq!(m.pba_read(0, 8), 0);
        assert!(m.trigger(0));
        assert_eq!(r.0.lock().unwrap().len(), 2);
        // Masque de fonction.
        m.set_control(MSIX_ENABLE | MSIX_FUNCTION_MASK);
        m.trigger(0);
        assert_eq!(r.0.lock().unwrap().len(), 2);
        m.set_control(MSIX_ENABLE);
        assert_eq!(r.0.lock().unwrap().len(), 3);
        // Vecteur hors table : ignoré sans panique.
        assert!(m.trigger(99));
    }

    #[test]
    fn etat_aller_retour_table_pba_et_masques() {
        let (mut a, rec) = setup();
        a.table_write(0, 8, 0xfee0_0040);
        a.table_write(8, 4, 77);
        a.table_write(12, 4, 0); // vecteur 0 démasqué
        a.table_write(16 + 8, 4, 5); // vecteur 1 : reste masqué
        a.set_control(MSIX_ENABLE);
        assert!(a.trigger(1)); // en attente (masqué)
        assert!(a.trigger(0));
        assert_eq!(rec.0.lock().unwrap().len(), 1);
        let mut w = SnapWriter::new();
        a.save_state(&mut w);
        let bytes = w.into_bytes();
        let (mut b, rec2) = setup();
        b.load_state(&mut SnapReader::new(&bytes)).unwrap();
        assert!(b.is_enabled());
        assert_eq!(b.table_read(0, 8), 0xfee0_0040);
        assert_eq!(b.table_read(8, 4), 77);
        assert_eq!(b.pba_read(0, 8), 0b10, "vecteur 1 en attente");
        // Démasquer livre l'interruption en attente avec la donnée restaurée.
        b.table_write(16 + 12, 4, 0);
        assert_eq!(rec2.0.lock().unwrap().as_slice(), &[(0, 5)]);
        // Nombre de vecteurs différent : refus.
        let mut c = MsiX::new(8, Arc::new(NullMsi));
        assert!(c.load_state(&mut SnapReader::new(&bytes)).is_err());
    }
}
