//! Primitives cryptographiques de SMB 3 (RustCrypto, compilées depuis les sources).
//!
//! - NTLMv2 : empreinte NT (MD4), HMAC-MD5.
//! - Dérivation des clés de 3.x (SP800-108, compteur, HMAC-SHA256).
//! - Signature des messages : AES-128-CMAC, ou AES-128-GMAC si négocié.
//! - Intégrité de pré-authentification de 3.1.1 (SHA-512).
//!
//! Toutes les comparaisons de secrets (signatures, preuves NTLM) se font en temps constant.

use aes::Aes128;
use aes_gcm::aead::{AeadInPlace, KeyInit as AeadKeyInit};
use aes_gcm::Aes128Gcm;
use cmac::Cmac;
use hmac::{Hmac, Mac};
use md4::Md4;
use md5::Md5;
use sha2::{Digest, Sha256, Sha512};
use subtle::ConstantTimeEq;

/// Égalité en temps constant (longueurs différentes : faux).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

/// HMAC-MD5.
pub fn hmac_md5(key: &[u8], parts: &[&[u8]]) -> [u8; 16] {
    // `new_from_slice` accepte toute longueur de clé pour HMAC.
    let mut m = <Hmac<Md5> as Mac>::new_from_slice(key).expect("clé HMAC de toute longueur");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

/// HMAC-SHA256.
pub fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("clé HMAC de toute longueur");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

/// Empreinte NT d'un mot de passe : MD4 de son UTF-16LE.
pub fn nt_hash(password: &str) -> [u8; 16] {
    let mut utf16 = crate::wire::string_to_utf16le(password);
    let h: [u8; 16] = Md4::digest(&utf16).into();
    utf16.iter_mut().for_each(|b| *b = 0);
    h
}

/// MD5.
pub fn md5(data: &[u8]) -> [u8; 16] {
    Md5::digest(data).into()
}

/// Dérivation de clé SP800-108 (compteur, HMAC-SHA256), une seule itération (L = 128 bits).
///
/// `label` et `context` sont donnés avec leur NUL final éventuel, comme dans MS-SMB2 ; le séparateur
/// `0x00` est ajouté ici.
pub fn kdf(key: &[u8], label: &[u8], context: &[u8]) -> [u8; 16] {
    let h = hmac_sha256(
        key,
        &[
            &1u32.to_be_bytes(),
            label,
            &[0],
            context,
            &128u32.to_be_bytes(),
        ],
    );
    let mut out = [0u8; 16];
    out.copy_from_slice(&h[..16]);
    out
}

/// Clé de signature d'une session SMB 3.x.
pub fn signing_key(dialect: u16, session_key: &[u8; 16], preauth_hash: &[u8; 64]) -> [u8; 16] {
    if dialect >= 0x0311 {
        kdf(session_key, b"SMBSigningKey\0", preauth_hash)
    } else {
        kdf(session_key, b"SMB2AESCMAC\0", b"SmbSign\0")
    }
}

/// Algorithme de signature négocié.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignAlg {
    AesCmac,
    AesGmac,
}

/// Signature d'un message (champ `Signature` déjà mis à zéro dans `msg`).
///
/// GMAC : nonce de 12 octets = `MessageId` (8) puis 4 octets dont le bit 0 vaut 1 pour une réponse
/// du serveur et le bit 1 pour une annulation (MS-SMB2 3.1.4.1).
pub fn sign(
    alg: SignAlg,
    key: &[u8; 16],
    msg: &[u8],
    message_id: u64,
    is_response: bool,
    is_cancel: bool,
) -> [u8; 16] {
    match alg {
        SignAlg::AesCmac => {
            let mut m = <Cmac<Aes128> as Mac>::new_from_slice(key).expect("clé AES-128");
            m.update(msg);
            m.finalize().into_bytes().into()
        }
        SignAlg::AesGmac => {
            let mut nonce = [0u8; 12];
            nonce[..8].copy_from_slice(&message_id.to_le_bytes());
            let mut flags = 0u32;
            if is_response {
                flags |= 1;
            }
            if is_cancel {
                flags |= 2;
            }
            nonce[8..].copy_from_slice(&flags.to_le_bytes());
            let c = <Aes128Gcm as AeadKeyInit>::new(key.into());
            let mut empty: [u8; 0] = [];
            match c.encrypt_in_place_detached((&nonce).into(), msg, &mut empty) {
                Ok(tag) => tag.into(),
                Err(_) => [0u8; 16],
            }
        }
    }
}

