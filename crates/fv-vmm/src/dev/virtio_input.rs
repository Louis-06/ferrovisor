//! Clavier et tablette (pointeur absolu) virtio-input (type 18), comme les `virtio-keyboard-pci`
//! et `virtio-tablet-pci` de QEMU : le pilote Windows `vioinput` les attend tels quels.
//!
//! Deux files : `eventq` (0, l'invité y poste des tampons de 8 octets que l'hôte remplit avec des
//! `struct virtio_input_event { type, code, value }`) et `statusq` (1, l'invité y envoie les
//! voyants du clavier). La configuration est une fenêtre « select/subsel → données » du
//! périphérique, décrite par la norme (§5.8).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use super::virtio::{Io, VirtioBackend, VirtioCore, VirtioHandle, VirtioPci};
use crate::bus::IrqLine;
use crate::mem::GuestMemory;
use crate::msi::MsiSink;
use crate::snap::{SnapReader, SnapResult, SnapWriter};

// Types d'événements Linux.
pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_REL: u16 = 2;
pub const EV_ABS: u16 = 3;
pub const EV_LED: u16 = 0x11;
pub const EV_REP: u16 = 0x14;
// Codes.
pub const REL_HWHEEL: u16 = 6;
pub const REL_WHEEL: u16 = 8;
pub const REL_X: u16 = 0;
pub const REL_Y: u16 = 1;
pub const ABS_X: u16 = 0;
pub const ABS_Y: u16 = 1;
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
pub const LED_NUML: u16 = 0;
pub const LED_CAPSL: u16 = 1;
pub const LED_SCROLLL: u16 = 2;
/// Étendue des axes absolus (0 à 0x7fff comme `INPUT_EVENT_ABS_SIZE` de QEMU).
pub const ABS_MAX: u32 = 0x7fff;

// Sélecteurs de configuration.
#[cfg(test)]
const CFG_UNSET: u8 = 0x00;
const CFG_ID_NAME: u8 = 0x01;
const CFG_ID_SERIAL: u8 = 0x02;
const CFG_ID_DEVIDS: u8 = 0x03;
const CFG_PROP_BITS: u8 = 0x10;
const CFG_EV_BITS: u8 = 0x11;
const CFG_ABS_INFO: u8 = 0x12;

/// Type de périphérique virtio pour l'entrée.
pub const DEVICE_TYPE_INPUT: u16 = 18;

/// Plafond des événements en attente quand l'invité ne fournit pas de tampons.
const MAX_PENDING: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    Keyboard,
    Tablet,
    /// Souris relative : sous Windows, clics et molette là où l'agent a mis le curseur (écrans supplémentaires).
    Mouse,
}

/// Un événement d'entrée (type, code, valeur).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputEvent {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl InputEvent {
    pub const fn new(kind: u16, code: u16, value: i32) -> Self {
        Self { kind, code, value }
    }
    pub const SYNC: Self = Self::new(EV_SYN, 0, 0);

    fn bytes(self) -> [u8; 8] {
        let mut b = [0u8; 8];
        b[0..2].copy_from_slice(&self.kind.to_le_bytes());
        b[2..4].copy_from_slice(&self.code.to_le_bytes());
        b[4..8].copy_from_slice(&self.value.to_le_bytes());
        b
    }
}

/// Voyants du clavier rapportés par l'invité (bit 0 Arrêt défil., bit 1 Verr. num., bit 2 Verr.
/// maj. : la convention de l'encodage VNC « LED State » de QEMU).
pub type LedSink = Arc<dyn Fn(u8) + Send + Sync>;

struct Shared {
    pending: Mutex<VecDeque<InputEvent>>,
}

pub struct VirtioInput {
    kind: InputKind,
    select: u8,
    subsel: u8,
    shared: Arc<Shared>,
    leds: u8,
    on_leds: Option<LedSink>,
}

/// Codes `KEY_*` Linux que le clavier annonce (tous ceux que `keymap` sait produire).
pub fn keyboard_keys() -> Vec<u16> {
    let mut v: Vec<u16> = (1..=88).collect(); // ESC … F12 (dont KEY_102ND = 86)
    v.extend([
        89, 96, 97, 98, 99, 100, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111, 117, 119, 121,
        124, 125, 126, 127,
    ]);
    v
}

