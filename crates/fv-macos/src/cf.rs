//! Liaisons CoreFoundation minimales (chaînes et tableaux), partagées par [`crate::prefs`] et
//! [`crate::netif`]. Tout `unsafe` de ce fichier suit la convention CF : une valeur obtenue par
//! une fonction `Copy`/`Create` appartient à l'appelant et se libère avec `CFRelease`.

use std::ffi::{c_char, c_void, CString};

pub type CFTypeRef = *const c_void;
pub type CFStringRef = *const c_void;
pub type CFArrayRef = *const c_void;
pub type CFIndex = isize;
pub type CFTypeID = usize;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub static kCFPreferencesAnyApplication: CFStringRef;
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    pub fn CFStringGetTypeID() -> CFTypeID;
    pub fn CFStringCreateWithCString(
        alloc: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    pub fn CFStringGetLength(s: CFStringRef) -> CFIndex;
    pub fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
    pub fn CFStringGetCString(
        s: CFStringRef,
        buffer: *mut c_char,
        size: CFIndex,
        encoding: u32,
    ) -> u8;
    pub fn CFArrayGetTypeID() -> CFTypeID;
    pub fn CFArrayGetCount(a: CFArrayRef) -> CFIndex;
    pub fn CFArrayGetValueAtIndex(a: CFArrayRef, idx: CFIndex) -> *const c_void;
    pub fn CFPreferencesCopyAppValue(key: CFStringRef, app: CFStringRef) -> CFTypeRef;
}

/// Objet CoreFoundation possédé (libéré à la destruction).
pub struct Owned(pub CFTypeRef);

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: valeur issue d'un `Copy`/`Create`, libérée une seule fois.
            unsafe { CFRelease(self.0) };
        }
    }
}

/// `CFString` possédée à partir d'un `&str` ; `None` si le texte contient un NUL.
pub fn cfstring(s: &str) -> Option<Owned> {
    let c = CString::new(s).ok()?;
    // SAFETY: chaîne C valide pour la durée de l'appel ; CF copie le contenu.
    let r = unsafe {
        CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), K_CF_STRING_ENCODING_UTF8)
    };
    (!r.is_null()).then_some(Owned(r))
}

/// Contenu d'une `CFString` (empruntée, non libérée ici) ; `None` si `s` est nul.
///
/// # Safety
/// `s` doit être nul ou une `CFStringRef` valide.
pub unsafe fn to_string(s: CFStringRef) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let len = CFStringGetLength(s);
    let max = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
    if len < 0 || max <= 0 {
        return None;
    }
    let mut buf = vec![0u8; max as usize];
    if CFStringGetCString(s, buf.as_mut_ptr().cast(), max, K_CF_STRING_ENCODING_UTF8) == 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    buf.truncate(end);
    String::from_utf8(buf).ok()
}
