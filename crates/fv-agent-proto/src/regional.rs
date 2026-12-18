//! Langue, fuseau horaire et clavier d'une VM Linux (étape 16e) : valeurs et validation stricte,
//! partagées par l'hôte (création, `fvctl`) et l'agent invité. Aucune valeur n'entre dans un
//! fichier, une ligne de commande ou un `user-data` sans être passée par ici : des listes
//! blanches de caractères, jamais d'échappement.

/// Réglages régionaux d'un invité.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Regional {
    /// Locale POSIX UTF-8, `fr_FR.UTF-8`.
    pub locale: String,
    /// Fuseau horaire IANA, `Europe/Paris`.
    pub timezone: String,
    /// Disposition de clavier XKB, `fr`.
    pub keyboard: String,
    /// Variante XKB (`mac`, `oss`…), vide si aucune.
    pub variant: String,
}

impl Regional {
    pub fn new(
        locale: &str,
        timezone: &str,
        keyboard: &str,
        variant: &str,
    ) -> Result<Self, String> {
        let r = Self {
            locale: normalize_locale(locale)?,
            timezone: validate_timezone(timezone)?.to_string(),
            keyboard: validate_keyboard(keyboard)?.to_string(),
            variant: validate_variant(variant)?.to_string(),
        };
        Ok(r)
    }

    /// Code de langue (`fr` pour `fr_FR.UTF-8`).
    pub fn language(&self) -> &str {
        language_of(&self.locale)
    }
}

/// `fr_FR`, `fr_FR.UTF-8`, `fr_FR.utf8`, `fr-FR` -> `fr_FR.UTF-8`. Refuse tout le reste (jamais
/// d'encodage autre qu'UTF-8, de `@modificateur` ni de caractère hors `[A-Za-z_-]`).
pub fn normalize_locale(s: &str) -> Result<String, String> {
    let bad = || format!("locale invalide : « {s} » (attendu : fr_FR ou fr_FR.UTF-8)");
    let s = s.trim();
    let base = match s.split_once('.') {
        Some((b, enc)) if enc.eq_ignore_ascii_case("utf-8") || enc.eq_ignore_ascii_case("utf8") => {
            b
        }
        Some(_) => return Err(bad()),
        None => s,
    };
    let base = base.replace('-', "_");
    let (lang, country) = match base.split_once('_') {
        Some((l, c)) => (l, Some(c)),
        None => (base.as_str(), None),
    };
    let lang_ok = (2..=3).contains(&lang.len()) && lang.chars().all(|c| c.is_ascii_lowercase());
    let country_ok = country.map_or(true, |c| {
        c.len() == 2 && c.chars().all(|c| c.is_ascii_uppercase())
    });
    if !lang_ok || !country_ok || s.len() > 32 {
        return Err(bad());
    }
    Ok(match country {
        Some(c) => format!("{lang}_{c}.UTF-8"),
        None => format!("{lang}.UTF-8"),
    })
}

/// Code de langue d'une locale déjà normalisée.
pub fn language_of(locale: &str) -> &str {
    locale.split(['_', '.']).next().unwrap_or(locale)
}

/// Fuseau IANA : 1 à 3 éléments `[A-Za-z0-9_+-]`, jamais `..`, jamais de `/` en bordure.
pub fn validate_timezone(s: &str) -> Result<&str, String> {
    let bad = || format!("fuseau horaire invalide : « {s} » (attendu : Europe/Paris, UTC…)");
    if s.is_empty() || s.len() > 64 || s.starts_with('/') || s.ends_with('/') {
        return Err(bad());
    }
    let parts: Vec<&str> = s.split('/').collect();
    if parts.len() > 3
        || parts.iter().any(|p| {
            p.is_empty()
                || *p == "."
                || *p == ".."
                || p.starts_with('-')
                || !p
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-'))
        })
    {
        return Err(bad());
    }
    Ok(s)
}

/// Disposition XKB : lettres minuscules, chiffres et `_` (`fr`, `us`, `latam`, `ch`).
pub fn validate_keyboard(s: &str) -> Result<&str, String> {
    let ok = (2..=16).contains(&s.len())
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if ok {
        Ok(s)
    } else {
        Err(format!(
            "disposition de clavier invalide : « {s} » (attendu : fr, us, de…)"
        ))
    }
}

/// Variante XKB, éventuellement vide.
pub fn validate_variant(s: &str) -> Result<&str, String> {
    let ok = s.len() <= 24
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'));
    if ok {
        Ok(s)
    } else {
        Err(format!("variante de clavier invalide : « {s} »"))
    }
}

/// Disposition XKB (et variante) d'un identifiant de disposition de macOS
/// (`com.apple.keylayout.French`). `None` : inconnue, on déduit du pays de la locale.
pub fn xkb_from_mac_layout(id: &str) -> Option<(&'static str, &'static str)> {
    let name = id.strip_prefix("com.apple.keylayout.").unwrap_or(id);
    Some(match name {
        "French" | "French-PC" | "French-numerical" => ("fr", ""),
        "ABC" | "US" | "USExtended" => ("us", ""),
        "British" | "British-PC" => ("gb", ""),
        "German" | "German-DIN-2137" => ("de", ""),
        "Spanish" | "Spanish-ISO" => ("es", ""),
        "Italian" | "Italian-Pro" => ("it", ""),
        "Swiss" | "SwissFrench" => ("ch", "fr"),
        "SwissGerman" => ("ch", "de"),
        "Belgian" => ("be", ""),
        "Canadian-CSA" | "CanadianFrench-PC" => ("ca", "fr"),
        "Portuguese" => ("pt", ""),
        "Brazilian" | "Brazilian-ABNT2" => ("br", ""),
        "Dutch" => ("nl", ""),
        "Swedish" | "Swedish-Pro" => ("se", ""),
        "Norwegian" => ("no", ""),
        "Danish" => ("dk", ""),
        "Finnish" => ("fi", ""),
        "Irish" => ("ie", ""),
        "Polish" | "PolishPro" => ("pl", ""),
        "Czech" => ("cz", ""),
        _ => return None,
    })
}

