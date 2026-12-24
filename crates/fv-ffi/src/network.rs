//! Réseaux et cartes réseau des VM exposés à Swift (étape 15a).

use fv_core::network::{
    CardInfo, CardStats, DirShape, EgressConfig, EgressStatus, FirewallConfig, FirewallStats,
    FwAction, FwDirection, FwProto, FwRule, FwdProto, FwdStatus, IfaceInfo, LaneStats, LeaseInfo,
    NetKind, NetworkInfo, NicInfo, ShapeConfig, ShapeStats, ShowInfo,
};
use std::collections::BTreeSet;
use std::sync::Mutex;

use crate::{FvError, FvManager};

/// Type de réseau.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkKind {
    /// Internet par le Mac (NAT), DHCP et DNS.
    Shared,
    /// VM entre elles, sans Internet ; DHCP et DNS.
    Internal,
    /// VM entre elles seulement ; DHCP optionnel.
    Isolated,
    /// Pont sur une interface physique (Wi-Fi, Ethernet, Ethernet USB) ; assistant réseau requis.
    Bridge,
    /// Interface réelle côté Mac (vmnet, mode hôte) ; assistant réseau requis.
    HostOnly,
}

impl From<NetKind> for NetworkKind {
    fn from(k: NetKind) -> Self {
        match k {
            NetKind::Shared => Self::Shared,
            NetKind::Internal => Self::Internal,
            NetKind::Isolated => Self::Isolated,
            NetKind::Bridge => Self::Bridge,
            NetKind::HostOnly => Self::HostOnly,
        }
    }
}

impl From<NetworkKind> for NetKind {
    fn from(k: NetworkKind) -> Self {
        match k {
            NetworkKind::Shared => Self::Shared,
            NetworkKind::Internal => Self::Internal,
            NetworkKind::Isolated => Self::Isolated,
            NetworkKind::Bridge => Self::Bridge,
            NetworkKind::HostOnly => Self::HostOnly,
        }
    }
}

/// Un réseau virtuel.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NetworkSummary {
    pub name: String,
    pub kind: NetworkKind,
    pub subnet: String,
    pub dhcp: bool,
    /// Cartes connectées en ce moment (démon en marche).
    pub cards: u32,
    pub leases: u32,
    /// Réservations DHCP : (MAC, adresse).
    pub reservations: Vec<NetworkReservation>,
    /// Pont : interface physique (`en7`).
    pub interface: Option<String>,
    /// Pont : repli BPF si vmnet échoue.
    pub bpf_fallback: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NetworkReservation {
    pub mac: String,
    pub ip: String,
}

impl From<NetworkInfo> for NetworkSummary {
    fn from(n: NetworkInfo) -> Self {
        Self {
            name: n.def.name,
            kind: n.def.kind.into(),
            subnet: n.def.subnet,
            dhcp: n.def.dhcp,
            interface: n.def.interface,
            bpf_fallback: n.def.bpf_fallback,
            cards: n.cards as u32,
            leases: n.leases as u32,
            reservations: n
                .def
                .reservations
                .into_iter()
                .map(|(mac, ip)| NetworkReservation {
                    mac,
                    ip: ip.to_string(),
                })
                .collect(),
        }
    }
}

/// Un bail DHCP.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NetworkLease {
    pub mac: String,
    pub ip: String,
    pub hostname: Option<String>,
    pub vm: Option<String>,
    /// Fin du bail (secondes Unix).
    pub expires: u64,
    pub active: bool,
}

impl From<LeaseInfo> for NetworkLease {
    fn from(l: LeaseInfo) -> Self {
        Self {
            mac: l.mac,
            ip: l.ip.to_string(),
            hostname: l.hostname,
            vm: l.vm,
            expires: l.expires,
            active: l.active,
        }
    }
}

/// Une carte connectée au démon.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NetworkCard {
    pub vm: String,
    pub nic: u32,
    pub mac: String,
    pub ip: Option<String>,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub dropped: u64,
}

impl From<CardInfo> for NetworkCard {
    fn from(c: CardInfo) -> Self {
        Self {
            vm: c.vm,
            nic: c.nic,
            mac: c.mac,
            ip: c.ip.map(|i| i.to_string()),
            rx_bytes: c.rx_bytes,
            tx_bytes: c.tx_bytes,
            dropped: c.dropped,
        }
    }
}

/// Détail d'un réseau.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NetworkDetail {
    pub summary: NetworkSummary,
    pub gateway: String,
    pub dns: String,
    pub leases: Vec<NetworkLease>,
    pub cards: Vec<NetworkCard>,
    pub daemon_running: bool,
    /// Pont et hôte seul : état de l'interface ouverte par l'assistant.
    pub uplink: Option<NetworkUplink>,
}

