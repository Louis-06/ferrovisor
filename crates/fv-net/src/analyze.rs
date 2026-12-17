//! Analyseur de trames (étape 15c) : Ethernet, ARP, IPv4, IPv6, ICMP/ICMPv6, TCP, UDP, DHCP, DNS,
//! HTTP/1.x, TLS (ClientHello), SMB2, QUIC (paquet initial).
//!
//! Règle d'or : **jamais de panique**. Toute lecture passe par des accesseurs qui renvoient
//! `None` hors limites ; une trame tronquée ou malformée donne un résumé « [tronqué] » et un
//! arbre partiel, jamais une erreur. Voir les tests (troncatures et mutations de chaque trame).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};

use crate::pkt::{mac_to_string, Mac};

// -- Accesseurs sûrs -------------------------------------------------------------------------

fn u8_at(b: &[u8], o: usize) -> Option<u8> {
    b.get(o).copied()
}
fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        b.get(o..o.checked_add(2)?)?.try_into().ok()?,
    ))
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        b.get(o..o.checked_add(4)?)?.try_into().ok()?,
    ))
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_be_bytes(
        b.get(o..o.checked_add(8)?)?.try_into().ok()?,
    ))
}
fn ip4_at(b: &[u8], o: usize) -> Option<Ipv4Addr> {
    let s: [u8; 4] = b.get(o..o.checked_add(4)?)?.try_into().ok()?;
    Some(Ipv4Addr::from(s))
}
fn ip6_at(b: &[u8], o: usize) -> Option<Ipv6Addr> {
    let s: [u8; 16] = b.get(o..o.checked_add(16)?)?.try_into().ok()?;
    Some(Ipv6Addr::from(s))
}
fn mac_at(b: &[u8], o: usize) -> Option<Mac> {
    b.get(o..o.checked_add(6)?)?.try_into().ok()
}
fn sub(b: &[u8], from: usize, len: usize) -> &[u8] {
    let s = from.min(b.len());
    let e = from.saturating_add(len).min(b.len());
    &b[s..e]
}

fn mac_label(m: &Mac) -> String {
    if *m == [0xff; 6] {
        "Broadcast".to_string()
    } else {
        mac_to_string(m)
    }
}

/// Texte d'octets affichables (le reste en `.`), au plus `max` caractères.
fn printable(b: &[u8], max: usize) -> String {
    b.iter()
        .take(max)
        .map(|c| {
            if (0x20..0x7f).contains(c) {
                *c as char
            } else {
                '.'
            }
        })
        .collect()
}

pub fn hex_encode(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push(H[usize::from(x >> 4)] as char);
        s.push(H[usize::from(x & 15)] as char);
    }
    s
}

pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    let v = s.as_bytes();
    let nib = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    v.chunks(2)
        .map(|p| Some(nib(p[0])? << 4 | nib(p[1])?))
        .collect()
}

/// Vidage hexadécimal classique : `0000  45 00 …  |E...|`.
pub fn hexdump(data: &[u8]) -> String {
    let mut out = String::new();
    for (i, chunk) in data.chunks(16).enumerate() {
        out.push_str(&format!("{:04x}  ", i * 16));
        for j in 0..16 {
            match chunk.get(j) {
                Some(b) => out.push_str(&format!("{b:02x} ")),
                None => out.push_str("   "),
            }
            if j == 7 {
                out.push(' ');
            }
        }
        out.push_str(" |");
        out.push_str(&printable(chunk, 16));
        out.push_str("|\n");
    }
    out
}

// -- Résultat --------------------------------------------------------------------------------

/// Nœud de l'arbre de détails ; `offset`/`len` délimitent les octets de la trame (surbrillance du
/// vidage hexadécimal).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeNode {
    pub label: String,
    pub offset: usize,
    pub len: usize,
    #[serde(default)]
    pub children: Vec<TreeNode>,
}

fn node(label: impl Into<String>, offset: usize, len: usize) -> TreeNode {
    TreeNode {
        label: label.into(),
        offset,
        len,
        children: vec![],
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dissection {
    /// Protocole le plus haut reconnu (« TCP », « DNS », « TLS », « ARP », …).
    pub proto: String,
    pub src: String,
    pub dst: String,
    /// Résumé d'une ligne.
    pub info: String,
    pub tree: Vec<TreeNode>,
    /// Trame tronquée ou incohérente (l'analyse s'est arrêtée à l'endroit du défaut).
    pub malformed: bool,
}

struct Ctx {
    proto: String,
    src: String,
    dst: String,
    info: String,
    tree: Vec<TreeNode>,
    malformed: bool,
    ttl: Option<u8>,
}

impl Ctx {
    fn layer(
        &mut self,
        res: Option<String>,
        default: &str,
        off: usize,
        len: usize,
        kids: Vec<TreeNode>,
    ) {
        let ok = res.is_some();
        let mut n = node(
            res.unwrap_or_else(|| format!("{default} [tronqué]")),
            off,
            len,
        );
        n.children = kids;
        self.tree.push(n);
        if !ok {
            self.malformed = true;
        }
    }
}

/// Analyse complète d'une trame Ethernet (résumé + arbre).
pub fn dissect(frame: &[u8]) -> Dissection {
    let mut c = Ctx {
        proto: "Ethernet".into(),
        src: String::new(),
        dst: String::new(),
        info: String::new(),
        tree: vec![],
        malformed: false,
        ttl: None,
    };
    ethernet(&mut c, frame);
    if c.malformed && !c.info.contains("[tronqué]") {
        c.info.push_str(" [tronqué]");
    }
    Dissection {
        proto: c.proto,
        src: c.src,
        dst: c.dst,
        info: c.info,
        tree: c.tree,
        malformed: c.malformed,
    }
}

// -- Ethernet --------------------------------------------------------------------------------

fn ethertype_name(t: u16) -> &'static str {
    match t {
        0x0800 => "IPv4",
        0x0806 => "ARP",
        0x86dd => "IPv6",
        0x8100 => "VLAN",
        0x88a8 => "QinQ",
        0x8847 => "MPLS",
        0x88cc => "LLDP",
        0x888e => "EAPOL",
        _ => "inconnu",
    }
}

fn ethernet(c: &mut Ctx, f: &[u8]) {
    let (Some(dst), Some(src)) = (mac_at(f, 0), mac_at(f, 6)) else {
        c.src = String::new();
        c.info = format!("Trame trop courte ({} octets)", f.len());
        c.malformed = true;
        c.tree.push(node("Ethernet [tronqué]", 0, f.len()));
        return;
    };
    c.src = mac_label(&src);
    c.dst = mac_label(&dst);
    let mut et = u16_at(f, 12);
    let mut kids = vec![
        node(format!("Destination : {}", mac_to_string(&dst)), 0, 6),
        node(format!("Source : {}", mac_to_string(&src)), 6, 6),
    ];
    let mut off = 14;
    let mut vlans = vec![];
    while matches!(et, Some(0x8100 | 0x88a8)) && vlans.len() < 2 {
        let Some(tci) = u16_at(f, off) else {
            et = None;
            break;
        };
        vlans.push(tci & 0x0fff);
        et = u16_at(f, off + 2);
        off += 4;
    }
    match et {
        Some(t) => kids.push(node(
            format!("Type : {} (0x{t:04x})", ethertype_name(t)),
            12,
            2,
        )),
        None => kids.push(node("Type : [tronqué]", 12, 2)),
    }
    for (i, v) in vlans.iter().enumerate() {
        kids.push(node(format!("VLAN {v}"), 14 + i * 4, 4));
    }
    let label = format!(
        "Ethernet II, source {}, destination {}",
        mac_to_string(&src),
        mac_to_string(&dst)
    );
    c.layer(et.map(|_| label), "Ethernet II", 0, off.min(f.len()), kids);
    let Some(et) = et else {
        c.info = "Trame tronquée".into();
        return;
    };
    let body = f.get(off..).unwrap_or(&[]);
    match et {
        0x0806 => arp(c, body, off),
        0x0800 => ipv4(c, body, off),
        0x86dd => ipv6(c, body, off),
        _ => {
            c.proto = ethertype_name(et).to_string();
            if c.proto == "inconnu" {
                c.proto = "Ethernet".into();
            }
            c.info = format!("EtherType 0x{et:04x}, {} octets", body.len());
        }
    }
}

// -- ARP -------------------------------------------------------------------------------------

fn arp(c: &mut Ctx, b: &[u8], off: usize) {
    c.proto = "ARP".into();
    let mut kids = vec![];
    let res = (|| {
        let hw = u16_at(b, 0)?;
        let pt = u16_at(b, 2)?;
        let hl = u8_at(b, 4)?;
        let pl = u8_at(b, 5)?;
        let op = u16_at(b, 6)?;
        kids.push(node(format!("Type de matériel : {hw}"), off, 2));
        kids.push(node(format!("Type de protocole : 0x{pt:04x}"), off + 2, 2));
        kids.push(node(
            format!(
                "Opération : {} ({op})",
                if op == 1 {
                    "requête"
                } else if op == 2 {
                    "réponse"
                } else {
                    "autre"
                }
            ),
            off + 6,
            2,
        ));
        if hl != 6 || pl != 4 {
            c.info = format!("ARP (matériel {hw}, tailles {hl}/{pl})");
            return Some("Address Resolution Protocol".to_string());
        }
        let sha = mac_at(b, 8)?;
        let spa = ip4_at(b, 14)?;
        let tha = mac_at(b, 18)?;
        let tpa = ip4_at(b, 24)?;
        kids.push(node(
            format!("Adresse MAC de l'émetteur : {}", mac_to_string(&sha)),
            off + 8,
            6,
        ));
        kids.push(node(
            format!("Adresse IP de l'émetteur : {spa}"),
            off + 14,
            4,
        ));
        kids.push(node(
            format!("Adresse MAC de la cible : {}", mac_to_string(&tha)),
            off + 18,
            6,
        ));
        kids.push(node(format!("Adresse IP de la cible : {tpa}"), off + 24, 4));
        c.info = match op {
            1 if spa == tpa => format!("ARP Announcement pour {spa}"),
            1 => format!("Qui a {tpa} ? Dites-le à {spa}"),
            2 => format!("{spa} est à {}", mac_to_string(&sha)),
            _ => format!("ARP opération {op}"),
        };
        Some(if op == 1 {
            format!("Address Resolution Protocol (requête) {spa} -> {tpa}")
        } else {
            "Address Resolution Protocol (réponse)".to_string()
        })
    })();
    if res.is_none() {
        c.info = "ARP [tronqué]".into();
    }
    c.layer(res, "Address Resolution Protocol", off, b.len(), kids);
}

// -- IPv4 / IPv6 ----------------------------------------------------------------------------

fn proto_name(p: u8) -> &'static str {
    match p {
        1 => "ICMP",
        2 => "IGMP",
        6 => "TCP",
        17 => "UDP",
        41 => "IPv6",
        47 => "GRE",
        50 => "ESP",
        58 => "ICMPv6",
        89 => "OSPF",
        132 => "SCTP",
        _ => "inconnu",
    }
}

