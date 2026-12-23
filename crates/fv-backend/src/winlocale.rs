//! Langue, formats et clavier de l'installation automatique de Windows : langue d'affichage de l'ISO
//! (étiquette de volume), formats et clavier du Mac.

use std::path::Path;

use fv_agent_proto::regional::Regional;

/// Langues d'affichage de Windows 11 proposées ici, une par variante régionale. La première de
/// chaque langue sert de repli.
const UI: &[&str] = &[
    "en-US", "en-GB", "fr-FR", "fr-CA", "de-DE", "es-ES", "es-MX", "it-IT", "pt-PT", "pt-BR",
    "nl-NL", "sv-SE", "nb-NO", "da-DK", "fi-FI", "pl-PL", "cs-CZ",
];

/// Formats régionaux admis en plus des langues d'affichage.
const FORMATS: &[&str] = &[
    "fr-BE", "fr-CH", "fr-LU", "de-AT", "de-CH", "en-AU", "en-CA", "en-IE", "en-NZ", "it-CH",
    "nl-BE",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WinLocale {
    /// Langue d'affichage : doit exister dans l'ISO, sinon l'installateur pose la question.
    pub ui: &'static str,
    /// Formats de dates et de nombres.
    pub user: &'static str,
    /// Clavier, `langue:disposition`.
    pub input: &'static str,
}

fn known(tag: &str, lists: &[&[&'static str]]) -> Option<&'static str> {
    lists
        .iter()
        .flat_map(|l| l.iter())
        .copied()
        .find(|t| t.eq_ignore_ascii_case(tag))
}

/// `CCCOMA_A64FRE_FR-FR_DV9` -> `fr-FR`.
fn ui_from_label(label: &str) -> Option<&'static str> {
    label.split('_').find_map(|p| known(p, &[UI]))
}

fn input(keyboard: &str, variant: &str) -> &'static str {
    match (keyboard, variant) {
        ("fr", _) => "040c:0000040c",
        ("gb", _) => "0809:00000809",
        ("de", _) => "0407:00000407",
        ("es", _) => "0c0a:0000040a",
        ("it", _) => "0410:00000410",
        ("ch", "de") => "0807:00000807",
        ("ch", _) => "100c:0000100c",
        ("be", _) => "080c:0000080c",
        ("ca", _) => "0c0c:00001009",
        ("pt", _) => "0816:00000816",
        ("br", _) => "0416:00000416",
        ("nl", _) => "0413:00020409",
        ("se", _) => "041d:0000041d",
        ("no", _) => "0414:00000414",
        ("dk", _) => "0406:00000406",
        ("fi", _) => "040b:0000040b",
        ("ie", _) => "1809:00001809",
        ("pl", _) => "0415:00000415",
        ("cz", _) => "0405:00000405",
        _ => "0409:00000409",
    }
}

impl WinLocale {
    pub(crate) fn new(iso_label: Option<&str>, mac: &Regional) -> Self {
        // `fr_FR.UTF-8` -> `fr-FR`
        let tag = mac.locale.split('.').next().unwrap_or("").replace('_', "-");
        let lang = match mac.language() {
            "no" | "nn" => "nb",
            l => l,
        };
        let ui = iso_label
            .and_then(ui_from_label)
            .or_else(|| known(&tag, &[UI]))
            .or_else(|| {
                UI.iter()
                    .copied()
                    .find(|t| t.split('-').next() == Some(lang))
            })
            .unwrap_or("en-US");
        Self {
            ui,
            user: known(&tag, &[UI, FORMATS]).unwrap_or(ui),
            input: input(&mac.keyboard, &mac.variant),
        }
    }

    pub(crate) fn detect(iso: Option<&Path>) -> Self {
        let label = iso
            .and_then(|p| fv_image::isoread::IsoReader::open(p).ok())
            .map(|r| r.label().to_string());
        Self::new(label.as_deref(), &crate::regional::detect_host())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loc(label: Option<&str>, locale: &str, kb: &str, var: &str) -> WinLocale {
        WinLocale::new(
            label,
            &Regional::new(locale, "Europe/Paris", kb, var).unwrap(),
        )
    }

    #[test]
    fn francais_inchange() {
        let fr = WinLocale {
            ui: "fr-FR",
            user: "fr-FR",
            input: "040c:0000040c",
        };
        assert_eq!(loc(None, "fr_FR", "fr", ""), fr);
        assert_eq!(loc(Some("CCCOMA_A64FRE_FR-FR_DV9"), "fr_FR", "fr", ""), fr);
    }

    #[test]
    fn la_langue_de_l_iso_l_emporte_les_formats_suivent_le_mac() {
        let l = loc(Some("CCCOMA_A64FRE_EN-US_DV9"), "fr_CH", "ch", "fr");
        assert_eq!((l.ui, l.user, l.input), ("en-US", "fr-CH", "100c:0000100c"));
        let l = loc(Some("AUTRE"), "en_GB", "gb", "");
        assert_eq!((l.ui, l.user, l.input), ("en-GB", "en-GB", "0809:00000809"));
    }

    #[test]
    fn repli_pour_une_combinaison_inconnue() {
        let l = loc(None, "en_FR", "us", "");
        assert_eq!((l.ui, l.user, l.input), ("en-US", "en-US", "0409:00000409"));
        assert_eq!(loc(None, "ja_JP", "us", "").ui, "en-US");
    }
}
