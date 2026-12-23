//! Manettes : macOS les pilote et ne les lâche pas, mais laisse lire leurs rapports. La VM reçoit
//! une manette USB simulée, avec les mêmes identifiants et la même description, alimentée par ces
//! rapports. Vibrations et lumières repartent vers la vraie. Le Mac continue de la voir aussi.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use fv_macos::cf::{self, CFTypeRef};

use crate::iokit::{self, Entry};
use crate::{answer, text_descriptor, HostDevice, Kind, Speed, UsbDevice, UsbError};

const IN: u8 = 0x81;
const OUT: u8 = 0x02;
/// Rapports gardés si la VM ne lit pas assez vite ; les plus anciens partent d'abord.
const QUEUE: usize = 32;
const MAX_REPORT: usize = 4096;

const REPORT_INPUT: u32 = 0;
const REPORT_OUTPUT: u32 = 1;
const REPORT_FEATURE: u32 = 2;

type ReportCallback = extern "C" fn(*mut c_void, i32, *mut c_void, u32, u32, *mut u8, isize);
type RemovalCallback = extern "C" fn(*mut c_void, i32, *mut c_void);

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOHIDDeviceCreate(alloc: *const c_void, service: u32) -> CFTypeRef;
    fn IOHIDDeviceOpen(dev: CFTypeRef, options: u32) -> i32;
    fn IOHIDDeviceClose(dev: CFTypeRef, options: u32) -> i32;
    fn IOHIDDeviceScheduleWithRunLoop(dev: CFTypeRef, rl: CFTypeRef, mode: CFTypeRef);
    fn IOHIDDeviceUnscheduleFromRunLoop(dev: CFTypeRef, rl: CFTypeRef, mode: CFTypeRef);
    fn IOHIDDeviceRegisterInputReportCallback(
        dev: CFTypeRef,
        report: *mut u8,
        len: isize,
        cb: Option<ReportCallback>,
        ctx: *mut c_void,
    );
    fn IOHIDDeviceRegisterRemovalCallback(
        dev: CFTypeRef,
        cb: Option<RemovalCallback>,
        ctx: *mut c_void,
    );
    fn IOHIDDeviceSetReport(
        dev: CFTypeRef,
        kind: u32,
        id: isize,
        data: *const u8,
        len: isize,
    ) -> i32;
    fn IOHIDDeviceGetReport(
        dev: CFTypeRef,
        kind: u32,
        id: isize,
        data: *mut u8,
        len: *mut isize,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopDefaultMode: CFTypeRef;
    fn CFRunLoopGetCurrent() -> CFTypeRef;
    fn CFRunLoopRunInMode(mode: CFTypeRef, seconds: f64, return_after: u8) -> i32;
}

/// Manette ou manche (page « Generic Desktop », usages 4, 5 et 8).
pub(crate) fn is_gamepad(e: &Entry) -> bool {
    e.is(c"IOHIDDevice")
        && e.number("PrimaryUsagePage") == Some(1)
        && matches!(e.number("PrimaryUsage"), Some(4 | 5 | 8))
}

pub fn list() -> Vec<HostDevice> {
    iokit::services("IOHIDDevice")
        .iter()
        .filter(|e| is_gamepad(e))
        .map(|e| HostDevice {
            id: format!("hid:{:x}", e.id()),
            name: e.text("Product").unwrap_or_else(|| "Manette".into()),
            vendor: e.number("VendorID").unwrap_or(0) as u16,
            product: e.number("ProductID").unwrap_or(0) as u16,
            kind: Kind::Gamepad,
            bytes: None,
        })
        .collect()
}

/// Ce que la manette simulée annonce.
#[derive(Clone, Debug, Default)]
struct Identity {
    vendor: u16,
    product: u16,
    version: u16,
    maker: String,
    name: String,
    /// Description des rapports, telle que la vraie manette la donne.
    layout: Vec<u8>,
    max_input: u16,
}

#[derive(Default)]
struct Queue {
    reports: VecDeque<Vec<u8>>,
    abort: bool,
    last: Vec<u8>,
}

#[derive(Default)]
struct Feed {
    queue: Mutex<Queue>,
    cv: Condvar,
    stop: AtomicBool,
    gone: AtomicBool,
}

impl Feed {
    fn push(&self, r: &[u8]) {
        let mut q = self.queue.lock().unwrap();
        if q.reports.len() == QUEUE {
            q.reports.pop_front();
        }
        q.last = r.to_vec();
        q.reports.push_back(r.to_vec());
        self.cv.notify_all();
    }