fn ipv4(c: &mut Ctx, b: &[u8], off: usize) {
    c.proto = "IPv4".into();
    let mut kids = vec![];
    let mut l4: Option<(u8, usize, usize)> = None; // proto, début, fin (dans b)
    let mut frag_off = 0;
    let res = (|| {
        let v = u8_at(b, 0)?;
        if v >> 4 != 4 {
            c.info = format!("IPv4 : version {} incohérente", v >> 4);
            return None;
        }
        let ihl = usize::from(v & 15) * 4;
        let tos = u8_at(b, 1)?;
        let total = usize::from(u16_at(b, 2)?);
        let id = u16_at(b, 4)?;
        let ff = u16_at(b, 6)?;
        let ttl = u8_at(b, 8)?;
        let proto = u8_at(b, 9)?;
        let ck = u16_at(b, 10)?;
        let src = ip4_at(b, 12)?;
        let dst = ip4_at(b, 16)?;
        c.ttl = Some(ttl);
        c.src = src.to_string();
        c.dst = dst.to_string();
        kids.push(node(
            format!("Version : 4, longueur d'en-tête : {ihl} octets"),
            off,
            1,
        ));
        kids.push(node(
            format!(
                "Services différenciés : 0x{tos:02x} (DSCP {}, ECN {})",
                tos >> 2,
                tos & 3
            ),
            off + 1,
            1,
        ));
        kids.push(node(format!("Longueur totale : {total}"), off + 2, 2));
        kids.push(node(
            format!("Identification : 0x{id:04x} ({id})"),
            off + 4,
            2,
        ));
        let mut flags = vec![];
        if ff & 0x4000 != 0 {
            flags.push("Ne pas fragmenter");
        }
        if ff & 0x2000 != 0 {
            flags.push("Fragments suivants");
        }
        kids.push(node(
            format!(
                "Drapeaux : 0x{:x} {}",
                ff >> 13,
                if flags.is_empty() {
                    String::new()
                } else {
                    format!("({})", flags.join(", "))
                }
            ),
            off + 6,
            1,
        ));
        frag_off = usize::from(ff & 0x1fff) * 8;
        kids.push(node(
            format!("Décalage de fragment : {frag_off}"),
            off + 6,
            2,
        ));
        kids.push(node(format!("Durée de vie : {ttl}"), off + 8, 1));
        kids.push(node(
            format!("Protocole : {} ({proto})", proto_name(proto)),
            off + 9,
            1,
        ));
        kids.push(node(format!("Somme de contrôle : 0x{ck:04x}"), off + 10, 2));
        kids.push(node(format!("Source : {src}"), off + 12, 4));
        kids.push(node(format!("Destination : {dst}"), off + 16, 4));
        if ihl < 20 || total < ihl {
            c.info = format!("IPv4 : longueur d'en-tête {ihl} / totale {total} incohérente");
            return None;
        }
        let end = total.min(b.len());
        if ihl > b.len() {
            return None;
        }
        l4 = Some((proto, ihl, end.max(ihl)));
        c.info = format!("{src} -> {dst} protocole {}", proto_name(proto));
        if frag_off != 0 {
            c.info = format!(
                "Fragment IPv4 (protocole {}, décalage {frag_off})",
                proto_name(proto)
            );
        }
        if total > b.len() {
            c.malformed = true;
        }
        Some(format!(
            "Internet Protocol Version 4, source {src}, destination {dst}"
        ))
    })();
    let hdr = l4.map_or(b.len(), |(_, s, _)| s);
    c.layer(res, "Internet Protocol Version 4", off, hdr, kids);
    if let Some((proto, s, e)) = l4 {
        if frag_off != 0 {
            return;
        }
        l4_dispatch(c, proto, &b[s..e], off + s);
    }
}

fn ipv6(c: &mut Ctx, b: &[u8], off: usize) {
    c.proto = "IPv6".into();
    let mut kids = vec![];
    let mut l4: Option<(u8, usize, usize)> = None;
    let mut fragmented = false;
    let res = (|| {
        let w = u32_at(b, 0)?;
        if w >> 28 != 6 {
            c.info = format!("IPv6 : version {} incohérente", w >> 28);
            return None;
        }
        let plen = usize::from(u16_at(b, 4)?);
        let mut nh = u8_at(b, 6)?;
        let hop = u8_at(b, 7)?;
        let src = ip6_at(b, 8)?;
        let dst = ip6_at(b, 24)?;
        c.ttl = Some(hop);
        c.src = src.to_string();
        c.dst = dst.to_string();
        kids.push(node(
            format!(
                "Version : 6, classe de trafic : 0x{:02x}, étiquette de flux : 0x{:05x}",
                (w >> 20) & 0xff,
                w & 0xfffff
            ),
            off,
            4,
        ));
        kids.push(node(format!("Longueur des données : {plen}"), off + 4, 2));
        kids.push(node(
            format!("En-tête suivant : {} ({nh})", proto_name(nh)),
            off + 6,
            1,
        ));
        kids.push(node(format!("Limite de sauts : {hop}"), off + 7, 1));
        kids.push(node(format!("Source : {src}"), off + 8, 16));
        kids.push(node(format!("Destination : {dst}"), off + 24, 16));
        let mut pos = 40;
        let end = (40 + plen).min(b.len());
        // En-têtes d'extension (au plus 8).
        for _ in 0..8 {
            match nh {
                0 | 43 | 60 => {
                    let next = u8_at(b, pos)?;
                    let len = (usize::from(u8_at(b, pos + 1)?) + 1) * 8;
                    kids.push(node(
                        format!("En-tête d'extension {nh} ({len} octets)"),
                        off + pos,
                        len,
                    ));
                    nh = next;
                    pos += len;
                }
                44 => {
                    let next = u8_at(b, pos)?;
                    let fo = u16_at(b, pos + 2)?;
                    kids.push(node(
                        format!("En-tête de fragment (décalage {})", (fo >> 3) * 8),
                        off + pos,
                        8,
                    ));
                    if fo >> 3 != 0 {
                        fragmented = true;
                    }
                    nh = next;
                    pos += 8;
                }
                _ => break,
            }
            if pos > b.len() {
                return None;
            }
        }
        l4 = Some((nh, pos.min(end), end.max(pos.min(end))));
        c.info = format!("{src} -> {dst} protocole {}", proto_name(nh));
        if 40 + plen > b.len() {
            c.malformed = true;
        }
        Some(format!(
            "Internet Protocol Version 6, source {src}, destination {dst}"
        ))
    })();
    let hdr = l4.map_or(b.len(), |(_, s, _)| s);
    c.layer(res, "Internet Protocol Version 6", off, hdr, kids);
    if let Some((proto, s, e)) = l4 {
        if fragmented {
            c.info = format!("Fragment IPv6 (protocole {})", proto_name(proto));
            return;
        }
        l4_dispatch(c, proto, &b[s..e], off + s);
    }
}

fn l4_dispatch(c: &mut Ctx, proto: u8, b: &[u8], off: usize) {
    match proto {
        1 => icmp(c, b, off),
        6 => tcp(c, b, off),
        17 => udp(c, b, off),
        58 => icmpv6(c, b, off),
        _ => {
            c.proto = proto_name(proto).to_string();
            if c.proto == "inconnu" {
                c.proto = format!("IP/{proto}");
            }
            c.info = format!("{} octets de données (protocole {proto})", b.len());
        }
    }
}

// -- ICMP ------------------------------------------------------------------------------------

