//! `EFI_SIGNATURE_LIST` : conteneur des certificats et empreintes de PK/KEK/db/dbx.

use sha2::{Digest, Sha256};

use crate::guid::{cert_x509, Guid};
use crate::SbError;

/// Une entrée de liste de signatures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigEntry {
    pub kind: Guid,
    pub owner: Guid,
    /// Certificat DER (X.509) ou empreinte (SHA-256…) selon `kind`.
    pub data: Vec<u8>,
}

impl SigEntry {
    pub fn is_x509(&self) -> bool {
        self.kind == cert_x509()
    }

    /// SHA-256 du contenu : empreinte du certificat DER, identique à celle de `openssl x509`.
    pub fn sha256_hex(&self) -> String {
        hex(&Sha256::digest(&self.data))
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Liste X.509 à une seule entrée (une liste par certificat : les tailles diffèrent).
pub fn x509_list(owner: Guid, der: &[u8]) -> Vec<u8> {
    let sig_size = 16 + der.len();
    let list_size = 28 + sig_size;
    let mut v = Vec::with_capacity(list_size);
    v.extend_from_slice(&cert_x509().0);
    v.extend_from_slice(&(list_size as u32).to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes()); // SignatureHeaderSize
    v.extend_from_slice(&(sig_size as u32).to_le_bytes());
    v.extend_from_slice(&owner.0);
    v.extend_from_slice(der);
    v
}

/// Concatène des certificats en une variable (`PK`, `KEK`, `db`…).
pub fn x509_lists(entries: &[(Guid, &[u8])]) -> Vec<u8> {
    entries.iter().flat_map(|(o, d)| x509_list(*o, d)).collect()
}

/// Décode une suite de listes de signatures.
pub fn parse(mut b: &[u8]) -> Result<Vec<SigEntry>, SbError> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let bad = || SbError::Format("liste de signatures tronquée ou incohérente".into());
        if b.len() < 28 {
            return Err(bad());
        }
        let kind = Guid::from_bytes(b).ok_or_else(bad)?;
        let rd = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().expect("4 octets")) as usize;
        let (list_size, header_size, sig_size) = (rd(16), rd(20), rd(24));
        if list_size < 28 + header_size || list_size > b.len() || sig_size < 16 {
            return Err(bad());
        }
        let body = &b[28 + header_size..list_size];
        if body.len() % sig_size != 0 {
            return Err(bad());
        }
        for s in body.chunks(sig_size) {
            out.push(SigEntry {
                kind,
                owner: Guid::from_bytes(s).ok_or_else(bad)?,
                data: s[16..].to_vec(),
            });
        }
        b = &b[list_size..];
    }
    Ok(out)
}

/// Retire l'en-tête d'une variable authentifiée signée (`EFI_VARIABLE_AUTHENTICATION_2`) et
/// renvoie la charge utile (les listes de signatures). C'est le format des fichiers
/// `DBXUpdate.bin` : horodatage (16 octets) + `WIN_CERTIFICATE_UEFI_GUID` (PKCS#7) + données.
pub fn strip_auth2(b: &[u8]) -> Result<&[u8], SbError> {
    let bad = |m: &str| SbError::Format(format!("variable authentifiée invalide : {m}"));
    if b.len() < 16 + 24 {
        return Err(bad("trop courte"));
    }
    let len = u32::from_le_bytes(b[16..20].try_into().expect("4 octets")) as usize;
    let cert_type = u16::from_le_bytes([b[22], b[23]]);
    if cert_type != 0x0EF1 || Guid::from_bytes(&b[24..]) != Some(crate::guid::cert_type_pkcs7()) {
        return Err(bad("type de certificat inattendu"));
    }
    let end = 16 + len;
    if len < 24 || end > b.len() {
        return Err(bad("longueur incohérente"));
    }
    Ok(&b[end..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guid::owner_microsoft;

    #[test]
    fn construction_et_relecture() {
        let a = vec![1u8; 700];
        let b = vec![2u8; 31];
        let blob = x509_lists(&[
            (owner_microsoft(), &a),
            (crate::guid::owner_ferrovisor(), &b),
        ]);
        let e = parse(&blob).unwrap();
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].data, a);
        assert_eq!(e[1].owner, crate::guid::owner_ferrovisor());
        assert!(e[1].is_x509());
        assert!(parse(&blob[..blob.len() - 1]).is_err());
    }

    #[test]
    fn auth2_en_tete() {
        let mut v = vec![0u8; 16];
        v.extend_from_slice(&(24u32 + 4).to_le_bytes());
        v.extend_from_slice(&0x0200u16.to_le_bytes());
        v.extend_from_slice(&0x0EF1u16.to_le_bytes());
        v.extend_from_slice(&crate::guid::cert_type_pkcs7().0);
        v.extend_from_slice(&[9, 9, 9, 9]); // « PKCS#7 »
        v.extend_from_slice(b"PAYLOAD");
        assert_eq!(strip_auth2(&v).unwrap(), b"PAYLOAD");
        assert!(strip_auth2(&v[..30]).is_err());
    }
}
