//! Pare-feu par carte (étape 15b) : règles ordonnées, politique par défaut, modèles. Appliqué par
//! le démon à chaque trame, au niveau du commutateur : le trafic sortant d'une carte est filtré
//! par ses règles « sortant », la trame livrée à une carte (venant d'une autre VM, de la
//! passerelle ou du NAT) par ses règles « entrant ». Les trames qui traversent le NAT passent donc
//! aussi par le pare-feu, comme celles entre deux VM.
//!
//! Sémantique (sans état, première règle qui correspond) :
//! - `net` : adresse **distante** (destination pour une règle sortante, source pour une règle
//!   entrante), en CIDR ;
//! - `ports` : port **de destination** du paquet (liste `80,443,1000-2000`), TCP et UDP seulement ;
//! - ARP passe toujours (sans lui, plus aucune résolution) ; les autres protocoles que IPv4
//!   (IPv6, etc.) sont bloqués si `block_other`.

use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

use crate::def::Addressing;
use crate::pkt::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Vers la VM.
    In,
    /// Depuis la VM.
    Out,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    #[default]
    Allow,
    Block,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Proto {
    #[default]
    Any,
    Tcp,
    Udp,
    Icmp,
}

impl Proto {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "any" | "tous" | "tout" | "all" | "*" => Some(Proto::Any),
            "tcp" => Some(Proto::Tcp),
            "udp" => Some(Proto::Udp),
            "icmp" => Some(Proto::Icmp),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Proto::Any => "tous",
            Proto::Tcp => "tcp",
            Proto::Udp => "udp",
            Proto::Icmp => "icmp",
        }
    }
}

impl Direction {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "in" | "entrant" | "entrante" => Some(Direction::In),
            "out" | "sortant" | "sortante" => Some(Direction::Out),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Direction::In => "entrant",
            Direction::Out => "sortant",
        }
    }
}

impl Action {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "allow" | "autoriser" | "autorise" | "accept" => Some(Action::Allow),
            "block" | "bloquer" | "bloque" | "deny" | "drop" => Some(Action::Block),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Action::Allow => "autoriser",
            Action::Block => "bloquer",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub dir: Direction,
    pub action: Action,
    #[serde(default)]
    pub proto: Proto,
    /// Réseau distant `a.b.c.d/n` (ou adresse seule) ; absent : toutes les adresses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net: Option<String>,
    /// Ports de destination `80,443,1000-2000` ; absent : tous.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

impl Rule {
    pub fn new(dir: Direction, action: Action) -> Self {
        Self {
            dir,
            action,
            proto: Proto::Any,
            net: None,
            ports: None,
            comment: None,
        }
    }
    pub fn proto(mut self, p: Proto) -> Self {
        self.proto = p;
        self
    }
    pub fn net(mut self, n: &str) -> Self {
        self.net = Some(n.into());
        self
    }
    pub fn ports(mut self, p: &str) -> Self {
        self.ports = Some(p.into());
        self
    }
    pub fn comment(mut self, c: &str) -> Self {
        self.comment = Some(c.into());
        self
    }