fn icmp(c: &mut Ctx, b: &[u8], off: usize) {
    c.proto = "ICMP".into();
    let mut kids = vec![];
    let res = (|| {
        let t = u8_at(b, 0)?;
        let code = u8_at(b, 1)?;
        let ck = u16_at(b, 2)?;
        let name = match (t, code) {
            (0, _) => "Réponse d'écho (ping)".to_string(),
            (8, _) => "Requête d'écho (ping)".to_string(),
            (3, 0) => "Destination inaccessible (réseau)".into(),
            (3, 1) => "Destination inaccessible (hôte)".into(),
            (3, 3) => "Destination inaccessible (port)".into(),
            (3, 4) => "Destination inaccessible (fragmentation requise)".into(),
            (3, n) => format!("Destination inaccessible (code {n})"),
            (5, _) => "Redirection".into(),
            (11, 0) => "Durée de vie dépassée".into(),
            (11, _) => "Temps de réassemblage dépassé".into(),
            (12, _) => "Problème de paramètre".into(),
            (n, k) => format!("Type {n}, code {k}"),
        };
        kids.push(node(format!("Type : {t} ({name})"), off, 1));
        kids.push(node(format!("Code : {code}"), off + 1, 1));
        kids.push(node(format!("Somme de contrôle : 0x{ck:04x}"), off + 2, 2));
        c.info = name;
        if t == 0 || t == 8 {
            let id = u16_at(b, 4)?;
            let sq = u16_at(b, 6)?;
            kids.push(node(format!("Identifiant : 0x{id:04x} ({id})"), off + 4, 2));
            kids.push(node(format!("Numéro de séquence : {sq}"), off + 6, 2));
            c.info = format!(
                "{}, id=0x{id:04x}, seq={sq}{}",
                c.info,
                c.ttl.map_or(String::new(), |t| format!(", ttl={t}"))
            );
        }
        Some("Internet Control Message Protocol".to_string())
    })();
    if res.is_none() {
        c.info = "ICMP [tronqué]".into();
    }
    c.layer(res, "Internet Control Message Protocol", off, b.len(), kids);
}

fn icmpv6(c: &mut Ctx, b: &[u8], off: usize) {
    c.proto = "ICMPv6".into();
    let mut kids = vec![];
    let res = (|| {
        let t = u8_at(b, 0)?;
        let code = u8_at(b, 1)?;
        let ck = u16_at(b, 2)?;
        let name = match t {
            1 => "Destination inaccessible".to_string(),
            2 => "Paquet trop grand".into(),
            3 => "Durée de vie dépassée".into(),
            4 => "Problème de paramètre".into(),
            128 => "Requête d'écho (ping)".into(),
            129 => "Réponse d'écho (ping)".into(),
            130 => "Requête MLD".into(),
            131 | 143 => "Rapport MLD".into(),
            132 => "Fin MLD".into(),
            133 => "Sollicitation de routeur".into(),
            134 => "Annonce de routeur".into(),
            135 => "Sollicitation de voisin".into(),
            136 => "Annonce de voisin".into(),
            137 => "Redirection".into(),
            n => format!("Type {n}"),
        };
        kids.push(node(format!("Type : {t} ({name})"), off, 1));
        kids.push(node(format!("Code : {code}"), off + 1, 1));
        kids.push(node(format!("Somme de contrôle : 0x{ck:04x}"), off + 2, 2));
        c.info = name;
        if t == 128 || t == 129 {
            let id = u16_at(b, 4)?;
            let sq = u16_at(b, 6)?;
            kids.push(node(
                format!("Identifiant : 0x{id:04x}, séquence : {sq}"),
                off + 4,
                4,
            ));
            c.info = format!("{}, id=0x{id:04x}, seq={sq}", c.info);
        } else if t == 135 || t == 136 {
            let target = ip6_at(b, 8)?;
            kids.push(node(format!("Adresse cible : {target}"), off + 8, 16));
            c.info = format!("{} pour {target}", c.info);
        }
        Some("Internet Control Message Protocol v6".to_string())
    })();
    if res.is_none() {
        c.info = "ICMPv6 [tronqué]".into();
    }
    c.layer(
        res,
        "Internet Control Message Protocol v6",
        off,
        b.len(),
        kids,
    );
}

// -- TCP -------------------------------------------------------------------------------------

pub const TCP_FIN: u8 = 0x01;
pub const TCP_SYN: u8 = 0x02;
pub const TCP_RST: u8 = 0x04;
pub const TCP_PSH: u8 = 0x08;
pub const TCP_ACK: u8 = 0x10;

pub fn tcp_flags_text(f: u16) -> String {
    let names = [
        (0x100, "NS"),
        (0x80, "CWR"),
        (0x40, "ECE"),
        (0x20, "URG"),
        (0x10, "ACK"),
        (0x08, "PSH"),
        (0x04, "RST"),
        (0x02, "SYN"),
        (0x01, "FIN"),
    ];
    let v: Vec<&str> = names
        .iter()
        .filter(|(m, _)| f & m != 0)
        .map(|(_, n)| *n)
        .collect();
    if v.is_empty() {
        "aucun".into()
    } else {
        v.join(", ")
    }
}

fn tcp(c: &mut Ctx, b: &[u8], off: usize) {
    c.proto = "TCP".into();
    let mut kids = vec![];
    let mut payload: Option<(usize, u16, u16)> = None;
    let res = (|| {
        let sp = u16_at(b, 0)?;
        let dp = u16_at(b, 2)?;
        let seq = u32_at(b, 4)?;
        let ack = u32_at(b, 8)?;
        let hl = usize::from(u8_at(b, 12)? >> 4) * 4;
        let flags = u16::from(u8_at(b, 12)? & 1) << 8 | u16::from(u8_at(b, 13)?);
        let win = u16_at(b, 14)?;
        let ck = u16_at(b, 16)?;
        let urg = u16_at(b, 18)?;
        if hl < 20 {
            c.info = format!("{sp} -> {dp} longueur d'en-tête TCP incohérente ({hl})");
            return None;
        }
        let dlen = b.len().saturating_sub(hl);
        c.src = format!("{}:{sp}", c.src);
        c.dst = format!("{}:{dp}", c.dst);
        kids.push(node(format!("Port source : {sp}"), off, 2));
        kids.push(node(format!("Port de destination : {dp}"), off + 2, 2));
        kids.push(node(format!("Numéro de séquence : {seq}"), off + 4, 4));
        kids.push(node(format!("Numéro d'acquittement : {ack}"), off + 8, 4));
        kids.push(node(
            format!("Longueur d'en-tête : {hl} octets"),
            off + 12,
            1,
        ));
        kids.push(node(
            format!("Drapeaux : 0x{flags:03x} ({})", tcp_flags_text(flags)),
            off + 12,
            2,
        ));
        kids.push(node(format!("Fenêtre : {win}"), off + 14, 2));
        kids.push(node(format!("Somme de contrôle : 0x{ck:04x}"), off + 16, 2));
        kids.push(node(format!("Pointeur d'urgence : {urg}"), off + 18, 2));
        // Options.
        let mut opts = vec![];
        let mut o = 20;
        let end = hl.min(b.len());
        while o < end {
            let k = b[o];
            if k == 0 {
                break;
            }
            if k == 1 {
                o += 1;
                continue;
            }
            let Some(l) = u8_at(b, o + 1).map(usize::from) else {
                break;
            };
            if l < 2 || o + l > end {
                break;
            }
            match k {
                2 => opts.push(format!("MSS={}", u16_at(b, o + 2).unwrap_or(0))),
                3 => opts.push(format!(
                    "WS={}",
                    1u32 << u8_at(b, o + 2).unwrap_or(0).min(14)
                )),
                4 => opts.push("SACK_PERM".to_string()),
                5 => opts.push("SACK".to_string()),
                8 => opts.push("TS".to_string()),
                _ => {}
            }
            o += l;
        }
        if !opts.is_empty() {
            kids.push(node(
                format!("Options : {}", opts.join(", ")),
                off + 20,
                end.saturating_sub(20),
            ));
        }
        let fl = tcp_flags_text(flags);
        let ackpart = if flags & u16::from(TCP_ACK) != 0 {
            format!(" Ack={ack}")
        } else {
            String::new()
        };
        c.info = format!(
            "{sp} -> {dp} [{fl}] Seq={seq}{ackpart} Win={win} Len={dlen}{}",
            if opts.is_empty() {
                String::new()
            } else {
                format!(" {}", opts.join(" "))
            }
        );
        if hl <= b.len() {
            payload = Some((hl, sp, dp));
        }
        Some(format!("Transmission Control Protocol, port source {sp}, destination {dp}, séq {seq}, len {dlen}"))
    })();
    c.layer(res, "Transmission Control Protocol", off, b.len(), kids);
    if let Some((hl, sp, dp)) = payload {
        let data = &b[hl..];
        if !data.is_empty() {
            tcp_app(c, data, off + hl, sp, dp);
        }
    }
}

fn tcp_app(c: &mut Ctx, d: &[u8], off: usize, sp: u16, dp: u16) {
    let is_port = |p: u16| sp == p || dp == p;
    if is_port(53) && d.len() > 2 {
        let l = usize::from(u16_at(d, 0).unwrap_or(0));
        if l + 2 <= d.len() || l > 11 {
            dns(c, &d[2..], off + 2, "DNS");
            return;
        }
    }
    if looks_http(d) {
        http(c, d, off);
        return;
    }
    if looks_tls(d) {
        tls(c, d, off);
        return;
    }
    if is_port(445) || is_port(139) {
        let (body, boff) = if d.first() == Some(&0) && d.len() > 4 {
            (&d[4..], off + 4)
        } else {
            (d, off)
        };
        if body.starts_with(&[0xfe, b'S', b'M', b'B']) {
            smb2(c, body, boff);
            return;
        }
        if body.starts_with(&[0xff, b'S', b'M', b'B']) {
            c.proto = "SMB".into();
            c.info = format!("SMB (v1) {} octets", body.len());
            c.tree
                .push(node("Server Message Block v1", boff, body.len()));
            return;
        }
    }
    // Reste : TCP avec données.
    c.info = format!("{} (données : {} octets)", c.info, d.len());
}

