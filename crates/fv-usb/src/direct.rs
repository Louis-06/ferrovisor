//! Appareils sans pilote macOS (programmateurs, analyseurs, clés de licence, téléphones en mode
//! développeur…) : leurs interfaces sont libres, un programme ordinaire peut les ouvrir.
//!
//! Passe par le framework IOUSBHost. Tout ce que macOS pilote est refusé dès la liste.

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
use std::sync::Mutex;

use crate::iokit::{self, Entry};
use crate::{disk, hid, HostDevice, Kind, Speed, UsbDevice, UsbError};

const APPLE: u64 = 0x05ac;
const CLASS_HUB: u64 = 9;
/// `kUSBHostReturnPipeStalled` et `kIOUSBPipeStalled`.
const STALLED: [u32; 2] = [0xe000_5000, 0xe000_404f];
/// `kIOReturnAborted`.
const ABORTED: u32 = 0xe000_02eb;

type Id = *mut c_void;
type Sel = *const c_void;

#[link(name = "IOUSBHost", kind = "framework")]
extern "C" {}
#[link(name = "Foundation", kind = "framework")]
extern "C" {}
#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(p: *mut c_void);
}

/// Envoie un message Objective-C avec la signature donnée.
macro_rules! send {
    ($obj:expr, $sel:expr $(, $arg:expr => $ty:ty)* ; $ret:ty) => {{
        let f: unsafe extern "C" fn(Id, Sel $(, $ty)*) -> $ret =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f($obj, sel_registerName($sel.as_ptr()) $(, $arg)*)
    }};
}

