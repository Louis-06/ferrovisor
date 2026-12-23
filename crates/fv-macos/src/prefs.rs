//! Préférences utilisateur du Mac (CoreFoundation), en lecture seule : remplace
//! `defaults read <domaine> <clé>`.

/// Valeur textuelle d'une préférence : `domain` = `None` pour le domaine global (`defaults -g`,
/// `NSGlobalDomain`), sinon l'identifiant d'une application (`com.apple.HIToolbox`). `None` si la
/// clé est absente ou n'est pas une chaîne.
pub fn string(domain: Option<&str>, key: &str) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        use crate::cf;
        let k = cf::cfstring(key)?;
        let dom = match domain {
            Some(d) => Some(cf::cfstring(d)?),
            None => None,
        };
        // SAFETY: `k` et `dom` sont des CFString valides ; la valeur renvoyée (« Copy ») est
        // possédée par `v`, qui la libère. `kCFPreferencesAnyApplication` est une constante CF.
        unsafe {
            let app = dom
                .as_ref()
                .map_or(cf::kCFPreferencesAnyApplication, |d| d.0);
            let v = cf::Owned(cf::CFPreferencesCopyAppValue(k.0, app));
            if v.0.is_null() || cf::CFGetTypeID(v.0) != cf::CFStringGetTypeID() {
                return None;
            }
            cf::to_string(v.0).filter(|s| !s.is_empty())
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (domain, key);
        None
    }
}

/// Liste de chaînes d'une préférence (`AppleLanguages`). Cherchée dans le domaine de l'application
/// puis dans le domaine global ; `None` si la clé est absente ou n'est pas une liste.
pub fn strings(domain: &str, key: &str) -> Option<Vec<String>> {
    #[cfg(target_os = "macos")]
    {
        use crate::cf;
        let k = cf::cfstring(key)?;
        let d = cf::cfstring(domain)?;
        // SAFETY: `k` et `d` sont des CFString valides ; la valeur « Copy » est libérée par `v`, et
        // ses éléments, empruntés, ne sont lus que tant que `v` vit.
        unsafe {
            let v = cf::Owned(cf::CFPreferencesCopyAppValue(k.0, d.0));
            if v.0.is_null() || cf::CFGetTypeID(v.0) != cf::CFArrayGetTypeID() {
                return None;
            }
            let list = (0..cf::CFArrayGetCount(v.0))
                .filter_map(|i| {
                    let e = cf::CFArrayGetValueAtIndex(v.0, i);
                    if e.is_null() || cf::CFGetTypeID(e) != cf::CFStringGetTypeID() {
                        return None;
                    }
                    cf::to_string(e)
                })
                .collect();
            Some(list)
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (domain, key);
        None
    }
}