fn set_bit(bitmap: &mut Vec<u8>, bit: u16) {
    let byte = usize::from(bit / 8);
    if bitmap.len() <= byte {
        bitmap.resize(byte + 1, 0);
    }
    bitmap[byte] |= 1 << (bit % 8);
}

impl VirtioInput {
    fn name(&self) -> &'static str {
        match self.kind {
            InputKind::Keyboard => "Ferrovisor Virtio Keyboard",
            InputKind::Tablet => "Ferrovisor Virtio Tablet",
            InputKind::Mouse => "Ferrovisor Virtio Mouse",
        }
    }

    fn ev_bits(&self, ev: u8) -> Vec<u8> {
        let mut b = Vec::new();
        match (self.kind, u16::from(ev)) {
            (InputKind::Keyboard, EV_KEY) => {
                keyboard_keys().into_iter().for_each(|k| set_bit(&mut b, k))
            }
            (InputKind::Keyboard, EV_LED) => {
                for l in [LED_NUML, LED_CAPSL, LED_SCROLLL] {
                    set_bit(&mut b, l);
                }
            }
            (InputKind::Keyboard, EV_REP) => b.push(0),
            (InputKind::Tablet | InputKind::Mouse, EV_KEY) => {
                for k in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE] {
                    set_bit(&mut b, k);
                }
            }
            (InputKind::Tablet | InputKind::Mouse, EV_REL) => {
                if self.kind == InputKind::Mouse {
                    set_bit(&mut b, REL_X);
                    set_bit(&mut b, REL_Y);
                }
                set_bit(&mut b, REL_WHEEL);
                set_bit(&mut b, REL_HWHEEL);
            }
            (InputKind::Tablet, EV_ABS) => {
                set_bit(&mut b, ABS_X);
                set_bit(&mut b, ABS_Y);
            }
            _ => {}
        }
        // Un bitmap vide s'annonce avec une taille nulle.
        if b.iter().all(|x| *x == 0)
            && !matches!((self.kind, u16::from(ev)), (InputKind::Keyboard, EV_REP))
        {
            b.clear();
        }
        b
    }

    /// Contenu de la fenêtre de configuration pour (select, subsel) : octets de données.
    fn config_data(&self) -> Vec<u8> {
        match self.select {
            CFG_ID_NAME => self.name().as_bytes().to_vec(),
            CFG_ID_SERIAL => b"0000".to_vec(),
            CFG_ID_DEVIDS => {
                // bustype BUS_VIRTUAL (6), fournisseur 0x0627, produit (clavier 1, souris 2, tablette 3), version 1.
                let product: u16 = match self.kind {
                    InputKind::Keyboard => 1,
                    InputKind::Mouse => 2,
                    InputKind::Tablet => 3,
                };
                let mut d = Vec::new();
                for v in [6u16, 0x0627, product, 1] {
                    d.extend_from_slice(&v.to_le_bytes());
                }
                d
            }
            CFG_PROP_BITS => Vec::new(),
            CFG_EV_BITS => self.ev_bits(self.subsel),
            CFG_ABS_INFO if self.kind == InputKind::Tablet && u16::from(self.subsel) <= ABS_Y => {
                // struct virtio_input_absinfo : min, max, fuzz, flat, res.
                let mut d = Vec::new();
                for v in [0u32, ABS_MAX, 0, 0, 0] {
                    d.extend_from_slice(&v.to_le_bytes());
                }
                d
            }
            _ => Vec::new(),
        }
    }

    /// Remplit les tampons de l'invité avec les événements en attente.
    fn deliver(&mut self, io: &mut Io) {
        loop {
            let ev = {
                let p = self.shared.pending.lock().unwrap();
                match p.front() {
                    Some(e) => *e,
                    None => return,
                }
            };
            let Some(chain) = io.pop(0) else { return };
            let n = io.write_chain(&chain, &ev.bytes());
            io.complete(0, &chain, n as u32);
            self.shared.pending.lock().unwrap().pop_front();
        }
    }

    fn handle_status(&mut self, io: &mut Io) {
        while let Some(chain) = io.pop(1) {
            let data = io.read_chain(&chain);
            for e in data.chunks_exact(8) {
                let kind = u16::from_le_bytes([e[0], e[1]]);
                let code = u16::from_le_bytes([e[2], e[3]]);
                let value = i32::from_le_bytes([e[4], e[5], e[6], e[7]]);
                if kind == EV_LED {
                    let bit = match code {
                        LED_SCROLLL => 1,
                        LED_NUML => 2,
                        LED_CAPSL => 4,
                        _ => 0,
                    };
                    if value != 0 {
                        self.leds |= bit;
                    } else {
                        self.leds &= !bit;
                    }
                } else if kind == EV_SYN {
                    if let Some(f) = &self.on_leds {
                        f(self.leds);
                    }
                }
            }
            io.complete(1, &chain, 0);
        }
    }
}