struct Pool(*mut c_void);
impl Pool {
    fn new() -> Self {
        // SAFETY: rendu par `drop`, dans le même thread.
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        // SAFETY: voir `new`.
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

/// Objet Objective-C possédé.
struct Object(Id);
// SAFETY: les objets IOUSBHost acceptent les appels depuis plusieurs threads (documentation du
// framework) ; la référence est libérée une seule fois.
unsafe impl Send for Object {}
unsafe impl Sync for Object {}

impl Drop for Object {
    fn drop(&mut self) {
        // SAFETY: référence possédée.
        unsafe { send!(self.0, c"release"; ()) };
    }
}

fn failure(error: Id) -> u32 {
    if error.is_null() {
        return 0;
    }
    // SAFETY: NSError valide.
    unsafe { send!(error, c"code"; isize) as u32 }
}

fn usb_error(error: Id) -> UsbError {
    match failure(error) {
        c if STALLED.contains(&c) => UsbError::Stall,
        ABORTED => UsbError::Aborted,
        _ => UsbError::Io,
    }
}

/// Ouvre un service avec la classe `class` (IOUSBHostDevice ou IOUSBHostInterface).
fn open_service(class: &CStr, e: &Entry) -> Result<Object, String> {
    let _pool = Pool::new();
    let mut error: Id = std::ptr::null_mut();
    let none = std::ptr::null_mut::<c_void>();
    // SAFETY: initialiseur désigné d'IOUSBHostObject ; file et bloc facultatifs.
    let o = unsafe {
        let c = objc_getClass(class.as_ptr());
        if c.is_null() {
            return Err("USB indisponible sur ce Mac".into());
        }
        let o = send!(c, c"alloc"; Id);
        send!(o, c"initWithIOService:options:queue:error:interestHandler:",
            e.raw() => u32, 0 => usize, none => Id, &mut error => *mut Id, none => Id; Id)
    };
    if o.is_null() {
        return Err(format!(
            "macOS refuse l'ouverture de cet appareil ({:#x})",
            failure(error)
        ));
    }
    Ok(Object(o))
}

/// Tampon Objective-C rempli avec `data`.
fn buffer(data: &[u8]) -> Object {
    // SAFETY: les octets sont copiés par `initWithBytes:length:`.
    unsafe {
        let c = objc_getClass(c"NSMutableData".as_ptr());
        let o = send!(c, c"alloc"; Id);
        Object(
            send!(o, c"initWithBytes:length:", data.as_ptr() => *const u8, data.len() => usize; Id),
        )
    }
}

fn read_back(b: &Object, data: &mut [u8], n: usize) -> usize {
    // SAFETY: le tampon garde sa longueur d'origine, celle de `data`.
    unsafe {
        let len: usize = send!(b.0, c"length"; usize);
        let p: *const u8 = send!(b.0, c"bytes"; *const u8);
        let n = n.min(len).min(data.len());
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(p, data.as_mut_ptr(), n);
        }
        n
    }
}

fn interfaces(device: &Entry) -> Vec<Entry> {
    let mut all = device.children();
    all.retain(|c| c.is(c"IOUSBHostInterface"));
    all
}

/// Aucune interface n'est prise par un pilote.
fn is_free(device: &Entry) -> bool {
    let all = interfaces(device);
    !all.is_empty() && all.iter().all(|i| i.children().is_empty())
}

pub fn list() -> Vec<HostDevice> {
    let shown_elsewhere =
        |e: &Entry| hid::is_gamepad(e) || e.is(c"IOMedia") && e.flag("Whole") && disk::is_usb(e);
    iokit::services("IOUSBHostDevice")
        .iter()
        .filter(|e| {
            e.number("idVendor") != Some(APPLE) && e.number("bDeviceClass") != Some(CLASS_HUB)
        })
        .filter(|e| !e.any_below(&shown_elsewhere))
        .map(|e| HostDevice {
            id: format!("usb:{:x}", e.id()),
            name: e
                .text("USB Product Name")
                .or_else(|| e.text("kUSBProductString"))
                .unwrap_or_else(|| "Appareil USB".into()),
            vendor: e.number("idVendor").unwrap_or(0) as u16,
            product: e.number("idProduct").unwrap_or(0) as u16,
            kind: if is_free(e) {
                Kind::Direct
            } else {
                Kind::Blocked
            },
            bytes: None,
        })
        .collect()
}

#[derive(Default)]
struct Opened {
    /// Interfaces ouvertes, par numéro.
    interfaces: HashMap<u8, Object>,
    /// Points de terminaison, par adresse.
    pipes: HashMap<u8, std::sync::Arc<Object>>,
    /// Points abandonnés par un changement de configuration alors qu'un transfert peut encore y attendre.
    retired: Vec<std::sync::Weak<Object>>,
}

impl Opened {
    /// Oublie les points ouverts. Leurs transferts en cours restent interruptibles ([`Direct::abort`]).
    fn retire(&mut self) {
        self.retired.retain(|p| p.strong_count() > 0);
        for (_, p) in self.pipes.drain() {
            abort_pipe(&p);
            self.retired.push(std::sync::Arc::downgrade(&p));
        }
    }
}

fn abort_pipe(p: &Object) {
    let _pool = Pool::new();
    let mut error: Id = std::ptr::null_mut();
    // SAFETY: méthode documentée d'IOUSBHostPipe.
    unsafe { send!(p.0, c"abortWithError:", &mut error => *mut Id; i8) };
}

pub struct Direct {
    entry: u64,
    device: Object,
    speed: Speed,
    configuration: Mutex<u8>,
    opened: Mutex<Opened>,
}

impl Direct {
    pub fn open(entry: u64) -> Result<Self, String> {
        let e = iokit::by_id(entry)
            .filter(|e| e.is(c"IOUSBHostDevice"))
            .ok_or("cet appareil n'est plus branché")?;
        if e.number("idVendor") == Some(APPLE) || !is_free(&e) {
            return Err("macOS utilise cet appareil : il ne peut pas passer dans une VM".into());
        }
        // Numérotation d'IOKit : 0 complète, 1 basse, 2 haute, 3 et plus : USB 3.
        let speed = match e.number("Device Speed") {
            Some(0) => Speed::Full,
            Some(1) => Speed::Low,
            Some(2) | None => Speed::High,
            Some(_) => Speed::Super,
        };
        let d = Self {
            entry,
            device: open_service(c"IOUSBHostDevice", &e)?,
            speed,
            configuration: Mutex::new(e.number("kUSBCurrentConfiguration").unwrap_or(1) as u8),
            opened: Mutex::default(),
        };
        d.open_interfaces()?;
        Ok(d)
    }