// -- UDP -------------------------------------------------------------------------------------

fn udp(c: &mut Ctx, b: &[u8], off: usize) {
    c.proto = "UDP".into();
    let mut kids = vec![];
    let mut app: Option<(u16, u16, usize)> = None;
    let res = (|| {
        let sp = u16_at(b, 0)?;
        let dp = u16_at(b, 2)?;
        let len = usize::from(u16_at(b, 4)?);
        let ck = u16_at(b, 6)?;
        c.src = format!("{}:{sp}", c.src);
        c.dst = format!("{}:{dp}", c.dst);
        kids.push(node(format!("Port source : {sp}"), off, 2));
        kids.push(node(format!("Port de destination : {dp}"), off + 2, 2));
        kids.push(node(format!("Longueur : {len}"), off + 4, 2));
        kids.push(node(format!("Somme de contrôle : 0x{ck:04x}"), off + 6, 2));
        c.info = format!("{sp} -> {dp} Len={}", len.saturating_sub(8));
        app = Some((sp, dp, len));
        Some(format!(
            "User Datagram Protocol, port source {sp}, destination {dp}"
        ))
    })();
    c.layer(res, "User Datagram Protocol", off, b.len().min(8), kids);
    let Some((sp, dp, len)) = app else { return };
    let end = if (8..=b.len()).contains(&len) {
        len
    } else {
        b.len()
    };
    let d = b.get(8..end).unwrap_or(&[]);
    let is_port = |p: u16| sp == p || dp == p;
    if d.is_empty() {
        return;
    }
    if is_port(53) {
        dns(c, d, off + 8, "DNS");
    } else if is_port(5353) {
        dns(c, d, off + 8, "mDNS");
    } else if is_port(5355) {
        dns(c, d, off + 8, "LLMNR");
    } else if (is_port(67) || is_port(68)) && d.len() >= 240 {
        dhcp(c, d, off + 8);
    } else if is_port(443) {
        quic(c, d, off + 8);
    }
}

// -- DNS -------------------------------------------------------------------------------------

fn dns_type(t: u16) -> String {
    match t {
        1 => "A",
        2 => "NS",
        5 => "CNAME",
        6 => "SOA",
        12 => "PTR",
        15 => "MX",
        16 => "TXT",
        28 => "AAAA",
        33 => "SRV",
        41 => "OPT",
        64 => "SVCB",
        65 => "HTTPS",
        255 => "ANY",
        n => return format!("TYPE{n}"),
    }
    .to_string()
}

/// Nom DNS (avec compression) ; renvoie le nom et l'offset qui suit le nom à la position d'origine.
fn dns_name(m: &[u8], start: usize) -> Option<(String, usize)> {
    let mut o = start;
    let mut end = None;
    let mut name = String::new();
    let mut jumps = 0;
    loop {
        let l = usize::from(u8_at(m, o)?);
        if l == 0 {
            o += 1;
            break;
        }
        if l & 0xc0 == 0xc0 {
            let p = (l & 0x3f) << 8 | usize::from(u8_at(m, o + 1)?);
            if end.is_none() {
                end = Some(o + 2);
            }
            jumps += 1;
            if jumps > 16 || p >= m.len() {
                return None;
            }
            o = p;
            continue;
        }
        if l > 63 {
            return None;
        }
        let lab = m.get(o + 1..o + 1 + l)?;
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(&String::from_utf8_lossy(lab));
        if name.len() > 255 {
            return None;
        }
        o += 1 + l;
    }
    Some((
        if name.is_empty() { ".".into() } else { name },
        end.unwrap_or(o),
    ))
}

/// (type, texte de la donnée, offset suivant)
fn dns_rr(m: &[u8], o: usize) -> Option<(String, u16, String, usize)> {
    let (name, mut o) = dns_name(m, o)?;
    let t = u16_at(m, o)?;
    let ttl = u32_at(m, o + 4)?;
    let rl = usize::from(u16_at(m, o + 8)?);
    o += 10;
    let rd = m.get(o..o + rl)?;
    let data = match t {
        1 if rl == 4 => ip4_at(rd, 0)?.to_string(),
        28 if rl == 16 => ip6_at(rd, 0)?.to_string(),
        2 | 5 | 12 => dns_name(m, o)?.0,
        15 => format!("{} {}", u16_at(rd, 0)?, dns_name(m, o + 2)?.0),
        33 => format!(
            "{} {} {} {}",
            u16_at(rd, 0)?,
            u16_at(rd, 2)?,
            u16_at(rd, 4)?,
            dns_name(m, o + 6)?.0
        ),
        16 => {
            let l = usize::from(u8_at(rd, 0)?);
            String::from_utf8_lossy(rd.get(1..1 + l)?).into_owned()
        }
        _ => format!("{rl} octets"),
    };
    Some((name, t, format!("{data} (TTL {ttl})"), o + rl))
}

fn dns(c: &mut Ctx, m: &[u8], off: usize, label: &str) {
    c.proto = label.into();
    let mut kids = vec![];
    let res = (|| {
        let id = u16_at(m, 0)?;
        let fl = u16_at(m, 2)?;
        let qd = usize::from(u16_at(m, 4)?);
        let an = usize::from(u16_at(m, 6)?);
        let ns = usize::from(u16_at(m, 8)?);
        let ar = usize::from(u16_at(m, 10)?);
        let resp = fl & 0x8000 != 0;
        let opcode = (fl >> 11) & 15;
        let rcode = fl & 15;
        kids.push(node(format!("Identifiant : 0x{id:04x}"), off, 2));
        kids.push(node(
            format!(
                "Drapeaux : 0x{fl:04x} ({}{}{}{})",
                if resp { "réponse" } else { "requête" },
                if fl & 0x0400 != 0 {
                    ", autoritaire"
                } else {
                    ""
                },
                if fl & 0x0100 != 0 {
                    ", récursion demandée"
                } else {
                    ""
                },
                if fl & 0x0080 != 0 {
                    ", récursion disponible"
                } else {
                    ""
                }
            ),
            off + 2,
            2,
        ));
        kids.push(node(
            format!("Questions : {qd}, réponses : {an}, autorité : {ns}, additionnels : {ar}"),
            off + 4,
            8,
        ));
        let rname = match rcode {
            0 => "",
            1 => "erreur de format",
            2 => "échec du serveur",
            3 => "nom inexistant",
            5 => "refusé",
            _ => "erreur",
        };
        let mut o = 12;
        let mut qtext = vec![];
        for _ in 0..qd.min(16) {
            let (n, e) = dns_name(m, o)?;
            let t = u16_at(m, e)?;
            let cl = u16_at(m, e + 2)?;
            let ts = dns_type(t);
            kids.push(node(
                format!("Question : {n}, type {ts}, classe {cl}"),
                off + o,
                e + 4 - o,
            ));
            qtext.push(format!("{ts} {n}"));
            o = e + 4;
        }
        let mut atext = vec![];
        let mut trunc = false;
        for i in 0..(an + ns + ar).min(64) {
            let Some((n, t, d, next)) = dns_rr(m, o) else {
                trunc = true;
                break;
            };
            let sect = if i < an {
                "Réponse"
            } else if i < an + ns {
                "Autorité"
            } else {
                "Additionnel"
            };
            kids.push(node(
                format!("{sect} : {n}, type {}, {d}", dns_type(t)),
                off + o,
                next - o,
            ));
            if i < an {
                atext.push(format!(
                    "{} {}",
                    dns_type(t),
                    d.split(" (TTL").next().unwrap_or("")
                ));
            }
            o = next;
        }
        let opn = if opcode == 0 {
            String::new()
        } else {
            format!(" (opcode {opcode})")
        };
        c.info = if resp {
            format!(
                "Réponse standard 0x{id:04x}{opn} {}{}{}",
                if rname.is_empty() {
                    String::new()
                } else {
                    format!("{rname} ")
                },
                qtext.join(", "),
                if atext.is_empty() {
                    String::new()
                } else {
                    format!(" -> {}", atext.join(", "))
                }
            )
        } else {
            format!("Requête standard 0x{id:04x}{opn} {}", qtext.join(", "))
        };
        if trunc {
            c.malformed = true;
        }
        Some(format!(
            "Domain Name System ({})",
            if resp { "réponse" } else { "requête" }
        ))
    })();
    if res.is_none() {
        c.info = format!("{label} [tronqué]");
    }
    c.layer(res, "Domain Name System", off, m.len(), kids);
}

// -- DHCP ------------------------------------------------------------------------------------

fn dhcp_type_name(t: u8) -> &'static str {
    match t {
        1 => "Discover",
        2 => "Offer",
        3 => "Request",
        4 => "Decline",
        5 => "ACK",
        6 => "NAK",
        7 => "Release",
        8 => "Inform",
        _ => "message",
    }
}