    /// Résumé lisible : `sortant bloquer tcp 10.0.0.0/8 ports 80,443`.
    pub fn describe(&self) -> String {
        let mut s = format!(
            "{} {} {}",
            self.dir.label(),
            self.action.label(),
            self.proto.label()
        );
        if let Some(n) = &self.net {
            s.push_str(&format!(" réseau {n}"));
        }
        if let Some(p) = &self.ports {
            s.push_str(&format!(" ports {p}"));
        }
        s
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirewallConfig {
    /// Modèle appliqué en dernier (`allow_all`, `internet_only`, `local_blocked`, `cut`) ; absent
    /// pour des règles personnalisées.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    #[serde(default)]
    pub default_in: Action,
    #[serde(default)]
    pub default_out: Action,
    /// Bloque aussi les trames qui ne sont ni ARP ni IPv4 (IPv6, etc.).
    #[serde(default)]
    pub block_other: bool,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

impl Default for FirewallConfig {
    fn default() -> Self {
        Self {
            template: None,
            default_in: Action::Allow,
            default_out: Action::Allow,
            block_other: false,
            rules: Vec::new(),
        }
    }
}

pub const TEMPLATES: [(&str, &str); 4] = [
    ("allow_all", "Tout autoriser"),
    ("internet_only", "Internet seulement"),
    ("local_blocked", "Réseau local bloqué"),
    ("cut", "Coupé"),
];

pub fn template_label(id: &str) -> Option<&'static str> {
    TEMPLATES.iter().find(|(i, _)| *i == id).map(|(_, l)| *l)
}

/// Identifiant d'un modèle à partir d'un nom saisi (id, libellé, variantes).
pub fn parse_template(s: &str) -> Option<&'static str> {
    let k: String = s
        .to_lowercase()
        .replace(['é', 'è', 'ê'], "e")
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    let k = k.trim_matches('_');
    match k {
        "allow_all" | "all" | "tout_autoriser" | "tout" | "autoriser" | "default" => {
            Some("allow_all")
        }
        "internet_only" | "internet" | "internet_seulement" => Some("internet_only"),
        "local_blocked" | "local" | "reseau_local_bloque" => Some("local_blocked"),
        "cut" | "coupe" | "off" => Some("cut"),
        _ => None,
    }
}

const PRIVATE: [&str; 8] = [
    "0.0.0.0/8",
    "100.64.0.0/10",
    "198.18.0.0/15",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "169.254.0.0/16",
    "127.0.0.0/8",
];

impl FirewallConfig {
    /// Aucun filtrage du tout.
    pub fn is_allow_all(&self) -> bool {
        self.rules.is_empty()
            && self.default_in == Action::Allow
            && self.default_out == Action::Allow
            && !self.block_other
    }

    /// Modèle `id` pour un réseau d'adressage `a`.
    #[allow(clippy::vec_init_then_push)]
    pub fn from_template(id: &str, a: &Addressing) -> Option<Self> {
        use Action::*;
        use Direction::*;
        let gw = format!("{}/32", a.gateway());
        let dns = format!("{}/32", a.dns());
        let smb = format!("{}/32", a.smb());
        let mut c = Self {
            template: Some(id.to_string()),
            ..Self::default()
        };
        match id {
            "allow_all" => {}
            "cut" => {
                c.default_in = Block;
                c.default_out = Block;
                c.block_other = true;
            }
            "internet_only" | "local_blocked" => {
                c.block_other = true;
                let mut r = Vec::new();
                // Services de la passerelle : DHCP, DNS, ping de la passerelle, Samba.
                r.push(
                    Rule::new(Out, Allow)
                        .proto(Proto::Udp)
                        .net(&gw)
                        .ports("53,67")
                        .comment("DHCP et DNS de la passerelle"),
                );
                r.push(
                    Rule::new(Out, Allow)
                        .proto(Proto::Udp)
                        .net(&dns)
                        .ports("53")
                        .comment("DNS"),
                );
                r.push(
                    Rule::new(Out, Allow)
                        .proto(Proto::Icmp)
                        .net(&gw)
                        .comment("ping de la passerelle"),
                );
                r.push(
                    Rule::new(Out, Allow)
                        .proto(Proto::Tcp)
                        .net(&smb)
                        .ports("445")
                        .comment("dossier partagé (Samba)"),
                );
                if id == "local_blocked" {
                    r.push(
                        Rule::new(Out, Allow)
                            .net(&gw)
                            .comment("le Mac (passerelle) reste joignable"),
                    );
                } else {
                    for p in [Proto::Tcp, Proto::Udp] {
                        r.push(
                            Rule::new(Out, Block)
                                .proto(p)
                                .net(&gw)
                                .comment("le Mac (passerelle) : services interdits"),
                        );
                    }
                }
                for n in PRIVATE {
                    r.push(
                        Rule::new(Out, Block)
                            .net(n)
                            .comment("réseaux privés, lien-local, boucle locale"),
                    );
                }
                r.push(
                    Rule::new(Out, Block)
                        .net("224.0.0.0/4")
                        .comment("multicast (découverte d'autres machines)"),
                );
                // Entrant : la passerelle et ses services répondent ; les autres machines privées non.
                r.push(
                    Rule::new(In, Allow)
                        .net(&format!("{}/30", a.ip(0)))
                        .comment("passerelle et DNS"),
                );
                r.push(Rule::new(In, Allow).net(&smb).comment("dossier partagé"));
                for n in PRIVATE {
                    r.push(
                        Rule::new(In, Block)
                            .net(n)
                            .comment("autres machines des réseaux privés"),
                    );
                }
                r.push(Rule::new(In, Block).net("224.0.0.0/4").comment("multicast"));
                c.rules = r;
            }
            _ => return None,
        }
        Some(c)
    }