    fn open_interfaces(&self) -> Result<(), String> {
        let e = iokit::by_id(self.entry).ok_or("cet appareil n'est plus branché")?;
        let mut o = self.opened.lock().unwrap();
        o.retire();
        o.interfaces.clear();
        for i in interfaces(&e) {
            let n = i.number("bInterfaceNumber").unwrap_or(0) as u8;
            o.interfaces
                .insert(n, open_service(c"IOUSBHostInterface", &i)?);
        }
        Ok(())
    }

    fn configure(&self, value: u8) -> Result<(), UsbError> {
        let mut now = self.configuration.lock().unwrap();
        // Déjà en place : macOS a configuré l'appareil au branchement.
        if value == *now || value == 0 {
            return Ok(());
        }
        {
            let mut o = self.opened.lock().unwrap();
            o.retire();
            o.interfaces.clear();
        }
        let _pool = Pool::new();
        let mut error: Id = std::ptr::null_mut();
        // SAFETY: méthode documentée d'IOUSBHostDevice.
        let ok = unsafe {
            send!(self.device.0, c"configureWithValue:error:", value.into() => usize, &mut error => *mut Id; i8)
        };
        if ok == 0 {
            return Err(usb_error(error));
        }
        *now = value;
        // Les nouvelles interfaces apparaissent un peu après.
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if iokit::by_id(self.entry).is_some_and(|e| !interfaces(&e).is_empty()) {
                break;
            }
        }
        self.open_interfaces().map_err(|_| UsbError::Io)
    }

    fn select(&self, interface: u8, alternate: u8) -> Result<(), UsbError> {
        let mut o = self.opened.lock().unwrap();
        o.retire();
        let i = o.interfaces.get(&interface).ok_or(UsbError::Stall)?;
        let _pool = Pool::new();
        let mut error: Id = std::ptr::null_mut();
        // SAFETY: méthode documentée d'IOUSBHostInterface.
        let ok = unsafe {
            send!(i.0, c"selectAlternateSetting:error:", alternate.into() => usize, &mut error => *mut Id; i8)
        };
        if ok == 0 {
            return Err(usb_error(error));
        }
        Ok(())
    }

    fn pipe(&self, ep: u8) -> Option<std::sync::Arc<Object>> {
        let mut o = self.opened.lock().unwrap();
        if let Some(p) = o.pipes.get(&ep) {
            return Some(p.clone());
        }
        let _pool = Pool::new();
        let found = o.interfaces.values().find_map(|i| {
            let mut error: Id = std::ptr::null_mut();
            // SAFETY: méthode documentée ; « copy » : la référence nous appartient.
            let p = unsafe {
                send!(i.0, c"copyPipeWithAddress:error:", ep.into() => usize, &mut error => *mut Id; Id)
            };
            (!p.is_null()).then(|| std::sync::Arc::new(Object(p)))
        })?;
        o.pipes.insert(ep, found.clone());
        Some(found)
    }
}

impl UsbDevice for Direct {
    fn speed(&self) -> Speed {
        self.speed
    }

