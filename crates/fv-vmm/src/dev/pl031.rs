//! Horloge temps réel ARM PrimeCell PL031.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::bus::{IrqLine, MmioDevice};

const DR: u64 = 0x00;
const MR: u64 = 0x04;
const LR: u64 = 0x08;
const CR: u64 = 0x0c;
const IMSC: u64 = 0x10;
const RIS: u64 = 0x14;
const MIS: u64 = 0x18;
const ICR: u64 = 0x1c;

/// PeriphID 0xfe0.., PCellID 0xff0.. du PL031.
const ID: [u8; 8] = [0x31, 0x10, 0x04, 0x00, 0x0d, 0xf0, 0x05, 0xb1];

/// Source du temps (secondes depuis 1970), remplaçable dans les tests.
pub type Clock = Box<dyn Fn() -> u64 + Send>;

pub fn host_clock() -> Clock {
    Box::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    })
}

pub struct Pl031 {
    clock: Clock,
    irq: Arc<dyn IrqLine>,
    /// `valeur du compteur = horloge + offset` (modulo 2^32).
    offset: u32,
    match_reg: u32,
    imsc: bool,
    ris: bool,
    /// Alarme armée (par l'écriture de MR) et pas encore déclenchée.
    armed: bool,
}

impl Pl031 {
    pub fn new(clock: Clock, irq: Arc<dyn IrqLine>) -> Self {
        Self {
            clock,
            irq,
            offset: 0,
            match_reg: 0,
            imsc: false,
            ris: false,
            armed: false,
        }
    }

    fn now(&self) -> u32 {
        ((self.clock)() as u32).wrapping_add(self.offset)
    }

    /// Évalue l'alarme (appelé à chaque accès : pas de fil dédié).
    fn poll_alarm(&mut self) {
        if self.armed && self.now() == self.match_reg {
            self.armed = false;
            self.ris = true;
        }
        self.irq.set_level(self.ris && self.imsc);
    }
}

impl MmioDevice for Pl031 {
    fn read(&mut self, offset: u64, _size: usize) -> u64 {
        self.poll_alarm();
        match offset {
            DR => u64::from(self.now()),
            MR => u64::from(self.match_reg),
            LR => u64::from(self.now()),
            CR => 1,
            IMSC => u64::from(self.imsc),
            RIS => u64::from(self.ris),
            MIS => u64::from(self.ris && self.imsc),
            0xfe0..=0xffc if offset % 4 == 0 => u64::from(ID[((offset - 0xfe0) / 4) as usize]),
            _ => 0,
        }
    }

    fn write(&mut self, offset: u64, _size: usize, value: u64) {
        let v = value as u32;
        match offset {
            MR => {
                self.match_reg = v;
                self.armed = true;
            }
            LR => self.offset = v.wrapping_sub((self.clock)() as u32),
            IMSC => self.imsc = v & 1 != 0,
            ICR => self.ris &= v & 1 == 0,
            _ => {}
        }
        self.poll_alarm();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::TestIrq;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn rtc(t: &Arc<AtomicU64>) -> (Pl031, Arc<TestIrq>) {
        let c = t.clone();
        let irq = Arc::new(TestIrq::default());
        (
            Pl031::new(Box::new(move || c.load(Ordering::SeqCst)), irq.clone()),
            irq,
        )
    }

    #[test]
    fn lecture_et_chargement() {
        let t = Arc::new(AtomicU64::new(1_000_000));
        let (mut r, _) = rtc(&t);
        assert_eq!(r.read(DR, 4), 1_000_000);
        t.store(1_000_010, Ordering::SeqCst);
        assert_eq!(r.read(DR, 4), 1_000_010);
        r.write(LR, 4, 5_000);
        assert_eq!(r.read(DR, 4), 5_000);
        t.store(1_000_020, Ordering::SeqCst);
        assert_eq!(r.read(DR, 4), 5_010);
    }

    #[test]
    fn alarme() {
        let t = Arc::new(AtomicU64::new(100));
        let (mut r, irq) = rtc(&t);
        r.write(MR, 4, 105);
        r.write(IMSC, 4, 1);
        assert!(!irq.level());
        t.store(105, Ordering::SeqCst);
        assert_eq!(r.read(RIS, 4), 1);
        assert!(irq.level());
        r.write(ICR, 4, 1);
        t.store(106, Ordering::SeqCst);
        assert!(!irq.level());
        assert_eq!(r.read(MIS, 4), 0);
    }

    #[test]
    fn identification() {
        let t = Arc::new(AtomicU64::new(0));
        let (mut r, _) = rtc(&t);
        assert_eq!(r.read(0xfe0, 4), 0x31);
        assert_eq!(r.read(0xffc, 4), 0xb1);
        assert_eq!(r.read(CR, 4), 1);
    }
}
