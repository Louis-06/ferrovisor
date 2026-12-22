//! Réseau utilisateur historique (mode `--net user`) : une carte, 10.0.2.0/24, DHCP fixe.
//!
//! Le NAT lui-même (ARP, UDP, TCP terminé localement, ICMP, `guestfwd`) vit dans la crate
//! `fv-net` ([`fv_net::nat`]), partagée avec les réseaux Partagés de `fv-netd`. Ce module ne
//! garde que ce qui est propre au mode historique, inchangé : adresses fixes (invité 10.0.2.15,
//! passerelle 10.0.2.2, DNS 10.0.2.3) et serveur DHCP à adresse unique.

use std::net::Ipv4Addr;
use std::sync::mpsc::Receiver;

pub use fv_net::nat::{host_resolver, FrameQueue, GuestFwd};
use fv_net::nat::{Nat, NatConfig};

pub const GUEST_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
pub const GATEWAY_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
pub const DNS_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);
/// Adresse MAC de la carte de l'invité (annoncée par le périphérique virtio-net).
pub const GUEST_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
/// Adresse MAC de la passerelle et du DNS.
pub const GATEWAY_MAC: [u8; 6] = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];

// ---- DHCP -----------------------------------------------------------------------------------

/// Réponse DHCP (offre ou acquittement) à une requête BOOTP de l'invité.
fn dhcp_reply(req: &[u8]) -> Option<Vec<u8>> {
    if req.len() < 240 || req[0] != 1 || req[236..240] != [0x63, 0x82, 0x53, 0x63] {
        return None;
    }
    let mut kind = 0u8;
    let mut i = 240;
    while i < req.len() {
        match req[i] {
            0 => i += 1,
            255 => break,
            opt => {
                let len = usize::from(*req.get(i + 1)?);
                if opt == 53 && len == 1 {
                    kind = *req.get(i + 2)?;
                }
                i += 2 + len;
            }
        }
    }
    let reply_kind = match kind {
        1 => 2, // DISCOVER -> OFFER
        3 => 5, // REQUEST -> ACK
        _ => return None,
    };
    let mut r = vec![0u8; 240];
    r[0] = 2;
    r[1] = 1;
    r[2] = 6;
    r[4..8].copy_from_slice(&req[4..8]); // xid
    r[10..12].copy_from_slice(&req[10..12]); // flags
    r[16..20].copy_from_slice(&GUEST_IP.octets()); // yiaddr
    r[20..24].copy_from_slice(&GATEWAY_IP.octets()); // siaddr
    r[28..44].copy_from_slice(&req[28..44]); // chaddr
    r[236..240].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]);
    let mut opt = |code: u8, data: &[u8]| {
        r.push(code);
        r.push(data.len() as u8);
        r.extend_from_slice(data);
    };
    opt(53, &[reply_kind]);
    opt(54, &GATEWAY_IP.octets());
    opt(51, &86400u32.to_be_bytes());
    opt(58, &43200u32.to_be_bytes());
    opt(59, &75600u32.to_be_bytes());
    opt(1, &[255, 255, 255, 0]);
    opt(3, &GATEWAY_IP.octets());
    opt(6, &DNS_IP.octets());
    opt(28, &[10, 0, 2, 255]);
    opt(26, &1500u16.to_be_bytes());
    r.push(255);
    Some(r)
}

/// NAT du mode historique : [`Nat`] configuré pour un seul invité (10.0.2.15) avec le DHCP fixe.
pub struct Slirp {
    nat: Nat,
}

impl Slirp {
    pub fn new(out: FrameQueue, notify: Box<dyn Fn() + Send>, dns_upstream: Ipv4Addr) -> Self {
        let cfg = NatConfig {
            gateway_ip: GATEWAY_IP,
            gateway_mac: GATEWAY_MAC,
            dns_ip: DNS_IP,
            broadcast: Ipv4Addr::new(10, 0, 2, 255),
            extra_ips: Vec::new(),
            arp_whole_subnet: Some([10, 0, 2]),
            only_src: Some(GUEST_IP),
            subnet: None,
            dns_upstream,
            fast: false,
        };
        let mut nat = Nat::new(cfg, out, notify);
        nat.set_dhcp_handler(Box::new(dhcp_reply));
        Self { nat }
    }