    /// Les règles sont-elles valides ?
    pub fn validate(&self) -> Result<(), String> {
        if self.rules.len() > 200 {
            return Err("200 règles au plus".into());
        }
        for (i, r) in self.rules.iter().enumerate() {
            CRule::compile(r).map_err(|e| format!("règle {} : {e}", i + 1))?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct CRule {
    dir: Direction,
    action: Action,
    proto: Proto,
    net: Option<(u32, u32)>,
    ports: Vec<(u16, u16)>,
}

/// `a.b.c.d/n` ou `a.b.c.d` → (réseau, masque).
pub fn parse_cidr(s: &str) -> Result<(u32, u32), String> {
    let (ip, p) = match s.split_once('/') {
        Some((a, b)) => (
            a,
            b.parse::<u8>()
                .map_err(|_| format!("préfixe invalide : {s}"))?,
        ),
        None => (s, 32),
    };
    if p > 32 {
        return Err(format!("préfixe invalide : {s}"));
    }
    let ip: Ipv4Addr = ip
        .trim()
        .parse()
        .map_err(|_| format!("adresse invalide : {s}"))?;
    let mask = if p == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(p))
    };
    Ok((u32::from(ip) & mask, mask))
}

/// `80`, `80,443`, `1000-2000` → intervalles.
pub fn parse_ports(s: &str) -> Result<Vec<(u16, u16)>, String> {
    let mut v = Vec::new();
    for part in s.split(',') {
        let part = part.trim();
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (a.trim(), b.trim()),
            None => (part, part),
        };
        let a: u16 = a
            .parse()
            .map_err(|_| format!("port invalide : « {part} »"))?;
        let b: u16 = b
            .parse()
            .map_err(|_| format!("port invalide : « {part} »"))?;
        if a == 0 || b < a {
            return Err(format!("intervalle de ports invalide : « {part} »"));
        }
        v.push((a, b));
    }
    if v.is_empty() {
        return Err("liste de ports vide".into());
    }
    Ok(v)
}

impl CRule {
    fn compile(r: &Rule) -> Result<Self, String> {
        let ports = match &r.ports {
            Some(p) => {
                if matches!(r.proto, Proto::Icmp) {
                    return Err("des ports n'ont pas de sens pour ICMP".into());
                }
                parse_ports(p)?
            }
            None => Vec::new(),
        };
        Ok(Self {
            dir: r.dir,
            action: r.action,
            proto: r.proto,
            net: r.net.as_deref().map(parse_cidr).transpose()?,
            ports,
        })
    }
}

/// Champs d'un paquet utiles au filtrage.
struct Pkt {
    proto: u8,
    src: Ipv4Addr,
    dst: Ipv4Addr,
    /// Port de destination (premier fragment TCP/UDP seulement).
    dport: Option<u16>,
}

fn parse_pkt(frame: &[u8]) -> Option<Pkt> {
    if frame.len() < 34 || be16(frame, 12) != ETH_IP || frame[14] >> 4 != 4 {
        return None;
    }
    let b = &frame[14..];
    let ihl = usize::from(b[0] & 0xf) * 4;
    if ihl < 20 || b.len() < ihl {
        return None;
    }
    let proto = b[9];
    let first_fragment = be16(b, 6) & 0x1fff == 0;
    let dport = (first_fragment && matches!(proto, PROTO_TCP | PROTO_UDP) && b.len() >= ihl + 4)
        .then(|| be16(b, ihl + 2));
    Some(Pkt {
        proto,
        src: ip4(b, 12),
        dst: ip4(b, 16),
        dport,
    })
}

/// Compteurs d'une règle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleStat {
    pub rule: Rule,
    /// Paquets qui ont correspondu à la règle (bloqués si l'action est « bloquer »).
    pub hits: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FirewallStats {
    pub template: Option<String>,
    pub default_in: Action,
    pub default_out: Action,
    pub block_other: bool,
    pub rules: Vec<RuleStat>,
    /// Paquets bloqués par la politique par défaut (entrant, sortant) et par `block_other`.
    pub default_in_blocked: u64,
    pub default_out_blocked: u64,
    pub other_blocked: u64,
    /// Total des paquets bloqués (règles « bloquer » + politique par défaut + autres).
    pub blocked_total: u64,
}

pub struct Firewall {
    cfg: FirewallConfig,
    rules: Vec<CRule>,
    hits: Vec<u64>,
    default_blocked: [u64; 2],
    other_blocked: u64,
    active: bool,
}

impl Default for Firewall {
    fn default() -> Self {
        Self::new(FirewallConfig::default()).expect("pare-feu vide")
    }
}

impl Firewall {
    pub fn new(cfg: FirewallConfig) -> Result<Self, String> {
        let rules = cfg
            .rules
            .iter()
            .map(CRule::compile)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            hits: vec![0; rules.len()],
            active: !cfg.is_allow_all(),
            cfg,
            rules,
            default_blocked: [0; 2],
            other_blocked: 0,
        })
    }

