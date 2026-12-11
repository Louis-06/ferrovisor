//! GUID UEFI (format mixte : les trois premiers champs en petit-boutiste).

use std::fmt;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Guid(pub [u8; 16]);

impl Guid {
    /// Analyse `aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee`. Panique si le texte est invalide
    /// (réservé aux constantes).
    pub fn new(s: &str) -> Self {
        Self::parse(s).unwrap_or_else(|| panic!("GUID invalide : {s}"))
    }

    pub fn parse(s: &str) -> Option<Self> {
        let hex: String = s.chars().filter(|c| *c != '-').collect();
        if hex.len() != 32 || s.matches('-').count() != 4 {
            return None;
        }
        let b: Vec<u8> = (0..16)
            .map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok())
            .collect::<Option<_>>()?;
        let mut o = [0u8; 16];
        o[0..4].copy_from_slice(&[b[3], b[2], b[1], b[0]]);
        o[4..6].copy_from_slice(&[b[5], b[4]]);
        o[6..8].copy_from_slice(&[b[7], b[6]]);
        o[8..16].copy_from_slice(&b[8..16]);
        Some(Self(o))
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        Some(Self(b.get(..16)?.try_into().ok()?))
    }
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = &self.0;
        write!(
            f,
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            b[3], b[2], b[1], b[0], b[5], b[4], b[7], b[6], b[8], b[9], b[10], b[11], b[12], b[13],
            b[14], b[15]
        )
    }
}

impl fmt::Debug for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Guid({self})")
    }
}

/// `EFI_GLOBAL_VARIABLE` : PK, KEK, SetupMode, SecureBoot, Boot####.
pub fn global_variable() -> Guid {
    Guid::new("8be4df61-93ca-11d2-aa0d-00e098032b8c")
}
/// `EFI_IMAGE_SECURITY_DATABASE_GUID` : db, dbx, dbt.
pub fn image_security_database() -> Guid {
    Guid::new("d719b2cb-3d3a-4596-a3bc-dad00e67656f")
}
/// GUID de la variable `SecureBootEnable`.
pub fn secure_boot_enable() -> Guid {
    Guid::new("f0a30bc7-af08-4556-99c4-001009c93a44")
}
/// `EFI_CERT_X509_GUID`.
pub fn cert_x509() -> Guid {
    Guid::new("a5c059a1-94e4-4aa7-87b5-ab155c2bf072")
}
/// `EFI_CERT_SHA256_GUID`.
pub fn cert_sha256() -> Guid {
    Guid::new("c1c41626-504c-4092-aca9-41f936934328")
}
/// `EFI_CERT_TYPE_PKCS7_GUID` (enveloppe d'une variable authentifiée signée).
pub fn cert_type_pkcs7() -> Guid {
    Guid::new("4aafd29d-68df-49ee-8aa9-347d375665a7")
}
/// Propriétaire des signatures Microsoft.
pub fn owner_microsoft() -> Guid {
    Guid::new("77fa9abd-0359-4d32-bd60-28f4e78f784b")
}
/// Propriétaire des signatures Ferrovisor (PK, KEK, pilotes).
pub fn owner_ferrovisor() -> Guid {
    Guid::new("e6a3c1d2-5b7f-4a38-9c14-f3e0d8b7a1c5")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aller_retour_et_ordre_des_octets() {
        let g = Guid::new("8be4df61-93ca-11d2-aa0d-00e098032b8c");
        assert_eq!(g.0[..4], [0x61, 0xdf, 0xe4, 0x8b]);
        assert_eq!(g.to_string(), "8be4df61-93ca-11d2-aa0d-00e098032b8c");
        assert!(Guid::parse("abc").is_none());
    }
}
