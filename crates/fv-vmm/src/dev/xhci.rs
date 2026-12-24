//! Contrôleur USB 3 (xHCI 1.0) sur PCI : c'est lui que voient Windows (`usbxhci`), Linux
//! (`xhci-pci`) et le firmware, sans pilote à installer.
//!
//! Quatre prises USB 2 et quatre prises USB 3. Un appareil est tout ce qui implémente
//! [`UsbDevice`] : un vrai appareil du Mac ou un appareil simulé ; il se branche et se retire à
//! chaud ([`Hub::attach`], [`Hub::detach`]).
//!
//! Répartition des rôles : les accès aux registres sont traités dans le thread du vCPU ; un thread
//! exécute les commandes (certaines attendent l'arrêt d'un transfert) ; chaque point de terminaison
//! (« endpoint ») ouvert a son thread, qui lit son anneau et attend l'appareil. Rien n'attend
//! l'appareil en tenant le verrou du contrôleur.
//!
//! Non géré : transferts isochrones (webcams, cartes son), flux multiples, concentrateurs.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use fv_usb::{Speed, UsbDevice, UsbError};

use crate::bus::IrqLine;
use crate::mem::GuestMemory;
use crate::msi::{msix_capability, MsiSink, MsiX, MSIX_ENABLE, MSIX_FUNCTION_MASK};
use crate::pci::{ConfigSpace, PciDevice};
use crate::snap::{self, SnapReader, SnapResult, SnapWriter};

// ---------------------------------------------------------------------------------------------
// Constantes

const MAX_SLOTS: usize = 32;
const PORTS: usize = 8;
/// Prises 0 à 3 : USB 2 ; 4 à 7 : USB 3.
const USB2_PORTS: usize = 4;

const BAR0_SIZE: u64 = 0x4000;
const CAP_LEN: u64 = 0x40;
const PORT_OFF: u64 = 0x440;
const PORT_END: u64 = PORT_OFF + 16 * PORTS as u64;
const RT_OFF: u64 = 0x1000;
const DB_OFF: u64 = 0x2000;
const MSIX_TABLE_OFF: u64 = 0x3000;
const MSIX_PBA_OFF: u64 = 0x3800;
const MSIX_VECTORS: usize = 1;

const CMD_RS: u32 = 1;
const CMD_HCRST: u32 = 1 << 1;
const CMD_INTE: u32 = 1 << 2;
const CMD_CRS: u32 = 1 << 9;

const STS_HCH: u32 = 1;
const STS_EINT: u32 = 1 << 3;
const STS_PCD: u32 = 1 << 4;
const STS_SRE: u32 = 1 << 10;
const STS_RW1C: u32 = 1 << 2 | STS_EINT | STS_PCD | STS_SRE;

const PORTSC_CCS: u32 = 1;
const PORTSC_PED: u32 = 1 << 1;
const PORTSC_PR: u32 = 1 << 4;
const PORTSC_PP: u32 = 1 << 9;
const PORTSC_LWS: u32 = 1 << 16;
const PORTSC_CSC: u32 = 1 << 17;
const PORTSC_WRC: u32 = 1 << 19;
const PORTSC_PRC: u32 = 1 << 21;
const PORTSC_PLC: u32 = 1 << 22;
/// Bits « changement » (écriture d'un 1 pour effacer).
const PORTSC_CHANGES: u32 = 0x7f << 17;
/// Réveils : conservés tels quels.
const PORTSC_WAKE: u32 = 7 << 25;
const PORTSC_WPR: u32 = 1 << 31;
const PLS_U0: u32 = 0;
const PLS_U3: u32 = 3;
const PLS_RXDETECT: u32 = 5;
const PLS_POLLING: u32 = 7;
const PLS_RESUME: u32 = 15;

const IMAN_IP: u32 = 1;
const IMAN_IE: u32 = 2;
const ERDP_EHB: u64 = 1 << 3;

const TRB_NORMAL: u32 = 1;
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_EVENT_DATA: u32 = 7;
const TRB_NOOP: u32 = 8;
const CR_ENABLE_SLOT: u32 = 9;
const CR_DISABLE_SLOT: u32 = 10;
const CR_ADDRESS_DEVICE: u32 = 11;
const CR_CONFIGURE_EP: u32 = 12;
const CR_EVALUATE_CTX: u32 = 13;
const CR_RESET_EP: u32 = 14;
const CR_STOP_EP: u32 = 15;
const CR_SET_DEQUEUE: u32 = 16;
const CR_RESET_DEVICE: u32 = 17;
const CR_NOOP: u32 = 23;
const EV_TRANSFER: u32 = 32;
const EV_COMMAND: u32 = 33;
const EV_PORT: u32 = 34;

const TRB_CYCLE: u32 = 1;
const TRB_TC: u32 = 1 << 1;
const TRB_ISP: u32 = 1 << 2;
const TRB_CH: u32 = 1 << 4;
const TRB_IOC: u32 = 1 << 5;
const TRB_IDT: u32 = 1 << 6;
/// « Block Set Address » (Address Device) et « Deconfigure » (Configure Endpoint).
const TRB_BSR: u32 = 1 << 9;

const CC_SUCCESS: u32 = 1;
const CC_TRANSACTION: u32 = 4;
const CC_TRB: u32 = 5;
const CC_STALL: u32 = 6;
const CC_BANDWIDTH: u32 = 8;
const CC_NO_SLOTS: u32 = 9;
const CC_SLOT_DISABLED: u32 = 11;
const CC_EP_DISABLED: u32 = 12;
const CC_SHORT: u32 = 13;
const CC_PARAMETER: u32 = 17;
const CC_CONTEXT_STATE: u32 = 19;
const CC_RING_STOPPED: u32 = 24;
const CC_STOPPED: u32 = 26;

const EP_DISABLED: u32 = 0;
const EP_RUNNING: u32 = 1;
const EP_HALTED: u32 = 2;
const EP_STOPPED: u32 = 3;
const EP_ERROR: u32 = 4;

const SLOT_DEFAULT: u32 = 1;
const SLOT_ADDRESSED: u32 = 2;
const SLOT_CONFIGURED: u32 = 3;

/// Bornes d'un transfert, contre un invité qui décrirait un anneau absurde.
const MAX_TD_TRBS: usize = 4096;
const MAX_TD_BYTES: usize = 16 << 20;
/// Événements retenus quand l'anneau de l'invité est plein.
const MAX_PENDING: usize = 4096;

// ---------------------------------------------------------------------------------------------
// Anneaux

#[derive(Clone, Copy, Default, Debug)]
struct Trb {
    addr: u64,
    param: u64,
    status: u32,
    control: u32,
}

impl Trb {
    fn kind(&self) -> u32 {
        self.control >> 10 & 0x3f
    }
    fn len(&self) -> usize {
        (self.status & 0x1_ffff) as usize
    }
    fn slot(&self) -> usize {
        (self.control >> 24) as usize
    }
    fn ep(&self) -> usize {
        (self.control >> 16 & 0x1f) as usize
    }
    /// Porte des octets de données.
    fn has_data(&self) -> bool {
        matches!(self.kind(), TRB_NORMAL | TRB_DATA)
    }
}

/// Position de lecture dans un anneau de l'invité.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Ring {
    ptr: u64,
    cycle: bool,
}

impl Ring {
    fn from_reg(v: u64) -> Self {
        Self {
            ptr: v & !0xf,
            cycle: v & 1 != 0,
        }
    }
    fn to_reg(self) -> u64 {
        self.ptr | u64::from(self.cycle)
    }

    /// Lit l'élément suivant (liens suivis) ; `None` si l'invité ne l'a pas encore fourni.
    fn next(&mut self, mem: &GuestMemory) -> Option<Trb> {
        // Deux liens de suite sont permis ; davantage serait une boucle.
        for _ in 0..4 {
            let mut raw = [0u8; 16];
            if self.ptr == 0 || !mem.read(self.ptr, &mut raw) {
                return None;
            }
            let word = |i: usize| u32::from_le_bytes(raw[i..i + 4].try_into().unwrap());
            let t = Trb {
                addr: self.ptr,
                param: u64::from(word(0)) | u64::from(word(4)) << 32,
                status: word(8),
                control: word(12),
            };
            if (t.control & TRB_CYCLE != 0) != self.cycle {
                return None;
            }
            if t.kind() == TRB_LINK {
                self.ptr = t.param & !0xf;
                self.cycle ^= t.control & TRB_TC != 0;
                continue;
            }
            self.ptr += 16;
            return Some(t);
        }
        None
    }