    fn pop(&self) -> Result<Vec<u8>, UsbError> {
        let mut q = self.queue.lock().unwrap();
        loop {
            if std::mem::take(&mut q.abort) {
                return Err(UsbError::Aborted);
            }
            if self.gone.load(Ordering::SeqCst) {
                return Err(UsbError::Io);
            }
            if let Some(r) = q.reports.pop_front() {
                return Ok(r);
            }
            q = self.cv.wait(q).unwrap();
        }
    }
}

/// Rapports envoyés à la vraie manette.
trait Back: Send + Sync {
    fn set(&self, kind: u32, id: u8, data: &[u8]) -> bool;
    fn get(&self, kind: u32, id: u8, data: &mut [u8]) -> Option<usize>;
}

struct Host(CFTypeRef);
// SAFETY: IOHIDDevice accepte Get/SetReport depuis n'importe quel thread ; la référence est
// libérée une seule fois, après l'arrêt du thread de lecture.
unsafe impl Send for Host {}
unsafe impl Sync for Host {}

impl Drop for Host {
    fn drop(&mut self) {
        // SAFETY: objet créé par `IOHIDDeviceCreate`.
        unsafe {
            IOHIDDeviceClose(self.0, 0);
            cf::CFRelease(self.0);
        }
    }
}

impl Back for Host {
    fn set(&self, kind: u32, id: u8, data: &[u8]) -> bool {
        // SAFETY: tampon valide pour la durée de l'appel synchrone.
        unsafe {
            IOHIDDeviceSetReport(self.0, kind, id.into(), data.as_ptr(), data.len() as isize) == 0
        }
    }
    fn get(&self, kind: u32, id: u8, data: &mut [u8]) -> Option<usize> {
        let mut n = data.len() as isize;
        // SAFETY: tampon et longueur valides pour la durée de l'appel synchrone.
        let r = unsafe { IOHIDDeviceGetReport(self.0, kind, id.into(), data.as_mut_ptr(), &mut n) };
        (r == 0 && n >= 0).then_some((n as usize).min(data.len()))
    }
}

extern "C" fn on_report(
    ctx: *mut c_void,
    result: i32,
    _: *mut c_void,
    kind: u32,
    _id: u32,
    report: *mut u8,
    len: isize,
) {
    if result != 0 || kind != REPORT_INPUT || report.is_null() || len <= 0 {
        return;
    }
    // SAFETY: `ctx` est le `Feed` gardé en vie par le thread de lecture ; IOKit garantit `len` octets.
    let (feed, r) = unsafe {
        (
            &*(ctx as *const Feed),
            std::slice::from_raw_parts(report, len as usize),
        )
    };
    feed.push(r);
}

extern "C" fn on_removal(ctx: *mut c_void, _: i32, _: *mut c_void) {
    // SAFETY: voir `on_report`.
    let feed = unsafe { &*(ctx as *const Feed) };
    feed.gone.store(true, Ordering::SeqCst);
    drop(feed.queue.lock().unwrap());
    feed.cv.notify_all();
}

/// Thread de lecture : la boucle d'événements de macOS y livre les rapports.
fn read_loop(host: Arc<Host>, feed: Arc<Feed>) {
    let mut buf = vec![0u8; MAX_REPORT];
    let ctx = Arc::as_ptr(&feed) as *mut c_void;
    // SAFETY: `buf`, `feed` et `host` vivent jusqu'à la fin de cette fonction, qui retire les
    // rappels avant de rendre la main.
    unsafe {
        let rl = CFRunLoopGetCurrent();
        let mode = kCFRunLoopDefaultMode;
        let n = buf.len() as isize;
        IOHIDDeviceRegisterInputReportCallback(host.0, buf.as_mut_ptr(), n, Some(on_report), ctx);
        IOHIDDeviceRegisterRemovalCallback(host.0, Some(on_removal), ctx);
        IOHIDDeviceScheduleWithRunLoop(host.0, rl, mode);
        while !feed.stop.load(Ordering::SeqCst) && !feed.gone.load(Ordering::SeqCst) {
            CFRunLoopRunInMode(mode, 0.25, 0);
        }
        IOHIDDeviceRegisterInputReportCallback(host.0, buf.as_mut_ptr(), n, None, ctx);
        IOHIDDeviceRegisterRemovalCallback(host.0, None, ctx);
        IOHIDDeviceUnscheduleFromRunLoop(host.0, rl, mode);
    }
}