impl VirtioBackend for VirtioInput {
    fn features(&self) -> u64 {
        0
    }
    fn num_queues(&self) -> usize {
        2
    }

    fn config_read(&self, off: u64, size: usize) -> u64 {
        // Disposition : select (0), subsel (1), size (2), réservé (3..8), données (8..136).
        let data = self.config_data();
        let mut out = [0u8; 8];
        for (k, slot) in out.iter_mut().enumerate().take(size.min(8)) {
            let o = off + k as u64;
            *slot = match o {
                0 => self.select,
                1 => self.subsel,
                2 => data.len().min(128) as u8,
                8..=135 => data.get((o - 8) as usize).copied().unwrap_or(0),
                _ => 0,
            };
        }
        u64::from_le_bytes(out)
    }

    fn config_write(&mut self, off: u64, size: usize, value: u64) {
        for k in 0..size.min(8) as u64 {
            let b = (value >> (8 * k)) as u8;
            match off + k {
                0 => self.select = b,
                1 => self.subsel = b,
                _ => {}
            }
        }
    }

    fn notify(&mut self, io: &mut Io, q: usize) {
        match q {
            0 => self.deliver(io),
            1 => self.handle_status(io),
            _ => {}
        }
    }

    fn poll(&mut self, io: &mut Io) {
        self.deliver(io);
    }

    fn reset(&mut self) {
        self.select = 0;
        self.subsel = 0;
        self.leds = 0;
    }

    fn save_state(&self, w: &mut SnapWriter) {
        w.u8(self.select);
        w.u8(self.subsel);
        w.u8(self.leds);
        let p = self.shared.pending.lock().unwrap();
        w.u32(p.len() as u32);
        for e in p.iter() {
            w.raw(&e.bytes());
        }
    }

    fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        self.select = r.u8()?;
        self.subsel = r.u8()?;
        self.leds = r.u8()?;
        let n = r.u32()? as usize;
        let mut p = self.shared.pending.lock().unwrap();
        p.clear();
        for _ in 0..n {
            p.push_back(InputEvent {
                kind: r.u16()?,
                code: r.u16()?,
                value: r.i32()?,
            });
        }
        Ok(())
    }
}

/// Envoi d'événements depuis l'hôte (threads VNC, contrôle).
#[derive(Clone)]
pub struct InputHandle {
    shared: Arc<Shared>,
    core: VirtioHandle,
}

impl InputHandle {
    /// Met les événements en file (suivis d'un `EV_SYN`) et réveille le périphérique.
    pub fn send(&self, events: &[InputEvent]) {
        {
            let mut p = self.shared.pending.lock().unwrap();
            if p.len() + events.len() + 1 > MAX_PENDING {
                // L'invité ne consomme pas : on jette les plus anciens plutôt que de grossir.
                let drop = (p.len() + events.len() + 1).saturating_sub(MAX_PENDING);
                let n = drop.min(p.len());
                p.drain(..n);
            }
            p.extend(events.iter().copied());
            p.push_back(InputEvent::SYNC);
        }
        self.core.poll();
    }

    /// Retire et renvoie les événements en attente (tests : l'invité n'a pas fourni de tampons).
    #[cfg(test)]
    pub fn pending_events(&self) -> Vec<InputEvent> {
        self.shared.pending.lock().unwrap().drain(..).collect()
    }

    pub fn pending(&self) -> usize {
        self.shared.pending.lock().unwrap().len()
    }
}

