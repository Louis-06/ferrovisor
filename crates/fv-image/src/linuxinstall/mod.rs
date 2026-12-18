//! Installation automatique de Linux depuis une ISO (étape 16f) : reconnaissance de l'ISO
//! ([`detect`]), fichiers de réponses ([`answers`]) et média d'amorçage généré ([`media`]).
//!
//! Tout est produit en Rust, sans modifier l'ISO de l'utilisateur : voir `docs/phase-16f.md`.

pub mod answers;
pub mod detect;
pub mod media;

use crate::ImageError;

/// Installateur automatisable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Installer {
    /// Debian (`debian-installer`, preseed).
    Debian,
    /// Kali (`debian-installer`, preseed).
    Kali,
    /// Ubuntu Server (Subiquity, autoinstall).
    Ubuntu,
    /// Fedora (Anaconda, kickstart).
    Fedora,
}

impl Installer {
    pub fn key(self) -> &'static str {
        match self {
            Self::Debian => "debian",
            Self::Kali => "kali",
            Self::Ubuntu => "ubuntu",
            Self::Fedora => "fedora",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "debian" => Self::Debian,
            "kali" => Self::Kali,
            "ubuntu" => Self::Ubuntu,
            "fedora" => Self::Fedora,
            _ => return None,
        })
    }

    /// Nom lisible.
    pub fn label(self) -> &'static str {
        match self {
            Self::Debian => "Debian (debian-installer, preseed)",
            Self::Kali => "Kali Linux (debian-installer, preseed)",
            Self::Ubuntu => "Ubuntu Server (Subiquity, autoinstall)",
            Self::Fedora => "Fedora (Anaconda, kickstart)",
        }
    }

    /// Format des réponses.
    pub fn answer_format(self) -> &'static str {
        match self {
            Self::Debian | Self::Kali => "preseed",
            Self::Ubuntu => "autoinstall",
            Self::Fedora => "kickstart",
        }
    }

    /// Étiquette du média de réponses : `cidata` (cloud-init NoCloud, lu par Subiquity),
    /// `OEMDRV` (volume que lit Anaconda), sinon une étiquette à nous.
    pub fn media_label(self) -> &'static str {
        match self {
            Self::Ubuntu => "cidata",
            Self::Fedora => "OEMDRV",
            Self::Debian | Self::Kali => "FVINSTALL",
        }
    }
}

/// Architecture de l'ISO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    Aarch64,
    X86_64,
    Unknown,
}

pub(crate) fn invalid(msg: impl Into<String>) -> ImageError {
    ImageError::Invalid(msg.into())
}

/// Texte sûr pour un fichier de réponses ou une ligne de commande : alphanumériques et
/// `. _ - + / , @` seulement (jamais de guillemet, d'espace, de `$`, `\`, `;`, `&`, `|`, `<`,
/// `>`, backtick, `#` ni de contrôle). Les valeurs de l'utilisateur passent d'abord par leurs
/// validateurs stricts ; ceci est une seconde barrière : on refuse, on n'échappe jamais.
pub(crate) fn safe_token(what: &str, s: &str) -> Result<(), ImageError> {
    let ok = !s.is_empty()
        && s.len() <= 128
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '/' | ',' | '@')
        });
    if ok {
        Ok(())
    } else {
        Err(invalid(format!(
            "{what} invalide pour l'installateur : {s:?}"
        )))
    }
}

/// Hachage SHA-512 crypt strict : `$6$` + sel (1 à 16 caractères) + `$` + 86 caractères.
pub fn validate_hash(h: &str) -> Result<(), ImageError> {
    let b64 = |s: &str| {
        s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '/')
    };
    let ok = h.strip_prefix("$6$").is_some_and(|rest| {
        rest.split_once('$').is_some_and(|(salt, enc)| {
            (1..=16).contains(&salt.len()) && b64(salt) && enc.len() == 86 && b64(enc)
        })
    });
    if ok {
        Ok(())
    } else {
        Err(invalid(
            "hachage de mot de passe invalide (SHA-512 crypt attendu)",
        ))
    }
}

/// Nom d'hôte DNS : `[a-z0-9-]`, 1 à 63 caractères, pas de tiret aux bords.
pub fn validate_hostname(h: &str) -> Result<(), ImageError> {
    let ok = (1..=63).contains(&h.len())
        && !h.starts_with('-')
        && !h.ends_with('-')
        && h.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ok {
        Ok(())
    } else {
        Err(invalid(format!("nom d'hôte invalide : {h:?}")))
    }
}