    /// Lit un transfert entier ; `None` s'il est incomplet. `control` : du paquet SETUP à l'étape
    /// d'état. Une erreur signale un transfert hors bornes ou mal formé.
    fn next_td(&mut self, mem: &GuestMemory, control: bool) -> Option<Result<Vec<Trb>, Trb>> {
        let mut at = *self;
        let mut td = Vec::new();
        let mut bytes = 0;
        loop {
            let t = at.next(mem)?;
            if control && td.is_empty() && !matches!(t.kind(), TRB_SETUP | TRB_NOOP) {
                *self = at;
                return Some(Err(t));
            }
            if t.has_data() {
                bytes += t.len();
            }
            td.push(t);
            if td.len() > MAX_TD_TRBS || bytes > MAX_TD_BYTES {
                *self = at;
                return Some(Err(t));
            }
            let chained = t.control & TRB_CH != 0;
            let more =
                control && td[0].kind() == TRB_SETUP && !td.iter().any(|t| t.kind() == TRB_STATUS);
            if !chained && !more {
                *self = at;
                return Some(Ok(td));
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Points de terminaison

#[derive(Default)]
struct EpState {
    ring: Ring,
    running: bool,
    /// L'invité a sonné depuis la dernière lecture de l'anneau.
    rung: bool,
    busy: bool,
    quit: bool,
}

struct Endpoint {
    slot: usize,
    /// Index de contexte : 1 pour le contrôle, sinon 2 × numéro + (1 si entrée).
    dci: usize,
    dev: Arc<dyn UsbDevice>,
    state: Mutex<EpState>,
    cv: Condvar,
}

impl Endpoint {
    /// Adresse USB (bit 7 : entrée) ; 0 pour le contrôle.
    fn address(&self) -> u8 {
        if self.dci == 1 {
            0
        } else {
            (self.dci / 2) as u8 | if self.dci & 1 != 0 { 0x80 } else { 0 }
        }
    }

    fn ring_bell(&self) {
        self.state.lock().unwrap().rung = true;
        self.cv.notify_all();
    }

    /// Arrête le point et attend que son transfert rende la main. Renvoie faux s'il ne tournait pas.
    fn halt(&self, quit: bool) -> bool {
        let mut s = self.state.lock().unwrap();
        let was = s.running;
        s.running = false;
        s.quit |= quit;
        self.cv.notify_all();
        // L'interruption peut précéder de peu le début du transfert : on la répète.
        while s.busy {
            drop(s);
            self.dev.abort(self.address());
            s = self.state.lock().unwrap();
            if s.busy {
                s = self.cv.wait_timeout(s, Duration::from_millis(5)).unwrap().0;
            }
        }
        was
    }
}

/// Octets échangés et issue d'un transfert.
struct Outcome {
    code: u32,
    got: usize,
}

fn error_code(e: UsbError) -> u32 {
    match e {
        UsbError::Stall => CC_STALL,
        UsbError::Aborted => CC_STOPPED,
        UsbError::Io => CC_TRANSACTION,
    }
}

/// Exécute un transfert. Les données de l'invité sont lues ou écrites dans l'ordre des éléments.
fn perform(mem: &GuestMemory, ep: &Endpoint, td: &[Trb]) -> Outcome {
    let bad = Outcome {
        code: CC_TRB,
        got: 0,
    };
    let total: usize = td.iter().filter(|t| t.has_data()).map(Trb::len).sum();
    let mut data = vec![0u8; total];
    let setup = (ep.dci == 1).then(|| td[0].param.to_le_bytes());
    let input = match &setup {
        Some(s) => s[0] & 0x80 != 0,
        None => ep.dci & 1 != 0,
    };
    if td[0].kind() == TRB_NOOP {
        return Outcome {
            code: CC_SUCCESS,
            got: 0,
        };
    }
    if !input {
        let mut at = 0;
        for t in td.iter().filter(|t| t.has_data()) {
            let part = &mut data[at..at + t.len()];
            if t.control & TRB_IDT != 0 {
                let Some(src) = t.param.to_le_bytes().get(..part.len()).map(<[u8]>::to_vec) else {
                    return bad;
                };
                part.copy_from_slice(&src);
            } else if !mem.read(t.param, part) {
                return bad;
            }
            at += t.len();
        }
    }
    let r = match setup {
        Some(s) => ep.dev.control(s, &mut data),
        None => ep.dev.transfer(ep.address(), &mut data),
    };
    let got = match r {
        Ok(n) => n.min(total),
        Err(e) => {
            return Outcome {
                code: error_code(e),
                got: 0,
            }
        }
    };
    if input {
        let mut at = 0;
        for t in td.iter().filter(|t| t.has_data()) {
            let n = t.len().min(got - at);
            if !mem.write(t.param, &data[at..at + n]) {
                return bad;
            }
            at += n;
        }
    }
    Outcome {
        code: CC_SUCCESS,
        got,
    }
}

/// Événements à publier pour un transfert terminé.
fn report(slot: usize, dci: usize, td: &[Trb], out: &Outcome) -> Vec<Trb> {
    let mut left = out.got;
    let mut events = Vec::new();
    let (mut short, mut reported) = (false, false);
    let mut total = 0u32;
    for t in td {
        let mut chunk = 0;
        if t.has_data() {
            chunk = t.len();
            if chunk > left {
                chunk = left;
                short |= out.code == CC_SUCCESS;
            }
            left -= chunk;
            total += chunk as u32;
        }
        if t.kind() == TRB_STATUS {
            // L'étape d'état a son propre compte rendu.
            reported = false;
            short = false;
        }
        let failed = out.code != CC_SUCCESS && left == 0;
        let wanted = t.control & TRB_IOC != 0 || short && t.control & TRB_ISP != 0 || failed;
        if !reported && wanted {
            let event_data = t.kind() == TRB_EVENT_DATA;
            let code = if out.code == CC_SUCCESS && short {
                CC_SHORT
            } else {
                out.code
            };
            let (param, length) = if event_data {
                (t.param, std::mem::take(&mut total) & 0xff_ffff)
            } else {
                let rest = if t.has_data() { t.len() - chunk } else { 0 };
                (t.addr, rest as u32)
            };
            events.push(Trb {
                addr: 0,
                param,
                status: length | code << 24,
                control: EV_TRANSFER << 10
                    | u32::from(event_data) << 2
                    | (dci as u32) << 16
                    | (slot as u32) << 24,
            });
            reported = true;
            if out.code != CC_SUCCESS {
                break;
            }
        }
        if t.kind() == TRB_SETUP {
            reported = false;
            short = false;
        }
    }
    events
}

// ---------------------------------------------------------------------------------------------
// Contrôleur

#[derive(Clone, Default)]
struct Port {
    portsc: u32,
    dev: Option<Arc<dyn UsbDevice>>,
}

impl Port {
    fn pls(&self) -> u32 {
        self.portsc >> 5 & 0xf
    }
    fn set_pls(&mut self, s: u32) {
        self.portsc = self.portsc & !(0xf << 5) | s << 5;
    }
}

#[derive(Default)]
struct Slot {
    port: Option<usize>,
    /// Indexés par DCI.
    eps: [Option<Arc<Endpoint>>; 32],
}

#[derive(Default)]
struct Core {
    usbcmd: u32,
    usbsts: u32,
    dnctrl: u32,
    crcr_lo: u32,
    cmd_ring: Ring,
    cmd_running: bool,
    cmd_rung: bool,
    dcbaap: u64,
    config: u32,
    iman: u32,
    imod: u32,
    erstsz: u32,
    erstba: u64,
    erdp: u64,
    ev_base: u64,
    ev_size: u32,
    ev_at: u32,
    ev_cycle: bool,
    pending: VecDeque<Trb>,
    ports: Vec<Port>,
    slots: Vec<Option<Slot>>,
}

impl Core {
    fn new() -> Self {
        let mut c = Core {
            ports: vec![Port::default(); PORTS],
            slots: (0..=MAX_SLOTS).map(|_| None).collect(),
            ..Default::default()
        };
        c.reset();
        c
    }

    /// Réinitialise les registres ; les appareils restent branchés. Les points doivent être arrêtés.
    fn reset(&mut self) {
        let ports = std::mem::take(&mut self.ports);
        let n = self.slots.len();
        *self = Core {
            usbsts: STS_HCH,
            ports,
            slots: (0..n).map(|_| None).collect(),
            ..Default::default()
        };
        for i in 0..self.ports.len() {
            self.ports[i].portsc = 0;
            self.plug(i);
        }
    }

    fn running(&self) -> bool {
        self.usbcmd & CMD_RS != 0
    }

    /// Recalcule l'état d'une prise d'après ce qui y est branché.
    fn plug(&mut self, i: usize) {
        let p = &mut self.ports[i];
        let old = p.portsc & PORTSC_CCS;
        p.portsc = PORTSC_PP | p.portsc & (PORTSC_WAKE | PORTSC_CHANGES);
        match &p.dev {
            Some(d) => {
                p.portsc |= PORTSC_CCS | (d.speed() as u32) << 10;
                if i >= USB2_PORTS {
                    // Un lien USB 3 s'établit seul.
                    p.portsc |= PORTSC_PED;
                    p.set_pls(PLS_U0);
                } else {
                    p.set_pls(PLS_POLLING);
                }
            }
            None => p.set_pls(PLS_RXDETECT),
        }
        if p.portsc & PORTSC_CCS != old {
            p.portsc |= PORTSC_CSC;
        }
    }
}

struct Inner {
    core: Mutex<Core>,
    cmd_cv: Condvar,
    stop: AtomicBool,
    msix: Mutex<MsiX>,
    irq: Arc<dyn IrqLine>,
    mem: Arc<GuestMemory>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap()
    }

    fn refresh_intx(&self, c: &Core) {
        let level = !self.msix.lock().unwrap().is_enabled()
            && c.iman & (IMAN_IP | IMAN_IE) == IMAN_IP | IMAN_IE
            && c.usbcmd & CMD_INTE != 0;
        self.irq.set_level(level);
    }

    /// Signale à l'invité qu'il y a des événements.
    fn interrupt(&self, c: &mut Core) {
        let already = c.erdp & ERDP_EHB != 0;
        c.erdp |= ERDP_EHB;
        c.iman |= IMAN_IP;
        c.usbsts |= STS_EINT;
        if already {
            return;
        }
        if c.iman & IMAN_IE != 0 && c.usbcmd & CMD_INTE != 0 && self.msix.lock().unwrap().trigger(0)
        {
            c.iman &= !IMAN_IP;
        }
        self.refresh_intx(c);
    }

    fn ev_ptr(c: &Core) -> u64 {
        c.ev_base.wrapping_add(16 * u64::from(c.ev_at))
    }

    /// Écrit dans l'anneau ce qui y tient encore.
    fn flush_events(&self, c: &mut Core) {
        let mut wrote = false;
        while c.ev_size != 0 && !c.pending.is_empty() {
            let next = if c.ev_at + 1 == c.ev_size {
                0
            } else {
                c.ev_at + 1
            };
            if c.ev_base.wrapping_add(16 * u64::from(next)) == c.erdp & !0xf {
                break; // plein : la suite partira quand l'invité aura lu
            }
            let e = c.pending.pop_front().unwrap();
            let mut raw = [0u8; 12];
            raw[..8].copy_from_slice(&e.param.to_le_bytes());
            raw[8..].copy_from_slice(&e.status.to_le_bytes());
            let at = Self::ev_ptr(c);
            self.mem.write(at, &raw);
            // Le bit de cycle rend l'événement visible : en dernier.
            std::sync::atomic::fence(Ordering::SeqCst);
            self.mem.write_u32(
                at.wrapping_add(12),
                e.control & !TRB_CYCLE | u32::from(c.ev_cycle),
            );
            c.ev_at = next;
            c.ev_cycle ^= next == 0;
            wrote = true;
        }
        if wrote {
            self.interrupt(c);
        }
    }

    fn post(&self, c: &mut Core, e: Trb) {
        if c.pending.len() < MAX_PENDING {
            c.pending.push_back(e);
        }
        self.flush_events(c);
    }

    fn command_done(&self, c: &mut Core, addr: u64, code: u32, slot: usize) {
        self.post(
            c,
            Trb {
                addr: 0,
                param: addr,
                status: code << 24,
                control: EV_COMMAND << 10 | (slot as u32) << 24,
            },
        );
    }

    /// Prévient l'invité d'un changement sur la prise `i`.
    fn port_event(&self, c: &mut Core, i: usize) {
        c.usbsts |= STS_PCD;
        if c.running() {
            self.post(
                c,
                Trb {
                    addr: 0,
                    param: ((i + 1) as u64) << 24,
                    status: CC_SUCCESS << 24,
                    control: EV_PORT << 10,
                },
            );
        }
    }

    fn port_write(&self, c: &mut Core, i: usize, v: u32) {
        let mut notify = 0;
        let p = &mut c.ports[i];
        p.portsc &= !(v & PORTSC_CHANGES);
        p.portsc = p.portsc & !PORTSC_WAKE | v & PORTSC_WAKE;
        let warm = v & PORTSC_WPR != 0 && i >= USB2_PORTS;
        if v & PORTSC_PR != 0 || warm {
            if let Some(d) = &p.dev {
                d.reset();
                p.portsc |= PORTSC_PED;
                p.set_pls(PLS_U0);
                notify = PORTSC_PRC | if warm { PORTSC_WRC } else { 0 };
            }
        } else if v & PORTSC_LWS != 0 {
            let (old, new) = (p.pls(), v >> 5 & 0xf);
            match new {
                PLS_U0 if old != PLS_U0 && p.dev.is_some() => {
                    p.set_pls(PLS_U0);
                    notify = PORTSC_PLC;
                }
                PLS_U3 if old < PLS_U3 => p.set_pls(PLS_U3),
                PLS_RESUME if old == PLS_U3 => p.set_pls(PLS_RESUME),
                _ => {}
            }
        } else if v & PORTSC_PED != 0 {
            p.portsc &= !PORTSC_PED;
        }
        let fresh = notify & !p.portsc;
        p.portsc |= notify;
        if fresh != 0 {
            self.port_event(c, i);
        }
    }

    // -- contextes en mémoire invitée

    /// Contexte de sortie de l'emplacement `slot`.
    fn out_ctx(&self, c: &Core, slot: usize) -> Option<u64> {
        let p = self.mem.read_u64(c.dcbaap.wrapping_add(8 * slot as u64))? & !0x3f;
        (p != 0).then_some(p)
    }

    fn set_ep_ctx(&self, c: &Core, slot: usize, dci: usize, state: u32, ring: Option<Ring>) {
        let Some(ctx) = self.out_ctx(c, slot) else {
            return;
        };
        let at = ctx.wrapping_add(32 * dci as u64);
        let dw0 = self.mem.read_u32(at).unwrap_or(0);
        self.mem.write_u32(at, dw0 & !7 | state);
        if let Some(r) = ring {
            self.mem
                .write(at.wrapping_add(8), &r.to_reg().to_le_bytes());
        }
    }

    fn ep_ctx_state(&self, c: &Core, slot: usize, dci: usize) -> u32 {
        self.out_ctx(c, slot)
            .and_then(|x| self.mem.read_u32(x.wrapping_add(32 * dci as u64)))
            .map_or(EP_DISABLED, |v| v & 7)
    }

    fn set_slot_state(&self, c: &Core, slot: usize, state: u32, address: Option<u32>) {
        let Some(ctx) = self.out_ctx(c, slot) else {
            return;
        };
        let dw3 = self.mem.read_u32(ctx.wrapping_add(12)).unwrap_or(0);
        let addr = address.unwrap_or(dw3 & 0xff);
        self.mem.write_u32(ctx.wrapping_add(12), state << 27 | addr);
    }

    // -- points de terminaison

    fn open(
        self: &Arc<Self>,
        c: &mut Core,
        slot: usize,
        dci: usize,
        dev: &Arc<dyn UsbDevice>,
        ring: Ring,
    ) {
        let ep = Arc::new(Endpoint {
            slot,
            dci,
            dev: dev.clone(),
            state: Mutex::new(EpState {
                ring,
                running: true,
                ..Default::default()
            }),
            cv: Condvar::new(),
        });
        let (me, worker) = (self.clone(), ep.clone());
        let started = std::thread::Builder::new()
            .name(format!("usb-{slot}-{dci}"))
            .spawn(move || me.serve(&worker));
        if started.is_ok() {
            if let Some(s) = &mut c.slots[slot] {
                s.eps[dci] = Some(ep);
            }
        }
    }

    /// Boucle d'un point de terminaison.
    fn serve(&self, ep: &Endpoint) {
        loop {
            {
                let mut s = ep.state.lock().unwrap();
                while !s.quit && !(s.running && s.rung) {
                    s = ep.cv.wait(s).unwrap();
                }
                if s.quit {
                    return;
                }
                s.busy = true;
            }
            self.serve_one(ep);
            ep.state.lock().unwrap().busy = false;
            ep.cv.notify_all();
        }
    }

    fn serve_one(&self, ep: &Endpoint) {
        let (before, after, td) = {
            let _gate = snap::gate().enter();
            let mut s = ep.state.lock().unwrap();
            let before = s.ring;
            // Remis avant la lecture : une sonnerie pendant celle-ci en déclenche une autre.
            s.rung = false;
            let mut at = before;
            let Some(td) = at.next_td(&self.mem, ep.dci == 1) else {
                return;
            };
            s.rung = true;
            (before, at, td)
        };
        // Sans le portail : l'appareil peut répondre dans longtemps.
        let (td, out) = match td {
            Ok(td) => {
                let out = perform(&self.mem, ep, &td);
                (td, out)
            }
            Err(t) => (
                vec![t],
                Outcome {
                    code: CC_TRB,
                    got: 0,
                },
            ),
        };
        let _gate = snap::gate().enter();
        let events = report(ep.slot, ep.dci, &td, &out);
        // Ordre des verrous : contrôleur, puis point.
        let mut c = self.lock();
        let mut s = ep.state.lock().unwrap();
        match out.code {
            CC_SUCCESS => s.ring = after,
            // Interruption arrivée trop tard pour le transfert visé : celui-ci recommence.
            CC_STOPPED if s.running => return,
            // Repris au même endroit si l'invité relance le point.
            CC_STOPPED => s.ring = before,
            code => {
                s.ring = before;
                s.running = false;
                let state = if code == CC_TRB { EP_ERROR } else { EP_HALTED };
                if !s.quit {
                    self.set_ep_ctx(&c, ep.slot, ep.dci, state, Some(before));
                }
            }
        }
        // Un point fermé n'a plus rien à annoncer.
        if s.quit {
            return;
        }
        drop(s);
        for e in events {
            self.post(&mut c, e);
        }
    }

    fn endpoint(&self, slot: usize, dci: usize) -> Option<Arc<Endpoint>> {
        self.lock().slots.get(slot)?.as_ref()?.eps.get(dci)?.clone()
    }

    /// Ferme des points de terminaison (sans tenir le verrou pendant l'attente).
    fn close(&self, slot: usize, which: impl Fn(usize) -> bool) {
        let gone: Vec<_> = {
            let mut c = self.lock();
            let Some(Some(s)) = c.slots.get_mut(slot) else {
                return;
            };
            s.eps
                .iter_mut()
                .enumerate()
                .filter(|(i, _)| which(*i))
                .filter_map(|(_, e)| e.take())
                .collect()
        };
        for e in gone {
            e.halt(true);
        }
    }

    fn close_all(&self) {
        for i in 1..=MAX_SLOTS {
            self.close(i, |_| true);
        }
    }

    fn hc_reset(&self) {
        self.close_all();
        let mut c = self.lock();
        c.reset();
        self.refresh_intx(&c);
    }

    // -- commandes

    /// Thread des commandes : anneau de commandes et réinitialisation du contrôleur.
    fn command_loop(self: &Arc<Self>) {
        loop {
            {
                let mut c = self.lock();
                while !self.stop.load(Ordering::SeqCst) && !c.cmd_rung && c.usbcmd & CMD_HCRST == 0
                {
                    c = self.cmd_cv.wait(c).unwrap();
                }
            }
            if self.stop.load(Ordering::SeqCst) {
                return;
            }
            self.run_commands();
        }
    }

    fn run_commands(self: &Arc<Self>) {
        loop {
            // Portail des instantanés, sauf si un appareil est branché : une commande peut alors
            // attendre un transfert qui a lui-même besoin du portail (et l'instantané est refusé).
            // Un anneau refermé sur lui-même ne s'épuise jamais : l'arrêt de la machine doit passer quand même.
            if self.stop.load(Ordering::SeqCst) {
                return;
            }
            let alone = self.lock().ports.iter().all(|p| p.dev.is_none());
            let _gate = alone.then(|| snap::gate().enter());
            let t = {
                let mut c = self.lock();
                if c.usbcmd & CMD_HCRST != 0 {
                    drop(c);
                    self.hc_reset();
                    return;
                }
                c.cmd_rung = false;
                if !c.running() {
                    return;
                }
                c.cmd_running = true;
                let mut ring = c.cmd_ring;
                let t = ring.next(&self.mem);
                c.cmd_ring = ring;
                match t {
                    Some(t) => t,
                    None => return,
                }
            };
            let (code, slot) = self.command(&t);
            let mut c = self.lock();
            self.command_done(&mut c, t.addr, code, slot);
        }
    }

    fn command(self: &Arc<Self>, t: &Trb) -> (u32, usize) {
        match t.kind() {
            CR_NOOP => return (CC_SUCCESS, 0),
            CR_ENABLE_SLOT => {
                let mut c = self.lock();
                let max = ((c.config & 0xff) as usize).min(MAX_SLOTS);
                return match (1..=max).find(|i| c.slots[*i].is_none()) {
                    Some(i) => {
                        c.slots[i] = Some(Slot::default());
                        (CC_SUCCESS, i)
                    }
                    None => (CC_NO_SLOTS, 0),
                };
            }
            _ => {}
        }
        let slot = t.slot();
        if !self.lock().slots.get(slot).is_some_and(Option::is_some) {
            return (CC_SLOT_DISABLED, slot);
        }
        let code = match t.kind() {
            CR_DISABLE_SLOT => {
                self.close(slot, |_| true);
                let mut c = self.lock();
                self.set_slot_state(&c, slot, 0, None);
                c.slots[slot] = None;
                CC_SUCCESS
            }
            CR_ADDRESS_DEVICE => self.address_device(slot, t),
            CR_CONFIGURE_EP => self.configure(slot, t),
            CR_EVALUATE_CTX => self.evaluate(slot, t),
            CR_RESET_EP => self.reset_ep(slot, t.ep()),
            CR_STOP_EP => self.stop_ep(slot, t.ep()),
            CR_SET_DEQUEUE => self.set_dequeue(slot, t),
            CR_RESET_DEVICE => {
                self.close(slot, |i| i > 1);
                let c = self.lock();
                for i in 2..32 {
                    self.set_ep_ctx(&c, slot, i, EP_DISABLED, None);
                }
                self.set_slot_state(&c, slot, SLOT_DEFAULT, Some(0));
                CC_SUCCESS
            }
            _ => CC_TRB,
        };
        (code, slot)
    }

    fn copy(&self, from: u64, to: u64) -> bool {
        let mut b = [0u8; 32];
        self.mem.read(from, &mut b) && self.mem.write(to, &b)
    }

    fn address_device(self: &Arc<Self>, slot: usize, t: &Trb) -> u32 {
        let input = t.param & !0xf;
        let read = |off: u64| self.mem.read_u32(input.wrapping_add(off)).unwrap_or(0);
        // Prise demandée, lue une seule fois. Si elle change, plus aucun point ne doit rester sur l'ancien appareil :
        // il survivrait à son retrait.
        let port = (read(32 + 4) >> 16 & 0xff) as usize;
        let before = self.lock().slots[slot].as_ref().and_then(|s| s.port);
        let moved = before.is_some_and(|p| p + 1 != port);
        self.close(slot, |i| i == 1 || moved);
        let mut c = self.lock();
        let (Some(out), 3) = (self.out_ctx(&c, slot), read(4) & 3) else {
            return CC_PARAMETER;
        };
        // Appareil derrière un concentrateur : non géré.
        if read(32) & 0xf_ffff != 0 || port == 0 || port > PORTS {
            return CC_PARAMETER;
        }
        let port = port - 1;
        let taken = |i: usize, s: &Option<Slot>| {
            i != slot && s.as_ref().is_some_and(|s| s.port == Some(port))
        };
        if c.slots.iter().enumerate().any(|(i, s)| taken(i, s)) {
            return CC_PARAMETER;
        }
        let Some(dev) = c.ports[port].dev.clone() else {
            return CC_TRANSACTION;
        };
        if !self.copy(input.wrapping_add(32), out)
            || !self.copy(input.wrapping_add(64), out.wrapping_add(32))
        {
            return CC_PARAMETER;
        }
        let Some(ring) = self
            .mem
            .read_u64(input.wrapping_add(64 + 8))
            .map(Ring::from_reg)
        else {
            return CC_PARAMETER;
        };
        if let Some(s) = &mut c.slots[slot] {
            s.port = Some(port);
        }
        if t.control & TRB_BSR != 0 {
            self.set_slot_state(&c, slot, SLOT_DEFAULT, Some(0));
        } else {
            self.set_slot_state(&c, slot, SLOT_ADDRESSED, Some(slot as u32));
        }
        self.set_ep_ctx(&c, slot, 1, EP_RUNNING, None);
        self.open(&mut c, slot, 1, &dev, ring);
        CC_SUCCESS
    }

    fn configure(self: &Arc<Self>, slot: usize, t: &Trb) -> u32 {
        let input = t.param & !0xf;
        let deconfigure = t.control & TRB_BSR != 0;
        let read = |off: u64| self.mem.read_u32(input.wrapping_add(off)).unwrap_or(0);
        let (drop_flags, add) = if deconfigure {
            (!3, 0)
        } else {
            (read(0) & !3, read(4) & !3)
        };
        let (out, port, dev) = {
            let c = self.lock();
            let port = c.slots[slot].as_ref().and_then(|s| s.port);
            let (Some(out), Some(port)) = (self.out_ctx(&c, slot), port) else {
                return CC_CONTEXT_STATE;
            };
            (out, port, c.ports[port].dev.clone())
        };
        let kind = |i: usize| read(32 * (i as u64 + 1) + 4) >> 3 & 7;
        // Types 1 et 5 : isochrone. Refus propre : le pilote garde le réglage précédent.
        if (2..32).any(|i| add >> i & 1 != 0 && matches!(kind(i), 1 | 5)) {
            return CC_BANDWIDTH;
        }
        self.close(slot, |i| i > 1 && (drop_flags | add) >> i & 1 != 0);
        let mut c = self.lock();
        // Retiré pendant la fermeture des points : on ne rouvre rien dessus.
        let dev = dev.filter(|d| {
            let now = c.ports[port].dev.as_ref();
            now.is_some_and(|n| Arc::ptr_eq(n, d))
        });
        for i in 2..32usize {
            let at = 32 * i as u64;
            if drop_flags >> i & 1 != 0 {
                self.set_ep_ctx(&c, slot, i, EP_DISABLED, None);
            }
            if add >> i & 1 == 0 {
                continue;
            }
            let Some(dev) = &dev else {
                return CC_TRANSACTION;
            };
            let ring = self
                .mem
                .read_u64(input.wrapping_add(at + 32 + 8))
                .map(Ring::from_reg);
            let (true, Some(ring)) = (
                self.copy(input.wrapping_add(at + 32), out.wrapping_add(at)),
                ring,
            ) else {
                return CC_PARAMETER;
            };
            self.set_ep_ctx(&c, slot, i, EP_RUNNING, None);
            self.open(&mut c, slot, i, dev, ring);
        }
        // Nombre de contextes valides (bits 31:27 du premier mot).
        let dw0 = self.mem.read_u32(out).unwrap_or(0) & !(0x1f << 27);
        let entries = if deconfigure {
            1 << 27
        } else {
            read(32) & 0x1f << 27
        };
        self.mem.write_u32(out, dw0 | entries);
        let any = c.slots[slot]
            .as_ref()
            .is_some_and(|s| s.eps[2..].iter().any(Option::is_some));
        let state = if any { SLOT_CONFIGURED } else { SLOT_ADDRESSED };
        self.set_slot_state(&c, slot, state, None);
        CC_SUCCESS
    }

    fn evaluate(&self, slot: usize, t: &Trb) -> u32 {
        let input = t.param & !0xf;
        let c = self.lock();
        let Some(out) = self.out_ctx(&c, slot) else {
            return CC_CONTEXT_STATE;
        };
        let add = self.mem.read_u32(input.wrapping_add(4)).unwrap_or(0);
        let merge = |off_in: u64, off_out: u64, mask: u32| {
            let new = self.mem.read_u32(input.wrapping_add(off_in)).unwrap_or(0) & mask;
            let old = self.mem.read_u32(out.wrapping_add(off_out)).unwrap_or(0) & !mask;
            self.mem.write_u32(out.wrapping_add(off_out), old | new);
        };
        if add & 1 != 0 {
            merge(32 + 4, 4, 0xffff); // latence de sortie maximale
            merge(32 + 8, 8, 0xffc0_0000); // numéro d'interrupteur
        }
        if add & 2 != 0 {
            merge(64 + 4, 32 + 4, 0xffff_0000); // taille de paquet du point 0
        }
        CC_SUCCESS
    }

    fn reset_ep(&self, slot: usize, dci: usize) -> u32 {
        let Some(ep) = self.endpoint(slot, dci) else {
            return CC_EP_DISABLED;
        };
        {
            let c = self.lock();
            if self.ep_ctx_state(&c, slot, dci) != EP_HALTED {
                return CC_CONTEXT_STATE;
            }
            self.set_ep_ctx(&c, slot, dci, EP_STOPPED, None);
        }
        ep.dev.clear_halt(ep.address());
        CC_SUCCESS
    }

    fn stop_ep(&self, slot: usize, dci: usize) -> u32 {
        let Some(ep) = self.endpoint(slot, dci) else {
            return CC_EP_DISABLED;
        };
        // Le compte rendu « interrompu » du transfert en cours part pendant cette attente.
        if !ep.halt(false) {
            return CC_CONTEXT_STATE;
        }
        let c = self.lock();
        let ring = ep.state.lock().unwrap().ring;
        self.set_ep_ctx(&c, slot, dci, EP_STOPPED, Some(ring));
        CC_SUCCESS
    }

    fn set_dequeue(&self, slot: usize, t: &Trb) -> u32 {
        let Some(ep) = self.endpoint(slot, t.ep()) else {
            return CC_EP_DISABLED;
        };
        let c = self.lock();
        if !matches!(self.ep_ctx_state(&c, slot, t.ep()), EP_STOPPED | EP_ERROR) {
            return CC_CONTEXT_STATE;
        }
        let ring = Ring::from_reg(t.param);
        ep.state.lock().unwrap().ring = ring;
        self.set_ep_ctx(&c, slot, t.ep(), EP_STOPPED, Some(ring));
        CC_SUCCESS
    }

    fn doorbell(&self, slot: usize, v: u32) {
        if slot == 0 {
            if v & 0xff == 0 {
                self.lock().cmd_rung = true;
                self.cmd_cv.notify_all();
            }
            return;
        }
        let dci = (v & 0x1f) as usize;
        let c = self.lock();
        let Some(ep) = c
            .slots
            .get(slot)
            .and_then(Option::as_ref)
            .and_then(|s| s.eps[dci].clone())
        else {
            return;
        };
        let mut s = ep.state.lock().unwrap();
        if !s.running {
            // Sonner relance un point arrêté, pas un point en erreur.
            if self.ep_ctx_state(&c, slot, dci) != EP_STOPPED {
                return;
            }
            s.running = true;
            self.set_ep_ctx(&c, slot, dci, EP_RUNNING, None);
        }
        drop(s);
        drop(c);
        ep.ring_bell();
    }

    // -- registres

    fn read32(&self, off: u64) -> u32 {
        let c = self.lock();
        let hi = |v: u64| (v >> 32) as u32;
        match off {
            0x00 => 0x0100_0000 | CAP_LEN as u32,
            0x04 => MAX_SLOTS as u32 | 1 << 8 | (PORTS as u32) << 24,
            0x08 => 0xf, // seuil d'ordonnancement ; un seul segment d'anneau d'événements
            0x10 => (0x20 / 4) << 16 | 1, // capacités étendues en 0x20 ; adresses de 64 bits
            0x14 => DB_OFF as u32,
            0x18 => RT_OFF as u32,
            // Protocoles des prises : USB 2.0 puis USB 3.0.
            0x20 => 0x0200_0002 | 4 << 8,
            0x24 | 0x34 => u32::from_le_bytes(*b"USB "),
            0x28 => 1 | (USB2_PORTS as u32) << 8,
            0x30 => 0x0300_0002,
            0x38 => (USB2_PORTS as u32 + 1) | ((PORTS - USB2_PORTS) as u32) << 8,
            0x40 => c.usbcmd,
            0x44 => c.usbsts,
            0x48 => 1, // pages de 4 Kio
            0x54 => c.dnctrl,
            0x58 => u32::from(c.cmd_running) << 3, // les autres bits se lisent à zéro
            0x70 => c.dcbaap as u32,
            0x74 => hi(c.dcbaap),
            0x78 => c.config,
            o if (PORT_OFF..PORT_END).contains(&o) => {
                let i = ((o - PORT_OFF) / 16) as usize;
                if o & 0xf == 0 {
                    c.ports[i].portsc
                } else {
                    0
                }
            }
            0x1020 => c.iman,
            0x1024 => c.imod,
            0x1028 => c.erstsz,
            0x1030 => c.erstba as u32,
            0x1034 => hi(c.erstba),
            0x1038 => c.erdp as u32,
            0x103c => hi(c.erdp),
            _ => 0,
        }
    }

    fn write32(&self, off: u64, v: u32) {
        if (DB_OFF..DB_OFF + 4 * (MAX_SLOTS as u64 + 1)).contains(&off) {
            self.doorbell(((off - DB_OFF) / 4) as usize, v);
            return;
        }
        let mut guard = self.lock();
        let c = &mut *guard;
        let lo = |old: u64| old & !0xffff_ffff | u64::from(v);
        let hi = |old: u64| old & 0xffff_ffff | u64::from(v) << 32;
        match off {
            0x40 => {
                if v & CMD_HCRST != 0 {
                    // Le thread des commandes s'en charge ; le bit retombe quand c'est fait.
                    c.usbcmd |= CMD_HCRST;
                    self.cmd_cv.notify_all();
                    return;
                }
                if v & CMD_CRS != 0 {
                    // État non conservé pendant la veille : l'invité réinitialise le contrôleur.
                    c.usbsts |= STS_SRE;
                }
                let was = c.running();
                c.usbcmd = v & 0xc0d;
                if c.running() {
                    c.usbsts &= !STS_HCH;
                } else {
                    c.usbsts |= STS_HCH;
                    c.cmd_running = false;
                }
                if c.running() && !was {
                    for i in 0..PORTS {
                        if c.ports[i].portsc & PORTSC_CHANGES != 0 {
                            self.port_event(c, i);
                        }
                    }
                }
                self.refresh_intx(c);
            }
            0x44 => c.usbsts &= !(v & STS_RW1C),
            0x54 => c.dnctrl = v & 0xffff,
            0x58 => {
                if c.cmd_running && v & 6 != 0 {
                    // Arrêt demandé : la commande en cours est toujours déjà finie.
                    c.cmd_running = false;
                    let at = c.cmd_ring.ptr;
                    self.command_done(c, at, CC_RING_STOPPED, 0);
                } else {
                    c.crcr_lo = v;
                }
            }
            0x5c => {
                if !c.cmd_running {
                    c.cmd_ring = Ring::from_reg(u64::from(c.crcr_lo) | u64::from(v) << 32);
                }
            }
            0x70 => c.dcbaap = lo(c.dcbaap) & !0x3f,
            0x74 => c.dcbaap = hi(c.dcbaap),
            0x78 => c.config = v & 0xff,
            o if (PORT_OFF..PORT_END).contains(&o) && o & 0xf == 0 => {
                self.port_write(c, ((o - PORT_OFF) / 16) as usize, v);
            }
            0x1020 => {
                c.iman = c.iman & !(v & IMAN_IP) & !IMAN_IE | v & IMAN_IE;
                self.refresh_intx(c);
            }
            0x1024 => c.imod = v,
            0x1028 => c.erstsz = v & 0xffff,
            0x1030 => c.erstba = lo(c.erstba) & !0x3f,
            0x1034 => {
                c.erstba = hi(c.erstba);
                c.ev_base = self.mem.read_u64(c.erstba).unwrap_or(0) & !0x3f;
                c.ev_size = self.mem.read_u32(c.erstba.wrapping_add(8)).unwrap_or(0) & 0xffff;
                if c.erstsz == 0 || c.ev_size < 16 {
                    c.ev_size = 0;
                }
                c.ev_at = 0;
                c.ev_cycle = true;
            }
            0x1038 => {
                let busy = c.erdp & ERDP_EHB & !u64::from(v);
                c.erdp = lo(c.erdp) & !ERDP_EHB | busy;
            }
            0x103c => {
                c.erdp = hi(c.erdp);
                self.flush_events(c);
                // L'invité s'est arrêté avant la fin : il faut le prévenir de nouveau.
                if c.ev_size != 0 && c.erdp & ERDP_EHB == 0 && Self::ev_ptr(c) != c.erdp & !0xf {
                    self.interrupt(c);
                }
            }
            _ => {}
        }
    }
}

/// Branchement à chaud, depuis n'importe quel thread.
#[derive(Clone)]
pub struct Hub(Arc<Inner>);

impl Hub {
    /// Branche un appareil sur une prise libre de sa vitesse ; renvoie le numéro de la prise.
    pub fn attach(&self, dev: Arc<dyn UsbDevice>) -> Option<usize> {
        let _gate = snap::gate().enter();
        let range = if dev.speed() == Speed::Super {
            USB2_PORTS..PORTS
        } else {
            0..USB2_PORTS
        };
        let mut c = self.0.lock();
        let i = range.into_iter().find(|i| c.ports[*i].dev.is_none())?;
        c.ports[i].dev = Some(dev);
        c.plug(i);
        self.0.port_event(&mut c, i);
        Some(i)
    }

    /// Retire l'appareil de la prise `i`. Au retour, plus aucun transfert n'est en cours.
    pub fn detach(&self, i: usize) -> bool {
        let slots: Vec<usize> = {
            let mut c = self.0.lock();
            let Some(dev) = c.ports.get_mut(i).and_then(|p| p.dev.take()) else {
                return false;
            };
            c.plug(i);
            self.0.port_event(&mut c, i);
            (1..=MAX_SLOTS)
                .filter(|s| {
                    c.slots[*s].as_ref().is_some_and(|s| {
                        let mut eps = s.eps.iter().flatten();
                        s.port == Some(i) || eps.any(|e| Arc::ptr_eq(&e.dev, &dev))
                    })
                })
                .collect()
        };
        for s in slots {
            self.0.close(s, |_| true);
        }
        true
    }

    /// Prises occupées.
    pub fn attached(&self) -> Vec<usize> {
        let c = self.0.lock();
        (0..PORTS).filter(|i| c.ports[*i].dev.is_some()).collect()
    }
}

pub struct Xhci {
    cfg: ConfigSpace,
    msix_cap: usize,
    inner: Arc<Inner>,
    worker: Option<JoinHandle<()>>,
}

impl Xhci {
    pub fn new(mem: Arc<GuestMemory>, irq: Arc<dyn IrqLine>, msi: Arc<dyn MsiSink>) -> Self {
        let mut cfg = ConfigSpace::new(0x1b36, 0x000d, 0x0c_0330, 1, (0x1af4, 0x1100));
        cfg.add_mem_bar(0, BAR0_SIZE, true, false);
        let cap = msix_capability(MSIX_VECTORS, 0, MSIX_TABLE_OFF as u32, MSIX_PBA_OFF as u32);
        let msix_cap = cfg.add_capability(&cap);
        cfg.add_writable(msix_cap + 3, 0xc0);
        let inner = Arc::new(Inner {
            core: Mutex::new(Core::new()),
            cmd_cv: Condvar::new(),
            stop: AtomicBool::new(false),
            msix: Mutex::new(MsiX::new(MSIX_VECTORS, msi)),
            irq,
            mem,
        });
        let me = inner.clone();
        let worker = std::thread::Builder::new()
            .name("usb-commandes".into())
            .spawn(move || me.command_loop())
            .ok();
        Self {
            cfg,
            msix_cap,
            inner,
            worker,
        }
    }

    pub fn hub(&self) -> Hub {
        Hub(self.inner.clone())
    }
}

impl Drop for Xhci {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        // Prend le verrou pour ne pas perdre le réveil d'un thread sur le point d'attendre.
        drop(self.inner.lock());
        self.inner.cmd_cv.notify_all();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        self.inner.close_all();
        for p in &mut self.inner.lock().ports {
            p.dev = None;
        }
        self.inner.irq.set_level(false);
    }
}

impl PciDevice for Xhci {
    fn config(&self) -> &ConfigSpace {
        &self.cfg
    }
    fn config_mut(&mut self) -> &mut ConfigSpace {
        &mut self.cfg
    }

    fn config_written(&mut self) {
        let ctl = u16::from(self.cfg.raw_byte(self.msix_cap + 3)) << 8;
        self.inner
            .msix
            .lock()
            .unwrap()
            .set_control(ctl & (MSIX_ENABLE | MSIX_FUNCTION_MASK));
        let c = self.inner.lock();
        self.inner.refresh_intx(&c);
    }

    fn bar_read(&mut self, bar: usize, off: u64, size: usize) -> u64 {
        if bar != 0 {
            return 0;
        }
        if (MSIX_TABLE_OFF..MSIX_TABLE_OFF + 16 * MSIX_VECTORS as u64).contains(&off) {
            let m = self.inner.msix.lock().unwrap();
            return m.table_read(off - MSIX_TABLE_OFF, size);
        }
        if (MSIX_PBA_OFF..MSIX_PBA_OFF + 8).contains(&off) {
            let m = self.inner.msix.lock().unwrap();
            return m.pba_read(off - MSIX_PBA_OFF, size);
        }
        let base = off & !3;
        let low = u64::from(self.inner.read32(base));
        if size >= 8 {
            return low | u64::from(self.inner.read32(base + 4)) << 32;
        }
        low >> (8 * (off & 3)) & ((1 << (8 * size as u64)) - 1)
    }

    fn bar_write(&mut self, bar: usize, off: u64, size: usize, value: u64) {
        if bar != 0 {
            return;
        }
        if (MSIX_TABLE_OFF..MSIX_TABLE_OFF + 16 * MSIX_VECTORS as u64).contains(&off) {
            let mut m = self.inner.msix.lock().unwrap();
            m.table_write(off - MSIX_TABLE_OFF, size, value);
            return;
        }
        // Les registres n'acceptent que des mots de 32 bits entiers (xHCI 5.1).
        if off & 3 != 0 || size < 4 {
            return;
        }
        self.inner.write32(off, value as u32);
        if size >= 8 {
            self.inner.write32(off + 4, (value >> 32) as u32);
        }
    }

    fn state_name(&self) -> &'static str {
        "xhci"
    }

    /// Un instantané n'est pris que sans appareil branché : il n'y a alors aucun point ouvert.
    fn save_state(&self, w: &mut SnapWriter) {
        let c = self.inner.lock();
        for v in [
            c.usbcmd, c.usbsts, c.dnctrl, c.crcr_lo, c.config, c.iman, c.imod, c.erstsz, c.ev_size,
            c.ev_at,
        ] {
            w.u32(v);
        }
        for v in [c.cmd_ring.to_reg(), c.dcbaap, c.erstba, c.erdp, c.ev_base] {
            w.u64(v);
        }
        for v in [c.cmd_running, c.cmd_rung, c.ev_cycle] {
            w.bool(v);
        }
        for p in &c.ports {
            w.u32(p.portsc);
        }
        w.u32(
            (1..=MAX_SLOTS)
                .filter(|i| c.slots[*i].is_some())
                .fold(0, |a, i| a | 1 << (i - 1)),
        );
        w.u32(c.pending.len() as u32);
        for e in &c.pending {
            w.u64(e.param);
            w.u32(e.status);
            w.u32(e.control);
        }
        drop(c);
        self.inner.msix.lock().unwrap().save_state(w);
    }

    fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        let mut guard = self.inner.lock();
        let c = &mut *guard;
        for v in [
            &mut c.usbcmd,
            &mut c.usbsts,
            &mut c.dnctrl,
            &mut c.crcr_lo,
            &mut c.config,
            &mut c.iman,
            &mut c.imod,
            &mut c.erstsz,
            &mut c.ev_size,
            &mut c.ev_at,
        ] {
            *v = r.u32()?;
        }
        c.cmd_ring = Ring::from_reg(r.u64()?);
        for v in [&mut c.dcbaap, &mut c.erstba, &mut c.erdp, &mut c.ev_base] {
            *v = r.u64()?;
        }
        for v in [&mut c.cmd_running, &mut c.cmd_rung, &mut c.ev_cycle] {
            *v = r.bool()?;
        }
        if c.ev_size != 0 && c.ev_at >= c.ev_size {
            return snap::err("USB : position invalide dans l'anneau d'événements");
        }
        for p in &mut c.ports {
            p.portsc = r.u32()?;
        }
        let slots = r.u32()?;
        for (i, slot) in c.slots.iter_mut().skip(1).enumerate() {
            *slot = ((slots >> i) & 1 != 0).then(Slot::default);
        }
        let n = r.u32()? as usize;
        if n > MAX_PENDING {
            return snap::err("USB : trop d'événements en attente");
        }
        c.pending.clear();
        for _ in 0..n {
            c.pending.push_back(Trb {
                addr: 0,
                param: r.u64()?,
                status: r.u32()?,
                control: r.u32()?,
            });
        }
        drop(guard);
        self.inner.msix.lock().unwrap().load_state(r)?;
        self.inner.cmd_cv.notify_all();
        Ok(())
    }