    fn control(&self, setup: [u8; 8], data: &mut [u8]) -> Result<usize, UsbError> {
        match (setup[0], setup[1]) {
            (0x00, 9) => return self.configure(setup[2]).map(|()| 0),
            (0x01, 11) => return self.select(setup[4], setup[2]).map(|()| 0),
            // CLEAR_FEATURE(ENDPOINT_HALT) : le Mac doit aussi remettre son côté à zéro.
            (0x02, 1) if setup[2] == 0 => {
                self.clear_halt(setup[4]);
                return Ok(0);
            }
            _ => {}
        }
        let _pool = Pool::new();
        let b = buffer(data);
        let mut n = 0usize;
        let mut error: Id = std::ptr::null_mut();
        // SAFETY: IOUSBDeviceRequest est une structure de 8 octets, passée dans un registre ; sa
        // longueur (wLength) vaut celle du tampon.
        let mut request = setup;
        request[6..].copy_from_slice(&(data.len() as u16).to_le_bytes());
        let ok = unsafe {
            send!(self.device.0, c"sendDeviceRequest:data:bytesTransferred:error:",
                u64::from_le_bytes(request) => u64, b.0 => Id, &mut n => *mut usize, &mut error => *mut Id; i8)
        };
        if ok == 0 {
            return Err(usb_error(error));
        }
        if setup[0] & 0x80 != 0 {
            n = read_back(&b, data, n);
        }
        Ok(n)
    }

    fn transfer(&self, ep: u8, data: &mut [u8]) -> Result<usize, UsbError> {
        let pipe = self.pipe(ep).ok_or(UsbError::Io)?;
        let _pool = Pool::new();
        let b = buffer(data);
        let mut n = 0usize;
        let mut error: Id = std::ptr::null_mut();
        // SAFETY: méthode documentée d'IOUSBHostPipe ; sans délai, elle attend l'appareil.
        let ok = unsafe {
            send!(pipe.0, c"sendIORequestWithData:bytesTransferred:completionTimeout:error:",
                b.0 => Id, &mut n => *mut usize, 0.0 => f64, &mut error => *mut Id; i8)
        };
        if ok == 0 {
            return Err(usb_error(error));
        }
        if ep & 0x80 != 0 {
            n = read_back(&b, data, n);
        }
        Ok(n)
    }

    fn abort(&self, ep: u8) {
        let _pool = Pool::new();
        let mut error: Id = std::ptr::null_mut();
        if ep == 0 {
            // SAFETY: méthode documentée d'IOUSBHostObject.
            unsafe {
                send!(self.device.0, c"abortDeviceRequestsWithError:", &mut error => *mut Id; i8)
            };
        } else {
            if let Some(p) = self.pipe(ep) {
                abort_pipe(&p);
            }
            let retired: Vec<_> = {
                let o = self.opened.lock().unwrap();
                o.retired.iter().filter_map(|p| p.upgrade()).collect()
            };
            retired.iter().for_each(|p| abort_pipe(p));
        }
    }

    fn clear_halt(&self, ep: u8) {
        if ep & 0x7f == 0 {
            return;
        }
        if let Some(p) = self.pipe(ep) {
            let _pool = Pool::new();
            let mut error: Id = std::ptr::null_mut();
            // SAFETY: méthode documentée d'IOUSBHostPipe.
            unsafe { send!(p.0, c"clearStallWithError:", &mut error => *mut Id; i8) };
        }
    }

    fn gone(&self) -> bool {
        iokit::by_id(self.entry).is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tampons_objective_c() {
        let b = buffer(&[1, 2, 3, 4]);
        let mut d = [0u8; 4];
        assert_eq!(read_back(&b, &mut d, 3), 3);
        assert_eq!(d, [1, 2, 3, 0]);
        assert_eq!(read_back(&b, &mut d, 99), 4);
    }

    #[test]
    fn service_inconnu_ou_etranger_refuse() {
        assert!(Direct::open(u64::MAX).is_err());
        // Un service qui n'est pas un appareil USB : IOUSBHost répond une erreur, sans planter.
        let e = &iokit::services("IOPlatformExpertDevice")[0];
        assert!(Direct::open(e.id()).is_err());
        assert!(open_service(c"IOUSBHostDevice", e).is_err());
    }

    #[test]
    fn la_liste_se_lit() {
        for d in crate::list() {
            assert!(d.id.contains(':') && !d.name.is_empty(), "{d:?}");
        }
        assert!(crate::open("disk:../x").is_err() && crate::open("x").is_err());
        assert!(crate::open("hid:zz").is_err() && crate::open("hid:1").is_err());
    }
}
