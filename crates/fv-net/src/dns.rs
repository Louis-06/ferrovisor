//! DNS local : `<nom>.ferrovisor` (noms de VM et noms d'hôte DHCP) et PTR du sous-réseau ; le
//! reste est relayé (par le NAT) vers le résolveur du Mac.

use std::net::Ipv4Addr;

use crate::def::DOMAIN;

/// Source des noms connus.
pub trait Names {
    /// Adresses de l'étiquette (sans le suffixe), vide si inconnue.
    fn lookup(&self, label: &str) -> Vec<Ipv4Addr>;
    /// Nom (étiquette) d'une adresse.
    fn reverse(&self, ip: Ipv4Addr) -> Option<String>;
    /// L'adresse appartient-elle au sous-réseau géré ?
    fn owns(&self, ip: Ipv4Addr) -> bool;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// Réponse complète à renvoyer.
    Reply(Vec<u8>),
    /// Pas de ressort local : relayer.
    Forward,
}

struct Question {
    name: String,
    qtype: u16,
    /// Fin de la section question.
    end: usize,
}

fn parse_question(q: &[u8]) -> Option<Question> {
    if q.len() < 12
        || q[2] & 0x80 != 0
        || (q[2] >> 3) & 0xf != 0
        || u16::from_be_bytes([q[4], q[5]]) != 1
    {
        return None;
    }
    let mut i = 12;
    let mut name = String::new();
    loop {
        let l = usize::from(*q.get(i)?);
        if l == 0 {
            i += 1;
            break;
        }
        if l & 0xc0 != 0 {
            return None;
        }
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(&String::from_utf8_lossy(q.get(i + 1..i + 1 + l)?).to_ascii_lowercase());
        i += 1 + l;
    }
    let qtype = u16::from_be_bytes([*q.get(i)?, *q.get(i + 1)?]);
    let class = u16::from_be_bytes([*q.get(i + 2)?, *q.get(i + 3)?]);
    (class == 1).then_some(Question {
        name,
        qtype,
        end: i + 4,
    })
}

fn header(q: &[u8], rcode: u8, answers: u16, end: usize) -> Vec<u8> {
    let mut r = q[..end].to_vec();
    r[2] = 0x80 | 0x04 | (q[2] & 0x01); // QR, AA, RD recopié
    r[3] = 0x80 | rcode; // RA
    r[6..8].copy_from_slice(&answers.to_be_bytes());
    r[8..12].copy_from_slice(&[0; 4]);
    r
}

fn rr(r: &mut Vec<u8>, rtype: u16, rdata: &[u8]) {
    r.extend_from_slice(&[0xc0, 0x0c]);
    r.extend_from_slice(&rtype.to_be_bytes());
    r.extend_from_slice(&1u16.to_be_bytes());
    r.extend_from_slice(&30u32.to_be_bytes());
    r.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    r.extend_from_slice(rdata);
}

fn encode_name(n: &str) -> Vec<u8> {
    let mut o = Vec::new();
    for l in n.split('.') {
        o.push(l.len() as u8);
        o.extend_from_slice(l.as_bytes());
    }
    o.push(0);
    o
}

/// Répond à une requête DNS (charge UDP) ou demande son relais.
pub fn answer(query: &[u8], names: &dyn Names) -> Answer {
    let Some(q) = parse_question(query) else {
        return Answer::Forward;
    };
    let suffix = format!(".{DOMAIN}");
    // Noms locaux : `x.ferrovisor`, ou nom simple connu.
    let local_label = q
        .name
        .strip_suffix(&suffix)
        .map(str::to_string)
        .or_else(|| {
            (!q.name.contains('.') && !names.lookup(&q.name).is_empty()).then(|| q.name.clone())
        });
    if let Some(label) = local_label {
        let addrs = names.lookup(&label);
        return Answer::Reply(match q.qtype {
            1 if !addrs.is_empty() => {
                let mut r = header(query, 0, addrs.len() as u16, q.end);
                for a in &addrs {
                    rr(&mut r, 1, &a.octets());
                }
                r
            }
            // Autre type (AAAA…) : NODATA si le nom existe, sinon NXDOMAIN.
            _ if !addrs.is_empty() => header(query, 0, 0, q.end),
            _ => header(query, 3, 0, q.end),
        });
    }
    if q.name == DOMAIN {
        return Answer::Reply(header(query, 0, 0, q.end));
    }
    // PTR du sous-réseau géré.
    if let Some(rest) = q.name.strip_suffix(".in-addr.arpa") {
        let o: Vec<u8> = rest.split('.').filter_map(|p| p.parse().ok()).collect();
        if o.len() == 4 {
            let ip = Ipv4Addr::new(o[3], o[2], o[1], o[0]);
            if names.owns(ip) {
                return Answer::Reply(match (q.qtype, names.reverse(ip)) {
                    (12, Some(l)) => {
                        let mut r = header(query, 0, 1, q.end);
                        rr(&mut r, 12, &encode_name(&format!("{l}.{DOMAIN}")));
                        r
                    }
                    (12, None) => header(query, 3, 0, q.end),
                    _ => header(query, 0, 0, q.end),
                });
            }
        }
    }
    Answer::Forward
}

