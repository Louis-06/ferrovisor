//! Interfaces réseau du Mac, en lecture seule : noms matériels (SystemConfiguration, remplace
//! `networksetup -listallhardwareports`) et interface de la route par défaut (table de routage du
//! noyau, remplace `route -n get default`). Ne modifie jamais la configuration réseau.

/// Noms matériels : `(nom BSD, nom lisible)`, par exemple `("en0", "Wi-Fi")`, dans l'ordre de
/// SystemConfiguration (celui de `networksetup`). Les interfaces sans nom BSD sont omises.
pub fn hardware_ports() -> Vec<(String, String)> {
    #[cfg(target_os = "macos")]
    {
        sc::hardware_ports()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

/// Nom BSD de l'interface qui porte la route IPv4 par défaut du Mac.
pub fn default_route_interface() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let buf = crate::routes::dump_ipv4()?;
        let idx = crate::routes::default_route_index(&buf)?;
        let mut name = [0 as libc::c_char; libc::IF_NAMESIZE];
        // SAFETY: tampon de IF_NAMESIZE octets, comme l'exige `if_indextoname`.
        let p = unsafe { libc::if_indextoname(u32::from(idx), name.as_mut_ptr()) };
        if p.is_null() {
            return None;
        }
        // SAFETY: `if_indextoname` a écrit une chaîne C terminée dans `name`.
        let s = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) };
        Some(s.to_string_lossy().into_owned())
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Adresse du routeur (route par défaut principale) ; `None` hors connexion ou hors macOS.
pub fn default_gateway() -> Option<std::net::Ipv4Addr> {
    #[cfg(target_os = "macos")]
    {
        crate::routes::parse_dump(&crate::routes::dump_ipv4()?)
            .into_iter()
            .find(crate::routes::Route::is_primary_default)?
            .gateway
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
mod sc {
    use crate::cf::{self, CFArrayRef, CFStringRef};
    use std::ffi::c_void;

    #[link(name = "SystemConfiguration", kind = "framework")]
    extern "C" {
        fn SCNetworkInterfaceCopyAll() -> CFArrayRef;
        fn SCNetworkInterfaceGetBSDName(i: *const c_void) -> CFStringRef;
        fn SCNetworkInterfaceGetLocalizedDisplayName(i: *const c_void) -> CFStringRef;
    }

    pub fn hardware_ports() -> Vec<(String, String)> {
        let mut out = Vec::new();
        // SAFETY: `all` (« Copy ») est possédée et libérée par `Owned` ; les éléments et les
        // chaînes renvoyées par les `Get` sont empruntés à `all` et copiés avant sa libération.
        unsafe {
            let all = cf::Owned(SCNetworkInterfaceCopyAll());
            if all.0.is_null() {
                return out;
            }
            for i in 0..cf::CFArrayGetCount(all.0) {
                let itf = cf::CFArrayGetValueAtIndex(all.0, i);
                if itf.is_null() {
                    continue;
                }
                let bsd = cf::to_string(SCNetworkInterfaceGetBSDName(itf));
                let name = cf::to_string(SCNetworkInterfaceGetLocalizedDisplayName(itf));
                if let (Some(b), Some(n)) = (bsd, name) {
                    if !b.is_empty() {
                        out.push((b, n));
                    }
                }
            }
        }
        out
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn noms_materiels_lisibles() {
        let hw = hardware_ports();
        // Toute interface physique a un nom BSD et un nom non vide.
        assert!(
            hw.iter().all(|(b, n)| !b.is_empty() && !n.is_empty()),
            "{hw:?}"
        );
    }

    #[test]
    fn route_par_defaut_est_une_interface_existante() {
        // Un Mac sans réseau n'a pas de route par défaut : on ne l'exige pas.
        if let Some(name) = default_route_interface() {
            let c = std::ffi::CString::new(name.clone()).unwrap();
            // SAFETY: chaîne C valide.
            assert_ne!(unsafe { libc::if_nametoindex(c.as_ptr()) }, 0, "{name}");
        }
    }
}
