//! Questions posées à IOKit et à `getmntinfo` par le démon : réseau porté par l'appareil, supports
//! de stockage (BSD) et volumes montés. Aucune commande externe n'est lancée.

use std::collections::BTreeSet;
use std::ffi::{c_char, c_void, CStr, CString};

type IoObject = u32;
type KernReturn = i32;
type CfRef = *const c_void;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingServices(
        master: u32,
        matching: *mut c_void,
        existing: *mut IoObject,
    ) -> KernReturn;
    fn IOIteratorNext(iterator: IoObject) -> IoObject;
    fn IOObjectRelease(object: IoObject) -> KernReturn;
    fn IOObjectConformsTo(object: IoObject, class_name: *const c_char) -> u32;
    fn IORegistryEntryCreateCFProperty(
        entry: IoObject,
        key: CfRef,
        allocator: CfRef,
        options: u32,
    ) -> CfRef;
    fn IORegistryEntryGetChildIterator(
        entry: IoObject,
        plane: *const c_char,
        iterator: *mut IoObject,
    ) -> KernReturn;
    fn IOServiceOpen(service: IoObject, task: u32, kind: u32, connect: *mut IoObject)
        -> KernReturn;
    fn IOServiceClose(connect: IoObject) -> KernReturn;
    fn IOServiceAuthorize(service: IoObject, options: u32) -> KernReturn;
}

extern "C" {
    /// Port de tâche du processus (variable de libSystem).
    static mach_task_self_: u32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFStringCreateWithCString(alloc: CfRef, s: *const c_char, encoding: u32) -> CfRef;
    fn CFStringGetCString(s: CfRef, buf: *mut c_char, size: isize, encoding: u32) -> u8;
    fn CFNumberGetValue(n: CfRef, kind: isize, out: *mut c_void) -> u8;
    fn CFGetTypeID(c: CfRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFRelease(c: CfRef);
}

const UTF8: u32 = 0x0800_0100;
const NUMBER_SINT32: isize = 3;
const MAX_DEPTH: usize = 12;
const MAX_NODES: usize = 4096;

/// Ce qu'IOKit dit d'un appareil USB.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IokitInfo {
    /// Interfaces réseau du Mac (`en7`).
    pub network_interfaces: Vec<String>,
    /// Supports de stockage (`disk4`, `disk4s1`, volumes APFS synthétisés compris).
    pub bsd_names: Vec<String>,
}

fn cfstr(s: &str) -> Option<CfRef> {
    let c = CString::new(s).ok()?;
    // SAFETY: chaîne C valide ; le résultat est libéré par l'appelant.
    let r = unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8) };
    (!r.is_null()).then_some(r)
}

fn prop_string(entry: IoObject, key: &str) -> Option<String> {
    let k = cfstr(key)?;
    // SAFETY: appels CoreFoundation/IOKit avec des objets valides ; tout objet « Create » est
    // libéré.
    unsafe {
        let v = IORegistryEntryCreateCFProperty(entry, k, std::ptr::null(), 0);
        CFRelease(k);
        if v.is_null() {
            return None;
        }
        let mut out = None;
        if CFGetTypeID(v) == CFStringGetTypeID() {
            let mut buf = [0 as c_char; 256];
            if CFStringGetCString(v, buf.as_mut_ptr(), 256, UTF8) != 0 {
                out = Some(CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned());
            }
        }
        CFRelease(v);
        out
    }
}

fn prop_u32(entry: IoObject, key: &str) -> Option<u32> {
    let k = cfstr(key)?;
    // SAFETY: voir `prop_string`.
    unsafe {
        let v = IORegistryEntryCreateCFProperty(entry, k, std::ptr::null(), 0);
        CFRelease(k);
        if v.is_null() {
            return None;
        }
        let mut out = None;
        if CFGetTypeID(v) == CFNumberGetTypeID() {
            let mut n: i32 = 0;
            if CFNumberGetValue(v, NUMBER_SINT32, (&mut n as *mut i32).cast()) != 0 {
                out = Some(n as u32);
            }
        }
        CFRelease(v);
        out
    }
}

fn conforms(entry: IoObject, class: &CStr) -> bool {
    // SAFETY: objet valide, nom de classe C valide.
    unsafe { IOObjectConformsTo(entry, class.as_ptr()) != 0 }
}

