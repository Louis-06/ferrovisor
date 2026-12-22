//! Enveloppe SPNEGO (GSS-API, RFC 4178) minimale autour de NTLMSSP : seul le nécessaire pour
//! `SESSION_SETUP`. Le décodeur DER est borné (profondeur fixe, longueurs vérifiées).

/// OID NTLMSSP 1.3.6.1.4.1.311.2.2.10 (contenu seul).
pub const OID_NTLMSSP: &[u8] = &[0x2b, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x02, 0x0a];
/// OID SPNEGO 1.3.6.1.5.5.2 (contenu seul).
const OID_SPNEGO: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x02];

/// `negState` de `NegTokenResp`.
pub const ACCEPT_COMPLETED: u8 = 0;
pub const ACCEPT_INCOMPLETE: u8 = 1;
pub const REJECT: u8 = 2;

/// Un élément DER : étiquette, contenu, reste.
fn tlv(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *b.first()?;
    let l0 = *b.get(1)?;
    let (len, hdr) = if l0 < 0x80 {
        (usize::from(l0), 2)
    } else {
        let n = usize::from(l0 & 0x7f);
        if n == 0 || n > 3 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | usize::from(*b.get(2 + i)?);
        }
        (len, 2 + n)
    };
    let end = hdr.checked_add(len)?;
    let content = b.get(hdr..end)?;
    Some((tag, content, &b[end..]))
}

/// Ce que contient un jeton SPNEGO du client.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Parsed<'a> {
    /// La première mécanisme proposé est NTLMSSP (jeton d'init seulement).
    pub first_mech_ntlm: bool,
    /// NTLMSSP figure parmi les mécanismes proposés (jeton d'init seulement).
    pub offers_ntlm: bool,
    /// Jeton du mécanisme (`mechToken` ou `responseToken`).
    pub token: Option<&'a [u8]>,
}

/// Analyse un `NegTokenInit` (enveloppe `60`) ou un `NegTokenResp` (`a1`).
pub fn parse(blob: &[u8]) -> Option<Parsed<'_>> {
    let (tag, content, _) = tlv(blob)?;
    match tag {
        0x60 => {
            // OID du mécanisme GSS (SPNEGO) puis NegotiationToken `a0` -> NegTokenInit (SEQUENCE).
            let (t, oid, rest) = tlv(content)?;
            if t != 0x06 || oid != OID_SPNEGO {
                return None;
            }
            let (t, init, _) = tlv(rest)?;
            if t != 0xa0 {
                return None;
            }
            let (t, seq, _) = tlv(init)?;
            if t != 0x30 {
                return None;
            }
            parse_fields(seq, true)
        }
        0xa1 => {
            let (t, seq, _) = tlv(content)?;
            if t != 0x30 {
                return None;
            }
            parse_fields(seq, false)
        }
        _ => None,
    }
}

fn parse_fields(mut seq: &[u8], init: bool) -> Option<Parsed<'_>> {
    let mut out = Parsed::default();
    while !seq.is_empty() {
        let (tag, content, rest) = tlv(seq)?;
        seq = rest;
        match tag {
            // mechTypes (init) : SEQUENCE OF OID.
            0xa0 if init => {
                let (t, mut list, _) = tlv(content)?;
                if t != 0x30 {
                    return None;
                }
                let mut first = true;
                let mut count = 0;
                while !list.is_empty() {
                    let (t, oid, r) = tlv(list)?;
                    list = r;
                    count += 1;
                    if count > 16 {
                        return None;
                    }
                    if t == 0x06 && oid == OID_NTLMSSP {
                        out.offers_ntlm = true;
                        if first {
                            out.first_mech_ntlm = true;
                        }
                    }
                    first = false;
                }
            }
            // mechToken (init) ou responseToken (resp) : OCTET STRING.
            0xa2 => {
                let (t, tok, _) = tlv(content)?;
                if t != 0x04 {
                    return None;
                }
                out.token = Some(tok);
            }
            // reqFlags, mechListMIC, negState, supportedMech : ignorés.
            _ => {}
        }
    }
    Some(out)
}