/// État de l'interface réelle d'un pont ou d'un réseau hôte seul (étape 15e).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NetworkUplink {
    pub connected: bool,
    pub interface: Option<String>,
    pub backend: Option<String>,
    pub mac: Option<String>,
    pub mtu: u32,
    pub start_address: Option<String>,
    pub end_address: Option<String>,
    pub subnet_mask: Option<String>,
    pub message: String,
    pub rx_frames: u64,
    pub tx_frames: u64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub dropped: u64,
}

impl From<fv_core::network::UplinkStatus> for NetworkUplink {
    fn from(u: fv_core::network::UplinkStatus) -> Self {
        Self {
            connected: u.connected,
            interface: u.interface,
            backend: u.backend,
            mac: u.mac,
            mtu: u.mtu,
            start_address: u.start_address,
            end_address: u.end_address,
            subnet_mask: u.subnet_mask,
            message: fv_i18n::tr(u.message),
            rx_frames: u.rx_frames,
            tx_frames: u.tx_frames,
            rx_bytes: u.rx_bytes,
            tx_bytes: u.tx_bytes,
            dropped: u.dropped,
        }
    }
}

/// Interface physique du Mac utilisable pour un pont (lecture seule).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct BridgeInterface {
    pub name: String,
    /// Nom lisible (« USB 10/100/1000 LAN (en7) »).
    pub label: String,
    /// `wifi` ou `ethernet`.
    pub kind: String,
    /// Adaptateur Ethernet USB.
    pub usb: bool,
    pub up: bool,
    pub addresses: Vec<String>,
    /// Porte la route par défaut du Mac (un pont dessus est déconseillé).
    pub is_default: bool,
}

/// État de l'assistant réseau privilégié.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NetHelperStatus {
    /// `not_installed`, `not_running`, `outdated` ou `ready`.
    pub state: String,
    pub message: String,
    pub version: Option<String>,
    pub sandboxed: bool,
    pub ready: bool,
}

impl From<ShowInfo> for NetworkDetail {
    fn from(s: ShowInfo) -> Self {
        let summary = NetworkSummary::from(NetworkInfo {
            cards: s.cards.len(),
            leases: s.leases.len(),
            def: s.def,
        });
        Self {
            summary,
            gateway: s.gateway.to_string(),
            dns: s.dns.to_string(),
            leases: s.leases.into_iter().map(Into::into).collect(),
            cards: s.cards.into_iter().map(Into::into).collect(),
            daemon_running: s.running,
            uplink: s.uplink.map(Into::into),
        }
    }
}

/// Dégradation d'un sens (étape 15d).
#[derive(Debug, Clone, Copy, PartialEq, Default, uniffi::Record)]
pub struct ShapeDirInfo {
    pub latency_ms: u32,
    pub jitter_ms: u32,
    pub loss_pct: f32,
    /// kbit/s ; 0 = illimité.
    pub rate_kbit: u32,
    pub duplicate_pct: f32,
    pub reorder_pct: f32,
}

impl From<DirShape> for ShapeDirInfo {
    fn from(d: DirShape) -> Self {
        Self {
            latency_ms: d.latency_ms,
            jitter_ms: d.jitter_ms,
            loss_pct: d.loss_pct,
            rate_kbit: d.rate_kbit,
            duplicate_pct: d.duplicate_pct,
            reorder_pct: d.reorder_pct,
        }
    }
}

impl From<ShapeDirInfo> for DirShape {
    fn from(d: ShapeDirInfo) -> Self {
        Self {
            latency_ms: d.latency_ms,
            jitter_ms: d.jitter_ms,
            loss_pct: d.loss_pct,
            rate_kbit: d.rate_kbit,
            duplicate_pct: d.duplicate_pct,
            reorder_pct: d.reorder_pct,
        }
    }
}

/// Qualité du lien d'une carte : profil (`none`, `3g`, `4g`, `wifi_poor`, `satellite`, `lossy10`,
/// `custom`) et réglages par sens (`out` = VM vers réseau, `inn` = réseau vers VM).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ShapeInfo {
    pub profile: String,
    pub label: String,
    pub out: ShapeDirInfo,
    pub inn: ShapeDirInfo,
}

impl From<&ShapeConfig> for ShapeInfo {
    fn from(c: &ShapeConfig) -> Self {
        let profile = c.profile_id();
        Self {
            label: fv_i18n::tr(fv_core::network::shape_profile_label(&profile)),
            profile,
            out: c.out.into(),
            inn: c.inn.into(),
        }
    }
}