fn walk(entry: IoObject, depth: usize, budget: &mut usize, out: &mut IokitInfo) {
    if depth > MAX_DEPTH || *budget == 0 {
        return;
    }
    *budget -= 1;
    if conforms(entry, c"IONetworkInterface") {
        if let Some(n) = prop_string(entry, "BSD Name") {
            out.network_interfaces.push(n);
        }
    }
    if conforms(entry, c"IOMedia") {
        if let Some(n) = prop_string(entry, "BSD Name") {
            out.bsd_names.push(n);
        }
    }
    let mut it: IoObject = 0;
    // SAFETY: itérateur de sortie local ; libéré plus bas.
    if unsafe { IORegistryEntryGetChildIterator(entry, c"IOService".as_ptr(), &mut it) } != 0 {
        return;
    }
    loop {
        // SAFETY: itérateur valide.
        let child = unsafe { IOIteratorNext(it) };
        if child == 0 {
            break;
        }
        walk(child, depth + 1, budget, out);
        // SAFETY: objet obtenu par IOIteratorNext, à libérer.
        unsafe { IOObjectRelease(child) };
    }
    // SAFETY: itérateur obtenu plus haut.
    unsafe { IOObjectRelease(it) };
}

/// Décrit l'appareil d'`locationID` donné. `None` : IOKit ne répond pas ou l'appareil est
/// introuvable (le démon refuse alors, par prudence).
pub fn inspect(location_id: u32) -> Option<IokitInfo> {
    // SAFETY: IOServiceMatching renvoie un dictionnaire consommé par IOServiceGetMatchingServices.
    unsafe {
        let m = IOServiceMatching(c"IOUSBHostDevice".as_ptr());
        if m.is_null() {
            return None;
        }
        let mut it: IoObject = 0;
        if IOServiceGetMatchingServices(0, m, &mut it) != 0 {
            return None;
        }
        let mut found: Option<IokitInfo> = None;
        loop {
            let dev = IOIteratorNext(it);
            if dev == 0 {
                break;
            }
            if found.is_none() && prop_u32(dev, "locationID") == Some(location_id) {
                let mut info = IokitInfo::default();
                let mut budget = MAX_NODES;
                walk(dev, 0, &mut budget, &mut info);
                info.network_interfaces.sort();
                info.network_interfaces.dedup();
                info.bsd_names.sort();
                info.bsd_names.dedup();
                found = Some(info);
            }
            IOObjectRelease(dev);
        }
        IOObjectRelease(it);
        found
    }
}

/// Nom lisible d'un code `kern_return_t` d'IOKit (diagnostic).
pub fn kern_name(rc: i32) -> String {
    let n = match rc as u32 {
        0 => "success",
        0xe000_02bc => "kIOReturnError",
        0xe000_02c0 => "kIOReturnNoDevice",
        0xe000_02c1 => "kIOReturnNotPrivileged",
        0xe000_02c2 => "kIOReturnBadArgument",
        0xe000_02c5 => "kIOReturnExclusiveAccess",
        0xe000_02c6 => "kIOReturnBadMessageID",
        0xe000_02c7 => "kIOReturnUnsupported",
        0xe000_02cd => "kIOReturnNotOpen",
        0xe000_02d5 => "kIOReturnBusy",
        0xe000_02d6 => "kIOReturnTimeout",
        0xe000_02d7 => "kIOReturnOffline",
        0xe000_02e2 => "kIOReturnNotPermitted",
        0xe000_02eb => "kIOReturnAborted",
        0xe000_02ed => "kIOReturnNotResponding",
        _ => return format!("{:#010x}", rc as u32),
    };
    format!("{n} ({:#010x})", rc as u32)
}

/// Une interface USB (`IOUSBHostInterface`) d'un appareil, vue par IOKit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfaceState {
    /// `bInterfaceNumber`.
    pub number: Option<u32>,
    /// Un pilote (nœud enfant dans IORegistry) est attaché : c'est le critère de
    /// `libusb_kernel_driver_active`.
    pub driver: bool,
    /// Code de `IOServiceOpen` (essai demandé seulement : voir [`probe_open_interfaces`]).
    pub open_rc: Option<i32>,
}

