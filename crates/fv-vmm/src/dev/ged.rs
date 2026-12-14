//! Périphérique d'événements ACPI générique (GED, `ACPI0013`) : bouton d'alimentation virtuel.
//!
//! Un seul registre de 32 bits à l'adresse de base : la lecture renvoie les événements en attente
//! (bit 1 = appui sur le bouton d'alimentation) et les acquitte. L'interruption (SPI, niveau haut)
//! reste levée tant qu'un événement attend. Le DSDT (`acpi.rs`) lit ce registre dans la méthode
//! `_EVT` du GED puis envoie `Notify(PWRB, 0x80)` : Windows lance alors l'action du bouton
//! d'alimentation (arrêt).

use std::sync::{Arc, Mutex};

use crate::bus::{IrqLine, MmioDevice};
use crate::snap::{SnapReader, SnapResult, SnapWriter};

/// Événement « bouton d'alimentation enfoncé ».
pub const EVT_POWER_DOWN: u32 = 1 << 1;

pub struct Ged {
    pending: u32,
    irq: Arc<dyn IrqLine>,
}

impl Ged {
    pub fn new(irq: Arc<dyn IrqLine>) -> Self {
        Self { pending: 0, irq }
    }

    /// Lève un événement (appelable depuis n'importe quel thread via [`GedHandle`]).
    pub fn raise(&mut self, evt: u32) {
        if std::env::var_os("FV_VMM_TRACE_GED").is_some() {
            eprintln!("[fv-vmm] ged : événement {evt:#x}");
        }
        self.pending |= evt;
        self.irq.set_level(true);
    }

    pub fn pending(&self) -> u32 {
        self.pending
    }
}

impl MmioDevice for Ged {
    fn save_state(&self, w: &mut SnapWriter) -> SnapResult<()> {
        w.u32(self.pending);
        Ok(())
    }

    fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        self.pending = r.u32()?;
        r.finish("ged")
    }

    fn restore_irq(&mut self) {
        self.irq.set_level(self.pending != 0);
    }

    fn read(&mut self, offset: u64, _size: usize) -> u64 {
        if offset != 0 {
            return 0;
        }
        let v = self.pending;
        if std::env::var_os("FV_VMM_TRACE_GED").is_some() {
            eprintln!("[fv-vmm] ged : lecture {v:#x}");
        }
        self.pending = 0;
        self.irq.set_level(false);
        u64::from(v)
    }

    fn write(&mut self, _offset: u64, _size: usize, _value: u64) {}
}

/// Poignée partagée pour lever des événements depuis l'extérieur du bus.
#[derive(Clone)]
pub struct GedHandle(pub Arc<Mutex<Ged>>);

impl GedHandle {
    pub fn power_button(&self) {
        self.0.lock().unwrap().raise(EVT_POWER_DOWN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::TestIrq;

    #[test]
    fn evenement_leve_puis_acquitte_par_la_lecture() {
        let irq = Arc::new(TestIrq::default());
        let ged = Arc::new(Mutex::new(Ged::new(irq.clone())));
        let h = GedHandle(ged.clone());
        assert!(!irq.level());
        h.power_button();
        assert!(irq.level(), "ligne levée");
        assert_eq!(ged.lock().unwrap().pending(), EVT_POWER_DOWN);
        assert_eq!(ged.lock().unwrap().read(0, 4), u64::from(EVT_POWER_DOWN));
        assert!(!irq.level(), "ligne abaissée par la lecture");
        assert_eq!(ged.lock().unwrap().read(0, 4), 0);
        assert_eq!(ged.lock().unwrap().read(4, 4), 0);
    }

    #[test]
    fn deux_appuis_se_cumulent_en_un_evenement() {
        let irq = Arc::new(TestIrq::default());
        let mut g = Ged::new(irq.clone());
        g.raise(EVT_POWER_DOWN);
        g.raise(EVT_POWER_DOWN);
        assert_eq!(g.read(0, 4), 2);
        assert_eq!(irq.rises(), 1);
    }

    #[test]
    fn etat_aller_retour_ligne_reaffirmee() {
        let irq = Arc::new(TestIrq::default());
        let mut a = Ged::new(irq.clone());
        a.raise(EVT_POWER_DOWN);
        let mut w = SnapWriter::new();
        a.save_state(&mut w).unwrap();
        let irq2 = Arc::new(TestIrq::default());
        let mut b = Ged::new(irq2.clone());
        b.load_state(&mut SnapReader::new(&w.into_bytes())).unwrap();
        assert_eq!(b.pending(), EVT_POWER_DOWN);
        assert!(!irq2.level());
        b.restore_irq();
        assert!(irq2.level());
    }
}