    /// Ajoute une redirection invité → commande de l'hôte.
    pub fn add_guestfwd(&mut self, fwd: GuestFwd) {
        self.nat.add_guestfwd(fwd);
    }

    pub fn handle_guest_frame(&mut self, frame: &[u8]) {
        self.nat.handle_guest_frame(frame);
    }

    /// Voir [`Nat::poll_once`].
    pub fn poll_once(&mut self, wake_fd: Option<i32>, timeout_ms: i32) -> bool {
        self.nat.poll_once(wake_fd, timeout_ms)
    }

    /// Fil principal : traite les trames de l'invité et les sockets de l'hôte jusqu'à la
    /// fermeture du canal.
    pub fn run(self, frames: Receiver<Vec<u8>>, wake: std::os::unix::net::UnixStream) {
        self.nat.run(frames, wake);
    }
}

#[cfg(test)]
mod tests {
    // Le NAT est testé dans `fv-net` ; ici, le comportement propre au mode historique (adresses
    // fixes, DHCP à adresse unique, ARP sur tout le /24, une seule source admise).
    use super::*;
    use fv_net::nat::{F_ACK, F_PSH, F_SYN};
    use fv_net::pkt::*;
    use fv_net::testkit::*;
    use std::net::UdpSocket;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    fn new_slirp() -> (Slirp, FrameQueue) {
        let q: FrameQueue = Arc::<Mutex<_>>::default();
        let s = Slirp::new(q.clone(), Box::new(|| {}), Ipv4Addr::LOCALHOST);
        (s, q)
    }

