//! Mise à jour de l'agent depuis l'hôte : reconstitution et vérification du nouvel exécutable.

use sha2::Digest;

use crate::hex;

/// Taille maximale acceptée pour un nouvel exécutable.
pub const MAX_UPDATE_BYTES: u64 = 64 * 1024 * 1024;

/// Reconstitution du nouvel exécutable : morceaux consécutifs, empreinte calculée au fil de
/// l'eau (vérifiée de nouveau sur le fichier écrit avant tout remplacement).
pub struct UpdateAssembly {
    len: u64,
    hasher: sha2::Sha256,
}

impl Default for UpdateAssembly {
    fn default() -> Self {
        Self::new()
    }
}

impl UpdateAssembly {
    pub fn new() -> Self {
        Self {
            len: 0,
            hasher: sha2::Sha256::new(),
        }
    }

    /// Octets reçus jusqu'ici.
    pub fn received(&self) -> u64 {
        self.len
    }

    /// Accepte le morceau `data` à `offset`. L'offset 0 repart de zéro ; tout autre offset doit
    /// suivre exactement le précédent (sinon un morceau a été perdu : échec). Renvoie `true` si
    /// le fichier doit être recréé (offset 0).
    pub fn push(&mut self, offset: u64, data: &[u8]) -> Result<bool, String> {
        let restart = offset == 0;
        if restart {
            *self = Self::new();
        } else if offset != self.len {
            return Err(format!(
                "morceau hors séquence (offset {offset}, attendu {}) : mise à jour abandonnée",
                self.len
            ));
        }
        if self.len + data.len() as u64 > MAX_UPDATE_BYTES {
            return Err("exécutable trop gros".into());
        }
        self.hasher.update(data);
        self.len += data.len() as u64;
        Ok(restart)
    }

    /// Termine : la taille et l'empreinte (hexadécimal) annoncées par l'hôte doivent
    /// correspondre à ce qui a été reçu. Renvoie l'empreinte en minuscules.
    pub fn finish(self, sha256: &str, size: u64) -> Result<String, String> {
        if self.len == 0 {
            return Err("aucun morceau reçu".into());
        }
        if self.len != size {
            return Err(format!("{} octets reçus, {size} annoncés", self.len));
        }
        let got = hex(&self.hasher.finalize());
        if got.eq_ignore_ascii_case(sha256) {
            Ok(got)
        } else {
            Err(format!("empreinte reçue {got}, annoncée {sha256}"))
        }
    }
}

/// Vérifie l'en-tête d'un exécutable ELF 64 bits little-endian pour AArch64 (`\x7fELF`, classe 2,
/// données 1, machine 183) : un fichier tronqué ou d'une autre architecture ne doit jamais
/// remplacer l'agent.
pub fn check_arm64_elf(head: &[u8]) -> Result<(), String> {
    if head.len() < 20 || &head[..4] != b"\x7fELF" {
        return Err("pas un exécutable Linux (en-tête ELF absent)".into());
    }
    if head[4] != 2 || head[5] != 1 {
        return Err("ELF qui n'est pas 64 bits little-endian".into());
    }
    let machine = u16::from_le_bytes([head[18], head[19]]);
    if machine != 183 {
        return Err(format!(
            "architecture ELF {machine} au lieu d'AArch64 (183)"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(data: &[u8]) -> String {
        hex(&sha2::Sha256::digest(data))
    }

    #[test]
    fn morceaux_consecutifs_puis_verification() {
        let mut a = UpdateAssembly::new();
        assert!(a.push(0, b"hello ").unwrap());
        assert!(!a.push(6, b"world").unwrap());
        assert_eq!(a.received(), 11);
        assert_eq!(
            a.finish(&sha(b"hello world").to_uppercase(), 11).unwrap(),
            sha(b"hello world")
        );
    }

    #[test]
    fn offset_hors_sequence_taille_et_empreinte_fausses() {
        let mut a = UpdateAssembly::new();
        a.push(0, b"abc").unwrap();
        assert!(a.push(5, b"d").unwrap_err().contains("hors séquence"));
        let mut a = UpdateAssembly::new();
        a.push(0, b"abc").unwrap();
        assert!(a.finish(&sha(b"abc"), 4).unwrap_err().contains("annoncés"));
        let mut a = UpdateAssembly::new();
        a.push(0, b"abc").unwrap();
        assert!(a.finish(&sha(b"abd"), 3).unwrap_err().contains("empreinte"));
        assert!(UpdateAssembly::new().finish("00", 0).is_err());
    }

    #[test]
    fn l_offset_zero_repart_de_zero() {
        let mut a = UpdateAssembly::new();
        a.push(0, b"xxxx").unwrap();
        a.push(0, b"ab").unwrap();
        assert_eq!(a.received(), 2);
    }

    #[test]
    fn en_tete_elf() {
        let mut ok = vec![0u8; 64];
        ok[..4].copy_from_slice(b"\x7fELF");
        ok[4] = 2;
        ok[5] = 1;
        ok[18] = 183;
        assert!(check_arm64_elf(&ok).is_ok());
        let mut x86 = ok.clone();
        x86[18] = 62;
        assert!(check_arm64_elf(&x86).unwrap_err().contains("62"));
        let mut b32 = ok.clone();
        b32[4] = 1;
        assert!(check_arm64_elf(&b32).is_err());
        assert!(check_arm64_elf(b"MZ\x90").is_err());
        assert!(check_arm64_elf(&[]).is_err());
    }
}