fn dhcp(c: &mut Ctx, d: &[u8], off: usize) {
    c.proto = "DHCP".into();
    let mut kids = vec![];
    let res = (|| {
        let op = u8_at(d, 0)?;
        let xid = u32_at(d, 4)?;
        let ci = ip4_at(d, 12)?;
        let yi = ip4_at(d, 16)?;
        let si = ip4_at(d, 20)?;
        let ch = mac_at(d, 28)?;
        kids.push(node(
            format!(
                "Opération : {} ({op})",
                if op == 1 { "requête" } else { "réponse" }
            ),
            off,
            1,
        ));
        kids.push(node(
            format!("Identifiant de transaction : 0x{xid:08x}"),
            off + 4,
            4,
        ));
        kids.push(node(format!("Adresse du client : {ci}"), off + 12, 4));
        kids.push(node(
            format!("Adresse proposée (votre) : {yi}"),
            off + 16,
            4,
        ));
        kids.push(node(format!("Adresse du serveur : {si}"), off + 20, 4));
        kids.push(node(
            format!("MAC du client : {}", mac_to_string(&ch)),
            off + 28,
            6,
        ));
        if d.get(236..240) != Some(&[0x63, 0x82, 0x53, 0x63]) {
            return None;
        }
        let mut mtype = 0u8;
        let mut req_ip = None;
        let mut host = None;
        let mut o = 240;
        let mut opts = vec![];
        while let Some(&code) = d.get(o) {
            if code == 255 {
                break;
            }
            if code == 0 {
                o += 1;
                continue;
            }
            let l = usize::from(u8_at(d, o + 1)?);
            let v = d.get(o + 2..o + 2 + l)?;
            let text = match code {
                53 => {
                    mtype = *v.first()?;
                    format!(
                        "Type de message DHCP : {} ({})",
                        dhcp_type_name(mtype),
                        mtype
                    )
                }
                1 => format!("Masque de sous-réseau : {}", ip4_at(v, 0)?),
                3 => format!("Routeur : {}", ip4_at(v, 0)?),
                6 => format!(
                    "Serveurs DNS : {}",
                    v.chunks_exact(4)
                        .map(|c| Ipv4Addr::new(c[0], c[1], c[2], c[3]).to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                12 => {
                    host = Some(String::from_utf8_lossy(v).into_owned());
                    format!("Nom d'hôte : {}", String::from_utf8_lossy(v))
                }
                15 => format!("Nom de domaine : {}", String::from_utf8_lossy(v)),
                50 => {
                    req_ip = ip4_at(v, 0);
                    format!("Adresse demandée : {}", ip4_at(v, 0)?)
                }
                51 => format!("Durée du bail : {} s", u32_at(v, 0)?),
                54 => format!("Identifiant du serveur : {}", ip4_at(v, 0)?),
                55 => format!("Liste des paramètres demandés : {} options", v.len()),
                60 => format!("Classe du fournisseur : {}", printable(v, 64)),
                61 => format!("Identifiant du client : {} octets", v.len()),
                n => format!("Option {n} ({l} octets)"),
            };
            opts.push(node(text, off + o, 2 + l));
            o += 2 + l;
        }
        let mut n = node("Options", off + 240, o.saturating_sub(240));
        n.children = opts;
        kids.push(n);
        c.info = format!(
            "DHCP {} - identifiant de transaction 0x{xid:08x}",
            dhcp_type_name(mtype)
        );
        if let Some(h) = host {
            c.info.push_str(&format!(" ({h})"));
        }
        if let Some(r) = req_ip {
            c.info.push_str(&format!(" demande {r}"));
        } else if !yi.is_unspecified() {
            c.info.push_str(&format!(" adresse {yi}"));
        }
        Some("Dynamic Host Configuration Protocol".to_string())
    })();
    if res.is_none() {
        c.info = "DHCP [tronqué]".into();
    }
    c.layer(
        res,
        "Dynamic Host Configuration Protocol",
        off,
        d.len(),
        kids,
    );
}

// -- HTTP/1.x --------------------------------------------------------------------------------

const METHODS: [&str; 9] = [
    "GET ", "POST ", "PUT ", "HEAD ", "DELETE ", "OPTIONS ", "PATCH ", "CONNECT ", "TRACE ",
];

fn looks_http(d: &[u8]) -> bool {
    d.starts_with(b"HTTP/1.") || METHODS.iter().any(|m| d.starts_with(m.as_bytes()))
}

fn http(c: &mut Ctx, d: &[u8], off: usize) {
    c.proto = "HTTP".into();
    let head_end = d
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map_or(d.len(), |p| p + 2);
    let head = String::from_utf8_lossy(&d[..head_end.min(4096).min(d.len())]).into_owned();
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("").to_string();
    let mut host = None;
    let mut kids = vec![node(first.clone(), off, first.len())];
    let mut pos = first.len() + 2;
    for l in lines {
        if l.is_empty() {
            break;
        }
        if let Some(h) = l.strip_prefix("Host:").or_else(|| l.strip_prefix("host:")) {
            host = Some(h.trim().to_string());
        }
        kids.push(node(l.to_string(), off + pos, l.len()));
        pos += l.len() + 2;
    }
    let is_resp = first.starts_with("HTTP/");
    c.info = match (&host, is_resp) {
        (Some(h), false) => format!("{first} (Host: {h})"),
        _ => first.clone(),
    };
    let mut n = node(
        format!(
            "Hypertext Transfer Protocol ({})",
            if is_resp { "réponse" } else { "requête" }
        ),
        off,
        d.len(),
    );
    n.children = kids;
    c.tree.push(n);
}

// -- TLS -------------------------------------------------------------------------------------

fn looks_tls(d: &[u8]) -> bool {
    d.len() >= 5
        && (0x14..=0x17).contains(&d[0])
        && d[1] == 3
        && d[2] <= 4
        && u16_at(d, 3).is_some_and(|l| l > 0 && l <= 16640)
}

fn tls_version(v: u16) -> String {
    match v {
        0x0300 => "SSL 3.0".into(),
        0x0301 => "TLS 1.0".into(),
        0x0302 => "TLS 1.1".into(),
        0x0303 => "TLS 1.2".into(),
        0x0304 => "TLS 1.3".into(),
        n => format!("0x{n:04x}"),
    }
}

fn hs_name(t: u8) -> &'static str {
    match t {
        1 => "Client Hello",
        2 => "Server Hello",
        4 => "New Session Ticket",
        8 => "Encrypted Extensions",
        11 => "Certificate",
        12 => "Server Key Exchange",
        13 => "Certificate Request",
        14 => "Server Hello Done",
        15 => "Certificate Verify",
        16 => "Client Key Exchange",
        20 => "Finished",
        _ => "Handshake",
    }
}

/// Résultat de l'analyse d'un ClientHello / ServerHello.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HelloInfo {
    pub version: u16,
    /// Version certaine (extension supported_versions vue, ou message complet) ; sinon seul le
    /// champ hérité est connu (« TLS 1.2 » même pour du TLS 1.3).
    pub version_known: bool,
    pub sni: Option<String>,
    pub alpn: Vec<String>,
}

/// Analyse un message de handshake (corps après les 4 octets d'en-tête).
fn parse_hello(body: &[u8], client: bool, complete: bool) -> Option<HelloInfo> {
    let mut h = HelloInfo {
        version: u16_at(body, 0)?,
        version_known: complete,
        ..HelloInfo::default()
    };
    let mut o = 2 + 32;
    let sid = usize::from(u8_at(body, o)?);
    o += 1 + sid;
    if client {
        o += 2 + usize::from(u16_at(body, o)?);
        o += 1 + usize::from(u8_at(body, o)?);
    } else {
        o += 2 + 1;
    }
    let ext_len = usize::from(u16_at(body, o)?);
    o += 2;
    let exts = body.get(o..o + ext_len.min(body.len().saturating_sub(o)))?;
    let mut e = 0;
    while let (Some(t), Some(l)) = (u16_at(exts, e), u16_at(exts, e + 2)) {
        let Some(v) = exts.get(e + 4..e + 4 + usize::from(l)) else {
            break;
        };
        match t {
            0 if client => {
                // liste de noms : longueur(2), type(1), longueur du nom(2), nom
                if let (Some(0), Some(nl)) = (u8_at(v, 2), u16_at(v, 3)) {
                    if let Some(n) = v.get(5..5 + usize::from(nl)) {
                        h.sni = Some(String::from_utf8_lossy(n).into_owned());
                    }
                }
            }
            43 => {
                if client {
                    let n = usize::from(u8_at(v, 0).unwrap_or(0));
                    let best = (0..n / 2)
                        .filter_map(|i| u16_at(v, 1 + i * 2))
                        .filter(|x| x >> 8 == 3)
                        .max();
                    if let Some(b) = best {
                        h.version = b;
                        h.version_known = true;
                    }
                } else if let Some(x) = u16_at(v, 0) {
                    h.version = x;
                    h.version_known = true;
                }
            }
            16 => {
                let mut p = 2;
                while let Some(&l) = v.get(p) {
                    let Some(s) = v.get(p + 1..p + 1 + usize::from(l)) else {
                        break;
                    };
                    h.alpn.push(String::from_utf8_lossy(s).into_owned());
                    p += 1 + usize::from(l);
                }
            }
            _ => {}
        }
        e += 4 + usize::from(l);
    }
    Some(h)
}