    fn restore_irq(&mut self) {
        let c = self.inner.lock();
        self.inner.refresh_intx(&c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fv_usb::disk::UsbDisk;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    const BASE: u64 = 0x4000_0000;
    const DCBAA: u64 = BASE + 0x1000;
    const CMD: u64 = BASE + 0x2000;
    const ERST: u64 = BASE + 0x3000;
    const EVENTS: u64 = BASE + 0x4000;
    const INPUT: u64 = BASE + 0x5000;
    const OUTPUT: u64 = BASE + 0x6000;
    const RINGS: u64 = BASE + 0x10000;
    const DATA: u64 = BASE + 0x40000;

    #[derive(Default)]
    struct Irq(AtomicBool);
    impl IrqLine for Irq {
        fn set_level(&self, l: bool) {
            self.0.store(l, Ordering::SeqCst);
        }
    }

    /// Pilote minimal : un anneau par point, événements lus dans l'ordre.
    struct Driver {
        x: Xhci,
        mem: Arc<GuestMemory>,
        irq: Arc<Irq>,
        at: [u64; 33],
        ev: u64,
        cycle: bool,
    }

    impl Driver {
        fn new() -> Self {
            let mem = Arc::new(GuestMemory::new(BASE, 8 << 20).unwrap());
            let irq = Arc::new(Irq::default());
            let x = Xhci::new(mem.clone(), irq.clone(), Arc::new(crate::msi::NullMsi));
            let mut d = Driver {
                x,
                mem,
                irq,
                at: [0; 33],
                ev: 0,
                cycle: true,
            };
            d.w(0x40, 2);
            while d.r(0x40) & 2 != 0 {
                std::thread::yield_now();
            }
            d.mem.write(DCBAA + 8, &OUTPUT.to_le_bytes());
            d.mem.write(ERST, &EVENTS.to_le_bytes());
            d.mem.write_u32(ERST + 8, 32);
            d.w(0x78, 8);
            d.w64(0x70, DCBAA);
            d.w64(0x58, CMD | 1);
            d.w(0x1028, 1);
            d.w64(0x1038, EVENTS);
            d.w64(0x1030, ERST);
            d.w(0x1020, 2);
            d.w(0x40, CMD_RS | CMD_INTE);
            d
        }
        fn r(&mut self, off: u64) -> u32 {
            self.x.bar_read(0, off, 4) as u32
        }
        fn w(&mut self, off: u64, v: u32) {
            self.x.bar_write(0, off, 4, v.into());
        }
        fn w64(&mut self, off: u64, v: u64) {
            self.x.bar_write(0, off, 8, v);
        }
        /// Ajoute un élément à l'anneau `ring` (0 : commandes, sinon DCI).
        fn push(&mut self, ring: usize, param: u64, status: u32, control: u32) -> u64 {
            let base = if ring == 0 {
                CMD
            } else {
                RINGS + 0x1000 * ring as u64
            };
            let p = base + 16 * self.at[ring];
            self.at[ring] += 1;
            self.mem.write(p, &param.to_le_bytes());
            self.mem.write_u32(p + 8, status);
            self.mem.write_u32(p + 12, control | 1);
            p
        }
        /// Événement suivant : (type, code, longueur, paramètre).
        fn event(&mut self) -> (u32, u32, u32, u64) {
            let t0 = Instant::now();
            let p = EVENTS + 16 * self.ev;
            loop {
                let c = self.mem.read_u32(p + 12).unwrap();
                if (c & 1 != 0) == self.cycle {
                    let s = self.mem.read_u32(p + 8).unwrap();
                    let param = self.mem.read_u64(p).unwrap();
                    self.ev = (self.ev + 1) % 32;
                    self.cycle ^= self.ev == 0;
                    self.w64(0x1038, (EVENTS + 16 * self.ev) | 8);
                    return (c >> 10 & 0x3f, s >> 24, s & 0xff_ffff, param);
                }
                assert!(t0.elapsed() < Duration::from_secs(20), "aucun événement");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        fn command(&mut self, param: u64, control: u32) -> u32 {
            let p = self.push(0, param, 0, control);
            self.w(DB_OFF, 0);
            let e = self.event();
            assert_eq!((e.0, e.3), (EV_COMMAND, p));
            e.1
        }
        /// Branche, réinitialise la prise et adresse l'appareil (emplacement 1).
        fn plug(&mut self, dev: Arc<dyn UsbDevice>) -> usize {
            let port = self.x.hub().attach(dev).unwrap();
            let e = self.event();
            assert_eq!((e.0, e.3 >> 24), (EV_PORT, port as u64 + 1));
            let off = PORT_OFF + 16 * port as u64;
            self.w(off, PORTSC_PP | PORTSC_PR | PORTSC_CSC);
            assert_eq!(self.event().0, EV_PORT);
            let sc = self.r(off);
            assert_eq!(
                sc & (PORTSC_CCS | PORTSC_PED | PORTSC_PRC | PORTSC_CSC),
                PORTSC_CCS | PORTSC_PED | PORTSC_PRC
            );
            self.w(off, PORTSC_PP | PORTSC_PRC);
            assert_eq!(self.command(0, CR_ENABLE_SLOT << 10), CC_SUCCESS);
            self.mem.write_u32(INPUT + 4, 3);
            self.mem.write_u32(INPUT + 32, 1 << 27);
            self.mem.write_u32(INPUT + 36, (port as u32 + 1) << 16);
            self.mem.write_u32(INPUT + 68, 4 << 3 | 64 << 16);
            self.mem
                .write(INPUT + 72, &((RINGS + 0x1000) | 1).to_le_bytes());
            assert_eq!(
                self.command(INPUT, CR_ADDRESS_DEVICE << 10 | 1 << 24),
                CC_SUCCESS
            );
            assert_eq!(
                self.mem.read_u32(OUTPUT + 12),
                Some(SLOT_ADDRESSED << 27 | 1)
            );
            port
        }
        /// Ouvre des points : (DCI, type).
        fn configure(&mut self, eps: &[(usize, u32)]) -> u32 {
            let add = eps.iter().fold(1, |a, (i, _)| a | 1 << i);
            self.mem.write_u32(INPUT, 0);
            self.mem.write_u32(INPUT + 4, add);
            self.mem.write_u32(INPUT + 32, 5 << 27);
            for (i, kind) in eps {
                let at = INPUT + 32 * (*i as u64 + 1);
                self.mem.write_u32(at + 4, kind << 3 | 512 << 16);
                self.mem
                    .write(at + 8, &((RINGS + 0x1000 * *i as u64) | 1).to_le_bytes());
            }
            self.command(INPUT, CR_CONFIGURE_EP << 10 | 1 << 24)
        }
        fn ring_ep(&mut self, dci: usize) {
            self.w(DB_OFF + 4, dci as u32);
        }
        fn get_descriptor(&mut self, kind: u8, len: u16) -> (u32, u32) {
            let setup = [0x80, 6, 0, kind, 0, 0, len as u8, (len >> 8) as u8];
            self.push(
                1,
                u64::from_le_bytes(setup),
                8,
                TRB_SETUP << 10 | TRB_IDT | 3 << 16,
            );
            self.push(1, DATA, len.into(), TRB_DATA << 10 | 1 << 16 | TRB_ISP);
            self.push(1, 0, 0, TRB_STATUS << 10 | TRB_IOC);
            self.ring_ep(1);
            let e = self.event();
            assert_eq!(e.0, EV_TRANSFER);
            (e.1, e.2)
        }
        fn bulk(&mut self, dci: usize, addr: u64, len: u32) -> (u32, u32) {
            let p = self.push(dci, addr, len, TRB_NORMAL << 10 | TRB_IOC | TRB_ISP);
            self.ring_ep(dci);
            let e = self.event();
            assert_eq!((e.0, e.3), (EV_TRANSFER, p));
            (e.1, e.2)
        }
        fn scsi(&mut self, cdb: &[u8], len: u32, input: bool, data: u64) -> u8 {
            let mut cbw = [0u8; 31];
            cbw[..4].copy_from_slice(b"USBC");
            cbw[8..12].copy_from_slice(&len.to_le_bytes());
            cbw[12] = if input { 0x80 } else { 0 };
            cbw[14] = cdb.len() as u8;
            cbw[15..15 + cdb.len()].copy_from_slice(cdb);
            self.mem.write(DATA + 0x1000, &cbw);
            assert_eq!(self.bulk(4, DATA + 0x1000, 31).0, CC_SUCCESS);
            if len > 0 {
                self.bulk(if input { 3 } else { 4 }, data, len);
            }
            assert_eq!(self.bulk(3, DATA + 0x1100, 13), (CC_SUCCESS, 0));
            let mut csw = [0u8; 13];
            self.mem.read(DATA + 0x1100, &mut csw);
            assert_eq!(&csw[..4], b"USBS");
            csw[12]
        }
    }

    fn disk(speed: Speed) -> (Arc<UsbDisk>, std::fs::File) {
        let f = tempfile::tempfile().unwrap();
        f.set_len(1 << 20).unwrap();
        (
            Arc::new(UsbDisk::new(f.try_clone().unwrap(), speed, "Essai").unwrap()),
            f,
        )
    }

    #[test]
    fn cle_usb_enumeree_lue_et_ecrite() {
        for speed in [Speed::High, Speed::Super] {
            let mut d = Driver::new();
            let (dev, file) = disk(speed);
            let port = d.plug(dev);
            assert_eq!(port >= USB2_PORTS, speed == Speed::Super);
            // Réponse exacte, puis plus courte que demandé.
            assert_eq!(d.get_descriptor(1, 18), (CC_SUCCESS, 0));
            assert_eq!(d.mem.read_u16(DATA + 8), Some(0x1209));
            let (code, left) = d.get_descriptor(2, 255);
            let real = u32::from(d.mem.read_u16(DATA + 2).unwrap());
            assert_eq!((code, left), (CC_SHORT, 255 - real));
            assert_eq!(d.event().1, CC_SUCCESS, "étape d'état annoncée à part");
            assert_eq!(d.configure(&[(3, 6), (4, 2)]), CC_SUCCESS);
            assert_eq!(d.scsi(&[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], 8, true, DATA), 0);
            assert_eq!(d.mem.read_u32(DATA), Some(2047u32.to_be()));
            let text = [0x5au8; 1024];
            d.mem.write(DATA + 0x2000, &text);
            assert_eq!(
                d.scsi(
                    &[0x2a, 0, 0, 0, 0, 4, 0, 0, 2, 0],
                    1024,
                    false,
                    DATA + 0x2000
                ),
                0
            );
            let mut back = [0u8; 1024];
            std::os::unix::fs::FileExt::read_exact_at(&file, &mut back, 2048).unwrap();
            assert_eq!(back, text);
            assert_eq!(
                d.scsi(
                    &[0x28, 0, 0, 0, 0, 4, 0, 0, 2, 0],
                    1024,
                    true,
                    DATA + 0x3000
                ),
                0
            );
            d.mem.read(DATA + 0x3000, &mut back);
            assert_eq!(back, text);
            // Hors du disque : refusé, puis expliqué.
            assert_eq!(
                d.scsi(&[0x28, 0, 0, 1, 0, 0, 0, 0, 1, 0], 512, true, DATA),
                1
            );
            assert_eq!(d.scsi(&[3, 0, 0, 0, 18, 0], 18, true, DATA), 0);
            let mut sense = [0u8; 18];
            d.mem.read(DATA, &mut sense);
            assert_eq!((sense[2], sense[12]), (5, 0x21));
        }
    }

    /// Un emplacement réadressé vers une autre prise ne garde rien de l'appareil précédent.
    #[test]
    fn appareil_retire_apres_changement_de_prise() {
        let mut d = Driver::new();
        let (a, _fa) = disk(Speed::High);
        let (b, _fb) = disk(Speed::High);
        let port = d.plug(a.clone());
        assert_eq!(d.configure(&[(3, 6), (4, 2)]), CC_SUCCESS);
        let other = d.x.hub().attach(b).unwrap();
        assert_eq!(d.event().0, EV_PORT);
        d.mem.write_u32(INPUT + 4, 3);
        d.mem.write_u32(INPUT + 36, (other as u32 + 1) << 16);
        assert_eq!(
            d.command(INPUT, CR_ADDRESS_DEVICE << 10 | 1 << 24),
            CC_SUCCESS
        );
        assert!(d.x.hub().detach(port));
        let t0 = Instant::now();
        while Arc::strong_count(&a) != 1 {
            assert!(t0.elapsed() < Duration::from_secs(5), "appareil retenu");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn anneau_de_commandes_sans_fin_n_empeche_pas_l_arret() {
        let mut d = Driver::new();
        d.push(0, 0, 0, CR_NOOP << 10);
        d.push(0, CMD, 0, TRB_LINK << 10);
        d.w(DB_OFF, 0);
        d.event();
        let t0 = Instant::now();
        drop(d);
        assert!(t0.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn refus_puis_reprise_du_point_de_controle() {
        let mut d = Driver::new();
        d.plug(disk(Speed::High).0);
        assert_eq!(d.get_descriptor(9, 8).0, CC_STALL);
        assert_eq!(d.mem.read_u32(OUTPUT + 32).unwrap() & 7, EP_HALTED);
        assert_eq!(
            d.command(0, CR_RESET_EP << 10 | 1 << 16 | 1 << 24),
            CC_SUCCESS
        );
        let next = RINGS + 0x1000 + 16 * d.at[1];
        assert_eq!(
            d.command(next | 1, CR_SET_DEQUEUE << 10 | 1 << 16 | 1 << 24),
            CC_SUCCESS
        );
        assert_eq!(d.get_descriptor(1, 18), (CC_SUCCESS, 0));
        // Rien à réinitialiser cette fois.
        assert_eq!(
            d.command(0, CR_RESET_EP << 10 | 1 << 16 | 1 << 24),
            CC_CONTEXT_STATE
        );
    }

    /// Souris muette : le transfert attend jusqu'à l'interruption, ou jusqu'à ce qu'elle bouge.
    #[derive(Default)]
    struct Mouse {
        state: Mutex<(bool, bool)>,
        cv: Condvar,
        calls: AtomicUsize,
    }
    impl UsbDevice for Mouse {
        fn speed(&self) -> Speed {
            Speed::Low
        }
        fn control(&self, _: [u8; 8], _: &mut [u8]) -> Result<usize, UsbError> {
            Ok(0)
        }
        fn transfer(&self, ep: u8, data: &mut [u8]) -> Result<usize, UsbError> {
            assert_eq!(ep, 0x81);
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut s = self.state.lock().unwrap();
            loop {
                if std::mem::take(&mut s.0) {
                    return Err(UsbError::Aborted);
                }
                if std::mem::take(&mut s.1) {
                    data[..4].copy_from_slice(&[0, 1, 2, 3]);
                    return Ok(4);
                }
                s = self.cv.wait(s).unwrap();
            }
        }
        fn abort(&self, _: u8) {
            self.state.lock().unwrap().0 = true;
            self.cv.notify_all();
        }
    }

    #[test]
    fn transfert_en_attente_arrete_relance_puis_debranche() {
        let mut d = Driver::new();
        let m = Arc::new(Mouse::default());
        let port = d.plug(m.clone());
        assert_eq!(d.configure(&[(3, 5)]), CC_BANDWIDTH, "isochrone refusé");
        assert_eq!(d.configure(&[(3, 7)]), CC_SUCCESS);
        let trb = d.push(3, DATA, 8, TRB_NORMAL << 10 | TRB_IOC);
        d.ring_ep(3);
        while m.calls.load(Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }
        d.push(0, 0, 0, CR_STOP_EP << 10 | 3 << 16 | 1 << 24);
        d.w(DB_OFF, 0);
        let e = d.event();
        assert_eq!((e.0, e.1, e.2, e.3), (EV_TRANSFER, CC_STOPPED, 8, trb));
        let e = d.event();
        assert_eq!((e.0, e.1), (EV_COMMAND, CC_SUCCESS));
        assert_eq!(
            d.mem.read_u64(OUTPUT + 96 + 8),
            Some(trb | 1),
            "reprise au même endroit"
        );
        // Relancé : le même transfert aboutit.
        m.state.lock().unwrap().0 = false;
        d.ring_ep(3);
        m.state.lock().unwrap().1 = true;
        m.cv.notify_all();
        let e = d.event();
        assert_eq!((e.0, e.1, e.2, e.3), (EV_TRANSFER, CC_SHORT, 4, trb));
        // Débranchement pendant une attente : rend la main, prévient l'invité, prise libre.
        d.push(3, DATA, 8, TRB_NORMAL << 10 | TRB_IOC);
        d.ring_ep(3);
        assert!(d.x.hub().detach(port));
        assert_eq!(d.event().0, EV_PORT);
        assert_eq!(d.r(PORT_OFF + 16 * port as u64) & PORTSC_CCS, 0);
        assert!(d.x.hub().attached().is_empty());
        assert_eq!(d.command(0, CR_DISABLE_SLOT << 10 | 1 << 24), CC_SUCCESS);
    }

    #[test]
    fn donnees_dispersees_et_evenement_de_donnees() {
        // Trois morceaux chaînés puis un « Event Data » (forme employée par Windows).
        let t = |kind: u32, len: u32, flags: u32| Trb {
            addr: 7,
            param: 99,
            status: len,
            control: kind << 10 | flags,
        };
        let td = [
            t(TRB_NORMAL, 512, TRB_CH),
            t(TRB_NORMAL, 512, TRB_CH),
            t(TRB_EVENT_DATA, 0, TRB_IOC),
        ];
        let e = report(
            2,
            3,
            &td,
            &Outcome {
                code: CC_SUCCESS,
                got: 700,
            },
        );
        assert_eq!(e.len(), 1);
        assert_eq!((e[0].param, e[0].status), (99, 700 | CC_SHORT << 24));
        assert_eq!(e[0].control, EV_TRANSFER << 10 | 4 | 3 << 16 | 2 << 24);
    }

    #[test]
    fn anneau_absurde_borne() {
        let mem = GuestMemory::new(BASE, 1 << 20).unwrap();
        // Lien vers lui-même.
        mem.write(BASE, &BASE.to_le_bytes());
        mem.write_u32(BASE + 12, TRB_LINK << 10 | 1);
        let mut r = Ring {
            ptr: BASE,
            cycle: true,
        };
        assert!(r.next(&mem).is_none());
        // Transfert chaîné sans fin : une page qui boucle.
        for i in 0..255 {
            mem.write_u32(BASE + 16 * i + 8, 1);
            mem.write_u32(BASE + 16 * i + 12, TRB_NORMAL << 10 | TRB_CH | 1);
        }
        mem.write(BASE + 16 * 255, &BASE.to_le_bytes());
        mem.write_u32(BASE + 16 * 255 + 12, TRB_LINK << 10 | TRB_CH | 1);
        let mut r = Ring {
            ptr: BASE,
            cycle: true,
        };
        assert!(matches!(r.next_td(&mem, false), Some(Err(_))));
        let mut r = Ring {
            ptr: !0xf,
            cycle: true,
        };
        assert!(r.next(&mem).is_none());
    }

    #[test]
    fn interruption_et_anneau_plein() {
        let mut d = Driver::new();
        for _ in 0..40 {
            d.push(0, 0, 0, CR_NOOP << 10);
        }
        d.w(DB_OFF, 0);
        std::thread::sleep(Duration::from_millis(50));
        assert!(d.irq.0.load(Ordering::SeqCst));
        // 32 places : les événements en trop attendent, aucun n'est perdu.
        for i in 0..40u64 {
            assert_eq!(d.event().3, CMD + 16 * i);
        }
        d.w(0x1020, 3);
        assert!(!d.irq.0.load(Ordering::SeqCst));
    }

    #[test]
    fn etat_aller_retour() {
        let mut a = Driver::new();
        assert_eq!(a.command(0, CR_NOOP << 10), CC_SUCCESS);
        assert_eq!(a.command(0, CR_ENABLE_SLOT << 10), CC_SUCCESS);
        let mut w = SnapWriter::new();
        a.x.save_state(&mut w);
        let bytes = w.into_bytes();
        let mut x = Xhci::new(a.mem.clone(), a.irq.clone(), Arc::new(crate::msi::NullMsi));
        x.load_state(&mut SnapReader::new(&bytes)).unwrap();
        a.x = x;
        assert_eq!(a.command(0, CR_NOOP << 10), CC_SUCCESS);
        assert_eq!(a.command(0, CR_DISABLE_SLOT << 10 | 1 << 24), CC_SUCCESS);
        assert_eq!(
            a.command(0, CR_DISABLE_SLOT << 10 | 1 << 24),
            CC_SLOT_DISABLED
        );
    }
}
