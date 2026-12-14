//! Bus MMIO : routage des accès de l'invité vers les périphériques.

use std::sync::{Arc, Mutex};

use crate::snap::{SnapReader, SnapResult, SnapWriter};

/// Périphérique à registres mappés en mémoire. Les décalages sont relatifs à la base du
/// périphérique ; `size` vaut 1, 2, 4 ou 8 octets ; les valeurs sont celles du registre CPU
/// (petit-boutiste).
pub trait MmioDevice: Send {
    fn read(&mut self, offset: u64, size: usize) -> u64;
    fn write(&mut self, offset: u64, size: usize, value: u64);
    /// Version de la disposition de l'état sérialisé (instantanés à chaud, voir `snap`).
    fn state_version(&self) -> u32 {
        1
    }
    /// Sérialise l'état (rien par défaut : périphérique sans état).
    fn save_state(&self, _w: &mut SnapWriter) -> SnapResult<()> {
        Ok(())
    }
    /// Relit l'état écrit par `save_state` dans un périphérique fraîchement créé.
    fn load_state(&mut self, _r: &mut SnapReader) -> SnapResult<()> {
        Ok(())
    }
    /// Après la restauration du GIC : ré-affirme les lignes d'interruption selon l'état relu.
    fn restore_irq(&mut self) {}
}

/// Ligne d'interruption d'un périphérique (niveau haut/bas).
pub trait IrqLine: Send + Sync {
    fn set_level(&self, level: bool);
}

pub type SharedDevice = Arc<Mutex<dyn MmioDevice>>;

struct Entry {
    base: u64,
    len: u64,
    name: &'static str,
    dev: SharedDevice,
}

/// Table d'adresses des périphériques MMIO.
#[derive(Default)]
pub struct Bus {
    entries: Vec<Entry>,
}

impl Bus {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enregistre un périphérique sur `[base, base + len)`. Panique si la plage en chevauche une
    /// autre (erreur de construction de la carte machine).
    pub fn add(&mut self, name: &'static str, base: u64, len: u64, dev: SharedDevice) {
        for e in &self.entries {
            assert!(
                base + len <= e.base || e.base + e.len <= base,
                "{name} chevauche {}",
                e.name
            );
        }
        self.entries.push(Entry {
            base,
            len,
            name,
            dev,
        });
        self.entries.sort_by_key(|e| e.base);
    }

    fn find(&self, addr: u64) -> Option<&Entry> {
        let i = self.entries.partition_point(|e| e.base <= addr);
        let e = self.entries.get(i.checked_sub(1)?)?;
        (addr < e.base + e.len).then_some(e)
    }

    /// Noms et versions des sections d'état (`bus:<nom>`), dans l'ordre des adresses.
    pub fn state_names(&self) -> Vec<(String, u32)> {
        self.entries
            .iter()
            .map(|e| {
                (
                    format!("bus:{}", e.name),
                    e.dev.lock().unwrap().state_version(),
                )
            })
            .collect()
    }

    /// Sérialise chaque périphérique : `(nom de section, version, octets)`.
    pub fn save_states(&self) -> SnapResult<Vec<(String, u32, SnapWriter)>> {
        self.entries
            .iter()
            .map(|e| {
                let d = e.dev.lock().unwrap();
                let mut w = SnapWriter::new();
                d.save_state(&mut w)
                    .map_err(|x| crate::snap::SnapError(format!("{} : {x}", e.name)))?;
                Ok((format!("bus:{}", e.name), d.state_version(), w))
            })
            .collect()
    }

    /// Relit l'état du périphérique `name` (section `bus:<nom>`).
    pub fn load_state(&self, name: &str, r: &mut SnapReader) -> SnapResult<()> {
        let e = self
            .entries
            .iter()
            .find(|e| e.name == name)
            .ok_or_else(|| crate::snap::SnapError(format!("périphérique {name} introuvable")))?;
        e.dev
            .lock()
            .unwrap()
            .load_state(r)
            .map_err(|x| crate::snap::SnapError(format!("{name} : {x}")))
    }

    pub fn restore_irq(&self) {
        for e in &self.entries {
            e.dev.lock().unwrap().restore_irq();
        }
    }

    /// Nom du périphérique à `addr` (diagnostic).
    pub fn name_at(&self, addr: u64) -> Option<&'static str> {
        self.find(addr).map(|e| e.name)
    }

    /// Lecture ; `None` si aucun périphérique n'y répond.
    pub fn read(&self, addr: u64, size: usize) -> Option<u64> {
        let e = self.find(addr)?;
        let v = e.dev.lock().unwrap().read(addr - e.base, size);
        Some(v)
    }

    /// Écriture ; `false` si aucun périphérique n'y répond.
    pub fn write(&self, addr: u64, size: usize, value: u64) -> bool {
        match self.find(addr) {
            Some(e) => {
                e.dev.lock().unwrap().write(addr - e.base, size, value);
                true
            }
            None => false,
        }
    }
}

/// Ligne d'interruption factice pour les tests : mémorise le dernier niveau et le nombre de fronts.
#[derive(Default)]
pub struct TestIrq {
    level: std::sync::atomic::AtomicBool,
    rises: std::sync::atomic::AtomicU32,
}

impl TestIrq {
    pub fn level(&self) -> bool {
        self.level.load(std::sync::atomic::Ordering::SeqCst)
    }
    pub fn rises(&self) -> u32 {
        self.rises.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl IrqLine for TestIrq {
    fn set_level(&self, level: bool) {
        use std::sync::atomic::Ordering::SeqCst;
        if level && !self.level.swap(true, SeqCst) {
            self.rises.fetch_add(1, SeqCst);
        } else if !level {
            self.level.store(false, SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Reg(u64);
    impl MmioDevice for Reg {
        fn read(&mut self, offset: u64, _size: usize) -> u64 {
            self.0 + offset
        }
        fn write(&mut self, _offset: u64, _size: usize, value: u64) {
            self.0 = value;
        }
    }

    #[test]
    fn routage_et_trous() {
        let mut bus = Bus::new();
        bus.add("b", 0x2000, 0x100, Arc::new(Mutex::new(Reg(0))));
        bus.add("a", 0x1000, 0x100, Arc::new(Mutex::new(Reg(100))));
        assert_eq!(bus.read(0x1010, 4), Some(116));
        assert_eq!(bus.read(0x20ff, 1), Some(0xff));
        assert_eq!(bus.read(0x1100, 4), None);
        assert_eq!(bus.read(0xfff, 4), None);
        assert!(bus.write(0x1000, 4, 7));
        assert_eq!(bus.read(0x1000, 4), Some(7));
        assert!(!bus.write(0x3000, 4, 7));
        assert_eq!(bus.name_at(0x2001), Some("b"));
    }

    #[test]
    #[should_panic(expected = "chevauche")]
    fn chevauchement_refuse() {
        let mut bus = Bus::new();
        bus.add("a", 0x1000, 0x100, Arc::new(Mutex::new(Reg(0))));
        bus.add("b", 0x10ff, 0x100, Arc::new(Mutex::new(Reg(0))));
    }
}