fn tls(c: &mut Ctx, d: &[u8], off: usize) {
    c.proto = "TLS".into();
    let mut descr = vec![];
    let mut kids = vec![];
    let mut o = 0;
    for _ in 0..6 {
        let (Some(ct), Some(ver), Some(len)) = (u8_at(d, o), u16_at(d, o + 1), u16_at(d, o + 3))
        else {
            break;
        };
        if !(0x14..=0x17).contains(&ct) || ver >> 8 != 3 {
            break;
        }
        let len = usize::from(len);
        let body = sub(d, o + 5, len);
        let mut rec = node(
            format!(
                "Couche d'enregistrement TLS : {}, {}",
                match ct {
                    20 => "Change Cipher Spec",
                    21 => "Alert",
                    22 => "Handshake",
                    _ => "Application Data",
                },
                tls_version(ver)
            ),
            off + o,
            (5 + len).min(d.len() - o),
        );
        match ct {
            20 => descr.push("Change Cipher Spec".to_string()),
            21 => descr.push("Alert".into()),
            23 => descr.push("Application Data".into()),
            _ => {
                let ht = u8_at(body, 0);
                match ht {
                    Some(t @ (1 | 2)) => {
                        let hl = (usize::from(u8_at(body, 1).unwrap_or(0)) << 16)
                            | (usize::from(u8_at(body, 2).unwrap_or(0)) << 8)
                            | usize::from(u8_at(body, 3).unwrap_or(0));
                        // Un ClientHello moderne (clés post-quantiques) dépasse un segment TCP : on lit
                        // ce qui est là (le SNI vient tôt dans les extensions).
                        let complete = body.len() >= 4 + hl;
                        let hello = parse_hello(
                            &body[4.min(body.len())..(4 + hl).min(body.len())],
                            t == 1,
                            complete,
                        );
                        let mut text = hs_name(t).to_string();
                        let mut hn = node(
                            format!("Handshake : {}", hs_name(t)),
                            off + o + 5,
                            body.len(),
                        );
                        if let Some(h) = &hello {
                            hn.children.push(node(
                                format!("Version (champ du message) : {}", tls_version(h.version)),
                                off + o + 9,
                                2,
                            ));
                            let ver = if h.version_known {
                                tls_version(h.version)
                            } else {
                                "version incomplète".to_string()
                            };
                            let frag = if complete { "" } else { ", fragment" };
                            if let Some(s) = &h.sni {
                                hn.children.push(node(
                                    format!("Extension SNI : {s}"),
                                    off + o + 5,
                                    body.len(),
                                ));
                                text = format!("{text} (SNI={s}, {ver}{frag})");
                            } else {
                                text = format!("{text} ({ver}{frag})");
                            }
                            if !h.alpn.is_empty() {
                                hn.children.push(node(
                                    format!("ALPN : {}", h.alpn.join(", ")),
                                    off + o + 5,
                                    body.len(),
                                ));
                            }
                        } else if t == 1 {
                            text.push_str(" (fragment)");
                        }
                        rec.children.push(hn);
                        descr.push(text);
                    }
                    Some(t) => descr.push(hs_name(t).to_string()),
                    None => descr.push("Handshake".into()),
                }
            }
        }
        kids.push(rec);
        o += 5 + len;
        if o >= d.len() {
            break;
        }
    }
    c.info = if descr.is_empty() {
        "TLS".into()
    } else {
        descr.join(", ")
    };
    c.tree.extend(kids);
}

/// SNI et version d'un ClientHello contenu dans la charge utile TCP, s'il y en a un (tests,
/// recherche).
pub fn tls_client_hello(payload: &[u8]) -> Option<HelloInfo> {
    if !looks_tls(payload) || payload[0] != 22 {
        return None;
    }
    let body = sub(payload, 5, usize::from(u16_at(payload, 3)?));
    if u8_at(body, 0)? != 1 {
        return None;
    }
    let hl = (usize::from(u8_at(body, 1)?) << 16)
        | (usize::from(u8_at(body, 2)?) << 8)
        | usize::from(u8_at(body, 3)?);
    parse_hello(
        body.get(4..(4 + hl).min(body.len()))?,
        true,
        body.len() >= 4 + hl,
    )
}

// -- SMB2 ------------------------------------------------------------------------------------

fn smb2_command(c: u16) -> &'static str {
    const N: [&str; 19] = [
        "Negotiate",
        "Session Setup",
        "Logoff",
        "Tree Connect",
        "Tree Disconnect",
        "Create",
        "Close",
        "Flush",
        "Read",
        "Write",
        "Lock",
        "Ioctl",
        "Cancel",
        "Echo",
        "Query Directory",
        "Change Notify",
        "Query Info",
        "Set Info",
        "Oplock Break",
    ];
    N.get(usize::from(c))
        .copied()
        .unwrap_or("commande inconnue")
}

fn smb2(c: &mut Ctx, d: &[u8], off: usize) {
    c.proto = "SMB2".into();
    let mut kids = vec![];
    let res = (|| {
        let ss = u16_at(d, 4)?;
        let status = u32_at(d, 8)?;
        let cmd = u16_at(d, 12)?;
        let flags = u32_at(d, 16)?;
        let mid = u64_at(d, 24)?;
        let resp = flags & 1 != 0;
        kids.push(node(format!("Taille de structure : {ss}"), off + 4, 2));
        kids.push(node(format!("État : 0x{status:08x}"), off + 8, 4));
        kids.push(node(
            format!("Commande : {} ({cmd})", smb2_command(cmd)),
            off + 12,
            2,
        ));
        kids.push(node(
            format!(
                "Drapeaux : 0x{flags:08x} ({})",
                if resp { "réponse" } else { "requête" }
            ),
            off + 16,
            4,
        ));
        kids.push(node(format!("Identifiant de message : {mid}"), off + 24, 8));
        c.info = format!(
            "{} {}{}",
            smb2_command(cmd),
            if resp { "Response" } else { "Request" },
            if resp && status != 0 {
                format!(" (état 0x{status:08x})")
            } else {
                String::new()
            }
        );
        Some("SMB2 (Server Message Block Protocol version 2)".to_string())
    })();
    if res.is_none() {
        c.info = "SMB2 [tronqué]".into();
    }
    c.layer(res, "SMB2", off, d.len(), kids);
}

// -- QUIC ------------------------------------------------------------------------------------

fn quic(c: &mut Ctx, d: &[u8], off: usize) -> bool {
    let (Some(b0), Some(ver)) = (u8_at(d, 0), u32_at(d, 1)) else {
        return false;
    };
    if b0 & 0xc0 != 0xc0 || d.len() < 7 {
        return false;
    }
    let ty = match (ver, (b0 >> 4) & 3) {
        (0, _) => "Version Negotiation",
        (0x6b3343cf, 1) => "Initial",
        (0x6b3343cf, 2) => "0-RTT",
        (0x6b3343cf, 3) => "Handshake",
        (0x6b3343cf, _) => "Retry",
        (_, 0) => "Initial",
        (_, 1) => "0-RTT",
        (_, 2) => "Handshake",
        _ => "Retry",
    };
    let dl = usize::from(u8_at(d, 5).unwrap_or(0));
    let dcid = d.get(6..6 + dl).unwrap_or(&[]);
    let sl = usize::from(u8_at(d, 6 + dl).unwrap_or(0));
    let scid = d.get(7 + dl..7 + dl + sl).unwrap_or(&[]);
    c.proto = "QUIC".into();
    c.info = format!(
        "{ty}, version 0x{ver:08x}, DCID={}, SCID={}",
        hex_encode(dcid),
        hex_encode(scid)
    );
    let mut n = node(format!("QUIC IETF, paquet {ty}"), off, d.len());
    n.children = vec![
        node(format!("En-tête long, version 0x{ver:08x}"), off, 5),
        node(format!("DCID : {}", hex_encode(dcid)), off + 5, 1 + dl),
        node(format!("SCID : {}", hex_encode(scid)), off + 6 + dl, 1 + sl),
    ];
    c.tree.push(n);
    true
}

/// `true` si la charge UDP est un paquet QUIC à en-tête long (Initial, Handshake…).
pub fn is_quic_long(d: &[u8]) -> bool {
    let mut c = Ctx {
        proto: String::new(),
        src: String::new(),
        dst: String::new(),
        info: String::new(),
        tree: vec![],
        malformed: false,
        ttl: None,
    };
    quic(&mut c, d, 0)
}

// -- Clés de flux (filtres, suivi TCP) -------------------------------------------------------

/// Informations de couches 2 à 4, extraites sans analyse complète.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowKey {
    pub eth_src: Mac,
    pub eth_dst: Mac,
    pub ethertype: u16,
    pub len: usize,
    pub ip: Option<IpKey>,
    /// ARP : adresses IPv4 de l'émetteur et de la cible.
    pub arp: Option<(Ipv4Addr, Ipv4Addr)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpKey {
    pub src: IpAddr,
    pub dst: IpAddr,
    /// Protocole de couche 4 (après les en-têtes d'extension IPv6).
    pub proto: u8,
    pub sport: Option<u16>,
    pub dport: Option<u16>,
    /// Début et fin de la charge de couche 4 dans la trame.
    pub l4: (usize, usize),
    /// Fragment non initial : pas de couche 4 lisible.
    pub fragment: bool,
}

