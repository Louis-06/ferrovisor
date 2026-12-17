//! Utilitaires de paquets Ethernet / IPv4 / UDP partagés par le NAT, le DHCP, le DNS et le
//! commutateur (sommes de contrôle, analyse et construction de trames).

use std::net::Ipv4Addr;

pub type Mac = [u8; 6];

pub const BROADCAST_MAC: Mac = [0xff; 6];
pub const ETH_ARP: u16 = 0x0806;
pub const ETH_IP: u16 = 0x0800;
pub const PROTO_ICMP: u8 = 1;
pub const PROTO_TCP: u8 = 6;
pub const PROTO_UDP: u8 = 17;

pub fn sum16(data: &[u8], mut acc: u32) -> u32 {
    let mut chunks = data.chunks_exact(2);
    for c in &mut chunks {
        acc += u32::from(u16::from_be_bytes([c[0], c[1]]));
    }
    if let [last] = chunks.remainder() {
        acc += u32::from(*last) << 8;
    }
    acc
}

pub fn fold(mut acc: u32) -> u16 {
    while acc >> 16 != 0 {
        acc = (acc & 0xffff) + (acc >> 16);
    }
    !(acc as u16)
}

pub fn checksum(data: &[u8]) -> u16 {
    fold(sum16(data, 0))
}

pub fn l4_checksum(src: Ipv4Addr, dst: Ipv4Addr, proto: u8, seg: &[u8]) -> u16 {
    let mut acc = sum16(&src.octets(), 0);
    acc = sum16(&dst.octets(), acc);
    acc += u32::from(proto) + seg.len() as u32;
    fold(sum16(seg, acc))
}

pub fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}
pub fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
pub fn ip4(b: &[u8], o: usize) -> Ipv4Addr {
    Ipv4Addr::new(b[o], b[o + 1], b[o + 2], b[o + 3])
}

/// Différence signée de numéros de séquence.
pub fn seq_diff(a: u32, b: u32) -> i32 {
    a.wrapping_sub(b) as i32
}

/// Adresse MAC de destination d'une trame Ethernet.
pub fn eth_dst(frame: &[u8]) -> Option<Mac> {
    frame.get(0..6)?.try_into().ok()
}

/// Adresse MAC source d'une trame Ethernet.
pub fn eth_src(frame: &[u8]) -> Option<Mac> {
    frame.get(6..12)?.try_into().ok()
}

/// Diffusion ou multicast (bit de groupe de l'adresse de destination).
pub fn is_multicast(mac: &Mac) -> bool {
    mac[0] & 1 != 0
}

/// Datagramme IPv4 analysé (sans copie).
pub struct Ip<'a> {
    pub src: Ipv4Addr,
    pub dst: Ipv4Addr,
    pub proto: u8,
    pub payload: &'a [u8],
}

pub fn parse_ip(frame: &[u8]) -> Option<Ip<'_>> {
    if frame.len() < 34 || be16(frame, 12) != ETH_IP {
        return None;
    }
    let b = &frame[14..];
    if b[0] >> 4 != 4 {
        return None;
    }
    let ihl = usize::from(b[0] & 0xf) * 4;
    let total = usize::from(be16(b, 2));
    if ihl < 20 || total < ihl || b.len() < total {
        return None;
    }
    // Fragments : non pris en charge.
    if be16(b, 6) & 0x3fff != 0 {
        return None;
    }
    Some(Ip {
        src: ip4(b, 12),
        dst: ip4(b, 16),
        proto: b[9],
        payload: &b[ihl..total],
    })
}

/// Trame Ethernet + IPv4.
/// Adresse IPv4 de l'expéditeur d'une trame (ARP ou IPv4) émise par la carte `mac`, si elle est
/// utilisable : pas 0.0.0.0 (DHCP, sonde ARP), ni diffusion, multicast, loopback ou lien-local
/// (169.254/16, adresse que Windows s'attribue faute de DHCP). Sert à connaître l'adresse d'une VM
/// sur un réseau sans bail (pont, hôte seul).
pub fn learn_source_ip(frame: &[u8], mac: &Mac) -> Option<Ipv4Addr> {
    if frame.len() < 34 || eth_src(frame)? != *mac {
        return None;
    }
    let ip = match be16(frame, 12) {
        // ARP Ethernet/IPv4 : adresse du « sender » seulement si c'est bien la MAC de la carte.
        ETH_ARP if frame.len() >= 42 && be16(frame, 14) == 1 && be16(frame, 16) == ETH_IP => {
            if frame[22..28] != mac[..] {
                return None;
            }
            ip4(frame, 28)
        }
        ETH_IP => parse_ip(frame)?.src,
        _ => return None,
    };
    let o = ip.octets();
    let unusable = ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_loopback()
        || (o[0] == 169 && o[1] == 254)
        || o[0] >= 240;
    (!unusable).then_some(ip)
}

