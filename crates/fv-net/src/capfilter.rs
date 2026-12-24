//! Langage de filtre de capture et d'affichage (étape 15c), proche de tcpdump, sans dépendance.
//!
//! ```text
//! expr    := ou
//! ou      := et ( ("or" | "||") et )*
//! et      := non ( ("and" | "&&")? non )*        (le « and » peut être omis : « tcp port 443 »)
//! non     := ("not" | "!") non | "(" expr ")" | atome
//! atome   := [src|dst] host <IP>          adresse IPv4/IPv6 (ARP : adresses de l'émetteur et de la cible)
//!          | [src|dst] net <IP/préfixe>   réseau (v4 ou v6)
//!          | [src|dst] port <n | n-m>     port TCP/UDP
//!          | [src|dst] mac <aa:bb:…>      adresse Ethernet
//!          | tcp | udp | icmp | icmp6 | arp | ip | ip6
//!          | dns | dhcp | http | quic     (par numéros de port usuels)
//!          | broadcast | multicast        (adresse Ethernet de destination)
//!          | less <n> | greater <n>       (longueur de la trame ≤ n, ≥ n)
//!          | blocked | cable | lost      (bloqué par le pare-feu / câble débranché / perte simulée)
//! ```
//! Les mots-clés ne sont pas sensibles à la casse. Un filtre vide laisse tout passer.

use std::fmt;
use std::net::IpAddr;

use crate::analyze::{flow_key, FlowKey};
use crate::capture::Verdict;
use crate::pkt::{parse_mac, Mac};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterError {
    /// Colonne (à partir de 0, en caractères) de l'erreur.
    pub col: usize,
    pub msg: String,
}

impl fmt::Display for FilterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "filtre invalide (colonne {}) : {}",
            self.col + 1,
            self.msg
        )
    }
}

