//! Serveur DHCP d'un réseau virtuel : pool, baux persistés, réservations par MAC, nom d'hôte
//! (option 12) remonté vers le DNS.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

use crate::def::{dns_label, Addressing, NetworkDef, DOMAIN};
use crate::pkt::{mac_to_string, parse_mac, Mac};

pub const LEASE_SECS: u64 = 86_400;
const MAGIC: [u8; 4] = [0x63, 0x82, 0x53, 0x63];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub mac: String,
    pub ip: Ipv4Addr,
    #[serde(default)]
    pub hostname: Option<String>,
    /// Expiration (secondes Unix).
    pub expires: u64,
}

pub struct DhcpServer {
    addr: Addressing,
    nat: bool,
    reservations: BTreeMap<Mac, Ipv4Addr>,
    leases: BTreeMap<Mac, Lease>,
    /// Offres en cours (DISCOVER sans REQUEST encore).
    offers: BTreeMap<Mac, (Ipv4Addr, u64)>,
    /// Vrai si `leases` a changé depuis le dernier `take_dirty`.
    dirty: bool,
}

struct Req {
    kind: u8,
    mac: Mac,
    xid: [u8; 4],
    flags: [u8; 2],
    ciaddr: [u8; 4],
    requested: Option<Ipv4Addr>,
    hostname: Option<String>,
}

fn parse(req: &[u8]) -> Option<Req> {
    if req.len() < 240 || req[0] != 1 || req[1] != 1 || req[2] != 6 || req[236..240] != MAGIC {
        return None;
    }
    let mut r = Req {
        kind: 0,
        mac: req[28..34].try_into().ok()?,
        xid: req[4..8].try_into().ok()?,
        flags: req[10..12].try_into().ok()?,
        ciaddr: req[12..16].try_into().ok()?,
        requested: None,
        hostname: None,
    };
    let mut i = 240;
    while i < req.len() {
        match req[i] {
            0 => i += 1,
            255 => break,
            opt => {
                let len = usize::from(*req.get(i + 1)?);
                let d = req.get(i + 2..i + 2 + len)?;
                match opt {
                    53 if len == 1 => r.kind = d[0],
                    50 if len == 4 => r.requested = Some(Ipv4Addr::new(d[0], d[1], d[2], d[3])),
                    12 => {
                        let h = String::from_utf8_lossy(d)
                            .trim_end_matches('\0')
                            .to_string();
                        let l = dns_label(&h);
                        if !l.is_empty() {
                            r.hostname = Some(l);
                        }
                    }
                    _ => {}
                }
                i += 2 + len;
            }
        }
    }
    Some(r)
}

impl DhcpServer {
    pub fn new(def: &NetworkDef) -> Result<Self, String> {
        let addr = def.addressing()?;
        let mut s = Self {
            addr,
            nat: def.has_nat(),
            reservations: BTreeMap::new(),
            leases: BTreeMap::new(),
            offers: BTreeMap::new(),
            dirty: false,
        };
        s.set_reservations(def);
        Ok(s)
    }

    pub fn set_reservations(&mut self, def: &NetworkDef) {
        self.reservations = def
            .reservations
            .iter()
            .filter_map(|(m, ip)| Some((parse_mac(m)?, *ip)))
            .collect();
    }

    pub fn import(&mut self, leases: &[Lease], now: u64) {
        for l in leases {
            if let (Some(m), true) = (
                parse_mac(&l.mac),
                l.expires > now && self.addr.contains(l.ip),
            ) {
                self.leases.insert(m, l.clone());
            }
        }
    }

    pub fn export(&self) -> Vec<Lease> {
        self.leases.values().cloned().collect()
    }