fn has_child(entry: IoObject) -> bool {
    let mut it: IoObject = 0;
    // SAFETY: itérateur de sortie local ; libéré plus bas.
    if unsafe { IORegistryEntryGetChildIterator(entry, c"IOService".as_ptr(), &mut it) } != 0 {
        return false;
    }
    // SAFETY: itérateur valide ; l'objet obtenu est libéré.
    let c = unsafe { IOIteratorNext(it) };
    let any = c != 0;
    unsafe {
        if any {
            IOObjectRelease(c);
        }
        IOObjectRelease(it);
    }
    any
}

fn collect_interfaces(
    entry: IoObject,
    depth: usize,
    budget: &mut usize,
    open: bool,
    out: &mut Vec<IfaceState>,
) {
    if depth > 4 || *budget == 0 {
        return;
    }
    let mut it: IoObject = 0;
    // SAFETY: itérateur de sortie local ; libéré plus bas.
    if unsafe { IORegistryEntryGetChildIterator(entry, c"IOService".as_ptr(), &mut it) } != 0 {
        return;
    }
    loop {
        // SAFETY: itérateur valide.
        let child = unsafe { IOIteratorNext(it) };
        if child == 0 {
            break;
        }
        *budget = budget.saturating_sub(1);
        if conforms(child, c"IOUSBHostInterface") {
            let open_rc = open.then(|| {
                let mut conn: IoObject = 0;
                // SAFETY: ouverture puis fermeture immédiate d'un client utilisateur de type 0 :
                // sert uniquement à lire le code (autorisation du système), aucune requête n'est
                // envoyée à l'interface.
                unsafe {
                    let rc = IOServiceOpen(child, mach_task_self_, 0, &mut conn);
                    if rc == 0 && conn != 0 {
                        IOServiceClose(conn);
                    }
                    rc
                }
            });
            out.push(IfaceState {
                number: prop_u32(child, "bInterfaceNumber"),
                driver: has_child(child),
                open_rc,
            });
        } else {
            collect_interfaces(child, depth + 1, budget, open, out);
        }
        // SAFETY: objet obtenu par IOIteratorNext.
        unsafe { IOObjectRelease(child) };
    }
    // SAFETY: itérateur obtenu plus haut.
    unsafe { IOObjectRelease(it) };
}

/// Appelle `f` avec le service `IOUSBHostDevice` d'`locationID` donné (`None` : introuvable).
fn with_device<R>(location_id: u32, f: impl FnOnce(IoObject) -> R) -> Option<R> {
    // SAFETY: IOServiceMatching renvoie un dictionnaire consommé par IOServiceGetMatchingServices.
    unsafe {
        let m = IOServiceMatching(c"IOUSBHostDevice".as_ptr());
        if m.is_null() {
            return None;
        }
        let mut it: IoObject = 0;
        if IOServiceGetMatchingServices(0, m, &mut it) != 0 {
            return None;
        }
        let mut f = Some(f);
        let mut res = None;
        loop {
            let dev = IOIteratorNext(it);
            if dev == 0 {
                break;
            }
            if res.is_none() && prop_u32(dev, "locationID") == Some(location_id) {
                if let Some(f) = f.take() {
                    res = Some(f(dev));
                }
            }
            IOObjectRelease(dev);
        }
        IOObjectRelease(it);
        res
    }
}

/// Interfaces de l'appareil et présence d'un pilote sur chacune (`None` : appareil introuvable).
pub fn interface_states(location_id: u32) -> Option<Vec<IfaceState>> {
    with_device(location_id, |dev| {
        let mut out = Vec::new();
        let mut budget = MAX_NODES;
        collect_interfaces(dev, 0, &mut budget, false, &mut out);
        out
    })
}

/// Comme [`interface_states`], avec en plus un `IOServiceOpen` (aussitôt refermé) sur chaque
/// interface : montre si le système autorise ce processus à ouvrir l'interface (journal du
/// noyau : « System Policy : deny iokit-open-service IOUSBHostInterface »).
pub fn probe_open_interfaces(location_id: u32) -> Option<Vec<IfaceState>> {
    with_device(location_id, |dev| {
        let mut out = Vec::new();
        let mut budget = MAX_NODES;
        collect_interfaces(dev, 0, &mut budget, true, &mut out);
        out
    })
}