fn der_len(out: &mut Vec<u8>, n: usize) {
    if n < 0x80 {
        out.push(n as u8);
    } else if n < 0x100 {
        out.extend_from_slice(&[0x81, n as u8]);
    } else {
        out.extend_from_slice(&[0x82, (n >> 8) as u8, n as u8]);
    }
}

fn wrap(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut v = vec![tag];
    der_len(&mut v, content.len());
    v.extend_from_slice(content);
    v
}

/// `NegTokenInit` annoncé par le serveur dans la réponse `NEGOTIATE` : NTLMSSP seul.
pub fn server_init() -> Vec<u8> {
    let oid = wrap(0x06, OID_NTLMSSP);
    let mech_types = wrap(0xa0, &wrap(0x30, &oid));
    let init = wrap(0xa0, &wrap(0x30, &mech_types));
    let mut inner = wrap(0x06, OID_SPNEGO);
    inner.extend_from_slice(&init);
    wrap(0x60, &inner)
}

/// `NegTokenResp`.
pub fn resp(state: u8, with_mech: bool, token: Option<&[u8]>) -> Vec<u8> {
    let mut seq = wrap(0xa0, &wrap(0x0a, &[state]));
    if with_mech {
        seq.extend_from_slice(&wrap(0xa1, &wrap(0x06, OID_NTLMSSP)));
    }
    if let Some(t) = token {
        seq.extend_from_slice(&wrap(0xa2, &wrap(0x04, t)));
    }
    wrap(0xa1, &wrap(0x30, &seq))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Jeton d'init tel qu'envoyé par un client (NTLMSSP seul, jeton NTLM de 4 octets).
    fn client_init(token: &[u8]) -> Vec<u8> {
        let oid = wrap(0x06, OID_NTLMSSP);
        let mech_types = wrap(0xa0, &wrap(0x30, &oid));
        let mech_token = wrap(0xa2, &wrap(0x04, token));
        let mut seq = mech_types;
        seq.extend_from_slice(&mech_token);
        let init = wrap(0xa0, &wrap(0x30, &seq));
        let mut inner = wrap(0x06, OID_SPNEGO);
        inner.extend_from_slice(&init);
        wrap(0x60, &inner)
    }

    #[test]
    fn init_aller_retour() {
        let b = client_init(b"NTLM");
        let p = parse(&b).unwrap();
        assert!(p.first_mech_ntlm && p.offers_ntlm);
        assert_eq!(p.token, Some(&b"NTLM"[..]));
        // L'annonce du serveur est elle aussi lisible, sans jeton.
        let init = server_init();
        let s = parse(&init).unwrap();
        assert!(s.first_mech_ntlm);
        assert_eq!(s.token, None);
    }

    #[test]
    fn resp_aller_retour() {
        let big = vec![0x55u8; 300];
        let b = resp(ACCEPT_INCOMPLETE, true, Some(&big));
        let p = parse(&b).unwrap();
        assert_eq!(p.token, Some(&big[..]));
        let b = resp(ACCEPT_COMPLETED, false, None);
        assert_eq!(parse(&b).unwrap().token, None);
    }

    #[test]
    fn entrees_hostiles_sans_panique() {
        let good = client_init(b"NTLMSSP\0abcdef");
        for cut in 0..good.len() {
            let _ = parse(&good[..cut]);
        }
        for i in 0..good.len() {
            let mut b = good.clone();
            b[i] ^= 0xff;
            let _ = parse(&b);
        }
        assert!(parse(&[]).is_none());
        assert!(parse(&[0x60, 0x84, 0xff, 0xff, 0xff, 0xff]).is_none());
        assert!(parse(&[0xa1, 0x80]).is_none());
    }
}