pub fn flow_key(f: &[u8]) -> Option<FlowKey> {
    let eth_dst = mac_at(f, 0)?;
    let eth_src = mac_at(f, 6)?;
    let mut et = u16_at(f, 12)?;
    let mut off = 14;
    for _ in 0..2 {
        if et == 0x8100 || et == 0x88a8 {
            et = u16_at(f, off + 2)?;
            off += 4;
        }
    }
    let mut k = FlowKey {
        eth_src,
        eth_dst,
        ethertype: et,
        len: f.len(),
        ip: None,
        arp: None,
    };
    let b = f.get(off..).unwrap_or(&[]);
    match et {
        0x0806 => {
            if u8_at(b, 4) == Some(6) && u8_at(b, 5) == Some(4) {
                k.arp = Some((ip4_at(b, 14)?, ip4_at(b, 24)?));
            }
        }
        0x0800 => {
            let v = u8_at(b, 0)?;
            let ihl = usize::from(v & 15) * 4;
            if v >> 4 != 4 || ihl < 20 || b.len() < ihl {
                return Some(k);
            }
            let total = usize::from(u16_at(b, 2)?);
            let end = if total >= ihl && total <= b.len() {
                total
            } else {
                b.len()
            };
            let frag = u16_at(b, 6)? & 0x1fff != 0;
            let proto = u8_at(b, 9)?;
            let (sport, dport) = if frag {
                (None, None)
            } else {
                ports_of(proto, b.get(ihl..end).unwrap_or(&[]))
            };
            k.ip = Some(IpKey {
                src: IpAddr::V4(ip4_at(b, 12)?),
                dst: IpAddr::V4(ip4_at(b, 16)?),
                proto,
                sport,
                dport,
                l4: (off + ihl, off + end),
                fragment: frag,
            });
        }
        0x86dd => {
            if u32_at(b, 0)? >> 28 != 6 {
                return Some(k);
            }
            let plen = usize::from(u16_at(b, 4)?);
            let mut nh = u8_at(b, 6)?;
            let mut pos = 40;
            let mut frag = false;
            for _ in 0..8 {
                match nh {
                    0 | 43 | 60 => {
                        let next = u8_at(b, pos)?;
                        pos += (usize::from(u8_at(b, pos + 1)?) + 1) * 8;
                        nh = next;
                    }
                    44 => {
                        let next = u8_at(b, pos)?;
                        if u16_at(b, pos + 2)? >> 3 != 0 {
                            frag = true;
                        }
                        pos += 8;
                        nh = next;
                    }
                    _ => break,
                }
            }
            let end = (40 + plen).min(b.len());
            let pos = pos.min(end);
            let (sport, dport) = if frag {
                (None, None)
            } else {
                ports_of(nh, b.get(pos..end).unwrap_or(&[]))
            };
            k.ip = Some(IpKey {
                src: IpAddr::V6(ip6_at(b, 8)?),
                dst: IpAddr::V6(ip6_at(b, 24)?),
                proto: nh,
                sport,
                dport,
                l4: (off + pos, off + end),
                fragment: frag,
            });
        }
        _ => {}
    }
    Some(k)
}

fn ports_of(proto: u8, l4: &[u8]) -> (Option<u16>, Option<u16>) {
    if proto == 6 || proto == 17 {
        (u16_at(l4, 0), u16_at(l4, 2))
    } else {
        (None, None)
    }
}

/// Segment TCP d'une trame, pour reconstituer un flux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TcpSegment {
    pub src: IpAddr,
    pub dst: IpAddr,
    pub sport: u16,
    pub dport: u16,
    pub seq: u32,
    pub flags: u8,
    /// Octets de données (début et fin dans la trame).
    pub data: (usize, usize),
}

pub fn tcp_segment(f: &[u8]) -> Option<TcpSegment> {
    let k = flow_key(f)?;
    let ip = k.ip?;
    if ip.proto != 6 || ip.fragment {
        return None;
    }
    let l4 = f.get(ip.l4.0..ip.l4.1)?;
    let hl = usize::from(u8_at(l4, 12)? >> 4) * 4;
    if hl < 20 || hl > l4.len() {
        return None;
    }
    Some(TcpSegment {
        src: ip.src,
        dst: ip.dst,
        sport: ip.sport?,
        dport: ip.dport?,
        seq: u32_at(l4, 4)?,
        flags: u8_at(l4, 13)?,
        data: (ip.l4.0 + hl, ip.l4.1),
    })
}

