//! Liaisons IOKit et CoreFoundation nécessaires à la liste des appareils.

use std::ffi::{c_char, c_void, CString};

use fv_macos::cf::{self, CFTypeRef, Owned};

pub type IoObject = u32;

const SEARCH_PARENTS: u32 = 1 | 2;
const SERVICE_PLANE: &std::ffi::CStr = c"IOService";
const NUMBER_SINT64: isize = 4;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IORegistryEntryIDMatching(id: u64) -> *mut c_void;
    fn IOServiceGetMatchingService(port: u32, matching: *mut c_void) -> IoObject;
    fn IOServiceGetMatchingServices(port: u32, matching: *mut c_void, it: *mut IoObject) -> i32;
    fn IOIteratorNext(it: IoObject) -> IoObject;
    fn IOObjectRelease(o: IoObject) -> i32;
    fn IOObjectConformsTo(o: IoObject, class: *const c_char) -> i32;
    fn IORegistryEntryGetRegistryEntryID(o: IoObject, id: *mut u64) -> i32;
    fn IORegistryEntryGetChildIterator(o: IoObject, plane: *const c_char, it: *mut IoObject)
        -> i32;
    fn IORegistryEntrySearchCFProperty(
        o: IoObject,
        plane: *const c_char,
        key: CFTypeRef,
        alloc: *const c_void,
        options: u32,
    ) -> CFTypeRef;
    fn IORegistryEntryCreateCFProperty(
        o: IoObject,
        key: CFTypeRef,
        alloc: *const c_void,
        options: u32,
    ) -> CFTypeRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(n: CFTypeRef, kind: isize, out: *mut c_void) -> u8;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(b: CFTypeRef) -> u8;
    fn CFDataGetTypeID() -> usize;
    fn CFDataGetLength(d: CFTypeRef) -> isize;
    fn CFDataGetBytePtr(d: CFTypeRef) -> *const u8;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFDictionaryGetValue(d: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
}

/// Entrée du registre IOKit (libérée à la destruction).
pub struct Entry(IoObject);

impl Drop for Entry {
    fn drop(&mut self) {
        // SAFETY: référence possédée, libérée une seule fois.
        unsafe { IOObjectRelease(self.0) };
    }
}

fn collect(it: IoObject) -> Vec<Entry> {
    let it = Entry(it);
    let mut v = Vec::new();
    loop {
        // SAFETY: itérateur valide ; chaque objet rendu nous appartient.
        let o = unsafe { IOIteratorNext(it.0) };
        if o == 0 {
            return v;
        }
        v.push(Entry(o));
    }
}

/// Services de la classe `class`.
pub fn services(class: &str) -> Vec<Entry> {
    let Ok(c) = CString::new(class) else {
        return Vec::new();
    };
    let mut it = 0;
    // SAFETY: le dictionnaire est consommé par l'appel ; `it` est un pointeur local.
    let r = unsafe { IOServiceGetMatchingServices(0, IOServiceMatching(c.as_ptr()), &mut it) };
    if r != 0 {
        return Vec::new();
    }
    collect(it)
}

/// Entrée d'identifiant `id`, si elle existe encore.
pub fn by_id(id: u64) -> Option<Entry> {
    // SAFETY: le dictionnaire est consommé par l'appel.
    let o = unsafe { IOServiceGetMatchingService(0, IORegistryEntryIDMatching(id)) };
    (o != 0).then_some(Entry(o))
}

fn number(v: CFTypeRef) -> Option<u64> {
    let mut n = 0i64;
    // SAFETY: `v` est un objet CF valide, dont le type est vérifié avant lecture.
    let ok = unsafe {
        cf::CFGetTypeID(v) == CFNumberGetTypeID()
            && CFNumberGetValue(v, NUMBER_SINT64, (&raw mut n).cast()) != 0
    };
    ok.then_some(n as u64)
}

fn text(v: CFTypeRef) -> Option<String> {
    // SAFETY: `v` est un objet CF valide, dont le type est vérifié avant lecture.
    unsafe {
        (cf::CFGetTypeID(v) == cf::CFStringGetTypeID())
            .then(|| cf::to_string(v))
            .flatten()
    }
}