/// Un profil prêt.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ShapeProfileInfo {
    pub id: String,
    pub label: String,
    pub description: String,
}

/// Compteurs d'un sens du lien dégradé.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct ShapeLaneInfo {
    /// Paquets retardés volontairement.
    pub delayed: u64,
    /// Paquets perdus volontairement (perte simulée).
    pub lost: u64,
    /// Paquets perdus parce que la file du débit maximal était pleine.
    pub lost_rate: u64,
    pub duplicated: u64,
    pub reordered: u64,
    pub queued: u32,
}

impl From<LaneStats> for ShapeLaneInfo {
    fn from(l: LaneStats) -> Self {
        Self {
            delayed: l.delayed,
            lost: l.lost,
            lost_rate: l.lost_rate,
            duplicated: l.duplicated,
            reordered: l.reordered,
            queued: l.queued,
        }
    }
}

/// Lien dégradé en direct : réglage appliqué et compteurs.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ShapeLive {
    pub config: ShapeInfo,
    pub out: ShapeLaneInfo,
    pub inn: ShapeLaneInfo,
}

impl From<ShapeStats> for ShapeLive {
    fn from(s: ShapeStats) -> Self {
        Self {
            config: (&s.config).into(),
            out: s.out.into(),
            inn: s.inn.into(),
        }
    }
}

/// Sortie imposée d'une carte : `mode` = `default`, `interface`, `socks5` ou `http`.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct EgressInfo {
    pub mode: String,
    /// Nom de l'interface (mode `interface`) ou hôte du proxy.
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    /// Résolveur imposé (défaut 1.1.1.1).
    pub dns: Option<String>,
    /// « Sortie normale », « Interface en0 », « SOCKS5 127.0.0.1:1080 »…
    pub label: String,
    /// Un mot de passe de proxy est dans le Trousseau.
    pub has_password: bool,
}

impl EgressInfo {
    fn of(c: &EgressConfig, has_password: bool) -> Self {
        // Mode, hôte et port : la même règle que la topologie (`fv-core`).
        let e = fv_core::logic::topology::Egress::from_config(c);
        let dns = match c {
            EgressConfig::Default => None,
            EgressConfig::Interface { dns, .. }
            | EgressConfig::Socks5 { dns, .. }
            | EgressConfig::Http { dns, .. } => *dns,
        };
        Self {
            mode: e.mode,
            host: e.host,
            port: e.port,
            user: c.user().map(String::from),
            dns: dns.map(|d| d.to_string()),
            label: fv_i18n::tr(c.label()),
            has_password,
        }
    }
}

/// Sortie imposée en direct (VM en marche) : état de la coupure de sécurité et compteurs.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct EgressLive {
    pub label: String,
    /// `false` : coupure de sécurité active, le trafic de la carte est bloqué.
    pub ok: bool,
    pub reason: String,
    pub opened: u64,
    pub refused: u64,
    pub cut: u64,
    /// UDP par le proxy : `Some(true)` / `Some(false)` / inconnu.
    pub udp: Option<bool>,
}

impl From<EgressStatus> for EgressLive {
    fn from(e: EgressStatus) -> Self {
        Self {
            label: fv_i18n::tr(e.label),
            ok: e.ok,
            reason: fv_i18n::tr(e.reason),
            opened: e.opened,
            refused: e.refused,
            cut: e.cut,
            udp: e.udp,
        }
    }
}

/// Une interface du Mac utilisable comme sortie.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NetInterface {
    pub name: String,
    /// `wifi`, `ethernet`, `vpn`, `tailscale`, `warp`, `bridge`, `other`.
    pub kind: String,
    pub label: String,
    pub up: bool,
    pub addresses: Vec<String>,
    /// Porte la route par défaut du Mac.
    pub is_default: bool,
}

impl From<IfaceInfo> for NetInterface {
    fn from(i: IfaceInfo) -> Self {
        Self {
            name: i.name,
            kind: i.kind,
            label: fv_i18n::tr(i.label),
            up: i.up,
            addresses: i.addrs.iter().map(|a| a.to_string()).collect(),
            is_default: i.is_default,
        }
    }
}

/// Une carte réseau d'une VM.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct VmNic {
    pub index: u32,
    pub network: String,
    pub mac: String,
    /// Adresse IPv4 (VM en marche, bail connu).
    pub ip: Option<String>,
    /// Câble débranché (coupure réseau).
    pub link_down: bool,
    /// Modèle de pare-feu (`allow_all`, `internet_only`, `local_blocked`, `cut`) ; `None` :
    /// règles personnalisées.
    pub firewall_template: Option<String>,
    pub firewall_rules: u32,
    /// Qualité du lien et sortie imposée (étape 15d).
    pub shaping: ShapeInfo,
    pub egress: EgressInfo,
}