// -- Tests -----------------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::pkt::{build_ip_frame, build_udp, PROTO_TCP, PROTO_UDP};
    use crate::testkit::tcp_seg;

    const A: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
    const B: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 34);
    const M1: Mac = [0x52, 0x54, 0, 0, 0, 1];
    const M2: Mac = [0x52, 0x55, 10, 0, 2, 2];

    pub fn dns_query(id: u16, name: &str, qtype: u16) -> Vec<u8> {
        let mut m = vec![(id >> 8) as u8, id as u8, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        for l in name.split('.') {
            m.push(l.len() as u8);
            m.extend_from_slice(l.as_bytes());
        }
        m.push(0);
        m.extend_from_slice(&qtype.to_be_bytes());
        m.extend_from_slice(&1u16.to_be_bytes());
        m
    }

    pub fn dns_response(id: u16, name: &str, ip: Ipv4Addr) -> Vec<u8> {
        let mut m = dns_query(id, name, 1);
        m[2] = 0x81;
        m[3] = 0x80;
        m[7] = 1;
        m.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
        m.extend_from_slice(&ip.octets());
        m
    }

    pub fn udp_frame(sp: u16, dp: u16, data: &[u8]) -> Vec<u8> {
        let u = build_udp(A, B, sp, dp, data);
        build_ip_frame(M2, M1, 1, A, B, PROTO_UDP, &u)
    }

    pub fn tcp_frame(sp: u16, dp: u16, seq: u32, ack: u32, flags: u8, data: &[u8]) -> Vec<u8> {
        build_ip_frame(
            M2,
            M1,
            2,
            A,
            B,
            PROTO_TCP,
            &tcp_seg(sp, dp, seq, ack, flags, data),
        )
    }

    /// Segment TCP du serveur vers le client (adresses inversées).
    pub fn tcp_frame_rev(sp: u16, dp: u16, seq: u32, ack: u32, flags: u8, data: &[u8]) -> Vec<u8> {
        build_ip_frame(
            M1,
            M2,
            2,
            B,
            A,
            PROTO_TCP,
            &tcp_seg(sp, dp, seq, ack, flags, data),
        )
    }

    pub fn client_hello(sni: &str) -> Vec<u8> {
        let mut ext = vec![];
        // SNI
        let name = sni.as_bytes();
        let mut sn = vec![];
        sn.extend_from_slice(&((name.len() + 3) as u16).to_be_bytes());
        sn.push(0);
        sn.extend_from_slice(&(name.len() as u16).to_be_bytes());
        sn.extend_from_slice(name);
        ext.extend_from_slice(&0u16.to_be_bytes());
        ext.extend_from_slice(&(sn.len() as u16).to_be_bytes());
        ext.extend_from_slice(&sn);
        // supported_versions : TLS 1.3 et 1.2
        ext.extend_from_slice(&[0, 43, 0, 5, 4, 3, 4, 3, 3]);
        let mut hello = vec![3, 3];
        hello.extend_from_slice(&[7u8; 32]);
        hello.push(0);
        hello.extend_from_slice(&[0, 2, 0x13, 0x01]);
        hello.extend_from_slice(&[1, 0]);
        hello.extend_from_slice(&(ext.len() as u16).to_be_bytes());
        hello.extend_from_slice(&ext);
        let mut hs = vec![1, 0, (hello.len() >> 8) as u8, hello.len() as u8];
        hs.extend_from_slice(&hello);
        let mut rec = vec![22, 3, 1];
        rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
        rec.extend_from_slice(&hs);
        rec
    }

    fn dhcp_msg(op: u8, mtype: u8) -> Vec<u8> {
        let mut d = vec![0u8; 240];
        d[0] = op;
        d[1] = 1;
        d[2] = 6;
        d[4..8].copy_from_slice(&0xdeadbeefu32.to_be_bytes());
        d[28..34].copy_from_slice(&M1);
        d[236..240].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]);
        d.extend_from_slice(&[
            53, 1, mtype, 12, 3, b'v', b'm', b'1', 50, 4, 10, 0, 2, 15, 255,
        ]);
        d
    }

    pub fn sample_frames() -> Vec<Vec<u8>> {
        let arp = {
            let mut f = vec![0xff; 6];
            f.extend_from_slice(&M1);
            f.extend_from_slice(&[8, 6, 0, 1, 8, 0, 6, 4, 0, 1]);
            f.extend_from_slice(&M1);
            f.extend_from_slice(&A.octets());
            f.extend_from_slice(&[0; 6]);
            f.extend_from_slice(&[10, 0, 2, 2]);
            f
        };
        let mut icmp = vec![8, 0, 0, 0, 0, 1, 0, 7];
        icmp.extend_from_slice(b"abcdefgh");
        let icmp_f = build_ip_frame(M2, M1, 3, A, B, 1, &icmp);
        let mut v6 = vec![];
        v6.extend_from_slice(&M2);
        v6.extend_from_slice(&M1);
        v6.extend_from_slice(&[0x86, 0xdd, 0x60, 0, 0, 0, 0, 12, 58, 255]);
        v6.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        v6.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        v6.extend_from_slice(&[128, 0, 0, 0, 0, 1, 0, 2, 1, 2, 3, 4]);
        let smb = {
            let mut s = vec![0u8; 64];
            s[0..4].copy_from_slice(&[0xfe, b'S', b'M', b'B']);
            s[4..6].copy_from_slice(&64u16.to_be_bytes());
            s[12..14].copy_from_slice(&5u16.to_be_bytes());
            let mut p = vec![0, 0, 0, 64];
            p.extend_from_slice(&s);
            p
        };
        let mut quic_p = vec![0xc0, 0, 0, 0, 1, 4, 1, 2, 3, 4, 2, 9, 9];
        quic_p.extend_from_slice(&[0; 40]);
        vec![
            arp,
            icmp_f,
            v6,
            udp_frame(5000, 53, &dns_query(0x1234, "example.com", 1)),
            udp_frame(53, 5000, &dns_response(0x1234, "example.com", B)),
            udp_frame(68, 67, &dhcp_msg(1, 1)),
            tcp_frame(50000, 443, 1, 0, TCP_SYN, &[]),
            tcp_frame(
                50000,
                443,
                2,
                1,
                TCP_PSH | TCP_ACK,
                &client_hello("example.com"),
            ),
            tcp_frame(
                50000,
                80,
                5,
                1,
                TCP_PSH | TCP_ACK,
                b"GET /index.html HTTP/1.1\r\nHost: example.com\r\nAccept: */*\r\n\r\n",
            ),
            tcp_frame(
                80,
                50000,
                5,
                1,
                TCP_PSH | TCP_ACK,
                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
            ),
            tcp_frame(50001, 445, 5, 1, TCP_PSH | TCP_ACK, &smb),
            udp_frame(50002, 443, &quic_p),
        ]
    }

    fn d(i: usize) -> Dissection {
        dissect(&sample_frames()[i])
    }

    #[test]
    fn arp_icmp_ipv6() {
        let a = d(0);
        assert_eq!(a.proto, "ARP");
        assert!(a.info.contains("Qui a 10.0.2.2"), "{}", a.info);
        assert_eq!(a.dst, "Broadcast");
        let i = d(1);
        assert_eq!(i.proto, "ICMP");
        assert!(
            i.info.contains("Requête d'écho") && i.info.contains("seq=7"),
            "{}",
            i.info
        );
        assert_eq!(
            (i.src.as_str(), i.dst.as_str()),
            ("10.0.2.15", "93.184.216.34")
        );
        let v = d(2);
        assert_eq!(v.proto, "ICMPv6");
        assert!(v.info.contains("Requête d'écho"));
    }

    #[test]
    fn dns_question_et_reponse() {
        let q = d(3);
        assert_eq!(q.proto, "DNS");
        assert_eq!(q.info, "Requête standard 0x1234 A example.com");
        assert_eq!(q.src, "10.0.2.15:5000");
        let r = d(4);
        assert!(
            r.info.contains("Réponse standard 0x1234") && r.info.contains("A 93.184.216.34"),
            "{}",
            r.info
        );
        assert!(r.tree.iter().any(|n| n
            .children
            .iter()
            .any(|c| c.label.starts_with("Réponse : example.com"))));
    }

    #[test]
    fn dhcp_type_et_options() {
        let x = d(5);
        assert_eq!(x.proto, "DHCP");
        assert!(
            x.info.starts_with("DHCP Discover")
                && x.info.contains("0xdeadbeef")
                && x.info.contains("vm1"),
            "{}",
            x.info
        );
        let opts = &x
            .tree
            .iter()
            .find(|n| n.label.starts_with("Dynamic"))
            .unwrap()
            .children;
        assert!(opts.iter().any(
            |n| n.label == "Options" && n.children.iter().any(|c| c.label.contains("Discover"))
        ));
    }

    #[test]
    fn tcp_drapeaux_tls_http_smb_quic() {
        let s = d(6);
        assert_eq!(s.proto, "TCP");
        assert!(
            s.info.contains("[SYN]") && s.info.contains("Seq=1") && s.info.contains("Win=65535"),
            "{}",
            s.info
        );
        let t = d(7);
        assert_eq!(t.proto, "TLS");
        assert!(
            t.info.contains("Client Hello (SNI=example.com, TLS 1.3)"),
            "{}",
            t.info
        );
        let h = d(8);
        assert_eq!(h.proto, "HTTP");
        assert_eq!(h.info, "GET /index.html HTTP/1.1 (Host: example.com)");
        assert_eq!(d(9).info, "HTTP/1.1 200 OK");
        let m = d(10);
        assert_eq!(
            (m.proto.as_str(), m.info.as_str()),
            ("SMB2", "Create Request")
        );
        let q = d(11);
        assert_eq!(q.proto, "QUIC");
        assert!(
            q.info.starts_with("Initial")
                && q.info.contains("DCID=01020304")
                && q.info.contains("SCID=0909"),
            "{}",
            q.info
        );
    }

    #[test]
    fn client_hello_fragmente_garde_le_sni() {
        // Un ClientHello coupé après les extensions SNI : le SNI se lit encore.
        let full = client_hello("exemple.org");
        let cut = &full[..full.len() - 6];
        let h = tls_client_hello(cut).unwrap();
        assert_eq!(h.sni.as_deref(), Some("exemple.org"));
        let f = tcp_frame(50000, 443, 2, 1, TCP_PSH | TCP_ACK, &full[..full.len() - 9]);
        let x = dissect(&f);
        assert!(
            x.info.contains("SNI=exemple.org")
                && x.info.contains("fragment")
                && x.info.contains("version incomplète"),
            "{}",
            x.info
        );
    }

    #[test]
    fn extraction_sni_directe() {
        let h = tls_client_hello(&client_hello("exemple.org")).unwrap();
        assert_eq!(h.sni.as_deref(), Some("exemple.org"));
        assert_eq!(h.version, 0x0304);
        assert!(tls_client_hello(b"GET / HTTP/1.1").is_none());
    }

    #[test]
    fn cle_de_flux_et_segment() {
        let f = tcp_frame(50000, 443, 77, 0, TCP_SYN, b"xyz");
        let k = flow_key(&f).unwrap();
        let ip = k.ip.unwrap();
        assert_eq!((ip.proto, ip.sport, ip.dport), (6, Some(50000), Some(443)));
        let s = tcp_segment(&f).unwrap();
        assert_eq!(&f[s.data.0..s.data.1], b"xyz");
        assert_eq!(s.seq, 77);
        let a = flow_key(&sample_frames()[0]).unwrap();
        assert_eq!(a.arp, Some((A, Ipv4Addr::new(10, 0, 2, 2))));
    }

    #[test]
    fn hex_et_hexdump() {
        assert_eq!(hex_decode("00ff10").unwrap(), vec![0, 255, 16]);
        assert!(hex_decode("0g").is_none() && hex_decode("abc").is_none());
        assert_eq!(hex_decode(&hex_encode(b"Ferro")).unwrap(), b"Ferro");
        let h = hexdump(b"ABCDEFGHIJKLMNOPQR");
        assert!(
            h.starts_with("0000  41 42 43")
                && h.contains("|ABCDEFGHIJKLMNOP|")
                && h.contains("0010  51 52")
        );
    }

    /// Générateur pseudo-aléatoire (xorshift) pour les tests de robustesse.
    fn rng(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    #[test]
    fn jamais_de_panique_sur_trames_tronquees_ou_mutees() {
        let mut seed = 0x9e3779b97f4a7c15u64;
        for f in sample_frames() {
            // Toutes les troncatures.
            for n in 0..=f.len() {
                let x = dissect(&f[..n]);
                let _ = flow_key(&f[..n]);
                let _ = tcp_segment(&f[..n]);
                if n < 14 {
                    assert!(x.malformed, "n={n}");
                }
            }
            // Mutations d'un à quatre octets, avec ou sans troncature.
            for _ in 0..600 {
                let mut g = f.clone();
                for _ in 0..=(rng(&mut seed) % 4) {
                    let i = (rng(&mut seed) as usize) % g.len();
                    g[i] = rng(&mut seed) as u8;
                }
                if rng(&mut seed) % 3 == 0 {
                    g.truncate((rng(&mut seed) as usize) % (g.len() + 1));
                }
                let _ = dissect(&g);
                let _ = flow_key(&g);
                let _ = tcp_segment(&g);
            }
        }
        // Octets entièrement aléatoires.
        for _ in 0..3000 {
            let n = (rng(&mut seed) % 200) as usize;
            let mut g: Vec<u8> = (0..n).map(|_| rng(&mut seed) as u8).collect();
            if n > 14 && rng(&mut seed) % 2 == 0 {
                g[12] = 8;
                g[13] = 0;
            }
            let _ = dissect(&g);
        }
    }

    #[test]
    fn trame_tronquee_resume_clair() {
        let f = &sample_frames()[7];
        let x = dissect(&f[..40]);
        assert!(x.malformed && x.info.contains("[tronqué]"), "{}", x.info);
        let x = dissect(&f[..5]);
        assert!(x.info.contains("trop courte"));
    }

    #[test]
    fn dns_compression_cyclique_refusee() {
        // Pointeur de compression qui boucle sur lui-même.
        let mut m = vec![0, 1, 0x81, 0x80, 0, 1, 0, 0, 0, 0, 0, 0];
        m.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1]);
        assert!(dns_name(&m, 12).is_none());
        let f = udp_frame(53, 5000, &m);
        assert!(dissect(&f).info.contains("[tronqué]"));
    }
}