impl Entry {
    pub fn raw(&self) -> IoObject {
        self.0
    }

    pub fn id(&self) -> u64 {
        let mut id = 0;
        // SAFETY: entrée valide, pointeur local.
        unsafe { IORegistryEntryGetRegistryEntryID(self.0, &mut id) };
        id
    }

    pub fn is(&self, class: &std::ffi::CStr) -> bool {
        // SAFETY: entrée et chaîne valides.
        unsafe { IOObjectConformsTo(self.0, class.as_ptr()) != 0 }
    }

    pub fn children(&self) -> Vec<Entry> {
        let mut it = 0;
        // SAFETY: entrée et chaîne valides, pointeur local.
        let r = unsafe { IORegistryEntryGetChildIterator(self.0, SERVICE_PLANE.as_ptr(), &mut it) };
        if r != 0 {
            return Vec::new();
        }
        collect(it)
    }

    /// Un descendant vérifie-t-il `test` ?
    pub fn any_below(&self, test: &dyn Fn(&Entry) -> bool) -> bool {
        self.children().iter().any(|c| test(c) || c.any_below(test))
    }

    fn own(&self, key: &str) -> Option<Owned> {
        let k = cf::cfstring(key)?;
        // SAFETY: entrée et clé valides ; la valeur rendue nous appartient.
        let v = unsafe { IORegistryEntryCreateCFProperty(self.0, k.0, std::ptr::null(), 0) };
        (!v.is_null()).then_some(Owned(v))
    }

    /// Propriété de cette entrée, ou de son plus proche ancêtre qui l'a.
    fn inherited(&self, key: &str) -> Option<Owned> {
        let k = cf::cfstring(key)?;
        // SAFETY: entrée et clé valides ; la valeur rendue nous appartient.
        let v = unsafe {
            IORegistryEntrySearchCFProperty(
                self.0,
                SERVICE_PLANE.as_ptr(),
                k.0,
                std::ptr::null(),
                SEARCH_PARENTS,
            )
        };
        (!v.is_null()).then_some(Owned(v))
    }

    pub fn number(&self, key: &str) -> Option<u64> {
        number(self.own(key)?.0)
    }

    pub fn text(&self, key: &str) -> Option<String> {
        text(self.own(key)?.0)
    }

    pub fn inherited_number(&self, key: &str) -> Option<u64> {
        number(self.inherited(key)?.0)
    }

    pub fn inherited_text(&self, key: &str) -> Option<String> {
        text(self.inherited(key)?.0)
    }

    pub fn flag(&self, key: &str) -> bool {
        self.own(key).is_some_and(|v| {
            // SAFETY: objet CF valide, type vérifié.
            unsafe { cf::CFGetTypeID(v.0) == CFBooleanGetTypeID() && CFBooleanGetValue(v.0) != 0 }
        })
    }

    pub fn data(&self, key: &str) -> Option<Vec<u8>> {
        let v = self.own(key)?;
        // SAFETY: objet CF valide, type vérifié ; les octets sont copiés avant la libération.
        unsafe {
            if cf::CFGetTypeID(v.0) != CFDataGetTypeID() {
                return None;
            }
            let (p, n) = (CFDataGetBytePtr(v.0), CFDataGetLength(v.0));
            if p.is_null() || n <= 0 {
                return None;
            }
            Some(std::slice::from_raw_parts(p, n as usize).to_vec())
        }
    }

    /// Texte `key` du dictionnaire `dict`, cherché chez les ancêtres.
    pub fn inherited_text_in(&self, dict: &str, key: &str) -> Option<String> {
        let d = self.inherited(dict)?;
        let k = cf::cfstring(key)?;
        // SAFETY: objet CF valide, type vérifié ; la valeur empruntée vit autant que `d`.
        unsafe {
            if cf::CFGetTypeID(d.0) != CFDictionaryGetTypeID() {
                return None;
            }
            let v = CFDictionaryGetValue(d.0, k.0);
            if v.is_null() {
                None
            } else {
                text(v)
            }
        }
    }
}