/// Construit un périphérique PCI virtio-input et sa poignée.
pub fn new_input(
    kind: InputKind,
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    msi: Arc<dyn MsiSink>,
    on_leds: Option<LedSink>,
) -> (VirtioPci, InputHandle) {
    let shared = Arc::new(Shared {
        pending: Mutex::new(VecDeque::new()),
    });
    let backend = VirtioInput {
        kind,
        select: 0,
        subsel: 0,
        shared: shared.clone(),
        leds: 0,
        on_leds,
    };
    let class = match kind {
        InputKind::Keyboard => 0x09_0000,
        InputKind::Tablet => 0x09_8000,
        InputKind::Mouse => 0x09_0200,
    };
    let (pci, core) = VirtioPci::new(
        DEVICE_TYPE_INPUT,
        class,
        VirtioCore::new(mem, irq, Box::new(backend)).with_msix(msi),
    );
    (pci, InputHandle { shared, core })
}

#[cfg(test)]
mod tests {
    use super::super::virtio::testutil::*;
    use super::*;

    fn rig(kind: InputKind) -> (Rig, InputHandle, Arc<Mutex<Vec<u8>>>) {
        let leds = Arc::new(Mutex::new(Vec::new()));
        let l2 = leds.clone();
        // Construit le cœur à la main pour garder la poignée sur le même cœur que le banc d'essai.
        let shared = Arc::new(Shared {
            pending: Mutex::new(VecDeque::new()),
        });
        let backend = VirtioInput {
            kind,
            select: 0,
            subsel: 0,
            shared: shared.clone(),
            leds: 0,
            on_leds: Some(Arc::new(move |b| l2.lock().unwrap().push(b))),
        };
        let rig = Rig::new(Box::new(backend));
        let handle = InputHandle {
            shared,
            core: VirtioHandle(rig.core.clone()),
        };
        (rig, handle, leds)
    }

    fn select(r: &Rig, sel: u8, sub: u8) -> (usize, Vec<u8>) {
        r.dev_write(0, 2, u64::from(sel) | u64::from(sub) << 8);
        let n = r.dev_read(2, 1) as usize;
        let data = (0..n).map(|i| r.dev_read(8 + i as u64, 1) as u8).collect();
        (n, data)
    }

    #[test]
    fn configuration_du_clavier() {
        let (r, _, _) = rig(InputKind::Keyboard);
        let (_, name) = select(&r, CFG_ID_NAME, 0);
        assert_eq!(name, b"Ferrovisor Virtio Keyboard");
        let (n, ids) = select(&r, CFG_ID_DEVIDS, 0);
        assert_eq!(n, 8);
        assert_eq!(u16::from_le_bytes([ids[0], ids[1]]), 6, "BUS_VIRTUAL");
        let (n, keys) = select(&r, CFG_EV_BITS, EV_KEY as u8);
        assert!(n >= 16);
        let has = |k: u16| keys[usize::from(k / 8)] >> (k % 8) & 1 == 1;
        assert!(
            has(1) && has(30) && has(57) && has(28),
            "Échap, A, Espace, Entrée"
        );
        assert!(has(125) && has(103), "Windows gauche, flèche haut");
        assert!(!has(0));
        // Voyants et répétition annoncés ; relatif et absolu absents.
        assert_eq!(select(&r, CFG_EV_BITS, EV_LED as u8).1, vec![0b111]);
        assert_eq!(select(&r, CFG_EV_BITS, EV_REP as u8).0, 1);
        assert_eq!(select(&r, CFG_EV_BITS, EV_ABS as u8).0, 0);
        assert_eq!(select(&r, CFG_EV_BITS, EV_REL as u8).0, 0);
        assert_eq!(select(&r, CFG_ABS_INFO, 0).0, 0, "pas d'axe sur un clavier");
        assert_eq!(select(&r, CFG_UNSET, 0).0, 0);
    }