impl From<NicInfo> for VmNic {
    fn from(n: NicInfo) -> Self {
        Self {
            index: n.index,
            network: n.network,
            mac: n.mac,
            ip: n.ip.map(|i| i.to_string()),
            link_down: n.link_down,
            firewall_template: n.firewall_template,
            firewall_rules: n.firewall_rules as u32,
            shaping: (&n.shaping).into(),
            egress: EgressInfo::of(&n.egress, false),
        }
    }
}

/// Une redirection de port du Mac vers une VM, avec son état.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PortForwardInfo {
    pub network: String,
    /// `tcp` ou `udp`.
    pub proto: String,
    /// Adresse d'écoute sur le Mac : `127.0.0.1`, ou `0.0.0.0` (exposé au réseau local).
    pub listen: String,
    pub port: u16,
    /// Nom de VM ou adresse IPv4.
    pub target: String,
    pub target_port: u16,
    /// Redirection créée pour un tunnel (`tunnel:<id>`) : se supprime avec lui.
    pub owner: Option<String>,
    pub active: bool,
    pub target_ip: Option<String>,
    /// État lisible (« active », « la VM … n'a pas encore d'adresse », port pris, etc.).
    pub message: String,
    pub accepted: u64,
    pub active_conns: u32,
    pub bytes_in: u64,
    pub bytes_out: u64,
}

/// Messages traduits qui signalaient un problème : l'état d'une redirection se lit dans le texte
/// français, que l'app ne reçoit plus une fois traduit.
static TRANSLATED_PROBLEMS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn forward_problem(message: &str) -> bool {
    fv_core::logic::network::forward_health(false, false, message)
        == fv_core::logic::network::ForwardHealth::Problem
}

/// Traduit le message d'une redirection en gardant son caractère de problème.
pub(crate) fn forward_message(raw: String) -> String {
    let problem = forward_problem(&raw);
    let shown = fv_i18n::tr(raw);
    if problem && !forward_problem(&shown) {
        if let Ok(mut set) = TRANSLATED_PROBLEMS.lock() {
            set.insert(shown.clone());
        }
    }
    shown
}

/// Le message traduit venait-il d'un problème ?
pub(crate) fn translated_problem(message: &str) -> bool {
    TRANSLATED_PROBLEMS
        .lock()
        .is_ok_and(|set| set.contains(message))
}

fn forward_info(network: String, st: FwdStatus) -> PortForwardInfo {
    PortForwardInfo {
        network,
        proto: st.forward.proto.label().into(),
        listen: st.forward.listen.to_string(),
        port: st.forward.port,
        target: st.forward.target,
        target_port: st.forward.target_port,
        owner: st.forward.label,
        active: st.active,
        target_ip: st.target_ip.map(|i| i.to_string()),
        message: forward_message(st.message),
        accepted: st.accepted,
        active_conns: st.active_conns,
        bytes_in: st.bytes_in,
        bytes_out: st.bytes_out,
    }
}

/// Une règle de pare-feu, avec son compteur de paquets.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FirewallRuleInfo {
    /// `in` (vers la VM) ou `out` (depuis la VM).
    pub direction: String,
    /// `allow` ou `block`.
    pub action: String,
    /// `any`, `tcp`, `udp` ou `icmp`.
    pub proto: String,
    pub net: Option<String>,
    pub ports: Option<String>,
    pub comment: Option<String>,
    pub hits: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FirewallInfo {
    pub template: Option<String>,
    pub default_in: String,
    pub default_out: String,
    pub block_other: bool,
    pub rules: Vec<FirewallRuleInfo>,
    pub blocked_total: u64,
    pub default_in_blocked: u64,
    pub default_out_blocked: u64,
    pub other_blocked: u64,
}

fn action_key(a: FwAction) -> String {
    match a {
        FwAction::Allow => "allow".into(),
        FwAction::Block => "block".into(),
    }
}

fn proto_key(p: FwProto) -> String {
    match p {
        FwProto::Any => "any".into(),
        FwProto::Tcp => "tcp".into(),
        FwProto::Udp => "udp".into(),
        FwProto::Icmp => "icmp".into(),
    }
}