/// Résumé d'une réponse (tests, `fvctl`) : (rcode, adresses A, noms PTR).
pub fn summarize(resp: &[u8]) -> Option<(u8, Vec<Ipv4Addr>, Vec<String>)> {
    if resp.len() < 12 {
        return None;
    }
    let rcode = resp[3] & 0xf;
    let an = usize::from(u16::from_be_bytes([resp[6], resp[7]]));
    let mut i = 12;
    // saute la question
    loop {
        let l = usize::from(*resp.get(i)?);
        i += 1;
        if l == 0 {
            break;
        }
        i += l;
    }
    i += 4;
    let (mut a, mut p) = (vec![], vec![]);
    for _ in 0..an {
        // nom : pointeur (2) ou étiquettes
        if resp.get(i)? & 0xc0 == 0xc0 {
            i += 2;
        } else {
            while *resp.get(i)? != 0 {
                i += usize::from(resp[i]) + 1;
            }
            i += 1;
        }
        let t = u16::from_be_bytes([*resp.get(i)?, *resp.get(i + 1)?]);
        let l = usize::from(u16::from_be_bytes([*resp.get(i + 8)?, *resp.get(i + 9)?]));
        let d = resp.get(i + 10..i + 10 + l)?;
        match t {
            1 if l == 4 => a.push(Ipv4Addr::new(d[0], d[1], d[2], d[3])),
            12 => {
                let mut n = String::new();
                let mut j = 0;
                while j < d.len() && d[j] != 0 {
                    n.push_str(&String::from_utf8_lossy(
                        &d[j + 1..j + 1 + usize::from(d[j])],
                    ));
                    n.push('.');
                    j += usize::from(d[j]) + 1;
                }
                p.push(n.trim_end_matches('.').to_string());
            }
            _ => {}
        }
        i += 10 + l;
    }
    Some((rcode, a, p))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn query(name: &str, qtype: u16) -> Vec<u8> {
        let mut q = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
        q.extend_from_slice(&encode_name(name));
        q.extend_from_slice(&qtype.to_be_bytes());
        q.extend_from_slice(&1u16.to_be_bytes());
        q
    }

    struct T;
    impl Names for T {
        fn lookup(&self, label: &str) -> Vec<Ipv4Addr> {
            match label {
                "vm-a" => vec![Ipv4Addr::new(10, 0, 2, 100)],
                "double" => vec![Ipv4Addr::new(10, 0, 2, 101), Ipv4Addr::new(10, 0, 2, 102)],
                _ => vec![],
            }
        }
        fn reverse(&self, ip: Ipv4Addr) -> Option<String> {
            (ip == Ipv4Addr::new(10, 0, 2, 100)).then(|| "vm-a".to_string())
        }
        fn owns(&self, ip: Ipv4Addr) -> bool {
            ip.octets()[..3] == [10, 0, 2]
        }
    }

    fn reply(q: &[u8]) -> Vec<u8> {
        match answer(q, &T) {
            Answer::Reply(r) => r,
            Answer::Forward => panic!("relais inattendu"),
        }
    }

    #[test]
    fn a_connu_inconnu_et_casse() {
        let r = reply(&query("VM-A.Ferrovisor", 1));
        assert_eq!(&r[0..2], &[0x12, 0x34], "identifiant recopié");
        assert_eq!(
            summarize(&r).unwrap(),
            (0, vec![Ipv4Addr::new(10, 0, 2, 100)], vec![])
        );
        assert_eq!(
            summarize(&reply(&query("double.ferrovisor", 1)))
                .unwrap()
                .1
                .len(),
            2
        );
        assert_eq!(
            summarize(&reply(&query("zzz.ferrovisor", 1))).unwrap().0,
            3,
            "NXDOMAIN"
        );
        // Nom simple connu.
        assert_eq!(
            summarize(&reply(&query("vm-a", 1))).unwrap().1,
            vec![Ipv4Addr::new(10, 0, 2, 100)]
        );
    }

    #[test]
    fn aaaa_est_nodata_pas_nxdomain() {
        let (rc, a, _) = summarize(&reply(&query("vm-a.ferrovisor", 28))).unwrap();
        assert_eq!((rc, a.len()), (0, 0));
        assert_eq!(
            summarize(&reply(&query("zzz.ferrovisor", 28))).unwrap().0,
            3
        );
    }

    #[test]
    fn ptr() {
        let (rc, _, p) = summarize(&reply(&query("100.2.0.10.in-addr.arpa", 12))).unwrap();
        assert_eq!((rc, p), (0, vec!["vm-a.ferrovisor".to_string()]));
        assert_eq!(
            summarize(&reply(&query("77.2.0.10.in-addr.arpa", 12)))
                .unwrap()
                .0,
            3
        );
        // Hors sous-réseau : relayé.
        assert_eq!(
            answer(&query("8.8.8.8.in-addr.arpa", 12), &T),
            Answer::Forward
        );
    }

    #[test]
    fn le_reste_est_relaye() {
        assert_eq!(answer(&query("example.com", 1), &T), Answer::Forward);
        assert_eq!(answer(&query("inconnu", 1), &T), Answer::Forward);
        assert_eq!(answer(&[1, 2, 3], &T), Answer::Forward);
        // Une réponse (QR=1) n'est pas une requête.
        let mut q = query("vm-a.ferrovisor", 1);
        q[2] |= 0x80;
        assert_eq!(answer(&q, &T), Answer::Forward);
    }
}