    #[test]
    fn configuration_de_la_tablette() {
        let (r, _, _) = rig(InputKind::Tablet);
        let (_, name) = select(&r, CFG_ID_NAME, 0);
        assert_eq!(name, b"Ferrovisor Virtio Tablet");
        let (n, abs) = select(&r, CFG_ABS_INFO, ABS_X as u8);
        assert_eq!(n, 20);
        assert_eq!(u32::from_le_bytes(abs[4..8].try_into().unwrap()), ABS_MAX);
        assert_eq!(select(&r, CFG_ABS_INFO, ABS_Y as u8).0, 20);
        assert_eq!(select(&r, CFG_ABS_INFO, 2).0, 0, "pas de troisième axe");
        assert_eq!(select(&r, CFG_EV_BITS, EV_ABS as u8).1, vec![0b11]);
        let (_, rel) = select(&r, CFG_EV_BITS, EV_REL as u8);
        assert_eq!(rel[1], 1, "REL_WHEEL (8)");
        assert_eq!(rel[0], 1 << 6, "REL_HWHEEL (6)");
        let (_, keys) = select(&r, CFG_EV_BITS, EV_KEY as u8);
        assert_eq!(keys.len(), 0x112 / 8 + 1);
        assert_eq!(keys[0x110 / 8], 0b111, "boutons gauche, droit, milieu");
        assert_eq!(select(&r, CFG_EV_BITS, EV_LED as u8).0, 0);
    }

    #[test]
    fn evenements_attendent_les_tampons_puis_partent() {
        let (mut r, h, _) = rig(InputKind::Keyboard);
        // Aucun tampon : les événements restent en attente.
        h.send(&[InputEvent::new(EV_KEY, 30, 1)]);
        assert_eq!(h.pending(), 2);
        assert!(r.take_used(0).is_empty());
        // L'invité poste trois tampons de 8 octets et notifie.
        for i in 0..3u16 {
            r.post(0, &[(q_data(0) + 16 * u64::from(i), 8, true)], i);
        }
        r.kick(0);
        let used = r.take_used(0);
        assert_eq!(
            used,
            vec![(0, 8), (1, 8)],
            "touche puis SYN ; le troisième reste disponible"
        );
        let mut b = [0u8; 8];
        r.mem.read(q_data(0), &mut b);
        assert_eq!(b, InputEvent::new(EV_KEY, 30, 1).bytes());
        r.mem.read(q_data(0) + 16, &mut b);
        assert_eq!(b, InputEvent::SYNC.bytes());
        assert_eq!(h.pending(), 0);
        assert!(r.irq.level());
        // Nouvel événement : consomme le troisième tampon sans notification de l'invité.
        h.send(&[InputEvent::new(EV_KEY, 30, 0)]);
        assert_eq!(h.pending(), 1, "le SYN attend un tampon");
        assert_eq!(r.take_used(0), vec![(2, 8)]);
    }

    #[test]
    fn voyants_recus_par_la_file_d_etat() {
        let (mut r, _, leds) = rig(InputKind::Keyboard);
        let ev = |t: u16, c: u16, v: i32| InputEvent::new(t, c, v).bytes();
        let mut data = Vec::new();
        data.extend(ev(EV_LED, LED_CAPSL, 1));
        data.extend(ev(EV_LED, LED_NUML, 1));
        data.extend(ev(EV_SYN, 0, 0));
        r.mem.write(q_data(1), &data);
        r.post(1, &[(q_data(1), data.len() as u32, false)], 0);
        r.kick(1);
        assert_eq!(r.take_used(1), vec![(0, 0)]);
        assert_eq!(
            *leds.lock().unwrap(),
            vec![0b110],
            "Verr. maj. + Verr. num."
        );
        let mut data = Vec::new();
        data.extend(ev(EV_LED, LED_CAPSL, 0));
        data.extend(ev(EV_SYN, 0, 0));
        r.mem.write(q_data(1) + 0x100, &data);
        r.post(1, &[(q_data(1) + 0x100, data.len() as u32, false)], 1);
        r.kick(1);
        assert_eq!(leds.lock().unwrap().last(), Some(&0b010));
    }

    #[test]
    fn file_d_attente_bornee() {
        let (_r, h, _) = rig(InputKind::Tablet);
        for i in 0..(MAX_PENDING as i32 * 2) {
            h.send(&[InputEvent::new(EV_ABS, ABS_X, i)]);
        }
        assert!(h.pending() <= MAX_PENDING);
    }
}