fn firewall_info(c: &FirewallConfig, st: Option<&FirewallStats>) -> FirewallInfo {
    FirewallInfo {
        template: c
            .template
            .clone()
            .or_else(|| c.is_allow_all().then(|| "allow_all".into())),
        default_in: action_key(c.default_in),
        default_out: action_key(c.default_out),
        block_other: c.block_other,
        rules: c
            .rules
            .iter()
            .enumerate()
            .map(|(i, r)| FirewallRuleInfo {
                direction: match r.dir {
                    FwDirection::In => "in".into(),
                    FwDirection::Out => "out".into(),
                },
                action: action_key(r.action),
                proto: proto_key(r.proto),
                net: r.net.clone(),
                ports: r.ports.clone(),
                comment: r.comment.clone(),
                hits: st.and_then(|s| s.rules.get(i)).map_or(0, |x| x.hits),
            })
            .collect(),
        blocked_total: st.map_or(0, |s| s.blocked_total),
        default_in_blocked: st.map_or(0, |s| s.default_in_blocked),
        default_out_blocked: st.map_or(0, |s| s.default_out_blocked),
        other_blocked: st.map_or(0, |s| s.other_blocked),
    }
}

/// Un flux suivi par le NAT.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NicFlow {
    pub tcp: bool,
    pub dst: String,
    pub dst_port: u16,
    /// Octets de la VM vers la destination, et inverse.
    pub out_bytes: u64,
    pub in_bytes: u64,
    pub age_secs: u64,
}

/// Statistiques en direct d'une carte (sens : sortant = de la VM vers le réseau).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct NicStats {
    pub network: String,
    pub vm: String,
    pub nic: u32,
    pub mac: String,
    pub ip: Option<String>,
    pub link_up: bool,
    pub out_frames: u64,
    pub out_bytes: u64,
    pub in_frames: u64,
    pub in_bytes: u64,
    pub drops_queue: u64,
    pub drops_link: u64,
    pub drops_firewall: u64,
    /// Débits instantanés, bits par seconde.
    pub out_bps: u64,
    pub in_bps: u64,
    /// Soixante dernières secondes (la plus récente en dernier), bits par seconde.
    pub history_out: Vec<u64>,
    pub history_in: Vec<u64>,
    pub connections: u32,
    pub flows: Vec<NicFlow>,
    pub firewall: FirewallInfo,
    /// Lien dégradé actif (absent : aucune dégradation).
    pub shaping: Option<ShapeLive>,
    /// Sortie imposée et coupure de sécurité (absent : sortie normale).
    pub egress: Option<EgressLive>,
}

impl From<CardStats> for NicStats {
    fn from(c: CardStats) -> Self {
        let fw = FirewallConfig {
            template: c.firewall.template.clone(),
            default_in: c.firewall.default_in,
            default_out: c.firewall.default_out,
            block_other: c.firewall.block_other,
            rules: c.firewall.rules.iter().map(|r| r.rule.clone()).collect(),
        };
        Self {
            firewall: firewall_info(&fw, Some(&c.firewall)),
            shaping: c.shaping.map(Into::into),
            egress: c.egress.map(Into::into),
            network: c.network,
            vm: c.vm,
            nic: c.nic,
            mac: c.mac,
            ip: c.ip.map(|i| i.to_string()),
            link_up: c.link_up,
            out_frames: c.out_frames,
            out_bytes: c.out_bytes,
            in_frames: c.in_frames,
            in_bytes: c.in_bytes,
            drops_queue: c.drops_queue,
            drops_link: c.drops_link,
            drops_firewall: c.drops_firewall,
            out_bps: c.out_bps,
            in_bps: c.in_bps,
            history_out: c.history.iter().map(|p| p.out_bps).collect(),
            history_in: c.history.iter().map(|p| p.in_bps).collect(),
            connections: c.connections,
            flows: c
                .flows
                .into_iter()
                .map(|f| NicFlow {
                    tcp: f.tcp,
                    dst: f.dst.to_string(),
                    dst_port: f.dst_port,
                    out_bytes: f.out_bytes,
                    in_bytes: f.in_bytes,
                    age_secs: f.age_secs,
                })
                .collect(),
        }
    }
}

fn bad(msg: String) -> FvError {
    FvError::InvalidConfig {
        message: fv_i18n::tr(msg),
    }
}