    /// Remplace la configuration (les compteurs repartent de zéro).
    pub fn set(&mut self, cfg: FirewallConfig) -> Result<(), String> {
        *self = Self::new(cfg)?;
        Ok(())
    }

    pub fn config(&self) -> &FirewallConfig {
        &self.cfg
    }

    /// Faux : aucune règle, rien à évaluer (chemin rapide).
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// `true` : la trame passe.
    pub fn check(&mut self, dir: Direction, frame: &[u8]) -> bool {
        if !self.active || frame.len() < 14 {
            return true;
        }
        let et = be16(frame, 12);
        if et == ETH_ARP {
            return true;
        }
        // Étiquette VLAN : les règles ne liraient pas ce qu'elle transporte, et beaucoup de systèmes
        // l'ignorent à la réception. Un invité n'a pas à en poser.
        let tagged = matches!(et, 0x8100 | 0x88a8 | 0x9100);
        let Some(p) = parse_pkt(frame).filter(|_| !tagged) else {
            if self.cfg.block_other || tagged {
                self.other_blocked += 1;
                return false;
            }
            return true;
        };
        let remote = u32::from(if dir == Direction::Out { p.dst } else { p.src });
        for (i, r) in self.rules.iter().enumerate() {
            if r.dir != dir {
                continue;
            }
            match (r.proto, p.proto) {
                (Proto::Any, _) => {}
                (Proto::Tcp, PROTO_TCP) | (Proto::Udp, PROTO_UDP) | (Proto::Icmp, PROTO_ICMP) => {}
                _ => continue,
            }
            if let Some((net, mask)) = r.net {
                if remote & mask != net {
                    continue;
                }
            }
            if !r.ports.is_empty() {
                let Some(dp) = p.dport else { continue };
                if !r.ports.iter().any(|(a, b)| (*a..=*b).contains(&dp)) {
                    continue;
                }
            }
            self.hits[i] += 1;
            return r.action == Action::Allow;
        }
        let d = if dir == Direction::In {
            self.cfg.default_in
        } else {
            self.cfg.default_out
        };
        if d == Action::Block {
            self.default_blocked[usize::from(dir == Direction::Out)] += 1;
            return false;
        }
        true
    }

