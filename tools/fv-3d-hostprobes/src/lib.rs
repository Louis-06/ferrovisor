//! Petit enrobage de `dlopen` / `dlsym` pour les sondes de la pile 3D (étape 19j).

use std::ffi::{c_void, CStr, CString};

/// Bibliothèque ouverte par `dlopen(RTLD_NOW | RTLD_LOCAL)` ; fermée à la sortie du programme.
pub struct Bibliotheque(*mut c_void);

impl Bibliotheque {
    /// Ouvre la bibliothèque ; l'erreur est le texte de `dlerror`.
    pub fn ouvrir(chemin: &str) -> Result<Self, String> {
        let c = CString::new(chemin).map_err(|_| "chemin invalide".to_string())?;
        // SAFETY : chaîne C valide ; dlopen n'a pas d'autre précondition.
        let h = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if h.is_null() {
            // SAFETY : dlerror renvoie NULL ou une chaîne C valide.
            let e = unsafe { libc::dlerror() };
            Err(if e.is_null() {
                "erreur inconnue".to_string()
            } else {
                unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned()
            })
        } else {
            Ok(Self(h))
        }
    }

    /// Adresse du symbole, ou nulle s'il est absent.
    pub fn symbole(&self, nom: &str) -> *mut c_void {
        let Ok(c) = CString::new(nom) else {
            return std::ptr::null_mut();
        };
        // SAFETY : `self.0` est un descripteur dlopen valide.
        unsafe { libc::dlsym(self.0, c.as_ptr()) }
    }
}