/// `IOServiceAuthorize` sur l'appareil (ce que libusb fait avant de capturer quand le processus a
/// l'entitlement `com.apple.vm.device-access`). `interactive` autorise une invitation à
/// l'utilisateur de la session. Renvoie le code, ou `None` si l'appareil est introuvable.
pub fn authorize_device(location_id: u32, interactive: bool) -> Option<i32> {
    with_device(location_id, |dev| {
        // SAFETY: service valide pendant l'appel.
        unsafe { IOServiceAuthorize(dev, u32::from(interactive)) }
    })
}

/// `disk4s1` -> `disk4`.
fn whole_disk(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("disk")?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    (digits > 0).then(|| &name[..4 + digits])
}

/// Points de montage des volumes appartenant aux supports donnés (`getmntinfo`).
pub fn mounted_points(bsd_names: &[String]) -> Vec<String> {
    let wholes: BTreeSet<&str> = bsd_names.iter().filter_map(|n| whole_disk(n)).collect();
    if wholes.is_empty() {
        return Vec::new();
    }
    let mut buf: *mut libc::statfs = std::ptr::null_mut();
    // SAFETY: getmntinfo renvoie un tableau interne valide jusqu'au prochain appel.
    let n = unsafe { libc::getmntinfo(&mut buf, libc::MNT_NOWAIT) };
    if n <= 0 || buf.is_null() {
        return Vec::new();
    }
    // SAFETY: `n` entrées valides à partir de `buf`.
    let mounts = unsafe { std::slice::from_raw_parts(buf, n as usize) };
    let mut out = Vec::new();
    for m in mounts {
        // SAFETY: champs C terminés par NUL.
        let (from, on) = unsafe {
            (
                CStr::from_ptr(m.f_mntfromname.as_ptr())
                    .to_string_lossy()
                    .into_owned(),
                CStr::from_ptr(m.f_mntonname.as_ptr())
                    .to_string_lossy()
                    .into_owned(),
            )
        };
        if let Some(dev) = from.strip_prefix("/dev/") {
            if whole_disk(dev).is_some_and(|w| wholes.contains(w)) {
                out.push(on);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disque_entier() {
        assert_eq!(whole_disk("disk4s1"), Some("disk4"));
        assert_eq!(whole_disk("disk12"), Some("disk12"));
        assert_eq!(whole_disk("en7"), None);
        assert_eq!(whole_disk("disk"), None);
    }

    #[test]
    fn montages_inconnus() {
        assert!(mounted_points(&[]).is_empty());
        assert!(mounted_points(&["disk999".into()]).is_empty());
    }

    #[test]
    fn le_disque_systeme_est_vu_comme_monte() {
        // `/` est monté depuis un disque : mounted_points doit le trouver (vérifie getmntinfo).
        let mut buf: *mut libc::statfs = std::ptr::null_mut();
        let n = unsafe { libc::getmntinfo(&mut buf, libc::MNT_NOWAIT) };
        let mounts = unsafe { std::slice::from_raw_parts(buf, n as usize) };
        let from = mounts
            .iter()
            .map(|m| {
                unsafe { CStr::from_ptr(m.f_mntfromname.as_ptr()) }
                    .to_string_lossy()
                    .into_owned()
            })
            .find_map(|f| f.strip_prefix("/dev/").map(str::to_string));
        if let Some(dev) = from {
            assert!(!mounted_points(&[dev]).is_empty());
        }
    }

    #[test]
    fn noms_de_codes() {
        assert_eq!(kern_name(0), "success (0x00000000)");
        assert!(kern_name(0xe000_02e2_u32 as i32).contains("NotPermitted"));
        assert_eq!(kern_name(5), "0x00000005");
    }

    #[test]
    fn appareil_introuvable_pour_les_sondes() {
        assert!(interface_states(0xdead_beef).is_none());
        assert!(probe_open_interfaces(0xdead_beef).is_none());
        assert!(authorize_device(0xdead_beef, false).is_none());
    }

    #[test]
    fn appareil_introuvable() {
        // aucun appareil n'a cet emplacement
        assert!(inspect(0xdead_beef).is_none());
    }
}