pub struct Gamepad {
    id: Identity,
    feed: Arc<Feed>,
    back: Arc<dyn Back>,
    reader: Option<JoinHandle<()>>,
}

impl Gamepad {
    pub fn open(entry: u64) -> Result<Self, String> {
        let e = iokit::by_id(entry)
            .filter(is_gamepad)
            .ok_or("cette manette n'est plus branchée")?;
        let id = Identity {
            vendor: e.number("VendorID").unwrap_or(0) as u16,
            product: e.number("ProductID").unwrap_or(0) as u16,
            version: e.number("VersionNumber").unwrap_or(0x100) as u16,
            maker: e.text("Manufacturer").unwrap_or_default(),
            name: e.text("Product").unwrap_or_else(|| "Manette".into()),
            layout: e
                .data("ReportDescriptor")
                .ok_or("macOS ne donne pas la description de cette manette")?,
            max_input: e.number("MaxInputReportSize").unwrap_or(64).clamp(8, 1024) as u16,
        };
        // SAFETY: entrée valide ; la référence rendue nous appartient.
        let dev = unsafe { IOHIDDeviceCreate(std::ptr::null(), e.raw()) };
        if dev.is_null() {
            return Err("ouverture de la manette impossible".into());
        }
        let host = Arc::new(Host(dev));
        // SAFETY: objet valide ; sans option, la manette reste partagée avec macOS.
        let r = unsafe { IOHIDDeviceOpen(dev, 0) };
        if r != 0 {
            return Err(format!(
                "ouverture de la manette refusée par macOS ({:#x})",
                r as u32
            ));
        }
        let feed = Arc::new(Feed::default());
        let (h, f) = (host.clone(), feed.clone());
        let reader = std::thread::Builder::new()
            .name("manette".into())
            .spawn(move || read_loop(h, f))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            id,
            feed,
            back: host,
            reader: Some(reader),
        })
    }

    /// Manette simulée pour les essais : deux axes, quatre boutons ; un bouton différent est
    /// enfoncé toutes les 100 ms.
    pub fn simulated() -> Self {
        struct Nothing;
        impl Back for Nothing {
            fn set(&self, _: u32, _: u8, _: &[u8]) -> bool {
                true
            }
            fn get(&self, _: u32, _: u8, _: &mut [u8]) -> Option<usize> {
                None
            }
        }
        let feed = Arc::new(Feed::default());
        let f = feed.clone();
        let reader = std::thread::spawn(move || {
            let mut n = 0u8;
            while !f.stop.load(Ordering::SeqCst) {
                f.push(&[n, 255 - n, 1 << (n % 4)]);
                n = n.wrapping_add(1);
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        });
        Self {
            id: Identity {
                vendor: 0x1209,
                product: 0x0002,
                version: 0x100,
                maker: "Ferrovisor".into(),
                name: "Manette d'essai".into(),
                layout: vec![
                    0x05, 0x01, 0x09, 0x05, 0xa1, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x26,
                    0xff, 0x00, 0x75, 0x08, 0x95, 0x02, 0x81, 0x02, 0x05, 0x09, 0x19, 0x01, 0x29,
                    0x04, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x04, 0x81, 0x02, 0x95, 0x04,
                    0x81, 0x03, 0xc0,
                ],
                max_input: 8,
            },
            feed,
            back: Arc::new(Nothing),
            reader: Some(reader),
        }
    }

    fn hid_descriptor(&self) -> [u8; 9] {
        let n = (self.id.layout.len() as u16).to_le_bytes();
        [9, 0x21, 0x11, 0x01, 0, 1, 0x22, n[0], n[1]]
    }

    fn descriptor(&self, kind: u8, index: u8) -> Option<Vec<u8>> {
        let le = u16::to_le_bytes;
        Some(match (kind, index) {
            (1, _) => {
                let mut d = vec![18, 1, 0x00, 0x02, 0, 0, 0, 64];
                for v in [self.id.vendor, self.id.product, self.id.version] {
                    d.extend(le(v));
                }
                d.extend([1, 2, 0, 1]);
                d
            }
            (2, _) => {
                let packet = le(self.id.max_input.max(64));
                let mut d = vec![9, 2, 0, 0, 1, 1, 0, 0x80, 250];
                d.extend([9, 4, 0, 0, 2, 3, 0, 0, 0]);
                d.extend(self.hid_descriptor());
                // Toutes les millisecondes (2^(4-1) micro-trames).
                d.extend([7, 5, IN, 3, packet[0], packet[1], 4]);
                d.extend([7, 5, OUT, 3, packet[0], packet[1], 4]);
                d[2] = d.len() as u8;
                d
            }
            (3, 0) => vec![4, 3, 0x09, 0x04],
            (3, 1) => text_descriptor(&self.id.maker),
            (3, 2) => text_descriptor(&self.id.name),
            (6, _) => vec![10, 6, 0x00, 0x02, 0, 0, 0, 64, 1, 0],
            (0x21, _) => self.hid_descriptor().to_vec(),
            (0x22, _) => self.id.layout.clone(),
            _ => return None,
        })
    }

    /// Rapport de type `kind` (1 : entrée, 2 : sortie, 3 : réglage) dans la numérotation de l'USB.
    fn host_kind(kind: u8) -> Option<u32> {
        Some(match kind {
            1 => REPORT_INPUT,
            2 => REPORT_OUTPUT,
            3 => REPORT_FEATURE,
            _ => return None,
        })
    }
}