#[uniffi::export]
impl FvManager {
    /// Réseaux définis (le démon n'est pas lancé pour lister).
    pub fn list_networks(&self) -> Result<Vec<NetworkSummary>, FvError> {
        Ok(self
            .manager
            .network_list()?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub fn show_network(&self, name: String) -> Result<NetworkDetail, FvError> {
        Ok(self.manager.network_show(&name)?.into())
    }

    /// Crée un réseau. `subnet` vide : choisi automatiquement ; `dhcp` : `None` = valeur par défaut du type.
    pub fn create_network(
        &self,
        name: String,
        kind: NetworkKind,
        subnet: Option<String>,
        dhcp: Option<bool>,
    ) -> Result<NetworkSummary, FvError> {
        let def = self.manager.network_create(
            &name,
            kind.into(),
            subnet.as_deref().filter(|s| !s.is_empty()),
            dhcp,
        )?;
        Ok(NetworkSummary::from(NetworkInfo {
            def,
            cards: 0,
            leases: 0,
        }))
    }

    /// Crée un réseau en pont sur une interface physique (`en7`). Utilisable seulement si
    /// l'assistant réseau est installé.
    pub fn create_bridge_network(
        &self,
        name: String,
        interface: String,
        bpf_fallback: bool,
    ) -> Result<NetworkSummary, FvError> {
        let def = self.manager.network_create_ext(
            &name,
            NetKind::Bridge,
            None,
            None,
            Some(&interface),
            bpf_fallback,
        )?;
        Ok(NetworkSummary::from(NetworkInfo {
            def,
            cards: 0,
            leases: 0,
        }))
    }

    /// Crée un réseau « hôte seul » ; `subnet` vide : sous-réseau libre choisi automatiquement.
    pub fn create_host_only_network(
        &self,
        name: String,
        subnet: Option<String>,
    ) -> Result<NetworkSummary, FvError> {
        let def = self.manager.network_create_ext(
            &name,
            NetKind::HostOnly,
            subnet.as_deref().filter(|s| !s.is_empty()),
            None,
            None,
            false,
        )?;
        Ok(NetworkSummary::from(NetworkInfo {
            def,
            cards: 0,
            leases: 0,
        }))
    }

    /// Interfaces physiques utilisables pour un pont, adaptateurs USB repérés (lecture seule).
    pub fn list_bridge_interfaces(&self) -> Vec<BridgeInterface> {
        fv_core::network::bridgeable_interfaces()
            .into_iter()
            .map(|i| BridgeInterface {
                name: i.name,
                label: fv_i18n::tr(i.label),
                kind: i.kind,
                usb: i.usb,
                up: i.up,
                addresses: i.addrs.iter().map(|a| a.to_string()).collect(),
                is_default: i.is_default,
            })
            .collect()
    }

    /// État de l'assistant réseau privilégié (un `hello` au démon, sans effet).
    pub fn net_helper_status(&self) -> NetHelperStatus {
        use fv_core::network::HelperState;
        let st = fv_core::network::helper_state();
        let (state, version, sandboxed) = match &st {
            HelperState::NotInstalled => ("not_installed", None, false),
            HelperState::NotRunning { .. } => ("not_running", None, false),
            HelperState::Outdated { installed, .. } => ("outdated", Some(installed.clone()), false),
            // Même remède pour l'app : le bouton de mise à jour.
            HelperState::OtherClient { version } => ("outdated", Some(version.clone()), false),
            HelperState::Ready { version, sandboxed } => {
                ("ready", Some(version.clone()), *sandboxed)
            }
        };
        NetHelperStatus {
            state: state.into(),
            message: fv_i18n::tr(st.describe()),
            version,
            sandboxed,
            ready: st.is_ready(),
        }
    }

    /// Supprime un réseau (refusé s'il est utilisé par une VM, ou s'il s'agit de « partage »).
    pub fn delete_network(&self, name: String) -> Result<(), FvError> {
        Ok(self.manager.network_delete(&name)?)
    }

    /// Réserve `ip` à la carte `mac` ; `ip` vide : retire la réservation.
    pub fn reserve_network_address(
        &self,
        network: String,
        mac: String,
        ip: Option<String>,
    ) -> Result<(), FvError> {
        let ip = match ip.as_deref().filter(|s| !s.is_empty()) {
            None => None,
            Some(s) => Some(s.parse().map_err(|_| FvError::InvalidConfig {
                message: fv_i18n::tr(format!("adresse IPv4 invalide : {s}")),
            })?),
        };
        Ok(self.manager.network_reserve(&network, &mac, ip)?)
    }

    pub fn list_vm_nics(&self, name: String) -> Result<Vec<VmNic>, FvError> {
        Ok(self
            .manager
            .vm_nics(&name)?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    /// Ajoute une carte (VM arrêtée).
    pub fn add_vm_nic(&self, name: String, network: String) -> Result<VmNic, FvError> {
        Ok(self.manager.vm_nic_add(&name, &network)?.into())
    }

    /// Retire la carte `index` (VM arrêtée).
    pub fn remove_vm_nic(&self, name: String, index: u32) -> Result<(), FvError> {
        Ok(self.manager.vm_nic_remove(&name, index as usize)?)
    }

    /// Branche la carte `index` sur un autre réseau (VM arrêtée).
    pub fn set_vm_nic_network(
        &self,
        name: String,
        index: u32,
        network: String,
    ) -> Result<(), FvError> {
        Ok(self.manager.vm_nic_set(&name, index as usize, &network)?)
    }

    // -- Étape 15b : redirections, pare-feu, coupure, statistiques ---------------------------

    /// Redirections de ports (d'un réseau, ou de tous) avec leur état.
    pub fn list_port_forwards(
        &self,
        network: Option<String>,
    ) -> Result<Vec<PortForwardInfo>, FvError> {
        Ok(self
            .manager
            .forward_list(network.as_deref())?
            .into_iter()
            .map(|(n, s)| forward_info(n, s))
            .collect())
    }

    /// Ajoute une redirection. `expose_lan` : écouter sur 0.0.0.0 (tout le réseau local du Mac) au
    /// lieu de 127.0.0.1 ; refusé sans `confirm_expose`.
    #[allow(clippy::too_many_arguments)]
    pub fn add_port_forward(
        &self,
        network: String,
        proto: String,
        port: u16,
        target: String,
        target_port: u16,
        expose_lan: bool,
        confirm_expose: bool,
    ) -> Result<(), FvError> {
        let p =
            FwdProto::parse(&proto).ok_or_else(|| bad(format!("protocole inconnu : {proto}")))?;
        self.manager.forward_add(
            &network,
            p,
            port,
            &target,
            target_port,
            expose_lan.then_some(std::net::Ipv4Addr::UNSPECIFIED),
            confirm_expose,
        )?;
        Ok(())
    }

    pub fn remove_port_forward(&self, proto: String, port: u16) -> Result<(), FvError> {
        let p =
            FwdProto::parse(&proto).ok_or_else(|| bad(format!("protocole inconnu : {proto}")))?;
        self.manager.forward_remove(p, port)?;
        Ok(())
    }

    /// Pare-feu enregistré de la carte (compteurs : voir `nic_stats`).
    pub fn nic_firewall(&self, name: String, index: u32) -> Result<FirewallInfo, FvError> {
        let c = self.manager.nic_firewall(&name, index as usize)?;
        Ok(firewall_info(&c, None))
    }

    /// Applique un modèle : `allow_all`, `internet_only`, `local_blocked` ou `cut`.
    pub fn apply_firewall_template(
        &self,
        name: String,
        index: u32,
        template: String,
    ) -> Result<FirewallInfo, FvError> {
        let c = self
            .manager
            .nic_firewall_template(&name, index as usize, &template)?;
        Ok(firewall_info(&c, None))
    }

    /// Ajoute une règle (`position` à partir de 1 ; `None` : à la fin).
    #[allow(clippy::too_many_arguments)]
    pub fn add_firewall_rule(
        &self,
        name: String,
        index: u32,
        direction: String,
        action: String,
        proto: String,
        net: Option<String>,
        ports: Option<String>,
        position: Option<u32>,
    ) -> Result<FirewallInfo, FvError> {
        let mut r = FwRule::new(
            FwDirection::parse(&direction)
                .ok_or_else(|| bad(format!("sens inconnu : {direction}")))?,
            FwAction::parse(&action).ok_or_else(|| bad(format!("action inconnue : {action}")))?,
        )
        .proto(FwProto::parse(&proto).ok_or_else(|| bad(format!("protocole inconnu : {proto}")))?);
        r.net = net.filter(|s| !s.trim().is_empty());
        r.ports = ports.filter(|s| !s.trim().is_empty());
        let at = position.map(|p| p.saturating_sub(1) as usize);
        let c = self
            .manager
            .nic_firewall_add_rule(&name, index as usize, r, at)?;
        Ok(firewall_info(&c, None))
    }

    /// Retire la règle `rule` (à partir de 0).
    pub fn remove_firewall_rule(
        &self,
        name: String,
        index: u32,
        rule: u32,
    ) -> Result<FirewallInfo, FvError> {
        let c = self
            .manager
            .nic_firewall_remove_rule(&name, index as usize, rule as usize)?;
        Ok(firewall_info(&c, None))
    }

    /// Coupure réseau en un clic : `up = false` débranche le câble (VM arrêtée ou en marche).
    pub fn set_nic_link(&self, name: String, index: u32, up: bool) -> Result<VmNic, FvError> {
        Ok(self.manager.nic_set_link(&name, index as usize, up)?.into())
    }

    /// Profils de qualité du lien prêts (Aucun, 3G, 4G, Wi-Fi médiocre, Satellite, Ligne perdue
    /// à 10 %, Personnalisé).
    pub fn list_shape_profiles(&self) -> Vec<ShapeProfileInfo> {
        fv_core::network::SHAPE_PROFILES
            .iter()
            .map(|(id, label, d)| ShapeProfileInfo {
                id: (*id).into(),
                label: fv_i18n::tr(*label),
                description: fv_i18n::tr(*d),
            })
            .collect()
    }

    /// Qualité du lien enregistrée de la carte `index`.
    pub fn nic_shaping(&self, name: String, index: u32) -> Result<ShapeInfo, FvError> {
        Ok((&self.manager.nic_shaping(&name, index as usize)?).into())
    }

    /// Applique un profil prêt (`none` pour revenir à la normale), à chaud si la VM tourne.
    pub fn set_nic_shaping_profile(
        &self,
        name: String,
        index: u32,
        profile: String,
    ) -> Result<ShapeInfo, FvError> {
        Ok((&self
            .manager
            .nic_shaping_profile(&name, index as usize, &profile)?)
            .into())
    }

    /// Réglages personnalisés par sens, à chaud si la VM tourne.
    pub fn set_nic_shaping(
        &self,
        name: String,
        index: u32,
        out: ShapeDirInfo,
        inn: ShapeDirInfo,
    ) -> Result<ShapeInfo, FvError> {
        let cfg = ShapeConfig {
            profile: Some("custom".into()),
            out: out.into(),
            inn: inn.into(),
        };
        Ok((&self.manager.nic_shaping_set(&name, index as usize, cfg)?).into())
    }

    /// Interfaces du Mac utilisables comme sortie (lecture seule).
    pub fn list_network_interfaces(&self) -> Vec<NetInterface> {
        self.manager
            .network_interfaces()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// Sortie imposée de la carte `index`.
    pub fn nic_egress(&self, name: String, index: u32) -> Result<EgressInfo, FvError> {
        let c = self.manager.nic_egress(&name, index as usize)?;
        let has = self
            .manager
            .nic_egress_has_password(&name, index as usize)
            .unwrap_or(false);
        Ok(EgressInfo::of(&c, has))
    }

    /// Impose une sortie : `mode` = `default`, `interface` (`host` = nom de l'interface), `socks5`
    /// ou `http`. `password` va dans le Trousseau macOS, jamais dans la configuration ; `None`
    /// garde celui qui y est. À chaud si la VM tourne (les flux en cours sont coupés).
    #[allow(clippy::too_many_arguments)] // champs du formulaire
    pub fn set_nic_egress(
        &self,
        name: String,
        index: u32,
        mode: String,
        host: String,
        port: u16,
        user: Option<String>,
        password: Option<String>,
        dns: Option<String>,
    ) -> Result<EgressInfo, FvError> {
        let dns = match dns.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
            Some(d) => Some(
                d.parse::<std::net::Ipv4Addr>()
                    .map_err(|_| bad(format!("résolveur DNS invalide : « {d} »")))?,
            ),
            None => None,
        };
        let user = user.map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
        let cfg = match mode.as_str() {
            "default" => EgressConfig::Default,
            "interface" => EgressConfig::Interface {
                name: host.trim().to_string(),
                dns,
            },
            "socks5" => EgressConfig::Socks5 {
                host: host.trim().to_string(),
                port,
                user,
                dns,
            },
            "http" => EgressConfig::Http {
                host: host.trim().to_string(),
                port,
                user,
                dns,
            },
            o => return Err(bad(format!("mode de sortie inconnu : « {o} »"))),
        };
        let pw = password.filter(|p| !p.is_empty());
        let c = self
            .manager
            .nic_egress_set(&name, index as usize, cfg, pw.as_deref())?;
        let has = self
            .manager
            .nic_egress_has_password(&name, index as usize)
            .unwrap_or(false);
        Ok(EgressInfo::of(&c, has))
    }

    /// Statistiques en direct des cartes d'une VM (vide si elle n'est pas connectée au démon).
    pub fn nic_stats(&self, name: String) -> Result<Vec<NicStats>, FvError> {
        Ok(self
            .manager
            .network_stats(None, Some(&name))
            .unwrap_or_default()
            .into_iter()
            .map(Into::into)
            .collect())
    }

    /// Statistiques de toutes les cartes d'un réseau.
    pub fn network_stats(&self, network: String) -> Result<Vec<NicStats>, FvError> {
        Ok(self
            .manager
            .network_stats(Some(&network), None)
            .unwrap_or_default()
            .into_iter()
            .map(Into::into)
            .collect())
    }
}
