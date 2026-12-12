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
    fn appareil_introuvable() {
        // aucun appareil n'a cet emplacement
        assert!(inspect(0xdead_beef).is_none());
    }
}