    fn guest_eth(ethertype: u16, body: &[u8]) -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(&GATEWAY_MAC);
        f.extend_from_slice(&GUEST_MAC);
        f.extend_from_slice(&ethertype.to_be_bytes());
        f.extend_from_slice(body);
        f
    }

    fn guest_ip(src: Ipv4Addr, dst: Ipv4Addr, proto: u8, l4: &[u8]) -> Vec<u8> {
        build_ip_frame(GATEWAY_MAC, GUEST_MAC, 1, src, dst, proto, l4)
    }

    #[test]
    fn arp_passerelle_repond_pas_a_l_invite() {
        let (mut s, q) = new_slirp();
        let mut a = vec![0, 1, 8, 0, 6, 4, 0, 1];
        a.extend_from_slice(&GUEST_MAC);
        a.extend_from_slice(&GUEST_IP.octets());
        a.extend_from_slice(&[0; 6]);
        a.extend_from_slice(&GATEWAY_IP.octets());
        s.handle_guest_frame(&guest_eth(ETH_ARP, &a));
        let r = take(&q);
        assert_eq!(r.len(), 1);
        assert_eq!(&r[0][22..28], &GATEWAY_MAC, "MAC émettrice");
        assert_eq!(&r[0][28..32], &GATEWAY_IP.octets());
        // Tout le /24 répond (comportement historique), sauf l'invité (détection de doublon).
        let mut a = vec![0, 1, 8, 0, 6, 4, 0, 1];
        a.extend_from_slice(&GUEST_MAC);
        a.extend_from_slice(&GUEST_IP.octets());
        a.extend_from_slice(&[0; 6]);
        a.extend_from_slice(&[10, 0, 2, 77]);
        s.handle_guest_frame(&guest_eth(ETH_ARP, &a));
        assert_eq!(take(&q).len(), 1);
        let mut a = vec![0, 1, 8, 0, 6, 4, 0, 1];
        a.extend_from_slice(&GUEST_MAC);
        a.extend_from_slice(&[0; 4]);
        a.extend_from_slice(&[0; 6]);
        a.extend_from_slice(&GUEST_IP.octets());
        s.handle_guest_frame(&guest_eth(ETH_ARP, &a));
        assert!(take(&q).is_empty());
    }

    #[test]
    fn dhcp_offre_et_acquittement() {
        let (mut s, q) = new_slirp();
        for (kind, reply) in [(1u8, 2u8), (3, 5)] {
            let mut b = vec![0u8; 240];
            b[0] = 1;
            b[1] = 1;
            b[2] = 6;
            b[4..8].copy_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
            b[28..34].copy_from_slice(&GUEST_MAC);
            b[236..240].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]);
            b.extend_from_slice(&[53, 1, kind, 255]);
            let udp = build_udp(Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, 68, 67, &b);
            s.handle_guest_frame(&guest_ip(
                Ipv4Addr::UNSPECIFIED,
                Ipv4Addr::BROADCAST,
                PROTO_UDP,
                &udp,
            ));
            let r = take(&q);
            assert_eq!(r.len(), 1);
            assert_eq!(&r[0][0..6], &[0xff; 6]);
            let ip = parse_ip(&r[0]).unwrap();
            let d = &ip.payload[8..];
            assert_eq!(&d[4..8], &[0xde, 0xad, 0xbe, 0xef]);
            assert_eq!(&d[16..20], &GUEST_IP.octets());
            assert!(d[240..].windows(3).any(|w| w == [53, 1, reply]));
            assert!(d[240..].windows(6).any(|w| w == [6, 4, 10, 0, 2, 3]), "DNS");
        }
    }

    #[test]
    fn source_usurpee_abandonnee() {
        let (mut s, q) = new_slirp();
        let mut icmp = vec![8u8, 0, 0, 0, 0, 1, 0, 1];
        let c = checksum(&icmp);
        icmp[2..4].copy_from_slice(&c.to_be_bytes());
        s.handle_guest_frame(&guest_ip(
            Ipv4Addr::new(10, 0, 2, 99),
            GATEWAY_IP,
            PROTO_ICMP,
            &icmp,
        ));
        assert!(take(&q).is_empty());
        s.handle_guest_frame(&guest_ip(GUEST_IP, GATEWAY_IP, PROTO_ICMP, &icmp));
        assert_eq!(take(&q).len(), 1);
    }

    #[test]
    fn udp_relaye_et_reponse() {
        let srv = UdpSocket::bind("127.0.0.1:0").unwrap();
        srv.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let port = srv.local_addr().unwrap().port();
        let (mut s, q) = new_slirp();
        // Le Mac se joint par l'adresse de la passerelle (127.0.0.1 direct est refusé).
        let udp = build_udp(GUEST_IP, GATEWAY_IP, 40000, port, b"question");
        s.handle_guest_frame(&guest_ip(GUEST_IP, GATEWAY_IP, PROTO_UDP, &udp));
        let mut b = [0u8; 64];
        let (n, from) = srv.recv_from(&mut b).unwrap();
        assert_eq!(&b[..n], b"question");
        srv.send_to(b"reponse", from).unwrap();
        let r = pump(
            || {
                s.poll_once(None, 10);
            },
            &q,
            |f| !f.is_empty(),
        );
        let ip = parse_ip(&r[0]).unwrap();
        assert_eq!((ip.src, ip.dst), (GATEWAY_IP, GUEST_IP));
        assert_eq!(&ip.payload[8..], b"reponse");
        assert_eq!(&r[0][0..6], &GUEST_MAC);
    }

    #[test]
    fn guestfwd_historique_lance_la_commande() {
        let (mut s, q) = new_slirp();
        let smb = Ipv4Addr::new(10, 0, 2, 4);
        s.add_guestfwd(GuestFwd::parse("10.0.2.4:445=/bin/cat").unwrap());
        let (gsport, gisn) = (50100u16, 5000u32);
        s.handle_guest_frame(&guest_ip(
            GUEST_IP,
            smb,
            PROTO_TCP,
            &tcp_seg(gsport, 445, gisn, 0, F_SYN, &[]),
        ));
        let r = pump(
            || {
                s.poll_once(None, 10);
            },
            &q,
            |f| !f.is_empty(),
        );
        let (iss, ack, flags, _) = tcp_of(&r[0]);
        assert_eq!((flags, ack), (F_SYN | F_ACK, gisn + 1));
        s.handle_guest_frame(&guest_ip(
            GUEST_IP,
            smb,
            PROTO_TCP,
            &tcp_seg(gsport, 445, gisn + 1, iss + 1, F_ACK | F_PSH, b"ping-smb"),
        ));
        let r = pump(
            || {
                s.poll_once(None, 10);
            },
            &q,
            |f| f.iter().any(|x| tcp_of(x).3 == b"ping-smb"),
        );
        assert!(r.iter().any(|x| tcp_of(x).3 == b"ping-smb"));
    }
}
