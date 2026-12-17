//! Mots de passe de proxy dans le Trousseau macOS (Security framework, `SecItem*`), étape 15d.
//!
//! Jamais dans un fichier de configuration ni dans un journal : la configuration d'une carte ne
//! garde que le nom d'utilisateur ; le mot de passe est rangé sous le service
//! `io.github.ferrovisor.proxy` et le compte `proxy:<adresse MAC de la carte>`.
//!
//! - `FV_SECRET_SERVICE` remplace le nom du service (essais : `io.github.ferrovisor.test…`).
//! - `FV_SECRET_BACKEND=memory` : trousseau factice en mémoire du processus (tests).
//! - La lecture ne demande jamais de saisie à l'écran : un accès refusé est une erreur claire.

use std::collections::HashMap;
use std::sync::Mutex;

pub const DEFAULT_SERVICE: &str = "io.github.ferrovisor.proxy";

/// Nom du compte du mot de passe du proxy d'une carte.
pub fn proxy_account(mac: &str) -> String {
    format!("proxy:{}", mac.to_lowercase())
}

pub fn service() -> String {
    std::env::var("FV_SECRET_SERVICE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_SERVICE.to_string())
}

fn memory_backend() -> bool {
    std::env::var("FV_SECRET_BACKEND").is_ok_and(|v| v == "memory") || !cfg!(target_os = "macos")
}

static MEMORY: Mutex<Option<HashMap<(String, String), String>>> = Mutex::new(None);

/// Mot de passe enregistré (`None` : aucun).
pub fn get(account: &str) -> Result<Option<String>, String> {
    if memory_backend() {
        let g = MEMORY.lock().unwrap();
        return Ok(g
            .as_ref()
            .and_then(|m| m.get(&(service(), account.to_string())).cloned()));
    }
    #[cfg(target_os = "macos")]
    return mac::get(&service(), account);
    #[allow(unreachable_code)]
    Ok(None)
}

/// L'entrée existe-t-elle ? Sans lire la valeur : aucune fenêtre d'autorisation du Trousseau,
/// même pour un binaire reconstruit (à utiliser pour les affichages).
pub fn exists(account: &str) -> Result<bool, String> {
    if memory_backend() {
        return Ok(MEMORY
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|m| m.contains_key(&(service(), account.to_string()))));
    }
    #[cfg(target_os = "macos")]
    return mac::exists(&service(), account);
    #[allow(unreachable_code)]
    Ok(false)
}

/// Comme [`get`], mais abandonne après `timeout` : sur un Trousseau classique, macOS peut attendre
/// une réponse à la fenêtre « Accès au trousseau » (binaire reconstruit) sans jamais rendre la
/// main. Le fil de lecture reste bloqué jusqu'à la réponse de l'utilisateur.
pub fn get_timeout(account: &str, timeout: std::time::Duration) -> Result<Option<String>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let acc = account.to_string();
    std::thread::spawn(move || {
        let _ = tx.send(get(&acc));
    });
    rx.recv_timeout(timeout).unwrap_or_else(|_| {
        Err("le Trousseau attend une autorisation : répondez à la fenêtre « Accès au trousseau » (Toujours autoriser) puis réessayez".into())
    })
}