    /// Libère les baux et offres de ces cartes ; renvoie le nombre de baux retirés.
    pub fn release(&mut self, macs: &[Mac]) -> usize {
        let mut n = 0;
        for m in macs {
            n += usize::from(self.leases.remove(m).is_some());
            self.offers.remove(m);
        }
        if n > 0 {
            self.dirty = true;
        }
        n
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// Bail actif de la MAC.
    pub fn lease_of(&self, mac: &Mac, now: u64) -> Option<&Lease> {
        self.leases.get(mac).filter(|l| l.expires > now)
    }

    /// Baux actifs.
    pub fn active(&self, now: u64) -> Vec<&Lease> {
        self.leases.values().filter(|l| l.expires > now).collect()
    }

    fn in_use_by_other(&self, ip: Ipv4Addr, mac: &Mac, now: u64) -> bool {
        self.leases
            .iter()
            .any(|(m, l)| m != mac && l.ip == ip && l.expires > now)
            || self
                .offers
                .iter()
                .any(|(m, (i, exp))| m != mac && *i == ip && *exp > now)
            || self.reservations.iter().any(|(m, i)| m != mac && *i == ip)
    }

    /// Adresse à proposer : réservation, bail existant, sinon première libre du pool.
    fn pick(&self, mac: &Mac, wanted: Option<Ipv4Addr>, now: u64) -> Option<Ipv4Addr> {
        if let Some(ip) = self.reservations.get(mac) {
            return Some(*ip);
        }
        if let Some(l) = self.lease_of(mac, now) {
            if !self.in_use_by_other(l.ip, mac, now) {
                return Some(l.ip);
            }
        }
        if let Some(w) = wanted {
            let (lo, hi) = self.addr.pool();
            let last = w.octets()[3];
            if self.addr.contains(w)
                && (lo..=hi).contains(&last)
                && !self.in_use_by_other(w, mac, now)
            {
                return Some(w);
            }
        }
        let (lo, hi) = self.addr.pool();
        (lo..=hi)
            .map(|n| self.addr.ip(n))
            .find(|ip| !self.in_use_by_other(*ip, mac, now))
    }

    /// Traite une requête BOOTP ; renvoie la réponse (charge BOOTP) ou `None`.
    pub fn handle(&mut self, req: &[u8], now: u64) -> Option<Vec<u8>> {
        let r = parse(req)?;
        self.offers.retain(|_, (_, exp)| *exp > now);
        match r.kind {
            1 => {
                let ip = self.pick(&r.mac, r.requested, now)?;
                self.offers.insert(r.mac, (ip, now + 60));
                Some(self.reply(&r, 2, ip))
            }
            3 => {
                // REQUEST : sélection (offre de ce serveur) ou renouvellement/reprise.
                let ip = r.requested.or_else(|| {
                    let c = Ipv4Addr::from(r.ciaddr);
                    (!c.is_unspecified()).then_some(c)
                })?;
                let good = self.pick(&r.mac, Some(ip), now) == Some(ip);
                if !good {
                    return Some(self.nak(&r));
                }
                self.leases.insert(
                    r.mac,
                    Lease {
                        mac: mac_to_string(&r.mac),
                        ip,
                        hostname: r
                            .hostname
                            .clone()
                            .or_else(|| self.leases.get(&r.mac).and_then(|l| l.hostname.clone())),
                        expires: now + LEASE_SECS,
                    },
                );
                self.offers.remove(&r.mac);
                self.dirty = true;
                Some(self.reply(&r, 5, ip))
            }
            4 | 7 => {
                // DECLINE / RELEASE : le bail disparaît.
                if self.leases.remove(&r.mac).is_some() {
                    self.dirty = true;
                }
                None
            }
            _ => None,
        }
    }

    fn base(&self, r: &Req, kind: u8, yiaddr: Ipv4Addr) -> Vec<u8> {
        let mut o = vec![0u8; 240];
        o[0] = 2;
        o[1] = 1;
        o[2] = 6;
        o[4..8].copy_from_slice(&r.xid);
        o[10..12].copy_from_slice(&r.flags);
        o[16..20].copy_from_slice(&yiaddr.octets());
        o[20..24].copy_from_slice(&self.addr.gateway().octets());
        o[28..34].copy_from_slice(&r.mac);
        o[236..240].copy_from_slice(&MAGIC);
        o.extend_from_slice(&[53, 1, kind, 54, 4]);
        o.extend_from_slice(&self.addr.gateway().octets());
        o
    }

    fn reply(&self, r: &Req, kind: u8, ip: Ipv4Addr) -> Vec<u8> {
        let mut o = self.base(r, kind, ip);
        let mut opt = |code: u8, data: &[u8]| {
            o.push(code);
            o.push(data.len() as u8);
            o.extend_from_slice(data);
        };
        opt(51, &(LEASE_SECS as u32).to_be_bytes());
        opt(58, &((LEASE_SECS / 2) as u32).to_be_bytes());
        opt(59, &((LEASE_SECS * 7 / 8) as u32).to_be_bytes());
        opt(1, &[255, 255, 255, 0]);
        if self.nat {
            opt(3, &self.addr.gateway().octets());
        }
        opt(6, &self.addr.dns().octets());
        opt(15, DOMAIN.as_bytes());
        opt(28, &self.addr.broadcast().octets());
        opt(26, &1500u16.to_be_bytes());
        o.push(255);
        o
    }

    fn nak(&self, r: &Req) -> Vec<u8> {
        let mut o = self.base(r, 6, Ipv4Addr::UNSPECIFIED);
        o.push(255);
        o
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::def::NetKind;

    pub fn request(
        kind: u8,
        mac: Mac,
        xid: u8,
        requested: Option<Ipv4Addr>,
        host: Option<&str>,
    ) -> Vec<u8> {
        let mut b = vec![0u8; 240];
        b[0] = 1;
        b[1] = 1;
        b[2] = 6;
        b[4..8].copy_from_slice(&[0xde, 0xad, 0xbe, xid]);
        b[28..34].copy_from_slice(&mac);
        b[236..240].copy_from_slice(&MAGIC);
        b.extend_from_slice(&[53, 1, kind]);
        if let Some(r) = requested {
            b.extend_from_slice(&[50, 4]);
            b.extend_from_slice(&r.octets());
        }
        if let Some(h) = host {
            b.push(12);
            b.push(h.len() as u8);
            b.extend_from_slice(h.as_bytes());
        }
        b.push(255);
        b
    }

    pub fn reply_kind(r: &[u8]) -> u8 {
        r[240..]
            .windows(3)
            .find(|w| w[0] == 53 && w[1] == 1)
            .map(|w| w[2])
            .unwrap()
    }
    pub fn yiaddr(r: &[u8]) -> Ipv4Addr {
        Ipv4Addr::new(r[16], r[17], r[18], r[19])
    }

    fn server() -> DhcpServer {
        DhcpServer::new(&NetworkDef::new("t", NetKind::Shared, "10.0.2.0/24", true)).unwrap()
    }
    const A: Mac = [0x52, 0x54, 0, 0, 0, 1];
    const B: Mac = [0x52, 0x54, 0, 0, 0, 2];
    const NOW: u64 = 1_000_000;

    #[test]
    fn discover_offer_request_ack() {
        let mut s = server();
        let o = s
            .handle(&request(1, A, 1, None, Some("PC-A")), NOW)
            .unwrap();
        assert_eq!(reply_kind(&o), 2);
        assert_eq!(yiaddr(&o), Ipv4Addr::new(10, 0, 2, 100));
        assert_eq!(&o[4..8], &[0xde, 0xad, 0xbe, 1], "xid");
        assert!(
            o[240..].windows(6).any(|w| w == [6, 4, 10, 0, 2, 3]),
            "DNS .3"
        );
        assert!(
            o[240..].windows(6).any(|w| w == [3, 4, 10, 0, 2, 2]),
            "routeur .2"
        );
        assert!(o[240..].windows(2).any(|w| w == [15, 10]), "domaine");
        assert!(s.lease_of(&A, NOW).is_none(), "pas de bail avant REQUEST");
        let a = s
            .handle(&request(3, A, 1, Some(yiaddr(&o)), Some("PC-A")), NOW)
            .unwrap();
        assert_eq!(reply_kind(&a), 5);
        let l = s.lease_of(&A, NOW).unwrap();
        assert_eq!(
            (l.ip, l.hostname.as_deref()),
            (Ipv4Addr::new(10, 0, 2, 100), Some("pc-a"))
        );
        assert!(s.take_dirty());
        assert!(!s.take_dirty());
    }

    #[test]
    fn deux_clients_deux_adresses_et_stabilite() {
        let mut s = server();
        let ip = |s: &mut DhcpServer, m: Mac| {
            let o = s.handle(&request(1, m, 1, None, None), NOW).unwrap();
            let ip = yiaddr(&o);
            s.handle(&request(3, m, 1, Some(ip), None), NOW).unwrap();
            ip
        };
        let (a, b) = (ip(&mut s, A), ip(&mut s, B));
        assert_ne!(a, b);
        assert_eq!(ip(&mut s, A), a, "même MAC, même adresse");
        // Redémarrage du serveur : les baux importés redonnent la même adresse.
        let ex = s.export();
        let mut s2 = server();
        s2.import(&ex, NOW);
        assert_eq!(ip(&mut s2, B), b);
    }

    #[test]
    fn reservation_respectee() {
        let mut def = NetworkDef::new("t", NetKind::Shared, "10.0.2.0/24", true);
        def.reservations
            .insert(mac_to_string(&B), Ipv4Addr::new(10, 0, 2, 50));
        let mut s = DhcpServer::new(&def).unwrap();
        let o = s.handle(&request(1, B, 1, None, None), NOW).unwrap();
        assert_eq!(yiaddr(&o), Ipv4Addr::new(10, 0, 2, 50));
        // Un autre client ne reçoit jamais l'adresse réservée, même s'il la demande.
        let o = s
            .handle(
                &request(1, A, 1, Some(Ipv4Addr::new(10, 0, 2, 50)), None),
                NOW,
            )
            .unwrap();
        assert_ne!(yiaddr(&o), Ipv4Addr::new(10, 0, 2, 50));
        let nak = s
            .handle(
                &request(3, A, 1, Some(Ipv4Addr::new(10, 0, 2, 50)), None),
                NOW,
            )
            .unwrap();
        assert_eq!(reply_kind(&nak), 6);
    }

    #[test]
    fn reservation_posterieure_a_un_bail_donne_nak_puis_nouvelle_adresse() {
        let mut s = server();
        let o = s.handle(&request(1, A, 1, None, None), NOW).unwrap();
        s.handle(&request(3, A, 1, Some(yiaddr(&o)), None), NOW)
            .unwrap();
        let mut def = NetworkDef::new("t", NetKind::Shared, "10.0.2.0/24", true);
        def.reservations
            .insert(mac_to_string(&A), Ipv4Addr::new(10, 0, 2, 60));
        s.set_reservations(&def);
        let nak = s
            .handle(&request(3, A, 2, Some(yiaddr(&o)), None), NOW)
            .unwrap();
        assert_eq!(reply_kind(&nak), 6);
        let o2 = s.handle(&request(1, A, 3, None, None), NOW).unwrap();
        assert_eq!(yiaddr(&o2), Ipv4Addr::new(10, 0, 2, 60));
    }

    #[test]
    fn release_expiration_et_pool_epuise() {
        let mut s = server();
        let o = s.handle(&request(1, A, 1, None, None), NOW).unwrap();
        s.handle(&request(3, A, 1, Some(yiaddr(&o)), None), NOW)
            .unwrap();
        assert!(s.lease_of(&A, NOW + LEASE_SECS + 1).is_none());
        assert!(s.handle(&request(7, A, 1, None, None), NOW).is_none());
        assert!(s.lease_of(&A, NOW).is_none());
        // Pool de 100 adresses.
        for n in 0..100u8 {
            let m = [0x52, 0x54, 1, 0, 0, n];
            let o = s.handle(&request(1, m, 1, None, None), NOW).unwrap();
            s.handle(&request(3, m, 1, Some(yiaddr(&o)), None), NOW)
                .unwrap();
        }
        assert!(
            s.handle(&request(1, [9; 6], 1, None, None), NOW).is_none(),
            "pool épuisé"
        );
    }

    #[test]
    fn reseau_interne_sans_routeur_et_requetes_invalides() {
        let mut s = DhcpServer::new(&NetworkDef::new(
            "i",
            NetKind::Internal,
            "10.0.3.0/24",
            true,
        ))
        .unwrap();
        let o = s.handle(&request(1, A, 1, None, None), NOW).unwrap();
        assert!(
            !o[240..].windows(2).any(|w| w == [3, 4]),
            "pas de routeur sans NAT"
        );
        assert!(s.handle(&[0u8; 10], NOW).is_none());
        let mut bad = request(1, A, 1, None, None);
        bad[236] = 0;
        assert!(s.handle(&bad, NOW).is_none());
    }
}
