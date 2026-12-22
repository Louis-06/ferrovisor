//! NTLMSSP côté serveur : NEGOTIATE → CHALLENGE → AUTHENTICATE (NTLMv2 uniquement).
//!
//! Un seul compte est connu (celui de la VM, mot de passe aléatoire). Refusés : invité, anonyme,
//! NTLMv1 / LM, réponse mal formée, MIC absent ou faux quand le client annonce en fournir un.
//! Le mot de passe n'est jamais conservé : seule son empreinte NT l'est, effacée à la fin.

use crate::crypto::{ct_eq, hmac_md5, md5, nt_hash, random_bytes, rc4_apply};
use crate::wire::{slice, string_to_utf16le, utf16le_to_string, Rd, Wr};

const SIGNATURE: &[u8; 8] = b"NTLMSSP\0";

pub const F_UNICODE: u32 = 0x0000_0001;
pub const F_REQUEST_TARGET: u32 = 0x0000_0004;
pub const F_SIGN: u32 = 0x0000_0010;
pub const F_SEAL: u32 = 0x0000_0020;
pub const F_NTLM: u32 = 0x0000_0200;
pub const F_ALWAYS_SIGN: u32 = 0x0000_8000;
pub const F_TARGET_TYPE_SERVER: u32 = 0x0002_0000;
pub const F_ESS: u32 = 0x0008_0000;
pub const F_TARGET_INFO: u32 = 0x0080_0000;
pub const F_VERSION: u32 = 0x0200_0000;
pub const F_128: u32 = 0x2000_0000;
pub const F_KEY_EXCH: u32 = 0x4000_0000;
pub const F_56: u32 = 0x8000_0000;

const AV_EOL: u16 = 0;
const AV_NB_COMPUTER: u16 = 1;
const AV_NB_DOMAIN: u16 = 2;
const AV_DNS_COMPUTER: u16 = 3;
const AV_DNS_DOMAIN: u16 = 4;
const AV_FLAGS: u16 = 6;
const AV_TIMESTAMP: u16 = 7;

/// Nom NetBIOS annoncé.
pub const SERVER_NAME: &str = "FERROVISOR";
pub const DOMAIN_NAME: &str = "WORKGROUP";

