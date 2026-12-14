//! UART ARM PrimeCell PL011 (console série de la carte).

use std::collections::VecDeque;
use std::sync::Arc;

use crate::bus::{IrqLine, MmioDevice};
use crate::snap::{SnapReader, SnapResult, SnapWriter};

const DR: u64 = 0x00;
const RSR: u64 = 0x04;
const FR: u64 = 0x18;
const ILPR: u64 = 0x20;
const IBRD: u64 = 0x24;
const FBRD: u64 = 0x28;
const LCR_H: u64 = 0x2c;
const CR: u64 = 0x30;
const IFLS: u64 = 0x34;
const IMSC: u64 = 0x38;
const RIS: u64 = 0x3c;
const MIS: u64 = 0x40;
const ICR: u64 = 0x44;
const DMACR: u64 = 0x48;

const FR_RXFE: u64 = 1 << 4;
const FR_TXFF: u64 = 1 << 5;
const FR_RXFF: u64 = 1 << 6;
const FR_TXFE: u64 = 1 << 7;

const INT_RX: u32 = 1 << 4;
const INT_TX: u32 = 1 << 5;

/// Profondeur de la FIFO de réception.
const RX_FIFO: usize = 16;

/// Registres d'identification (PeriphID 0xfe0.., PCellID 0xff0..), PL011 r1p5.
const ID: [u8; 8] = [0x11, 0x10, 0x14, 0x00, 0x0d, 0xf0, 0x05, 0xb1];

pub struct Pl011 {
    tx: Box<dyn FnMut(u8) + Send>,
    irq: Arc<dyn IrqLine>,
    rx: VecDeque<u8>,
    cr: u32,
    lcr_h: u32,
    ibrd: u32,
    fbrd: u32,
    ifls: u32,
    imsc: u32,
    dmacr: u32,
    /// État brut de l'interruption d'émission : la FIFO est toujours vide (octets émis aussitôt).
    tx_ris: bool,
}

impl Pl011 {
    pub fn new(tx: Box<dyn FnMut(u8) + Send>, irq: Arc<dyn IrqLine>) -> Self {
        Self {
            tx,
            irq,
            rx: VecDeque::new(),
            cr: 0x300,
            lcr_h: 0,
            ibrd: 0,
            fbrd: 0,
            ifls: 0x12,
            imsc: 0,
            dmacr: 0,
            tx_ris: true,
        }
    }

    /// Octets reçus de la console (appelé par le fil d'entrée). Les octets au-delà de la FIFO
    /// sont perdus, comme sur le matériel.
    pub fn push_rx(&mut self, data: &[u8]) {
        for &b in data {
            if self.rx.len() < RX_FIFO {
                self.rx.push_back(b);
            }
        }
        self.update_irq();
    }

    /// Octets en attente dans la FIFO de réception.
    pub fn rx_len(&self) -> usize {
        self.rx.len()
    }

    /// Place disponible dans la FIFO (pour la régulation du fil d'entrée).
    pub fn rx_room(&self) -> usize {
        RX_FIFO - self.rx.len()
    }

    fn ris(&self) -> u32 {
        let mut r = 0;
        if !self.rx.is_empty() {
            r |= INT_RX;
        }
        if self.tx_ris {
            r |= INT_TX;
        }
        r
    }

    fn update_irq(&self) {
        self.irq.set_level(self.ris() & self.imsc != 0);
    }
}

impl MmioDevice for Pl011 {
    fn save_state(&self, w: &mut SnapWriter) -> SnapResult<()> {
        w.bytes(&self.rx.iter().copied().collect::<Vec<u8>>());
        for v in [
            self.cr, self.lcr_h, self.ibrd, self.fbrd, self.ifls, self.imsc, self.dmacr,
        ] {
            w.u32(v);
        }
        w.bool(self.tx_ris);
        Ok(())
    }

    fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        self.rx = r.bytes()?.iter().copied().collect();
        self.cr = r.u32()?;
        self.lcr_h = r.u32()?;
        self.ibrd = r.u32()?;
        self.fbrd = r.u32()?;
        self.ifls = r.u32()?;
        self.imsc = r.u32()?;
        self.dmacr = r.u32()?;
        self.tx_ris = r.bool()?;
        r.finish("pl011")
    }

    fn restore_irq(&mut self) {
        self.update_irq();
    }

    fn read(&mut self, offset: u64, _size: usize) -> u64 {
        match offset {
            DR => {
                let b = self.rx.pop_front().unwrap_or(0);
                self.update_irq();
                u64::from(b)
            }
            RSR => 0,
            FR => {
                let mut f = FR_TXFE;
                if self.rx.is_empty() {
                    f |= FR_RXFE;
                }
                if self.rx.len() >= RX_FIFO {
                    f |= FR_RXFF;
                }
                f & !FR_TXFF
            }
            ILPR => 0,
            IBRD => u64::from(self.ibrd),
            FBRD => u64::from(self.fbrd),
            LCR_H => u64::from(self.lcr_h),
            CR => u64::from(self.cr),
            IFLS => u64::from(self.ifls),
            IMSC => u64::from(self.imsc),
            RIS => u64::from(self.ris()),
            MIS => u64::from(self.ris() & self.imsc),
            DMACR => u64::from(self.dmacr),
            0xfe0..=0xffc if offset % 4 == 0 => u64::from(ID[((offset - 0xfe0) / 4) as usize]),
            _ => 0,
        }
    }

    fn write(&mut self, offset: u64, _size: usize, value: u64) {
        let v = value as u32;
        match offset {
            DR => {
                (self.tx)(v as u8);
                self.tx_ris = true;
                self.update_irq();
            }
            IBRD => self.ibrd = v & 0xffff,
            FBRD => self.fbrd = v & 0x3f,
            LCR_H => self.lcr_h = v & 0xff,
            CR => self.cr = v & 0xffff,
            IFLS => self.ifls = v & 0x3f,
            IMSC => {
                let was_tx = self.imsc & INT_TX != 0;
                self.imsc = v & 0x7ff;
                // Activer TXIM alors que la FIFO est vide lève aussitôt l'interruption.
                if !was_tx && self.imsc & INT_TX != 0 {
                    self.tx_ris = true;
                }
                self.update_irq();
            }
            ICR => {
                if v & INT_TX != 0 {
                    self.tx_ris = false;
                }
                self.update_irq();
            }
            DMACR => self.dmacr = v & 7,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::TestIrq;
    use std::sync::Mutex;

    fn uart() -> (Pl011, Arc<Mutex<Vec<u8>>>, Arc<TestIrq>) {
        let out = Arc::new(Mutex::new(Vec::new()));
        let o = out.clone();
        let irq = Arc::new(TestIrq::default());
        let u = Pl011::new(Box::new(move |b| o.lock().unwrap().push(b)), irq.clone());
        (u, out, irq)
    }

    #[test]
    fn emission() {
        let (mut u, out, _) = uart();
        for b in b"Shell> " {
            u.write(DR, 4, u64::from(*b));
        }
        assert_eq!(out.lock().unwrap().as_slice(), b"Shell> ");
        assert_eq!(u.read(FR, 4) & FR_TXFE, FR_TXFE);
        assert_eq!(u.read(FR, 4) & FR_TXFF, 0);
    }

    #[test]
    fn reception_et_interruption() {
        let (mut u, _, irq) = uart();
        assert_eq!(u.read(FR, 4) & FR_RXFE, FR_RXFE);
        u.write(IMSC, 4, u64::from(INT_RX));
        assert!(!irq.level());
        u.push_rx(b"ab");
        assert!(irq.level());
        assert_eq!(u.read(MIS, 4), u64::from(INT_RX));
        assert_eq!(u.read(DR, 4), u64::from(b'a'));
        assert!(irq.level());
        assert_eq!(u.read(DR, 4), u64::from(b'b'));
        assert!(!irq.level(), "FIFO vide : ligne basse");
        assert_eq!(u.read(FR, 4) & FR_RXFE, FR_RXFE);
        // Débordement de la FIFO : les octets en trop sont perdus.
        u.push_rx(&[1u8; 40]);
        assert_eq!(u.rx_len(), RX_FIFO);
        assert_eq!(u.read(FR, 4) & FR_RXFF, FR_RXFF);
    }

    #[test]
    fn interruption_emission() {
        let (mut u, _, irq) = uart();
        u.write(ICR, 4, u64::from(INT_TX));
        assert_eq!(u.read(RIS, 4) & u64::from(INT_TX), 0);
        u.write(IMSC, 4, u64::from(INT_TX));
        assert!(irq.level(), "TXIM sur FIFO vide : interruption immédiate");
        u.write(ICR, 4, u64::from(INT_TX));
        assert!(!irq.level());
        u.write(DR, 4, 0x41);
        assert!(irq.level());
    }

    #[test]
    fn identification_et_registres() {
        let (mut u, _, _) = uart();
        let periph: Vec<u64> = (0..4).map(|i| u.read(0xfe0 + i * 4, 4)).collect();
        assert_eq!(periph, [0x11, 0x10, 0x14, 0x00]);
        let cell: Vec<u64> = (0..4).map(|i| u.read(0xff0 + i * 4, 4)).collect();
        assert_eq!(cell, [0x0d, 0xf0, 0x05, 0xb1]);
        u.write(CR, 4, 0x301);
        assert_eq!(u.read(CR, 4), 0x301);
        u.write(LCR_H, 4, 0x70);
        assert_eq!(u.read(LCR_H, 4), 0x70);
        u.write(IBRD, 4, 13);
        assert_eq!(u.read(IBRD, 4), 13);
    }

    #[test]
    fn etat_aller_retour() {
        let (mut a, _, irq_a) = uart();
        a.write(IBRD, 4, 13);
        a.write(LCR_H, 4, 0x70);
        a.write(CR, 4, 0x301);
        a.write(IMSC, 4, u64::from(INT_RX));
        a.push_rx(b"xyz");
        assert!(irq_a.level());
        let mut w = SnapWriter::new();
        a.save_state(&mut w).unwrap();
        let bytes = w.into_bytes();
        let (mut b, _, irq_b) = uart();
        let mut r = SnapReader::new(&bytes);
        b.load_state(&mut r).unwrap();
        assert!(!irq_b.level(), "la ligne n'est relevée qu'après le GIC");
        b.restore_irq();
        assert!(irq_b.level());
        assert_eq!(b.read(IBRD, 4), 13);
        assert_eq!(b.read(LCR_H, 4), 0x70);
        assert_eq!(b.read(CR, 4), 0x301);
        assert_eq!(b.read(DR, 4), u64::from(b'x'));
        assert_eq!(b.rx_len(), 2);
        // Troncature refusée.
        let mut r = SnapReader::new(&bytes[..bytes.len() - 1]);
        assert!(b.load_state(&mut r).is_err());
    }
}