    pub fn stats(&self) -> FirewallStats {
        let mut blocked = self.default_blocked[0] + self.default_blocked[1] + self.other_blocked;
        for (r, h) in self.rules.iter().zip(&self.hits) {
            if r.action == Action::Block {
                blocked += h;
            }
        }
        FirewallStats {
            template: self.cfg.template.clone(),
            default_in: self.cfg.default_in,
            default_out: self.cfg.default_out,
            block_other: self.cfg.block_other,
            rules: self
                .cfg
                .rules
                .iter()
                .zip(&self.hits)
                .map(|(r, h)| RuleStat {
                    rule: r.clone(),
                    hits: *h,
                })
                .collect(),
            default_in_blocked: self.default_blocked[0],
            default_out_blocked: self.default_blocked[1],
            other_blocked: self.other_blocked,
            blocked_total: blocked,
        }
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::def::{NetKind, NetworkDef};

    const A: Mac = [0x52, 0x54, 0, 0, 0, 1];
    const B: Mac = [0x52, 0x54, 0, 0, 0, 2];

    fn addr() -> Addressing {
        NetworkDef::new("t", NetKind::Shared, "10.0.2.0/24", true)
            .addressing()
            .unwrap()
    }

    fn udp(src: &str, dst: &str, dport: u16) -> Vec<u8> {
        let (s, d): (Ipv4Addr, Ipv4Addr) = (src.parse().unwrap(), dst.parse().unwrap());
        build_ip_frame(
            B,
            A,
            1,
            s,
            d,
            PROTO_UDP,
            &build_udp(s, d, 5000, dport, b"x"),
        )
    }
    fn tcp(src: &str, dst: &str, dport: u16) -> Vec<u8> {
        let (s, d): (Ipv4Addr, Ipv4Addr) = (src.parse().unwrap(), dst.parse().unwrap());
        let seg = crate::testkit::tcp_seg(5000, dport, 1, 0, crate::nat::F_SYN, &[]);
        build_ip_frame(B, A, 1, s, d, PROTO_TCP, &seg)
    }
    fn icmp(src: &str, dst: &str) -> Vec<u8> {
        let (s, d): (Ipv4Addr, Ipv4Addr) = (src.parse().unwrap(), dst.parse().unwrap());
        build_ip_frame(B, A, 1, s, d, PROTO_ICMP, &[8, 0, 0, 0, 0, 1, 0, 1])
    }

    #[test]
    fn tout_autoriser_ne_filtre_rien() {
        let mut f = Firewall::default();
        assert!(!f.is_active());
        assert!(f.check(Direction::Out, &tcp("10.0.2.100", "10.0.2.101", 22)));
        assert_eq!(f.stats().blocked_total, 0);
    }

    #[test]
    fn etiquette_vlan_bloquee_si_le_pare_feu_est_actif() {
        let mut t = tcp("10.0.2.100", "1.1.1.1", 443);
        t.splice(12..12, [0x81, 0, 0, 5]);
        assert!(Firewall::default().check(Direction::Out, &t));
        let mut cfg = FirewallConfig::default();
        cfg.rules = vec![Rule::new(Direction::Out, Action::Block).ports("443")];
        assert!(!Firewall::new(cfg).unwrap().check(Direction::Out, &t));
    }

    #[test]
    fn premiere_regle_gagne_et_compteurs() {
        let mut cfg = FirewallConfig::default();
        cfg.rules = vec![
            Rule::new(Direction::Out, Action::Allow)
                .proto(Proto::Tcp)
                .ports("443"),
            Rule::new(Direction::Out, Action::Block)
                .proto(Proto::Tcp)
                .net("1.1.1.0/24"),
            Rule::new(Direction::In, Action::Block).ports("3389,5000-5010"),
        ];
        let mut f = Firewall::new(cfg).unwrap();
        assert!(f.check(Direction::Out, &tcp("10.0.2.100", "1.1.1.1", 443)));
        assert!(!f.check(Direction::Out, &tcp("10.0.2.100", "1.1.1.1", 80)));
        assert!(f.check(Direction::Out, &tcp("10.0.2.100", "8.8.8.8", 80)));
        assert!(!f.check(Direction::In, &tcp("10.0.2.101", "10.0.2.100", 3389)));
        assert!(!f.check(Direction::In, &tcp("10.0.2.101", "10.0.2.100", 5005)));
        assert!(f.check(Direction::In, &udp("10.0.2.101", "10.0.2.100", 5011)));
        // Un sens ne touche pas l'autre.
        assert!(f.check(Direction::Out, &tcp("10.0.2.100", "10.0.2.101", 3389)));
        let s = f.stats();
        assert_eq!(
            s.rules.iter().map(|r| r.hits).collect::<Vec<_>>(),
            vec![1, 1, 2]
        );
        assert_eq!(s.blocked_total, 3);
    }

    #[test]
    fn politique_par_defaut_et_autres_protocoles() {
        let mut cfg = FirewallConfig::default();
        cfg.default_in = Action::Block;
        cfg.block_other = true;
        cfg.rules = vec![Rule::new(Direction::In, Action::Allow).proto(Proto::Icmp)];
        let mut f = Firewall::new(cfg).unwrap();
        assert!(f.check(Direction::In, &icmp("8.8.8.8", "10.0.2.100")));
        assert!(!f.check(Direction::In, &udp("8.8.8.8", "10.0.2.100", 53)));
        assert!(f.check(Direction::Out, &udp("10.0.2.100", "8.8.8.8", 53)));
        // IPv6 (ethertype 0x86dd) : bloqué ; ARP : toujours permis.
        let mut v6 = vec![0u8; 60];
        v6[12..14].copy_from_slice(&0x86ddu16.to_be_bytes());
        assert!(!f.check(Direction::Out, &v6));
        let mut arp = vec![0u8; 42];
        arp[12..14].copy_from_slice(&ETH_ARP.to_be_bytes());
        assert!(f.check(Direction::In, &arp));
        let s = f.stats();
        assert_eq!((s.default_in_blocked, s.other_blocked), (1, 1));
    }

    #[test]
    fn modele_internet_seulement() {
        let mut f = Firewall::new(FirewallConfig::from_template("internet_only", &addr()).unwrap())
            .unwrap();
        let out = |f: &mut Firewall, fr: Vec<u8>| f.check(Direction::Out, &fr);
        // Internet : oui.
        assert!(out(&mut f, tcp("10.0.2.100", "93.184.216.34", 443)));
        assert!(out(&mut f, udp("10.0.2.100", "8.8.8.8", 53)));
        assert!(out(&mut f, icmp("10.0.2.100", "1.1.1.1")));
        // Services de la passerelle : DHCP/DNS, ping, Samba.
        assert!(out(&mut f, udp("0.0.0.0", "255.255.255.255", 67)));
        assert!(out(&mut f, udp("10.0.2.100", "10.0.2.3", 53)));
        assert!(out(&mut f, udp("10.0.2.100", "10.0.2.2", 53)));
        assert!(out(&mut f, icmp("10.0.2.100", "10.0.2.2")));
        assert!(out(&mut f, tcp("10.0.2.100", "10.0.2.4", 445)));
        // Le Mac (passerelle), l'autre VM, le réseau local : non.
        assert!(!out(&mut f, tcp("10.0.2.100", "10.0.2.2", 22)));
        assert!(!out(&mut f, udp("10.0.2.100", "10.0.2.2", 5353)));
        assert!(!out(&mut f, tcp("10.0.2.100", "10.0.2.101", 3389)));
        assert!(!out(&mut f, icmp("10.0.2.100", "10.0.2.101")));
        assert!(!out(&mut f, tcp("10.0.2.100", "192.168.1.10", 80)));
        assert!(!out(&mut f, tcp("10.0.2.100", "127.0.0.1", 80)));
        assert!(!out(&mut f, tcp("10.0.2.100", "172.20.0.1", 80)));
        assert!(!out(&mut f, udp("10.0.2.100", "169.254.1.1", 80)));
        assert!(!out(&mut f, udp("10.0.2.100", "224.0.0.251", 5353)));
        // CGNAT (VPN type Tailscale), bancs d'essai et « ce réseau ».
        for n in [
            "100.64.0.1",
            "100.127.255.254",
            "198.18.0.1",
            "198.19.0.1",
            "0.1.2.3",
        ] {
            assert!(!out(&mut f, tcp("10.0.2.100", n, 80)), "{n}");
        }
        // Entrant : réponses d'Internet et de la passerelle, pas des autres VM.
        let inn = |f: &mut Firewall, fr: Vec<u8>| f.check(Direction::In, &fr);
        assert!(inn(&mut f, tcp("93.184.216.34", "10.0.2.100", 50000)));
        assert!(inn(&mut f, udp("10.0.2.2", "10.0.2.100", 68)));
        assert!(inn(&mut f, tcp("10.0.2.2", "10.0.2.100", 3389)));
        assert!(!inn(&mut f, tcp("10.0.2.101", "10.0.2.100", 3389)));
        assert!(!inn(&mut f, tcp("192.168.1.10", "10.0.2.100", 3389)));
        assert!(f.stats().blocked_total >= 9);
    }

    #[test]
    fn modeles_reseau_local_bloque_et_coupe() {
        let mut f = Firewall::new(FirewallConfig::from_template("local_blocked", &addr()).unwrap())
            .unwrap();
        // Le Mac reste joignable (passerelle), pas les autres machines.
        assert!(f.check(Direction::Out, &tcp("10.0.2.100", "10.0.2.2", 22)));
        assert!(!f.check(Direction::Out, &tcp("10.0.2.100", "10.0.2.101", 22)));
        assert!(f.check(Direction::Out, &tcp("10.0.2.100", "8.8.8.8", 443)));
        let mut c = Firewall::new(FirewallConfig::from_template("cut", &addr()).unwrap()).unwrap();
        assert!(!c.check(Direction::Out, &tcp("10.0.2.100", "8.8.8.8", 443)));
        assert!(!c.check(Direction::In, &tcp("8.8.8.8", "10.0.2.100", 443)));
        let mut arp = vec![0u8; 42];
        arp[12..14].copy_from_slice(&ETH_ARP.to_be_bytes());
        assert!(c.check(Direction::Out, &arp));
        assert!(FirewallConfig::from_template("zzz", &addr()).is_none());
        assert!(FirewallConfig::from_template("allow_all", &addr())
            .unwrap()
            .is_allow_all());
    }

    #[test]
    fn validation_et_noms_de_modeles() {
        assert!(parse_cidr("10.0.0.0/8").is_ok());
        assert!(parse_cidr("10.0.0.0/33").is_err());
        assert!(parse_cidr("x").is_err());
        assert_eq!(parse_ports("80, 443,1000-1002").unwrap().len(), 3);
        assert!(parse_ports("0").is_err());
        assert!(parse_ports("9-3").is_err());
        let mut c = FirewallConfig::default();
        c.rules = vec![Rule::new(Direction::In, Action::Block)
            .proto(Proto::Icmp)
            .ports("80")];
        assert!(c.validate().is_err());
        assert_eq!(parse_template("Internet seulement"), Some("internet_only"));
        assert_eq!(parse_template("Coupé"), Some("cut"));
        assert_eq!(parse_template("réseau local bloqué"), Some("local_blocked"));
        assert_eq!(parse_template("Tout autoriser"), Some("allow_all"));
        assert_eq!(parse_template("?"), None);
        // Fragment non initial : un port ne correspond pas, une règle sans port oui.
        let mut f = Firewall::new(FirewallConfig {
            rules: vec![Rule::new(Direction::Out, Action::Block).ports("80")],
            ..FirewallConfig::default()
        })
        .unwrap();
        let mut fr = tcp("10.0.2.100", "8.8.8.8", 80);
        fr[14 + 6] = 0x00;
        fr[14 + 7] = 0x08; // décalage de fragment non nul
        assert!(f.check(Direction::Out, &fr));
    }

    #[test]
    fn serialisation_stable() {
        let c = FirewallConfig::from_template("internet_only", &addr()).unwrap();
        let s = serde_json::to_string(&c).unwrap();
        let back: FirewallConfig = serde_json::from_str(&s).unwrap();
        assert_eq!(c, back);
        let d: FirewallConfig = serde_json::from_str("{}").unwrap();
        assert!(d.is_allow_all());
    }
}