/// Échec d'authentification (la raison n'est que journalisée, jamais renvoyée au client).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NtlmError {
    Malformed(&'static str),
    UnknownUser,
    BadProof,
    BadMic,
    Unsupported(&'static str),
}

/// Machine à états d'une authentification.
pub struct Ntlm {
    user: String,
    nt_hash: [u8; 16],
    challenge: [u8; 8],
    negotiate_msg: Vec<u8>,
    challenge_msg: Vec<u8>,
    flags: u32,
}

impl Drop for Ntlm {
    fn drop(&mut self) {
        self.nt_hash.iter_mut().for_each(|b| *b = 0);
    }
}

fn sec_buf(msg: &[u8], r: &mut Rd<'_>) -> Result<Vec<u8>, NtlmError> {
    let len = usize::from(r.u16().map_err(|_| NtlmError::Malformed("champ"))?);
    let _max = r.u16().map_err(|_| NtlmError::Malformed("champ"))?;
    let off = r.u32().map_err(|_| NtlmError::Malformed("champ"))? as usize;
    // Un champ vide peut avoir n'importe quel décalage.
    if len == 0 {
        return Ok(Vec::new());
    }
    slice(msg, off, len)
        .map(<[u8]>::to_vec)
        .map_err(|_| NtlmError::Malformed("décalage hors du message"))
}

/// Paires AV : `(identifiant, valeur)`, bornées.
fn av_pairs(b: &[u8]) -> Result<Vec<(u16, &[u8])>, NtlmError> {
    let mut r = Rd::new(b);
    let mut out = Vec::new();
    loop {
        let id = r.u16().map_err(|_| NtlmError::Malformed("paire AV"))?;
        let len = usize::from(r.u16().map_err(|_| NtlmError::Malformed("paire AV"))?);
        let v = r.bytes(len).map_err(|_| NtlmError::Malformed("paire AV"))?;
        if id == AV_EOL {
            return Ok(out);
        }
        out.push((id, v));
        if out.len() > 64 {
            return Err(NtlmError::Malformed("trop de paires AV"));
        }
    }
}

fn av(id: u16, v: &[u8], w: &mut Wr) {
    w.u16(id).u16(v.len() as u16).bytes(v);
}

impl Ntlm {
    pub fn new(user: &str, password: &str) -> Self {
        Self {
            user: user.to_string(),
            nt_hash: nt_hash(password),
            challenge: [0; 8],
            negotiate_msg: Vec::new(),
            challenge_msg: Vec::new(),
            flags: 0,
        }
    }

    /// Variante pour les tests : défi imposé.
    pub fn with_challenge(user: &str, password: &str, challenge: [u8; 8]) -> Self {
        let mut n = Self::new(user, password);
        n.challenge = challenge;
        n
    }

    /// Traite le message 1 (NEGOTIATE) et produit le message 2 (CHALLENGE).
    pub fn negotiate(&mut self, msg: &[u8], now_filetime: u64) -> Result<Vec<u8>, NtlmError> {
        let mut r = Rd::new(msg);
        let sig = r.bytes(8).map_err(|_| NtlmError::Malformed("signature"))?;
        let ty = r.u32().map_err(|_| NtlmError::Malformed("type"))?;
        let client_flags = r.u32().map_err(|_| NtlmError::Malformed("drapeaux"))?;
        if sig != SIGNATURE || ty != 1 {
            return Err(NtlmError::Malformed("pas un message NEGOTIATE"));
        }
        if self.challenge == [0; 8] {
            random_bytes(&mut self.challenge);
        }
        let keep = F_SIGN
            | F_SEAL
            | F_NTLM
            | F_ALWAYS_SIGN
            | F_ESS
            | F_VERSION
            | F_128
            | F_KEY_EXCH
            | F_56;
        self.flags = (client_flags & keep)
            | F_UNICODE
            | F_REQUEST_TARGET
            | F_TARGET_TYPE_SERVER
            | F_TARGET_INFO;
        let target = string_to_utf16le(SERVER_NAME);
        let mut ti = Wr::new();
        av(AV_NB_COMPUTER, &target, &mut ti);
        av(AV_NB_DOMAIN, &string_to_utf16le(DOMAIN_NAME), &mut ti);
        av(AV_DNS_COMPUTER, &string_to_utf16le("ferrovisor"), &mut ti);
        av(AV_DNS_DOMAIN, &string_to_utf16le("workgroup"), &mut ti);
        av(AV_TIMESTAMP, &now_filetime.to_le_bytes(), &mut ti);
        av(AV_EOL, &[], &mut ti);
        let mut w = Wr::new();
        w.bytes(SIGNATURE).u32(2);
        let base = 56u32;
        // TargetNameFields
        w.u16(target.len() as u16)
            .u16(target.len() as u16)
            .u32(base);
        w.u32(self.flags);
        w.bytes(&self.challenge);
        w.zeros(8);
        // TargetInfoFields
        w.u16(ti.len() as u16)
            .u16(ti.len() as u16)
            .u32(base + target.len() as u32);
        // Version : 10.0 (build 20348), révision NTLM 15.
        w.u8(10).u8(0).u16(20348).zeros(3).u8(15);
        w.bytes(&target).bytes(&ti.0);
        self.negotiate_msg = msg.to_vec();
        self.challenge_msg = w.0.clone();
        Ok(w.0)
    }

    /// Traite le message 3 (AUTHENTICATE). Renvoie la clé de session (16 octets) en cas de succès.
    pub fn authenticate(&mut self, msg: &[u8]) -> Result<[u8; 16], NtlmError> {
        if self.challenge_msg.is_empty() {
            return Err(NtlmError::Malformed("AUTHENTICATE sans NEGOTIATE"));
        }
        let mut r = Rd::new(msg);
        let sig = r.bytes(8).map_err(|_| NtlmError::Malformed("signature"))?;
        let ty = r.u32().map_err(|_| NtlmError::Malformed("type"))?;
        if sig != SIGNATURE || ty != 3 {
            return Err(NtlmError::Malformed("pas un message AUTHENTICATE"));
        }
        let lm = sec_buf(msg, &mut r)?;
        let nt = sec_buf(msg, &mut r)?;
        let domain = sec_buf(msg, &mut r)?;
        let user = sec_buf(msg, &mut r)?;
        let _workstation = sec_buf(msg, &mut r)?;
        let enc_key = sec_buf(msg, &mut r)?;
        let flags = r.u32().map_err(|_| NtlmError::Malformed("drapeaux"))?;
        let _ = lm;
        if flags & F_UNICODE == 0 {
            return Err(NtlmError::Unsupported("client sans Unicode"));
        }
        let user_s = utf16le_to_string(&user).ok_or(NtlmError::Malformed("nom d'utilisateur"))?;
        let domain_s = utf16le_to_string(&domain).ok_or(NtlmError::Malformed("domaine"))?;
        // Anonyme (utilisateur vide) et invité : refusés.
        if user_s.is_empty() || nt.is_empty() {
            return Err(NtlmError::UnknownUser);
        }
        if !user_s.eq_ignore_ascii_case(&self.user)
            && user_s.to_lowercase() != self.user.to_lowercase()
        {
            return Err(NtlmError::UnknownUser);
        }
        // NTLMv2 : 16 octets de preuve + blob de 28 octets au moins.
        if nt.len() < 16 + 28 {
            return Err(NtlmError::Unsupported("réponse NTLMv1 / LM"));
        }
        let (proof, blob) = nt.split_at(16);
        if blob[0] != 1 || blob[1] != 1 {
            return Err(NtlmError::Malformed("blob NTLMv2"));
        }
        let ident = string_to_utf16le(&format!("{}{}", user_s.to_uppercase(), domain_s));
        let response_key = hmac_md5(&self.nt_hash, &[&ident]);
        let expected = hmac_md5(&response_key, &[&self.challenge, blob]);
        if !ct_eq(&expected, proof) {
            return Err(NtlmError::BadProof);
        }
        let session_base = hmac_md5(&response_key, &[proof]);
        let mut exported = session_base;
        if flags & F_KEY_EXCH != 0 && self.flags & F_KEY_EXCH != 0 {
            let mut k: [u8; 16] = enc_key
                .as_slice()
                .try_into()
                .map_err(|_| NtlmError::Malformed("clé de session chiffrée"))?;
            rc4_apply(&session_base, &mut k);
            exported = k;
        }
        // MIC : exigé si les paires AV annoncent MsvAvFlags & 2.
        let pairs = av_pairs(&blob[28..])?;
        let mic_flag = pairs
            .iter()
            .find(|(id, v)| *id == AV_FLAGS && v.len() == 4)
            .map(|(_, v)| u32::from_le_bytes([v[0], v[1], v[2], v[3]]))
            .is_some_and(|f| f & 2 != 0);
        if mic_flag {
            // Le MIC occupe les octets 72..88 (après la version) quand la charge utile commence
            // plus loin.
            let mic = msg.get(72..88).ok_or(NtlmError::BadMic)?;
            let mut zeroed = msg.to_vec();
            zeroed[72..88].fill(0);
            let calc = hmac_md5(
                &exported,
                &[&self.negotiate_msg, &self.challenge_msg, &zeroed],
            );
            if !ct_eq(&calc, mic) {
                return Err(NtlmError::BadMic);
            }
        }
        // Ni la clé de session de base ni l'empreinte NT ne restent en mémoire plus que nécessaire.
        self.nt_hash.iter_mut().for_each(|b| *b = 0);
        let _ = md5; // (importé pour les tests de compatibilité)
        Ok(exported)
    }
}

// ---- côté client (tests et outil d'essai) ---------------------------------------------------

/// Message 1 d'un client.
pub fn client_negotiate() -> Vec<u8> {
    let mut w = Wr::new();
    w.bytes(SIGNATURE).u32(1);
    w.u32(
        F_UNICODE
            | F_REQUEST_TARGET
            | F_SIGN
            | F_NTLM
            | F_ALWAYS_SIGN
            | F_ESS
            | F_128
            | F_KEY_EXCH
            | F_56
            | F_VERSION
            | F_TARGET_INFO,
    );
    w.zeros(16); // domaine et poste vides
    w.u8(10).u8(0).u16(22631).zeros(3).u8(15);
    w.0
}

/// Message 3 d'un client NTLMv2 ; `client_challenge` fixe pour les tests. Renvoie le message et la clé
/// de session exportée. `with_mic` ajoute le MIC et l'indicateur AV correspondant.
pub fn client_authenticate(
    user: &str,
    domain: &str,
    password: &str,
    negotiate: &[u8],
    challenge_msg: &[u8],
    with_mic: bool,
    corrupt_proof: bool,
) -> Option<(Vec<u8>, [u8; 16])> {
    let mut r = Rd::new(challenge_msg);
    r.skip(12).ok()?;
    r.skip(8).ok()?; // TargetName
    let server_flags = r.u32().ok()?;
    let server_challenge: [u8; 8] = r.arr().ok()?;
    r.skip(8).ok()?;
    let ti_len = usize::from(r.u16().ok()?);
    let _ = r.u16().ok()?;
    let ti_off = r.u32().ok()? as usize;
    let target_info = slice(challenge_msg, ti_off, ti_len).ok()?;
    let nt = nt_hash(password);
    let ident = string_to_utf16le(&format!("{}{}", user.to_uppercase(), domain));
    let response_key = hmac_md5(&nt, &[&ident]);
    let mut client_challenge = [0u8; 8];
    random_bytes(&mut client_challenge);
    // Blob NTLMv2 : en-tête, horodatage du serveur, défi client, paires AV (+ MsvAvFlags si MIC).
    let mut blob = Wr::new();
    blob.u8(1).u8(1).u16(0).u32(0);
    let ts = av_pairs(target_info)
        .ok()?
        .iter()
        .find(|(id, v)| *id == AV_TIMESTAMP && v.len() == 8)
        .map(|(_, v)| v.to_vec())
        .unwrap_or_else(|| vec![0; 8]);
    blob.bytes(&ts).bytes(&client_challenge).u32(0);
    for (id, v) in av_pairs(target_info).ok()? {
        av(id, v, &mut blob);
    }
    if with_mic {
        av(AV_FLAGS, &2u32.to_le_bytes(), &mut blob);
    }
    av(AV_EOL, &[], &mut blob);
    blob.u32(0);
    let mut proof = hmac_md5(&response_key, &[&server_challenge, &blob.0]);
    let session_base = hmac_md5(&response_key, &[&proof]);
    if corrupt_proof {
        proof[0] ^= 1;
    }
    let mut exported = session_base;
    let mut enc_key = Vec::new();
    if server_flags & F_KEY_EXCH != 0 {
        random_bytes(&mut exported);
        let mut k = exported;
        rc4_apply(&session_base, &mut k);
        enc_key = k.to_vec();
    }
    let mut nt_resp = proof.to_vec();
    nt_resp.extend_from_slice(&blob.0);
    let dom = string_to_utf16le(domain);
    let usr = string_to_utf16le(user);
    let ws = string_to_utf16le("CLIENT");
    // Charge utile à partir de 88 (MIC compris).
    let base = 88u32;
    let mut off = base;
    let mut fields = Wr::new();
    let mut payload = Wr::new();
    for data in [&[][..], &nt_resp, &dom, &usr, &ws, &enc_key] {
        fields
            .u16(data.len() as u16)
            .u16(data.len() as u16)
            .u32(off);
        payload.bytes(data);
        off += data.len() as u32;
    }
    let mut w = Wr::new();
    w.bytes(SIGNATURE).u32(3).bytes(&fields.0);
    w.u32(server_flags & !F_SEAL);
    w.u8(10).u8(0).u16(22631).zeros(3).u8(15);
    w.zeros(16); // MIC
    w.bytes(&payload.0);
    if with_mic {
        let mic = hmac_md5(&exported, &[negotiate, challenge_msg, &w.0]);
        w.0[72..88].copy_from_slice(&mic);
    }
    Some((w.0, exported))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(user: &str, pw_client: &str, mic: bool, corrupt: bool) -> Result<[u8; 16], NtlmError> {
        let mut s = Ntlm::new("louis", "Secret123");
        let n1 = client_negotiate();
        let c = s.negotiate(&n1, 0x01d9_0000_0000_0000).unwrap();
        let (n3, key) = client_authenticate(user, "", pw_client, &n1, &c, mic, corrupt).unwrap();
        let k = s.authenticate(&n3)?;
        assert_eq!(k, key, "clé de session identique des deux côtés");
        Ok(k)
    }

    #[test]
    fn authentification_reussie_avec_et_sans_mic() {
        run("louis", "Secret123", true, false).unwrap();
        run("LOUIS", "Secret123", false, false).unwrap();
    }

    #[test]
    fn refus() {
        assert_eq!(run("louis", "autre", true, false), Err(NtlmError::BadProof));
        assert_eq!(
            run("louis", "Secret123", true, true),
            Err(NtlmError::BadProof)
        );
        assert_eq!(
            run("root", "Secret123", true, false),
            Err(NtlmError::UnknownUser)
        );
        assert_eq!(run("", "", true, false), Err(NtlmError::UnknownUser));
    }

    #[test]
    fn mic_falsifie_refuse() {
        let mut s = Ntlm::new("louis", "Secret123");
        let n1 = client_negotiate();
        let c = s.negotiate(&n1, 1).unwrap();
        let (mut n3, _) =
            client_authenticate("louis", "", "Secret123", &n1, &c, true, false).unwrap();
        n3[80] ^= 0xff;
        assert_eq!(s.authenticate(&n3), Err(NtlmError::BadMic));
    }

    #[test]
    fn messages_mal_formes_sans_panique() {
        let mut s = Ntlm::new("louis", "Secret123");
        let n1 = client_negotiate();
        let c = s.negotiate(&n1, 1).unwrap();
        let (n3, _) = client_authenticate("louis", "", "Secret123", &n1, &c, true, false).unwrap();
        for cut in 0..n3.len() {
            let mut t = Ntlm::new("louis", "Secret123");
            t.negotiate(&n1, 1).unwrap();
            let _ = t.authenticate(&n3[..cut]);
        }
        for i in 0..n3.len() {
            let mut t = Ntlm::new("louis", "Secret123");
            t.negotiate(&n1, 1).unwrap();
            let mut b = n3.clone();
            b[i] ^= 0xa5;
            let _ = t.authenticate(&b);
        }
        let mut t = Ntlm::new("louis", "x");
        assert!(t.negotiate(&[1, 2, 3], 1).is_err());
        assert!(t.authenticate(&n3).is_err()); // sans NEGOTIATE
    }
}