/// Disposition par défaut d'un pays (repli quand la disposition de macOS est inconnue).
pub fn xkb_from_country(country: &str) -> &'static str {
    match country {
        "FR" => "fr",
        "GB" => "gb",
        "DE" | "AT" => "de",
        "ES" => "es",
        "IT" => "it",
        "CH" => "ch",
        "BE" => "be",
        "CA" => "ca",
        "PT" => "pt",
        "BR" => "br",
        "NL" => "nl",
        "SE" => "se",
        "NO" => "no",
        "DK" => "dk",
        "FI" => "fi",
        "IE" => "ie",
        "PL" => "pl",
        "CZ" => "cz",
        _ => "us",
    }
}

/// Fuseau IANA d'après la cible du lien `/etc/localtime` de macOS
/// (`/var/db/timezone/zoneinfo/Europe/Paris`).
pub fn timezone_from_localtime_link(target: &str) -> Option<String> {
    let tz = target.split_once("zoneinfo/")?.1;
    validate_timezone(tz).ok().map(str::to_string)
}

/// Réglages par défaut quand rien n'est détectable : anglais américain, UTC, clavier `us`.
pub fn fallback() -> Regional {
    Regional {
        locale: "en_US.UTF-8".into(),
        timezone: "UTC".into(),
        keyboard: "us".into(),
        variant: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locales() {
        for (i, o) in [
            ("fr_FR", "fr_FR.UTF-8"),
            ("fr_FR.UTF-8", "fr_FR.UTF-8"),
            ("fr_FR.utf8", "fr_FR.UTF-8"),
            ("fr-FR", "fr_FR.UTF-8"),
            ("de", "de.UTF-8"),
            ("en_GB", "en_GB.UTF-8"),
        ] {
            assert_eq!(normalize_locale(i).unwrap(), o, "{i}");
        }
        for bad in [
            "",
            "fr_fr",
            "FR_fr",
            "fr_FR.ISO-8859-1",
            "fr_FR@euro",
            "fr_FR;rm -rf /",
            "fr_FR\nx",
            "français",
            "f",
            "fr_FRA",
            "../etc",
            "fr_FR.UTF-8 ",
            "x".repeat(40).as_str(),
        ] {
            // Seul le blanc de bordure est toléré (`trim`) : « fr_FR.UTF-8 » passe, le reste non.
            if bad == "fr_FR.UTF-8 " {
                assert!(normalize_locale(bad).is_ok());
            } else {
                assert!(normalize_locale(bad).is_err(), "{bad:?}");
            }
        }
    }

    #[test]
    fn fuseaux() {
        for ok in [
            "Europe/Paris",
            "UTC",
            "America/Argentina/Buenos_Aires",
            "Etc/GMT+1",
            "Asia/Ho_Chi_Minh",
        ] {
            assert!(validate_timezone(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "../etc/passwd",
            "Europe/../x",
            "Europe//Paris",
            "Europe/Paris/",
            "a/b/c/d",
            "Europe/Paris; reboot",
            "Europe/Pa ris",
            "-x",
            "Europe/é",
            ".",
        ] {
            assert!(validate_timezone(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            timezone_from_localtime_link("/var/db/timezone/zoneinfo/Europe/Paris").as_deref(),
            Some("Europe/Paris")
        );
        assert_eq!(timezone_from_localtime_link("/etc/x"), None);
    }

    #[test]
    fn claviers() {
        assert!(validate_keyboard("fr").is_ok() && validate_keyboard("latam").is_ok());
        for bad in [
            "", "f", "FR", "fr,us", "fr us", "fr\"", "1fr", "fr-x", "../",
        ] {
            assert!(validate_keyboard(bad).is_err(), "{bad:?}");
        }
        assert!(validate_variant("").is_ok() && validate_variant("mac").is_ok());
        assert!(validate_variant("a b").is_err() && validate_variant("é").is_err());
        assert_eq!(
            xkb_from_mac_layout("com.apple.keylayout.French"),
            Some(("fr", ""))
        );
        assert_eq!(
            xkb_from_mac_layout("com.apple.keylayout.ABC"),
            Some(("us", ""))
        );
        assert_eq!(
            xkb_from_mac_layout("com.apple.keylayout.Swiss"),
            Some(("ch", "fr"))
        );
        assert_eq!(xkb_from_mac_layout("com.apple.keylayout.Inconnu"), None);
        assert_eq!(xkb_from_country("FR"), "fr");
        assert_eq!(xkb_from_country("ZZ"), "us");
    }

    #[test]
    fn ensemble() {
        let r = Regional::new("fr_FR", "Europe/Paris", "fr", "").unwrap();
        assert_eq!((r.language(), r.locale.as_str()), ("fr", "fr_FR.UTF-8"));
        assert!(Regional::new("fr_FR", "../x", "fr", "").is_err());
        assert!(Regional::new("fr_FR", "UTC", "fr;", "").is_err());
        assert_eq!(fallback().timezone, "UTC");
    }
}