impl UsbDevice for Gamepad {
    fn speed(&self) -> Speed {
        Speed::High
    }

    fn control(&self, setup: [u8; 8], data: &mut [u8]) -> Result<usize, UsbError> {
        let report = Self::host_kind(setup[3]);
        match (setup[0], setup[1]) {
            (0x80 | 0x81, 6) => answer(
                data,
                &self.descriptor(setup[3], setup[2]).ok_or(UsbError::Stall)?,
            ),
            (0x80..=0x82, 0) => answer(data, &[0, 0]),
            (0x80, 8) => answer(data, &[1]),
            (0x81, 10) => answer(data, &[0]),
            (0x00..=0x02, 1 | 3 | 9 | 11) => Ok(data.len()),
            // HID : délai de répétition et protocole.
            (0x21, 0x0a | 0x0b) => Ok(data.len()),
            (0xa1, 0x02) => answer(data, &[0]),
            (0xa1, 0x03) => answer(data, &[1]),
            (0xa1, 0x01) => {
                let kind = report.ok_or(UsbError::Stall)?;
                if kind == REPORT_INPUT {
                    let last = self.feed.queue.lock().unwrap().last.clone();
                    if setup[2] == 0 || last.first() == Some(&setup[2]) {
                        return answer(data, &last);
                    }
                }
                self.back.get(kind, setup[2], data).ok_or(UsbError::Stall)
            }
            (0x21, 0x09) => {
                let kind = report.ok_or(UsbError::Stall)?;
                if self.back.set(kind, setup[2], data) {
                    Ok(data.len())
                } else {
                    Err(UsbError::Stall)
                }
            }
            _ => Err(UsbError::Stall),
        }
    }

    fn transfer(&self, ep: u8, data: &mut [u8]) -> Result<usize, UsbError> {
        match ep {
            IN => answer(data, &self.feed.pop()?),
            OUT => {
                // Avec des rapports numérotés, le premier octet est le numéro.
                let id = if has_report_ids(&self.id.layout) {
                    data.first().copied().unwrap_or(0)
                } else {
                    0
                };
                // Une vibration perdue ne doit pas bloquer la manette.
                self.back.set(REPORT_OUTPUT, id, data);
                Ok(data.len())
            }
            _ => Err(UsbError::Stall),
        }
    }

    fn abort(&self, ep: u8) {
        if ep == IN {
            self.feed.queue.lock().unwrap().abort = true;
            self.feed.cv.notify_all();
        }
    }

    fn gone(&self) -> bool {
        self.feed.gone.load(Ordering::SeqCst)
    }
}

impl Drop for Gamepad {
    fn drop(&mut self) {
        self.feed.stop.store(true, Ordering::SeqCst);
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
    }
}

