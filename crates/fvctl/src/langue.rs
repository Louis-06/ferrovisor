//! Langue d'affichage de `fvctl` : français (référence du code) ou anglais, par le dictionnaire de
//! `fv-i18n`. `FV_LANG=fr|en` l'impose ; sinon c'est la langue que l'app prendrait sur ce Mac.
//!
//! La sortie `--json` n'est jamais traduite (voir `main`).

/// Identifiant de l'app : un réglage de langue propre à Ferrovisor vaut aussi pour `fvctl`.
const APP_ID: &str = "io.github.ferrovisor.app";

/// L'affichage doit-il être en anglais ?
pub fn english_wanted() -> bool {
    let posix = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|v| !v.is_empty()));
    english_from(
        std::env::var("FV_LANG").ok().as_deref(),
        &fv_macos::prefs::strings(APP_ID, "AppleLanguages").unwrap_or_default(),
        posix.as_deref(),
    )
}

/// Comme l'app : la première langue préférée qui est le français ou l'anglais, sinon l'anglais.
/// Préférences illisibles : la locale du terminal.
fn english_from(forced: Option<&str>, preferred: &[String], posix: Option<&str>) -> bool {
    match forced {
        Some("fr") => return false,
        Some("en") => return true,
        _ => {}
    }
    if preferred.is_empty() {
        return !posix.is_some_and(|l| l.starts_with("fr"));
    }
    preferred
        .iter()
        .find_map(|l| match l.split(['-', '_']).next() {
            Some("fr") => Some(false),
            Some("en") => Some(true),
            _ => None,
        })
        .unwrap_or(true)
}

/// Texte affiché, traduit si besoin : mêmes arguments que `format!`.
macro_rules! t {
    ($($a:tt)*) => {
        fv_i18n::tr(format!($($a)*))
    };
}

/// `println!` traduit.
macro_rules! dire {
    ($($a:tt)*) => {
        println!("{}", t!($($a)*))
    };
}

/// `eprintln!` traduit.
macro_rules! alerter {
    ($($a:tt)*) => {
        eprintln!("{}", t!($($a)*))
    };
}

#[cfg(test)]
mod tests {
    use super::english_from;

    #[test]
    fn choix_de_la_langue() {
        let l = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(!english_from(None, &l(&["fr-FR", "en-US"]), None));
        assert!(!english_from(None, &l(&["de-DE", "fr-FR"]), None));
        assert!(english_from(
            None,
            &l(&["en-GB", "fr-FR"]),
            Some("fr_FR.UTF-8")
        ));
        assert!(english_from(None, &l(&["ja-JP"]), Some("fr_FR.UTF-8")));
        assert!(!english_from(None, &[], Some("fr_FR.UTF-8")));
        assert!(english_from(None, &[], None));
        assert!(!english_from(Some("fr"), &l(&["en-US"]), None));
        assert!(english_from(Some("en"), &l(&["fr-FR"]), None));
        assert!(!english_from(Some("de"), &l(&["fr-FR"]), None));
    }
}