/// Signature d'un message SMB2 complet : le champ `Signature` (octets 48..64) est traité comme nul.
pub fn sign_message(
    alg: SignAlg,
    key: &[u8; 16],
    msg: &[u8],
    message_id: u64,
    is_response: bool,
    is_cancel: bool,
) -> [u8; 16] {
    if msg.len() < 64 {
        return [0; 16];
    }
    match alg {
        SignAlg::AesCmac => {
            let mut m = <Cmac<Aes128> as Mac>::new_from_slice(key).expect("clé AES-128");
            m.update(&msg[..48]);
            m.update(&[0u8; 16]);
            m.update(&msg[64..]);
            m.finalize().into_bytes().into()
        }
        SignAlg::AesGmac => {
            let mut v = msg.to_vec();
            v[48..64].fill(0);
            sign(alg, key, &v, message_id, is_response, is_cancel)
        }
    }
}

/// Pré-authentification 3.1.1 : `H = SHA-512(H || message)`.
pub fn preauth_update(h: &[u8; 64], msg: &[u8]) -> [u8; 64] {
    let mut s = Sha512::new();
    s.update(h);
    s.update(msg);
    s.finalize().into()
}

/// RC4 (déchiffrement de la clé de session échangée par NTLM, `NEGOTIATE_KEY_EXCH`).
pub fn rc4_apply(key: &[u8; 16], data: &mut [u8]) {
    use rc4::{consts::U16, KeyInit, StreamCipher};
    let mut c = rc4::Rc4::<U16>::new(key.into());
    c.apply_keystream(data);
}

/// `n` octets aléatoires du système.
pub fn random_bytes(buf: &mut [u8]) {
    for chunk in buf.chunks_mut(256) {
        // SAFETY: `chunk` est un tampon valide de moins de 256 octets (limite de getentropy).
        let r = unsafe { libc::getentropy(chunk.as_mut_ptr().cast(), chunk.len()) };
        if r != 0 {
            // Ne devrait jamais arriver ; repli sur /dev/urandom.
            use std::io::Read;
            if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
                let _ = f.read_exact(chunk);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len() / 2)
            .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn nt_hash_connu() {
        // MS-NLMP 4.2.1 : mot de passe « Password ».
        assert_eq!(
            nt_hash("Password").to_vec(),
            unhex("a4f49c406510bdcab6824ee7c30fd852")
        );
    }

    #[test]
    fn ntlmv2_vecteur_ms_nlmp() {
        // MS-NLMP 4.2.4 : User « User », domaine « Domain », mot de passe « Password ».
        let nt = nt_hash("Password");
        let key = hmac_md5(&nt, &[&crate::wire::string_to_utf16le("USERDomain")]);
        assert_eq!(key.to_vec(), unhex("0c868a403bfd7a93a3001ef22ef02e3f"));
    }

    #[test]
    fn cmac_rfc4493() {
        // RFC 4493, exemple 2 (16 octets).
        let key: [u8; 16] = unhex("2b7e151628aed2a6abf7158809cf4f3c")
            .try_into()
            .unwrap();
        let msg = unhex("6bc1bee22e409f96e93d7e117393172a");
        let t = sign(SignAlg::AesCmac, &key, &msg, 0, false, false);
        assert_eq!(t.to_vec(), unhex("070a16b46b4d4144f79bdd9dd04a287c"));
        // Message vide.
        let t = sign(SignAlg::AesCmac, &key, &[], 0, false, false);
        assert_eq!(t.to_vec(), unhex("bb1d6929e95937287fa37d129b756746"));
    }

    #[test]
    fn rc4_vecteur() {
        // RFC 6229 : clé 0102030405060708090a0b0c0d0e0f10, début du flux.
        let key: [u8; 16] = unhex("0102030405060708090a0b0c0d0e0f10")
            .try_into()
            .unwrap();
        let mut d = [0u8; 8];
        rc4_apply(&key, &mut d);
        assert_eq!(d.to_vec(), unhex("9ac7cc9a609d1ef7"));
    }

    #[test]
    fn kdf_deterministe_et_separe_les_usages() {
        let k = [7u8; 16];
        let a = signing_key(0x0302, &k, &[0u8; 64]);
        let b = signing_key(0x0311, &k, &[0u8; 64]);
        let c = signing_key(0x0311, &k, &[1u8; 64]);
        assert_ne!(a, b);
        assert_ne!(b, c);
        assert_eq!(b, signing_key(0x0311, &k, &[0u8; 64]));
    }

    #[test]
    fn gmac_depend_du_nonce_et_du_message() {
        let k = [3u8; 16];
        let m = b"message".to_vec();
        let a = sign(SignAlg::AesGmac, &k, &m, 1, true, false);
        assert_eq!(a, sign(SignAlg::AesGmac, &k, &m, 1, true, false));
        assert_ne!(a, sign(SignAlg::AesGmac, &k, &m, 2, true, false));
        assert_ne!(a, sign(SignAlg::AesGmac, &k, &m, 1, false, false));
        assert_ne!(a, sign(SignAlg::AesGmac, &k, b"autre", 1, true, false));
    }

    #[test]
    fn temps_constant() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }
}