/// La description emploie-t-elle des rapports numérotés (élément « Report ID », 0x84 à 0x87) ?
fn has_report_ids(layout: &[u8]) -> bool {
    let mut i = 0;
    while i < layout.len() {
        let b = layout[i];
        if b & 0xfc == 0x84 {
            return true;
        }
        i += if b == 0xfe {
            3 + usize::from(layout.get(i + 1).copied().unwrap_or(0))
        } else {
            1 + [0, 1, 2, 4][usize::from(b & 3)]
        };
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[derive(Default)]
    struct Fake(Mutex<Vec<(u32, u8, Vec<u8>)>>);
    impl Back for Fake {
        fn set(&self, kind: u32, id: u8, data: &[u8]) -> bool {
            self.0.lock().unwrap().push((kind, id, data.to_vec()));
            true
        }
        fn get(&self, kind: u32, id: u8, data: &mut [u8]) -> Option<usize> {
            data[0] = id;
            data[1] = kind as u8;
            Some(2)
        }
    }

    fn pad(layout: &[u8]) -> (Gamepad, Arc<Fake>) {
        let back = Arc::new(Fake::default());
        let g = Gamepad {
            id: Identity {
                vendor: 0x054c,
                product: 0x0ce6,
                version: 0x100,
                maker: "Sony".into(),
                name: "Essai".into(),
                layout: layout.to_vec(),
                max_input: 78,
            },
            feed: Arc::default(),
            back: back.clone(),
            reader: None,
        };
        (g, back)
    }

    #[test]
    fn descriptions_coherentes() {
        let (g, _) = pad(&[5, 1, 9, 5, 0xa1, 1, 0x85, 1, 0xc0]);
        let mut d = [0u8; 255];
        assert_eq!(
            g.control([0x80, 6, 0, 1, 0, 0, 18, 0], &mut d[..18]),
            Ok(18)
        );
        assert_eq!(&d[8..12], &[0x4c, 0x05, 0xe6, 0x0c]);
        let n = g.control([0x80, 6, 0, 2, 0, 0, 255, 0], &mut d).unwrap();
        assert_eq!(n, usize::from(d[2]));
        // Longueur de la description des rapports, puis description elle-même.
        assert_eq!(d[18..27], [9, 0x21, 0x11, 1, 0, 1, 0x22, 9, 0]);
        assert_eq!(d[31], 78, "un rapport tient dans un paquet");
        assert_eq!(g.control([0x81, 6, 0, 0x22, 0, 0, 255, 0], &mut d), Ok(9));
        assert_eq!(
            g.control([0x80, 6, 0, 9, 0, 0, 255, 0], &mut d),
            Err(UsbError::Stall)
        );
    }

    #[test]
    fn rapports_relayes_dans_les_deux_sens() {
        let (g, back) = pad(&[5, 1, 9, 5, 0xa1, 1, 0x85, 1, 0xc0]);
        g.feed.push(&[1, 10]);
        g.feed.push(&[1, 11]);
        let mut d = [0u8; 78];
        assert_eq!(g.transfer(IN, &mut d), Ok(2));
        assert_eq!(d[..2], [1, 10]);
        assert_eq!(g.transfer(IN, &mut d), Ok(2));
        assert_eq!(d[..2], [1, 11]);
        // Vibration : numéro de rapport tiré du premier octet.
        assert_eq!(g.transfer(OUT, &mut [2, 0xff]), Ok(2));
        assert_eq!(g.control([0x21, 9, 5, 3, 0, 0, 2, 0], &mut [5, 7]), Ok(2));
        let sent = back.0.lock().unwrap().clone();
        assert_eq!(
            sent,
            [
                (REPORT_OUTPUT, 2, vec![2, 0xff]),
                (REPORT_FEATURE, 5, vec![5, 7])
            ]
        );
        assert_eq!(g.control([0xa1, 1, 9, 3, 0, 0, 64, 0], &mut d[..64]), Ok(2));
        assert_eq!(d[..2], [9, REPORT_FEATURE as u8]);
    }

    #[test]
    fn attente_interrompue_puis_manette_partie() {
        let (g, _) = pad(&[5, 1]);
        let g = Arc::new(g);
        let h = g.clone();
        let t = std::thread::spawn(move || h.transfer(IN, &mut [0; 8]));
        std::thread::sleep(Duration::from_millis(20));
        g.abort(IN);
        assert_eq!(t.join().unwrap(), Err(UsbError::Aborted));
        on_removal(Arc::as_ptr(&g.feed) as *mut c_void, 0, std::ptr::null_mut());
        assert!(g.gone());
        assert_eq!(g.transfer(IN, &mut [0; 8]), Err(UsbError::Io));
    }

    #[test]
    fn file_bornee_et_numeros_de_rapport() {
        let f = Feed::default();
        for i in 0..100u8 {
            f.push(&[i]);
        }
        assert_eq!(f.queue.lock().unwrap().reports.len(), QUEUE);
        assert_eq!(f.pop(), Ok(vec![100 - QUEUE as u8]));
        assert!(has_report_ids(&[5, 1, 0x85, 1]));
        // 0x85 n'est ici qu'une donnée.
        assert!(!has_report_ids(&[5, 0x85, 0x09, 0x85]));
        assert!(!has_report_ids(&[0xfe, 200]));
    }
}
