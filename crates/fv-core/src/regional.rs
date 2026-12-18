//! Langue, fuseau horaire et clavier du Mac (étape 16e), repris à la création d'une VM Linux.
//!
//! Détection : fuseau d'après le lien `/etc/localtime` (Rust seul), langue et disposition de clavier
//! d'après les préférences système lues par `defaults` (livré avec macOS : seul accès non
//! graphique aux préférences sans lier CoreFoundation). Tout ce qui est lu passe par la validation
//! stricte de [`fv_agent_proto::regional`] ; une valeur absente ou douteuse retombe sur un défaut
//! sûr, jamais sur une erreur : sans préférences lisibles, la création n'échoue pas.

use fv_agent_proto::regional::{self, Regional};

fn defaults(domain: &str, key: &str) -> Option<String> {
    let out = std::process::Command::new("/usr/bin/defaults")
        .args(["read", domain, key])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// `fr_FR@rg=frzzzz` (région de formatage) -> `fr_FR`.
fn locale_from_apple(s: &str) -> Option<String> {
    let base = s.split('@').next()?.trim();
    regional::normalize_locale(base).ok()
}

/// Réglages du Mac : locale (`AppleLocale`), fuseau (`/etc/localtime`), clavier (disposition active
/// ou, à défaut, celle du pays de la locale).
pub fn detect_host() -> Regional {
    let fb = regional::fallback();
    let locale = defaults("-g", "AppleLocale")
        .as_deref()
        .and_then(locale_from_apple)
        .or_else(|| {
            std::env::var("LANG")
                .ok()
                .and_then(|l| regional::normalize_locale(&l).ok())
        })
        .unwrap_or(fb.locale);
    let timezone = std::fs::read_link("/etc/localtime")
        .ok()
        .and_then(|p| regional::timezone_from_localtime_link(&p.to_string_lossy()))
        .unwrap_or(fb.timezone);
    let (keyboard, variant) = defaults(
        "com.apple.HIToolbox",
        "AppleCurrentKeyboardLayoutInputSourceID",
    )
    .and_then(|id| regional::xkb_from_mac_layout(&id))
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .unwrap_or_else(|| {
        let country = locale
            .split(['_', '.'])
            .nth(1)
            .filter(|c| c.len() == 2)
            .unwrap_or("US");
        (
            regional::xkb_from_country(country).to_string(),
            String::new(),
        )
    });
    Regional {
        locale,
        timezone,
        keyboard,
        variant,
    }
}

/// Réglages choisis explicitement, chaque valeur absente étant prise sur le Mac. Les valeurs
/// données sont validées strictement.
pub fn choose(
    locale: Option<&str>,
    timezone: Option<&str>,
    keyboard: Option<&str>,
) -> Result<Regional, String> {
    let host = detect_host();
    Regional::new(
        locale.unwrap_or(&host.locale),
        timezone.unwrap_or(&host.timezone),
        keyboard.unwrap_or(&host.keyboard),
        // La variante du Mac ne suit pas une disposition choisie à la main.
        if keyboard.is_some() {
            ""
        } else {
            &host.variant
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_de_macos() {
        assert_eq!(locale_from_apple("fr_FR").as_deref(), Some("fr_FR.UTF-8"));
        assert_eq!(
            locale_from_apple("fr_FR@rg=frzzzz").as_deref(),
            Some("fr_FR.UTF-8")
        );
        assert_eq!(
            locale_from_apple("en_US@calendar=gregorian").as_deref(),
            Some("en_US.UTF-8")
        );
        assert_eq!(locale_from_apple("zh-Hans_CN"), None);
        assert_eq!(locale_from_apple(""), None);
    }

    #[test]
    fn detection_toujours_valide() {
        let r = detect_host();
        assert!(
            Regional::new(&r.locale, &r.timezone, &r.keyboard, &r.variant).is_ok(),
            "{r:?}"
        );
    }

    #[test]
    fn choix_valides_strictement() {
        let r = choose(Some("de_DE"), Some("Europe/Berlin"), Some("de")).unwrap();
        assert_eq!(
            (r.locale.as_str(), r.keyboard.as_str(), r.variant.as_str()),
            ("de_DE.UTF-8", "de", "")
        );
        assert!(choose(Some("de_DE; x"), None, None).is_err());
        assert!(choose(None, Some("../etc"), None).is_err());
        assert!(choose(None, None, Some("de us")).is_err());
    }
}