pub fn build_ip_frame(
    dst_mac: Mac,
    src_mac: Mac,
    id: u16,
    src: Ipv4Addr,
    dst: Ipv4Addr,
    proto: u8,
    l4: &[u8],
) -> Vec<u8> {
    let mut f = Vec::with_capacity(34 + l4.len());
    f.extend_from_slice(&dst_mac);
    f.extend_from_slice(&src_mac);
    f.extend_from_slice(&ETH_IP.to_be_bytes());
    let mut ip = [0u8; 20];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&((20 + l4.len()) as u16).to_be_bytes());
    ip[4..6].copy_from_slice(&id.to_be_bytes());
    ip[6] = 0x40; // DF
    ip[8] = 64;
    ip[9] = proto;
    ip[12..16].copy_from_slice(&src.octets());
    ip[16..20].copy_from_slice(&dst.octets());
    let c = checksum(&ip);
    ip[10..12].copy_from_slice(&c.to_be_bytes());
    f.extend_from_slice(&ip);
    f.extend_from_slice(l4);
    f
}

pub fn build_udp(src: Ipv4Addr, dst: Ipv4Addr, sport: u16, dport: u16, data: &[u8]) -> Vec<u8> {
    let mut u = Vec::with_capacity(8 + data.len());
    u.extend_from_slice(&sport.to_be_bytes());
    u.extend_from_slice(&dport.to_be_bytes());
    u.extend_from_slice(&((8 + data.len()) as u16).to_be_bytes());
    u.extend_from_slice(&[0, 0]);
    u.extend_from_slice(data);
    let mut c = l4_checksum(src, dst, PROTO_UDP, &u);
    if c == 0 {
        c = 0xffff;
    }
    u[6..8].copy_from_slice(&c.to_be_bytes());
    u
}

/// Réponse ARP (`op` 2) de `owner_mac`/`owner_ip` vers le demandeur.
pub fn build_arp_reply(
    owner_mac: Mac,
    owner_ip: Ipv4Addr,
    req_mac: Mac,
    req_ip: [u8; 4],
) -> Vec<u8> {
    let mut r = Vec::with_capacity(42);
    r.extend_from_slice(&req_mac);
    r.extend_from_slice(&owner_mac);
    r.extend_from_slice(&ETH_ARP.to_be_bytes());
    r.extend_from_slice(&[0, 1, 8, 0, 6, 4, 0, 2]);
    r.extend_from_slice(&owner_mac);
    r.extend_from_slice(&owner_ip.octets());
    r.extend_from_slice(&req_mac);
    r.extend_from_slice(&req_ip);
    r
}

/// Datagramme UDP d'une trame (`src_port`, `dst_port`, données) si c'en est un.
pub fn parse_udp<'a>(ip: &Ip<'a>) -> Option<(u16, u16, &'a [u8])> {
    if ip.proto != PROTO_UDP || ip.payload.len() < 8 {
        return None;
    }
    let u = ip.payload;
    let len = usize::from(be16(u, 4)).clamp(8, u.len());
    Some((be16(u, 0), be16(u, 2), &u[8..len]))
}

/// Adresse MAC au format `aa:bb:cc:dd:ee:ff` (minuscules).
pub fn mac_to_string(m: &Mac) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        m[0], m[1], m[2], m[3], m[4], m[5]
    )
}

/// Analyse `aa:bb:cc:dd:ee:ff` (ou avec des `-`).
pub fn parse_mac(s: &str) -> Option<Mac> {
    let mut out = [0u8; 6];
    let mut n = 0;
    for part in s.trim().split([':', '-']) {
        if n >= 6 || part.len() != 2 {
            return None;
        }
        out[n] = u8::from_str_radix(part, 16).ok()?;
        n += 1;
    }
    (n == 6).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn somme_ip_connue() {
        let h = [
            0x45, 0x00, 0x00, 0x73, 0x00, 0x00, 0x40, 0x00, 0x40, 0x11, 0x00, 0x00, 0xc0, 0xa8,
            0x00, 0x01, 0xc0, 0xa8, 0x00, 0xc7,
        ];
        assert_eq!(checksum(&h), 0xb861);
    }

    #[test]
    fn mac_aller_retour() {
        let m = parse_mac("52:54:00:ab:CD:ef").unwrap();
        assert_eq!(mac_to_string(&m), "52:54:00:ab:cd:ef");
        assert_eq!(parse_mac("52-54-00-ab-cd-ef"), Some(m));
        assert!(parse_mac("52:54:00:ab:cd").is_none());
        assert!(parse_mac("52:54:00:ab:cd:ef:01").is_none());
        assert!(parse_mac("zz:54:00:ab:cd:ef").is_none());
    }

    #[test]
    fn trame_udp_aller_retour() {
        let (a, b) = (Ipv4Addr::new(10, 0, 2, 15), Ipv4Addr::new(10, 0, 2, 3));
        let udp = build_udp(a, b, 1234, 53, b"abc");
        let f = build_ip_frame([1; 6], [2; 6], 7, a, b, PROTO_UDP, &udp);
        let ip = parse_ip(&f).unwrap();
        assert_eq!((ip.src, ip.dst, ip.proto), (a, b, PROTO_UDP));
        assert_eq!(parse_udp(&ip), Some((1234, 53, &b"abc"[..])));
        assert_eq!(l4_checksum(a, b, PROTO_UDP, ip.payload), 0);
        assert_eq!(eth_dst(&f), Some([1; 6]));
        assert_eq!(eth_src(&f), Some([2; 6]));
    }
}