impl FilterError {
    /// Message sur trois lignes : erreur, filtre, repère `^`.
    pub fn explain(&self, src: &str) -> String {
        format!("{self}\n  {src}\n  {}^", " ".repeat(self.col))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Any,
    Src,
    Dst,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Atom {
    Host(Side, IpAddr),
    Net(Side, IpAddr, u8),
    Port(Side, u16, u16),
    Mac(Side, Mac),
    Tcp,
    Udp,
    Icmp,
    Icmp6,
    Arp,
    Ip,
    Ip6,
    Dns,
    Dhcp,
    Http,
    Quic,
    Broadcast,
    Multicast,
    Less(usize),
    Greater(usize),
    Blocked,
    Cable,
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Expr {
    Or(Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    Atom(Atom),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    LParen,
    RParen,
    Word(String),
    Not,
    And,
    Or,
}

fn tokenize(src: &str) -> Result<Vec<(Tok, usize)>, FilterError> {
    if src.len() > MAX_FILTER {
        return Err(FilterError {
            col: 0,
            msg: "filtre trop long".into(),
        });
    }
    let ch: Vec<char> = src.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    while i < ch.len() {
        let c = ch[i];
        match c {
            ' ' | '\t' => i += 1,
            '(' => {
                out.push((Tok::LParen, i));
                i += 1;
            }
            ')' => {
                out.push((Tok::RParen, i));
                i += 1;
            }
            '!' => {
                out.push((Tok::Not, i));
                i += 1;
            }
            '&' | '|' => {
                if ch.get(i + 1) == Some(&c) {
                    out.push((if c == '&' { Tok::And } else { Tok::Or }, i));
                    i += 2;
                } else {
                    return Err(FilterError {
                        col: i,
                        msg: format!("« {c}{c} » attendu (et/ou), pas « {c} » seul"),
                    });
                }
            }
            c if c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '/' | '-' | '_') => {
                let s = i;
                while i < ch.len()
                    && (ch[i].is_ascii_alphanumeric()
                        || matches!(ch[i], '.' | ':' | '/' | '-' | '_'))
                {
                    i += 1;
                }
                let w: String = ch[s..i].iter().collect();
                let lw = w.to_ascii_lowercase();
                out.push((
                    match lw.as_str() {
                        "and" => Tok::And,
                        "or" => Tok::Or,
                        "not" => Tok::Not,
                        _ => Tok::Word(w),
                    },
                    s,
                ));
            }
            c => {
                return Err(FilterError {
                    col: i,
                    msg: format!("caractère inattendu « {c} »"),
                })
            }
        }
    }
    Ok(out)
}

/// Bornes d'un filtre : son analyse et son évaluation sont récursives.
const MAX_FILTER: usize = 4096;
const MAX_NESTING: usize = 64;

struct Parser {
    depth: usize,
    toks: Vec<(Tok, usize)>,
    pos: usize,
    end: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos).map(|t| &t.0)
    }
    fn col(&self) -> usize {
        self.toks.get(self.pos).map_or(self.end, |t| t.1)
    }
    fn err<T>(&self, msg: impl Into<String>) -> Result<T, FilterError> {
        Err(FilterError {
            col: self.col(),
            msg: msg.into(),
        })
    }
    fn found(&self) -> String {
        match self.peek() {
            None => "fin du filtre".into(),
            Some(Tok::Word(w)) => format!("« {w} »"),
            Some(Tok::LParen) => "« ( »".into(),
            Some(Tok::RParen) => "« ) »".into(),
            Some(Tok::Not) => "« not »".into(),
            Some(Tok::And) => "« and »".into(),
            Some(Tok::Or) => "« or »".into(),
        }
    }

    fn or(&mut self) -> Result<Expr, FilterError> {
        let mut l = self.and()?;
        while self.peek() == Some(&Tok::Or) {
            self.pos += 1;
            let r = self.and()?;
            l = Expr::Or(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn starts_primary(&self) -> bool {
        matches!(self.peek(), Some(Tok::LParen | Tok::Not | Tok::Word(_)))
    }

    fn and(&mut self) -> Result<Expr, FilterError> {
        let mut l = self.not()?;
        loop {
            if self.peek() == Some(&Tok::And) {
                self.pos += 1;
            } else if !self.starts_primary() {
                break;
            }
            let r = self.not()?;
            l = Expr::And(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn not(&mut self) -> Result<Expr, FilterError> {
        if self.depth >= MAX_NESTING {
            return self.err("trop de niveaux imbriqués");
        }
        self.depth += 1;
        let e = self.primary();
        self.depth -= 1;
        e
    }

    fn primary(&mut self) -> Result<Expr, FilterError> {
        match self.peek() {
            Some(Tok::Not) => {
                self.pos += 1;
                Ok(Expr::Not(Box::new(self.not()?)))
            }
            Some(Tok::LParen) => {
                let open = self.col();
                self.pos += 1;
                let e = self.or()?;
                if self.peek() != Some(&Tok::RParen) {
                    return Err(FilterError {
                        col: open,
                        msg: "parenthèse ouvrante sans « ) » correspondante".into(),
                    });
                }
                self.pos += 1;
                Ok(e)
            }
            Some(Tok::RParen) => self.err("« ) » sans « ( » correspondante"),
            Some(Tok::And | Tok::Or) => {
                self.err(format!("expression attendue avant {}", self.found()))
            }
            None => self.err("expression attendue (filtre incomplet)"),
            Some(Tok::Word(_)) => self.atom().map(Expr::Atom),
        }
    }

    fn word(&mut self, what: &str, after: &str) -> Result<(String, usize), FilterError> {
        match self.peek() {
            Some(Tok::Word(w)) => {
                let w = w.clone();
                let c = self.col();
                self.pos += 1;
                Ok((w, c))
            }
            _ => self.err(format!("{what} après « {after} », reçu {}", self.found())),
        }
    }

    fn atom(&mut self) -> Result<Atom, FilterError> {
        let Some(Tok::Word(w)) = self.peek().cloned() else {
            return self.err("mot-clé attendu");
        };
        let start = self.col();
        self.pos += 1;
        let lw = w.to_ascii_lowercase();
        let side = match lw.as_str() {
            "src" => Some(Side::Src),
            "dst" => Some(Side::Dst),
            _ => None,
        };
        if let Some(side) = side {
            let Some(Tok::Word(k)) = self.peek().cloned() else {
                return self.err(format!(
                    "host, net, port ou mac attendu après « {w} », reçu {}",
                    self.found()
                ));
            };
            let kl = k.to_ascii_lowercase();
            if !matches!(kl.as_str(), "host" | "net" | "port" | "mac") {
                return self.err(format!(
                    "host, net, port ou mac attendu après « {w} », reçu « {k} »"
                ));
            }
            self.pos += 1;
            return self.qualified(side, &kl);
        }
        match lw.as_str() {
            "host" | "net" | "port" | "mac" => self.qualified(Side::Any, &lw),
            "tcp" => Ok(Atom::Tcp),
            "udp" => Ok(Atom::Udp),
            "icmp" => Ok(Atom::Icmp),
            "icmp6" | "icmpv6" => Ok(Atom::Icmp6),
            "arp" => Ok(Atom::Arp),
            "ip" | "ip4" => Ok(Atom::Ip),
            "ip6" | "ipv6" => Ok(Atom::Ip6),
            "dns" => Ok(Atom::Dns),
            "dhcp" | "bootp" => Ok(Atom::Dhcp),
            "http" => Ok(Atom::Http),
            "quic" => Ok(Atom::Quic),
            "broadcast" => Ok(Atom::Broadcast),
            "multicast" => Ok(Atom::Multicast),
            "blocked" => Ok(Atom::Blocked),
            "cable" => Ok(Atom::Cable),
            "lost" | "loss" => Ok(Atom::Lost),
            "less" | "greater" => {
                let (n, c) = self.word("longueur attendue", &lw)?;
                let v: usize = n.parse().map_err(|_| FilterError {
                    col: c,
                    msg: format!("longueur invalide « {n} » (nombre d'octets attendu)"),
                })?;
                Ok(if lw == "less" { Atom::Less(v) } else { Atom::Greater(v) })
            }
            _ => Err(FilterError {
                col: start,
                msg: format!(
                    "mot inconnu « {w} » (attendu : host, net, port, mac, tcp, udp, icmp, icmp6, arp, ip, ip6, dns, dhcp, http, quic, broadcast, multicast, less, greater, blocked, cable, lost, src, dst)"
                ),
            }),
        }
    }

    fn qualified(&mut self, side: Side, kind: &str) -> Result<Atom, FilterError> {
        match kind {
            "host" => {
                let (a, c) = self.word("adresse IP attendue", "host")?;
                let ip: IpAddr = a.parse().map_err(|_| FilterError {
                    col: c,
                    msg: format!("adresse IP invalide « {a} » après « host »"),
                })?;
                Ok(Atom::Host(side, ip))
            }
            "net" => {
                let (a, c) = self.word("réseau (adresse/préfixe) attendu", "net")?;
                let (ip, bits) = a
                    .split_once('/')
                    .map_or((a.as_str(), None), |(i, b)| (i, Some(b)));
                let ip: IpAddr = ip.parse().map_err(|_| FilterError {
                    col: c,
                    msg: format!("adresse de réseau invalide « {a} » (exemple : 10.0.0.0/8)"),
                })?;
                let max = if ip.is_ipv4() { 32 } else { 128 };
                let bits =
                    match bits {
                        None => max,
                        Some(b) => b.parse::<u8>().ok().filter(|b| *b <= max).ok_or_else(|| {
                            FilterError {
                                col: c,
                                msg: format!("préfixe invalide dans « {a} » (0 à {max} attendu)"),
                            }
                        })?,
                    };
                Ok(Atom::Net(side, ip, bits))
            }
            "port" => {
                let (a, c) = self.word("numéro de port attendu", "port")?;
                let bad = || FilterError {
                    col: c,
                    msg: format!("port invalide « {a} » (1 à 65535, ou plage 1000-2000)"),
                };
                let (lo, hi) = match a.split_once('-') {
                    Some((l, h)) => (
                        l.parse::<u16>().map_err(|_| bad())?,
                        h.parse::<u16>().map_err(|_| bad())?,
                    ),
                    None => {
                        let p = a.parse::<u16>().map_err(|_| bad())?;
                        (p, p)
                    }
                };
                if lo == 0 || hi < lo {
                    return Err(bad());
                }
                Ok(Atom::Port(side, lo, hi))
            }
            _ => {
                let (a, c) = self.word("adresse MAC attendue", "mac")?;
                let m = parse_mac(&a).ok_or_else(|| FilterError {
                    col: c,
                    msg: format!("adresse MAC invalide « {a} » (aa:bb:cc:dd:ee:ff attendu)"),
                })?;
                Ok(Atom::Mac(side, m))
            }
        }
    }
}

/// Filtre compilé. Vide : tout passe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    expr: Option<Expr>,
    src: String,
}

impl Filter {
    pub fn parse(src: &str) -> Result<Self, FilterError> {
        let toks = tokenize(src)?;
        if toks.is_empty() {
            return Ok(Self {
                expr: None,
                src: String::new(),
            });
        }
        let mut p = Parser {
            depth: 0,
            toks,
            pos: 0,
            end: src.chars().count(),
        };
        let e = p.or()?;
        if p.pos < p.toks.len() {
            return p.err(format!(
                "{} inattendu (« and » ou « or » manquant ?)",
                p.found()
            ));
        }
        Ok(Self {
            expr: Some(e),
            src: src.trim().to_string(),
        })
    }

    /// Texte du filtre.
    pub fn text(&self) -> &str {
        &self.src
    }

    pub fn is_empty(&self) -> bool {
        self.expr.is_none()
    }

    /// `true` si la trame (avec le sort que lui a réservé le réseau) satisfait le filtre.
    pub fn matches(&self, frame: &[u8], verdict: Verdict) -> bool {
        let Some(e) = &self.expr else { return true };
        let key = flow_key(frame);
        eval(e, frame, key.as_ref(), verdict)
    }
}

fn mask_match(a: &IpAddr, b: &IpAddr, bits: u8) -> bool {
    match (a, b) {
        (IpAddr::V4(x), IpAddr::V4(n)) => {
            let m = if bits == 0 {
                0
            } else {
                u32::MAX << (32 - u32::from(bits))
            };
            u32::from(*x) & m == u32::from(*n) & m
        }
        (IpAddr::V6(x), IpAddr::V6(n)) => {
            let m = if bits == 0 {
                0
            } else {
                u128::MAX << (128 - u32::from(bits))
            };
            u128::from(*x) & m == u128::from(*n) & m
        }
        _ => false,
    }
}

fn ports_match(k: &FlowKey, side: Side, lo: u16, hi: u16, protos: &[u8]) -> bool {
    let Some(ip) = &k.ip else { return false };
    if !protos.contains(&ip.proto) || ip.fragment {
        return false;
    }
    let inr = |p: Option<u16>| p.is_some_and(|p| (lo..=hi).contains(&p));
    match side {
        Side::Any => inr(ip.sport) || inr(ip.dport),
        Side::Src => inr(ip.sport),
        Side::Dst => inr(ip.dport),
    }
}

fn eval(e: &Expr, frame: &[u8], k: Option<&FlowKey>, v: Verdict) -> bool {
    match e {
        Expr::Or(a, b) => eval(a, frame, k, v) || eval(b, frame, k, v),
        Expr::And(a, b) => eval(a, frame, k, v) && eval(b, frame, k, v),
        Expr::Not(a) => !eval(a, frame, k, v),
        Expr::Atom(a) => atom(a, frame, k, v),
    }
}

fn atom(a: &Atom, frame: &[u8], k: Option<&FlowKey>, v: Verdict) -> bool {
    match a {
        Atom::Less(n) => return frame.len() <= *n,
        Atom::Greater(n) => return frame.len() >= *n,
        Atom::Blocked => return matches!(v, Verdict::Firewall | Verdict::Cable),
        Atom::Cable => return v == Verdict::Cable,
        Atom::Lost => return v == Verdict::Loss,
        _ => {}
    }
    let Some(k) = k else { return false };
    let ip = k.ip.as_ref();
    match a {
        Atom::Host(side, h) => {
            let hit = |x: &IpAddr| x == h;
            let arp = k.arp.map(|(s, d)| (IpAddr::V4(s), IpAddr::V4(d)));
            let (s, d) = match (ip, arp) {
                (Some(i), _) => (Some(i.src), Some(i.dst)),
                (None, Some((s, d))) => (Some(s), Some(d)),
                _ => (None, None),
            };
            match side {
                Side::Any => s.as_ref().is_some_and(hit) || d.as_ref().is_some_and(hit),
                Side::Src => s.as_ref().is_some_and(hit),
                Side::Dst => d.as_ref().is_some_and(hit),
            }
        }
        Atom::Net(side, n, bits) => {
            let arp = k.arp.map(|(s, d)| (IpAddr::V4(s), IpAddr::V4(d)));
            let (s, d) = match (ip, arp) {
                (Some(i), _) => (Some(i.src), Some(i.dst)),
                (None, Some((s, d))) => (Some(s), Some(d)),
                _ => (None, None),
            };
            let hit = |x: &IpAddr| mask_match(x, n, *bits);
            match side {
                Side::Any => s.as_ref().is_some_and(hit) || d.as_ref().is_some_and(hit),
                Side::Src => s.as_ref().is_some_and(hit),
                Side::Dst => d.as_ref().is_some_and(hit),
            }
        }
        Atom::Port(side, lo, hi) => ports_match(k, *side, *lo, *hi, &[6, 17, 132]),
        Atom::Mac(side, m) => match side {
            Side::Any => k.eth_src == *m || k.eth_dst == *m,
            Side::Src => k.eth_src == *m,
            Side::Dst => k.eth_dst == *m,
        },
        Atom::Tcp => ip.is_some_and(|i| i.proto == 6),
        Atom::Udp => ip.is_some_and(|i| i.proto == 17),
        Atom::Icmp => ip.is_some_and(|i| i.proto == 1 && i.src.is_ipv4()),
        Atom::Icmp6 => ip.is_some_and(|i| i.proto == 58),
        Atom::Arp => k.ethertype == 0x0806,
        Atom::Ip => k.ethertype == 0x0800,
        Atom::Ip6 => k.ethertype == 0x86dd,
        Atom::Dns => {
            ports_match(k, Side::Any, 53, 53, &[6, 17])
                || ports_match(k, Side::Any, 5353, 5353, &[17])
                || ports_match(k, Side::Any, 5355, 5355, &[17])
        }
        Atom::Dhcp => {
            ports_match(k, Side::Any, 67, 68, &[17]) || ports_match(k, Side::Any, 546, 547, &[17])
        }
        Atom::Http => {
            ports_match(k, Side::Any, 80, 80, &[6]) || ports_match(k, Side::Any, 8080, 8080, &[6])
        }
        Atom::Quic => ports_match(k, Side::Any, 443, 443, &[17]),
        Atom::Broadcast => k.eth_dst == [0xff; 6],
        Atom::Multicast => k.eth_dst[0] & 1 != 0 && k.eth_dst != [0xff; 6],
        Atom::Less(_) | Atom::Greater(_) | Atom::Blocked | Atom::Cable | Atom::Lost => {
            unreachable!()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze::tests::*;

    fn m(f: &str, frame: &[u8]) -> bool {
        Filter::parse(f).unwrap().matches(frame, Verdict::Pass)
    }

    #[test]
    fn atomes_de_base() {
        let s = sample_frames();
        let arp = &s[0];
        let icmp = &s[1];
        let dnsq = &s[3];
        let dhcp = &s[5];
        let syn = &s[6];
        let tls = &s[7];
        assert!(
            m("host 10.0.2.15", icmp) && m("host 93.184.216.34", icmp) && !m("host 1.2.3.4", icmp)
        );
        assert!(
            m("src host 10.0.2.15", icmp)
                && !m("dst host 10.0.2.15", icmp)
                && m("dst host 93.184.216.34", icmp)
        );
        assert!(
            m("net 10.0.0.0/8", icmp)
                && m("net 93.184.0.0/16", icmp)
                && !m("net 192.168.0.0/16", icmp)
        );
        assert!(m("src net 10.0.0.0/8", icmp) && !m("dst net 10.0.0.0/8", icmp));
        assert!(
            m("port 53", dnsq)
                && m("dst port 53", dnsq)
                && !m("src port 53", dnsq)
                && !m("port 80", dnsq)
        );
        assert!(m("port 400-500", tls) && m("port 443", tls) && !m("port 444-500", tls));
        assert!(
            m("tcp", syn) && !m("udp", syn) && m("udp", dnsq) && m("icmp", icmp) && m("arp", arp)
        );
        assert!(m("dns", dnsq) && !m("dns", syn) && m("dhcp", dhcp) && !m("dhcp", dnsq));
        assert!(m("ip", icmp) && !m("ip", arp) && m("icmp6", &s[2]) && m("ip6", &s[2]));
        assert!(m("broadcast", arp) && !m("broadcast", icmp) && m("mac 52:54:00:00:00:01", icmp));
        assert!(m("src mac 52:54:00:00:00:01", icmp) && !m("dst mac 52:54:00:00:00:01", icmp));
        assert!(m("less 60", arp) && !m("greater 100", arp) && m("greater 100", tls));
    }

    #[test]
    fn arp_et_host() {
        let arp = &sample_frames()[0];
        assert!(
            m("host 10.0.2.2", arp)
                && m("src host 10.0.2.15", arp)
                && m("arp and host 10.0.2.15", arp)
        );
        assert!(!m("tcp", arp) && !m("port 80", arp));
    }

    #[test]
    fn combinaisons() {
        let s = sample_frames();
        let tls = &s[7];
        let dnsq = &s[3];
        assert!(
            m("tcp and port 443", tls) && m("tcp port 443", tls) && !m("udp and port 443", tls)
        );
        assert!(
            m("tcp or udp", dnsq) && m("not tcp", dnsq) && !m("not tcp", tls) && m("!tcp", dnsq)
        );
        assert!(m("(port 53 or port 443) and not icmp", tls));
        assert!(m("host 10.0.2.15 and (port 53 or port 80) and udp", dnsq));
        assert!(!m("host 10.0.2.15 and not (port 53 or port 80)", dnsq));
        assert!(m("TCP AND PORT 443", tls) && m("tcp && port 443", tls) && m("udp || tcp", tls));
        assert!(m("", dnsq) && m("   ", dnsq), "filtre vide : tout passe");
        assert!(Filter::parse("").unwrap().is_empty());
    }

    #[test]
    fn verdicts() {
        let f = &sample_frames()[6];
        let blocked = Filter::parse("blocked").unwrap();
        assert!(
            !blocked.matches(f, Verdict::Pass)
                && blocked.matches(f, Verdict::Firewall)
                && blocked.matches(f, Verdict::Cable)
        );
        let cable = Filter::parse("cable and tcp").unwrap();
        assert!(cable.matches(f, Verdict::Cable) && !cable.matches(f, Verdict::Firewall));
    }

    #[test]
    fn ipv6() {
        let f = &sample_frames()[2];
        assert!(m("host ::1", f) && m("net ::/8", f) && !m("host ::2", f) && m("ip6 and icmp6", f));
    }

    fn err(f: &str) -> FilterError {
        Filter::parse(f).unwrap_err()
    }

    #[test]
    fn erreurs_claires() {
        let e = err("host");
        assert!(
            e.msg.contains("adresse IP attendue après « host »") && e.msg.contains("fin du filtre"),
            "{e}"
        );
        let e = err("host 10.0.0");
        assert_eq!(e.col, 5);
        assert!(e.msg.contains("adresse IP invalide « 10.0.0 »"));
        assert!(err("port 0").msg.contains("port invalide"));
        assert!(err("port 70000").msg.contains("port invalide"));
        assert!(err("port 9-3").msg.contains("port invalide"));
        assert!(err("net 10.0.0.0/33").msg.contains("préfixe invalide"));
        assert!(err("net 10.0.0.0/x").msg.contains("préfixe invalide"));
        assert!(err("mac zz").msg.contains("adresse MAC invalide"));
        assert!(err("tcp and").msg.contains("expression attendue"));
        assert!(err("(tcp").msg.contains("parenthèse ouvrante sans"));
        assert!(
            err("tcp)").msg.contains("« ) » sans « ( »") || err("tcp)").msg.contains("inattendu")
        );
        assert!(err("and tcp")
            .msg
            .contains("expression attendue avant « and »"));
        assert!(err("tcp & udp").msg.contains("« && » attendu"));
        assert!(err("src tcp")
            .msg
            .contains("host, net, port ou mac attendu après « src »"));
        assert!(err("src").msg.contains("host, net, port ou mac attendu"));
        assert!(err("foo").msg.contains("mot inconnu « foo »"));
        assert!(err("tcp @").msg.contains("caractère inattendu « @ »"));
        assert!(err("less x").msg.contains("longueur invalide"));
        let x = err("tcp and host 1.2.3");
        let t = x.explain("tcp and host 1.2.3");
        assert!(
            t.contains("colonne 14") && t.lines().count() == 3 && t.ends_with("^"),
            "{t}"
        );
    }

    #[test]
    fn filtre_jamais_de_panique_sur_trames_cassees() {
        let f = Filter::parse("(host 10.0.2.15 or net 1.0.0.0/8) and not port 80 or dns or arp")
            .unwrap();
        let frames = sample_frames();
        for fr in &frames {
            for n in 0..=fr.len() {
                let _ = f.matches(&fr[..n], Verdict::Pass);
            }
        }
    }

    #[test]
    fn filtres_demesures_refuses() {
        assert!(Filter::parse(&"!".repeat(4000)).is_err());
        assert!(Filter::parse(&"(".repeat(4000)).is_err());
        assert!(Filter::parse(&"tcp ".repeat(5000)).is_err());
        assert!(Filter::parse(&"tcp ".repeat(1000)).is_ok());
        assert!(Filter::parse("not (tcp or (udp and not port 53))").is_ok());
    }
}