pub fn set(account: &str, password: &str) -> Result<(), String> {
    if memory_backend() {
        MEMORY
            .lock()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .insert((service(), account.to_string()), password.to_string());
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    return mac::set(&service(), account, password);
    #[allow(unreachable_code)]
    Ok(())
}

/// Interdit toute fenêtre du Trousseau dans ce processus (démon : il ne doit jamais bloquer sur une
/// demande d'autorisation que personne ne verra). Une lecture qui exigerait une autorisation échoue
/// aussitôt. À appeler une fois au démarrage de `fv-netd`. Les secrets sont relus par les clients
/// (app, `fvctl`), qui ont créé les entrées : voir `client::resume_secrets`.
pub fn forbid_interaction() {
    #[cfg(target_os = "macos")]
    mac::forbid_interaction();
}

/// Supprime l'entrée (sans erreur si elle n'existe pas).
pub fn delete(account: &str) -> Result<(), String> {
    if memory_backend() {
        if let Some(m) = MEMORY.lock().unwrap().as_mut() {
            m.remove(&(service(), account.to_string()));
        }
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    return mac::delete(&service(), account);
    #[allow(unreachable_code)]
    Ok(())
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_char, c_void, CString};

    type CFTypeRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFIndex = isize;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        static kCFBooleanTrue: CFTypeRef;
        fn CFStringCreateWithCString(a: CFAllocatorRef, s: *const c_char, enc: u32) -> CFTypeRef;
        fn CFDataCreate(a: CFAllocatorRef, b: *const u8, len: CFIndex) -> CFTypeRef;
        fn CFDataGetBytePtr(d: CFTypeRef) -> *const u8;
        fn CFDataGetLength(d: CFTypeRef) -> CFIndex;
        fn CFDictionaryCreateMutable(
            a: CFAllocatorRef,
            cap: CFIndex,
            k: *const c_void,
            v: *const c_void,
        ) -> CFTypeRef;
        fn CFDictionarySetValue(d: CFTypeRef, k: CFTypeRef, v: CFTypeRef);
        fn CFRelease(c: CFTypeRef);
    }

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecClass: CFTypeRef;
        static kSecClassGenericPassword: CFTypeRef;
        static kSecAttrService: CFTypeRef;
        static kSecAttrAccount: CFTypeRef;
        static kSecValueData: CFTypeRef;
        static kSecReturnData: CFTypeRef;
        static kSecReturnAttributes: CFTypeRef;
        static kSecMatchLimit: CFTypeRef;
        static kSecMatchLimitOne: CFTypeRef;
        static kSecUseAuthenticationUI: CFTypeRef;
        static kSecUseAuthenticationUIFail: CFTypeRef;
        fn SecKeychainSetUserInteractionAllowed(allowed: u8) -> i32;
        fn SecItemAdd(attrs: CFTypeRef, result: *mut CFTypeRef) -> i32;
        fn SecItemCopyMatching(query: CFTypeRef, result: *mut CFTypeRef) -> i32;
        fn SecItemUpdate(query: CFTypeRef, update: CFTypeRef) -> i32;
        fn SecItemDelete(query: CFTypeRef) -> i32;
    }

    const UTF8: u32 = 0x0800_0100;
    const NOT_FOUND: i32 = -25300;
    const DUPLICATE: i32 = -25299;

    fn describe(status: i32) -> String {
        let what = match status {
            -25308 => "accès au Trousseau refusé sans interaction (autoriser Ferrovisor dans l'Accès au trousseau)",
            -25293 => "authentification du Trousseau refusée",
            -128 => "accès au Trousseau annulé",
            -25307 => "aucun trousseau par défaut",
            -25291 => "trousseau verrouillé ou indisponible",
            _ => "erreur du Trousseau",
        };
        format!("{what} (code {status})")
    }

    /// Objet Core Foundation libéré à la sortie.
    struct Cf(CFTypeRef);
    impl Drop for Cf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: objet créé par une fonction `Create`.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn string(s: &str) -> Result<Cf, String> {
        let c = CString::new(s).map_err(|_| "texte invalide (octet nul)".to_string())?;
        // SAFETY: chaîne C valide.
        let r = unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8) };
        if r.is_null() {
            Err("chaîne Core Foundation non créée".into())
        } else {
            Ok(Cf(r))
        }
    }

    fn dict() -> Cf {
        // SAFETY: fonctions de rappel statiques de Core Foundation.
        Cf(unsafe {
            CFDictionaryCreateMutable(
                std::ptr::null(),
                0,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            )
        })
    }

    fn base_query(service: &str, account: &str) -> Result<(Cf, Vec<Cf>), String> {
        let q = dict();
        let (s, a) = (string(service)?, string(account)?);
        // SAFETY: le dictionnaire retient ses valeurs ; les constantes sont des globales de Security.
        unsafe {
            CFDictionarySetValue(q.0, kSecClass, kSecClassGenericPassword);
            CFDictionarySetValue(q.0, kSecAttrService, s.0);
            CFDictionarySetValue(q.0, kSecAttrAccount, a.0);
        }
        Ok((q, vec![s, a]))
    }

    pub fn forbid_interaction() {
        // SAFETY: simple réglage de la session du processus (API dépréciée mais fonctionnelle).
        unsafe {
            SecKeychainSetUserInteractionAllowed(0);
        }
    }

    pub fn get(service: &str, account: &str) -> Result<Option<String>, String> {
        let (q, _keep) = base_query(service, account)?;
        let mut out: CFTypeRef = std::ptr::null();
        // SAFETY: requête valide ; pas d'interface d'authentification (échec plutôt qu'une invite).
        let st = unsafe {
            CFDictionarySetValue(q.0, kSecReturnData, kCFBooleanTrue);
            CFDictionarySetValue(q.0, kSecMatchLimit, kSecMatchLimitOne);
            CFDictionarySetValue(q.0, kSecUseAuthenticationUI, kSecUseAuthenticationUIFail);
            SecItemCopyMatching(q.0, &mut out)
        };
        let out = Cf(out);
        match st {
            0 => {
                // SAFETY: `out` est un CFData tant que `Cf` le retient.
                let bytes = unsafe {
                    std::slice::from_raw_parts(
                        CFDataGetBytePtr(out.0),
                        CFDataGetLength(out.0) as usize,
                    )
                };
                Ok(Some(String::from_utf8_lossy(bytes).into_owned()))
            }
            NOT_FOUND => Ok(None),
            s => Err(describe(s)),
        }
    }

    pub fn exists(service: &str, account: &str) -> Result<bool, String> {
        let (q, _keep) = base_query(service, account)?;
        let mut out: CFTypeRef = std::ptr::null();
        // SAFETY: requête valide ; attributs seulement (la valeur n'est pas déchiffrée : pas
        // d'invite d'autorisation).
        let st = unsafe {
            CFDictionarySetValue(q.0, kSecReturnAttributes, kCFBooleanTrue);
            CFDictionarySetValue(q.0, kSecMatchLimit, kSecMatchLimitOne);
            CFDictionarySetValue(q.0, kSecUseAuthenticationUI, kSecUseAuthenticationUIFail);
            SecItemCopyMatching(q.0, &mut out)
        };
        let _out = Cf(out);
        match st {
            0 => Ok(true),
            NOT_FOUND => Ok(false),
            s => Err(describe(s)),
        }
    }

    pub fn set(service: &str, account: &str, password: &str) -> Result<(), String> {
        let (q, _keep) = base_query(service, account)?;
        // SAFETY: données copiées par CFDataCreate.
        let data = Cf(unsafe {
            CFDataCreate(
                std::ptr::null(),
                password.as_ptr(),
                password.len() as CFIndex,
            )
        });
        let add = dict();
        // SAFETY: dictionnaires et valeurs valides.
        let st = unsafe {
            CFDictionarySetValue(add.0, kSecClass, kSecClassGenericPassword);
            let (s, a) = (string(service)?, string(account)?);
            CFDictionarySetValue(add.0, kSecAttrService, s.0);
            CFDictionarySetValue(add.0, kSecAttrAccount, a.0);
            CFDictionarySetValue(add.0, kSecValueData, data.0);
            SecItemAdd(add.0, std::ptr::null_mut())
        };
        match st {
            0 => Ok(()),
            DUPLICATE => {
                let upd = dict();
                // SAFETY: idem.
                let st = unsafe {
                    CFDictionarySetValue(upd.0, kSecValueData, data.0);
                    SecItemUpdate(q.0, upd.0)
                };
                if st == 0 {
                    Ok(())
                } else {
                    Err(describe(st))
                }
            }
            s => Err(describe(s)),
        }
    }

    pub fn delete(service: &str, account: &str) -> Result<(), String> {
        let (q, _keep) = base_query(service, account)?;
        // SAFETY: requête valide.
        match unsafe { SecItemDelete(q.0) } {
            0 | NOT_FOUND => Ok(()),
            s => Err(describe(s)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compte_et_trousseau_factice() {
        assert_eq!(
            proxy_account("52:54:00:AA:bb:01"),
            "proxy:52:54:00:aa:bb:01"
        );
        std::env::set_var("FV_SECRET_BACKEND", "memory");
        let a = proxy_account("52:54:00:00:00:99");
        assert_eq!(get(&a).unwrap(), None);
        set(&a, "un mot de passe").unwrap();
        assert_eq!(get(&a).unwrap().as_deref(), Some("un mot de passe"));
        set(&a, "autre").unwrap();
        assert_eq!(get(&a).unwrap().as_deref(), Some("autre"));
        delete(&a).unwrap();
        assert_eq!(get(&a).unwrap(), None);
        delete(&a).unwrap();
    }
}
