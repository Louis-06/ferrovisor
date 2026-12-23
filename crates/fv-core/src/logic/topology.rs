//! Graphe de l'éditeur de topologie (étape 15g, descendu de Swift à l'étape 19h, lot 2) : à partir
//! de l'état déjà chargé (réseaux, VM, cartes, statistiques, interfaces, tunnels, redirections),
//! calcule les nœuds et les liens à dessiner. Fonctions pures. La disposition est dans
//! `topology_layout`, les règles d'action dans `topology_actions`.
//!
//! Les types d'entrée (`Net`, `Nic`, `Iface`…) sont des « faits » minimaux : `fv-ffi` les remplit
//! depuis ses enregistrements, `fvctl` depuis le cœur.

use fv_i18n::tr;
use std::collections::{BTreeMap, HashMap, HashSet};

use fv_backend::VmState;
use fv_net::def::NetKind;

use super::network::{egress_title, firewall_title, interface_icon, kind_title, needs_helper};
use super::text::rate_text;
use super::tunnel::{state_title as tunnel_state_title, title as tunnel_title};

// ------------------------------------------------------------------ Entrée

/// Un réseau virtuel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Net {
    pub name: String,
    pub kind: NetKind,
    pub subnet: String,
    /// Pont : interface physique.
    pub interface: Option<String>,
}

/// Une interface du Mac.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Iface {
    pub name: String,
    /// `wifi`, `ethernet`, `vpn`, `tailscale`, `warp`, `bridge`, `other`.
    pub kind: String,
    pub label: String,
    pub up: bool,
    pub addresses: Vec<String>,
    pub is_default: bool,
}

/// Sortie imposée d'une carte (`default`, `interface`, `socks5`, `http`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Egress {
    pub mode: String,
    pub host: String,
    pub port: u16,
}

/// Une carte réseau d'une VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nic {
    pub index: u32,
    pub network: String,
    pub ip: Option<String>,
    pub link_down: bool,
    /// Modèle de pare-feu ; `None` : règles personnalisées.
    pub firewall_template: Option<String>,
    pub firewall_rules: u32,
    /// Profil de qualité du lien (`none`, `3g`…) et son libellé.
    pub shaping_profile: String,
    pub shaping_label: String,
    pub egress: Egress,
}

/// Débit en direct d'une carte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stat {
    pub nic: u32,
    pub out_bps: u64,
    pub in_bps: u64,
}

/// Un tunnel d'une VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tunnel {
    pub id: String,
    pub vm: String,
    pub nic: u32,
    pub kind: String,
    pub hostname: Option<String>,
    pub mode: Option<String>,
    pub port: u16,
    pub state: String,
    pub is_public: bool,
}

/// Une VM telle que l'éditeur la voit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vm {
    pub name: String,
    pub state: VmState,
}

impl Vm {
    pub fn is_running(&self) -> bool {
        self.state == VmState::Running
    }
}

/// Tout ce qu'il faut pour dessiner le graphe.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Input {
    pub networks: Vec<Net>,
    pub vms: Vec<Vm>,
    pub nics: HashMap<String, Vec<Nic>>,
    pub stats: HashMap<String, Vec<Stat>>,
    pub interfaces: Vec<Iface>,
    pub tunnels: HashMap<String, Vec<Tunnel>>,
    /// Réseau de chaque redirection de port (une entrée par redirection).
    pub forwards: Vec<String>,
    pub helper_ready: bool,
}

// ------------------------------------------------------------------ Depuis le cœur

impl Net {
    pub fn from_info(n: &fv_net::proto::NetworkInfo) -> Self {
        Self {
            name: n.def.name.clone(),
            kind: n.def.kind,
            subnet: n.def.subnet.clone(),
            interface: n.def.interface.clone(),
        }
    }
}

impl Iface {
    pub fn from_info(i: &fv_net::egress::IfaceInfo) -> Self {
        Self {
            name: i.name.clone(),
            kind: i.kind.clone(),
            label: i.label.clone(),
            up: i.up,
            addresses: i.addrs.iter().map(ToString::to_string).collect(),
            is_default: i.is_default,
        }
    }
}

impl Egress {
    pub fn from_config(c: &fv_net::egress::EgressConfig) -> Self {
        use fv_net::egress::EgressConfig as C;
        let (mode, host, port) = match c {
            C::Default => ("default", String::new(), 0),
            C::Interface { name, .. } => ("interface", name.clone(), 0),
            C::Socks5 { host, port, .. } => ("socks5", host.clone(), *port),
            C::Http { host, port, .. } => ("http", host.clone(), *port),
        };
        Self {
            mode: mode.into(),
            host,
            port,
        }
    }
}

impl Nic {
    pub fn from_info(n: &crate::network::NicInfo) -> Self {
        let profile = n.shaping.profile_id();
        Self {
            index: n.index,
            network: n.network.clone(),
            ip: n.ip.map(|i| i.to_string()),
            link_down: n.link_down,
            firewall_template: n.firewall_template.clone(),
            firewall_rules: n.firewall_rules as u32,
            shaping_label: crate::network::shape_profile_label(&profile).to_string(),
            shaping_profile: profile,
            egress: Egress::from_config(&n.egress),
        }
    }
}

impl Tunnel {
    pub fn from_info(t: &crate::tunnel::TunnelInfo) -> Self {
        use crate::tunnel::TunnelKind;
        let (hostname, mode) = match &t.def.kind {
            TunnelKind::CloudflareNamed { hostname } => (Some(hostname.clone()), None),
            TunnelKind::TailscaleServe { mode, .. } => (None, Some(mode.label().to_string())),
            TunnelKind::CloudflareQuick => (None, None),
        };
        Self {
            id: t.def.id.clone(),
            vm: t.def.vm.clone(),
            nic: t.def.nic,
            kind: t.def.kind.label().into(),
            hostname,
            mode,
            port: t.def.port,
            state: t.state.clone(),
            is_public: t.def.kind.is_public(),
        }
    }
}

// ------------------------------------------------------------------ Sortie

/// Genre d'un nœud du graphe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Internet,
    Mac,
    Iface,
    Proxy,
    Network,
    Vm,
    Tunnel,
}

/// Teinte d'un nœud ou d'un lien (la vue la traduit en couleur).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Blue,
    Teal,
    Orange,
    Indigo,
    Brown,
    Green,
    Red,
    Purple,
    Gray,
}

/// État d'un nœud : détermine l'opacité et la pastille.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    On,
    Off,
    Starting,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub id: String,
    pub kind: Kind,
    pub title: String,
    pub subtitle: String,
    /// Nom d'un symbole SF.
    pub icon: String,
    pub tone: Tone,
    pub state: State,
    /// Pastilles de texte (« 2 redirections », « assistant absent »…).
    pub badges: Vec<String>,
    /// Phrase lue par VoiceOver.
    pub accessibility: String,
    /// Colonne de la disposition : 0 Internet/Mac, 1 réseaux, 2 VM, 3 tunnels.
    pub column: u32,
    /// Pour un réseau : son type.
    pub network_kind: Option<NetKind>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EdgeKind {
    /// Carte d'une VM branchée sur un réseau (VM → réseau).
    Nic { vm: String, index: u32 },
    /// Interface du Mac → Internet.
    Uplink,
    /// Réseau partagé → interface du Mac qui porte son NAT.
    Nat,
    /// Réseau en pont → interface physique.
    Bridge,
    /// Réseau hôte seul ou interne → le Mac.
    HostLink,
    /// Réseau → Mac par redirections de ports.
    Forwards,
    /// Sortie imposée d'un réseau partagé (interface VPN ou proxy).
    Egress,
    /// Tunnel → VM.
    Tunnel { id: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChipRole {
    Cable,
    Firewall,
    Shaping,
    Egress,
}

/// Pastille d'un lien de carte (câble, pare-feu, qualité du lien, sortie).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chip {
    pub role: ChipRole,
    pub icon: String,
    pub text: String,
    pub tone: Tone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    pub id: String,
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
    pub tone: Tone,
    /// Trait pointillé : lien conceptuel, débranché ou inactif.
    pub dashed: bool,
    /// Câble branché (liens de carte) ; faux : le lien est dessiné coupé.
    pub cable_up: bool,
    /// Texte court au milieu du lien (adresse IP, débit en direct).
    pub label: String,
    pub chips: Vec<Chip>,
    /// Débit en direct (octets émis + reçus, en bit/s), seulement VM en marche.
    pub rate_bps: u64,
    /// 0 (silence) à 5 : paliers du débit, qui donnent l'épaisseur et l'animation.
    pub rate_level: u32,
    pub accessibility: String,
}

impl Edge {
    /// Est-ce le lien d'une carte de VM ?
    pub fn is_nic(&self) -> bool {
        matches!(self.kind, EdgeKind::Nic { .. })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

impl Graph {
    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// Y a-t-il au moins un lien qui s'anime (débit non nul sur un câble branché) ?
    pub fn needs_animation(&self) -> bool {
        self.edges.iter().any(|e| e.cable_up && e.rate_level > 0)
    }
}

// ------------------------------------------------------------------ Identifiants

pub const INTERNET_ID: &str = "internet";
pub const MAC_ID: &str = "mac";

pub fn network_id(name: &str) -> String {
    format!("net:{name}")
}
pub fn vm_id(name: &str) -> String {
    format!("vm:{name}")
}
pub fn iface_id(name: &str) -> String {
    format!("if:{name}")
}
pub fn proxy_id(mode: &str, host: &str, port: u16) -> String {
    format!("proxy:{mode}:{host}:{port}")
}
pub fn tunnel_id(id: &str) -> String {
    format!("tun:{id}")
}
pub fn nic_edge_id(vm: &str, index: u32) -> String {
    format!("nic:{vm}#{index}")
}

// ------------------------------------------------------------------ Débit : paliers, épaisseur

/// 0 : silence (< 1 kbit/s), 1 : < 100 kbit/s, 2 : < 1 Mbit/s, 3 : < 10 Mbit/s, 4 : < 100 Mbit/s,
/// 5 : au-delà. Des paliers (pas la valeur) pilotent l'épaisseur : le lien ne « tremble » pas à
/// chaque échantillon.
pub fn rate_level(bps: u64) -> u32 {
    match bps {
        0..=999 => 0,
        1_000..=99_999 => 1,
        100_000..=999_999 => 2,
        1_000_000..=9_999_999 => 3,
        10_000_000..=99_999_999 => 4,
        _ => 5,
    }
}

pub fn line_width(level: u32) -> f64 {
    const TABLE: [f64; 6] = [1.5, 2.0, 3.0, 4.5, 6.0, 8.0];
    TABLE[level.min(5) as usize]
}

/// Durée (en secondes) d'un cycle de l'animation des pointillés : plus le débit est fort, plus
/// c'est rapide.
pub fn flow_period(level: u32) -> f64 {
    const TABLE: [f64; 6] = [0.0, 3.0, 2.2, 1.5, 1.0, 0.6];
    TABLE[level.min(5) as usize]
}

// ------------------------------------------------------------------ Textes

pub fn vm_state_title(s: &VmState) -> &'static str {
    match s {
        VmState::Stopped => "Arrêtée",
        VmState::Starting => "Démarrage…",
        VmState::Running => "En marche",
        VmState::Stopping => "Arrêt…",
        VmState::Error(_) => "En erreur",
    }
}

fn vm_node_state(s: &VmState) -> State {
    match s {
        VmState::Stopped => State::Off,
        VmState::Starting | VmState::Stopping => State::Starting,
        VmState::Running => State::On,
        VmState::Error(_) => State::Error,
    }
}

pub fn network_tone(kind: NetKind) -> Tone {
    match kind {
        NetKind::Shared => Tone::Blue,
        NetKind::Internal => Tone::Teal,
        NetKind::Isolated => Tone::Orange,
        NetKind::Bridge => Tone::Indigo,
        NetKind::HostOnly => Tone::Brown,
    }
}

pub fn network_icon(kind: NetKind) -> &'static str {
    match kind {
        NetKind::Shared => "arrow.triangle.2.circlepath",
        NetKind::Internal => "rectangle.connected.to.line.below",
        NetKind::Isolated => "lock.shield",
        NetKind::Bridge => "cable.connector.horizontal",
        NetKind::HostOnly => "desktopcomputer.and.arrow.down",
    }
}

/// `bridgeNNN` avec NNN ≥ 100 : pont créé par vmnet (le `bridge0` de Thunderbolt reste affiché).
fn is_vmnet_bridge(name: &str) -> bool {
    name.strip_prefix("bridge")
        .and_then(|n| n.parse::<i64>().ok())
        .is_some_and(|n| n >= 100)
}

fn interface_tone(kind: &str) -> Tone {
    match kind {
        "wifi" => Tone::Blue,
        "vpn" | "tailscale" => Tone::Purple,
        "warp" => Tone::Orange,
        _ => Tone::Gray,
    }
}

fn s_if(n: usize) -> &'static str {
    if n > 1 {
        "s"
    } else {
        ""
    }
}

fn lowercase_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn plain_edge(
    id: String,
    from: String,
    to: String,
    kind: EdgeKind,
    tone: Tone,
    dashed: bool,
    text: String,
    label: String,
) -> Edge {
    Edge {
        id,
        from,
        to,
        kind,
        tone,
        dashed,
        cable_up: true,
        label,
        chips: vec![],
        rate_bps: 0,
        rate_level: 0,
        accessibility: text,
    }
}

// ------------------------------------------------------------------ Construction

/// Le graphe à dessiner. Déterministe : mêmes entrées, même graphe (les VM sont parcourues dans
/// l'ordre de `input.vms`, les tables par nom de VM).
pub fn build(input: &Input) -> Graph {
    let mut nodes: Vec<Node> = vec![];
    let mut edges: Vec<Edge> = vec![];
    let mut net_by_name: HashMap<&str, &Net> = HashMap::new();
    for n in &input.networks {
        net_by_name.entry(n.name.as_str()).or_insert(n);
    }
    // Les listes de cartes, dans l'ordre des noms de VM (déterministe).
    let mut nic_lists: Vec<(&String, &Vec<Nic>)> = input.nics.iter().collect();
    nic_lists.sort_by(|a, b| a.0.cmp(b.0));

    // Réseaux utilisés par chaque VM, pour les compteurs.
    let mut vms_on_network: HashMap<&str, Vec<&str>> = HashMap::new();
    for vm in &input.vms {
        for n in input.nics.get(&vm.name).into_iter().flatten() {
            let list = vms_on_network.entry(n.network.as_str()).or_default();
            if !list.contains(&vm.name.as_str()) {
                list.push(vm.name.as_str());
            }
        }
    }
    let if_pairs: Vec<(String, String)> = input
        .interfaces
        .iter()
        .map(|i| (i.name.clone(), i.label.clone()))
        .collect();

    // --- Internet et le Mac
    nodes.push(Node {
        id: INTERNET_ID.into(),
        kind: Kind::Internet,
        title: "Internet".into(),
        subtitle: String::new(),
        icon: "globe".into(),
        tone: Tone::Neutral,
        state: State::On,
        badges: vec![],
        accessibility: "Internet".into(),
        column: 0,
        network_kind: None,
    });
    nodes.push(Node {
        id: MAC_ID.into(),
        kind: Kind::Mac,
        title: tr("Ce Mac"),
        subtitle: tr("hôte des machines virtuelles"),
        icon: "desktopcomputer".into(),
        tone: Tone::Neutral,
        state: State::On,
        badges: vec![],
        accessibility: tr("Ce Mac, hôte des machines virtuelles"),
        column: 0,
        network_kind: None,
    });

    // --- Interfaces du Mac : celles qui ont un lien, plus celles que le graphe référence.
    let mut referenced: HashSet<&str> = HashSet::new();
    for n in input.networks.iter().filter(|n| n.kind == NetKind::Bridge) {
        if let Some(i) = &n.interface {
            referenced.insert(i);
        }
    }
    for (_, list) in &nic_lists {
        for nic in list.iter().filter(|n| n.egress.mode == "interface") {
            referenced.insert(&nic.egress.host);
        }
    }
    let default_iface = input
        .interfaces
        .iter()
        .find(|i| i.is_default)
        .map(|i| i.name.as_str());
    let mut iface_names: HashSet<&str> = HashSet::new();
    for i in &input.interfaces {
        // Ponts créés par vmnet (`bridge100`…) : déjà représentés par le réseau Hôte seul (lien
        // vers « Ce Mac ») ou appartenant à une autre app de virtualisation.
        let vmnet_bridge = is_vmnet_bridge(&i.name);
        let keep = (i.up && !vmnet_bridge && (i.is_default || i.kind != "other"))
            || referenced.contains(i.name.as_str());
        if !keep || !iface_names.insert(&i.name) {
            continue;
        }
        let unusable = !i.up;
        let mut badges = vec![];
        if i.is_default {
            badges.push(tr("route par défaut"));
        }
        nodes.push(Node {
            id: iface_id(&i.name),
            kind: Kind::Iface,
            title: i.label.clone(),
            subtitle: if unusable {
                tr("sans lien")
            } else {
                i.addresses.first().cloned().unwrap_or_default()
            },
            icon: interface_icon(&i.kind).into(),
            tone: interface_tone(&i.kind),
            state: if unusable { State::Off } else { State::On },
            badges,
            accessibility: {
                let mut say = tr(format!("Interface du Mac : {}", i.label));
                if i.is_default {
                    say.push_str(&format!(", {}", tr("route par défaut")));
                }
                if unusable {
                    say.push_str(&format!(", {}", tr("sans lien")));
                }
                say
            },
            column: 0,
            network_kind: None,
        });
        if i.up && (i.is_default || ["vpn", "tailscale", "warp"].contains(&i.kind.as_str())) {
            edges.push(plain_edge(
                format!("uplink:{}", i.name),
                iface_id(&i.name),
                INTERNET_ID.into(),
                EdgeKind::Uplink,
                Tone::Gray,
                false,
                tr(format!("Interface {} vers Internet", i.label)),
                String::new(),
            ));
        }
    }
    // Interface référencée mais inconnue du système (débranchée, retirée) : nœud « absente ».
    let mut missing: Vec<&str> = referenced.iter().copied().collect();
    missing.sort_unstable();
    for name in missing {
        if iface_names.contains(name) {
            continue;
        }
        iface_names.insert(name);
        nodes.push(Node {
            id: iface_id(name),
            kind: Kind::Iface,
            title: name.into(),
            subtitle: tr("introuvable"),
            icon: "network".into(),
            tone: Tone::Gray,
            state: State::Error,
            badges: vec![],
            accessibility: tr(format!("Interface {name}, introuvable")),
            column: 0,
            network_kind: None,
        });
    }

    // --- Sorties par proxy
    let mut proxies: HashSet<String> = HashSet::new();
    for (_, list) in &nic_lists {
        for nic in list
            .iter()
            .filter(|n| n.egress.mode == "socks5" || n.egress.mode == "http")
        {
            let e = &nic.egress;
            let id = proxy_id(&e.mode, &e.host, e.port);
            if !proxies.insert(id.clone()) {
                continue;
            }
            let title = egress_title(&e.mode, &e.host, e.port, &if_pairs);
            nodes.push(Node {
                id: id.clone(),
                kind: Kind::Proxy,
                title: title.clone(),
                subtitle: tr("sortie imposée"),
                icon: "arrow.triangle.branch".into(),
                tone: Tone::Purple,
                state: State::On,
                badges: vec![],
                accessibility: format!("Proxy {title}"),
                column: 0,
                network_kind: None,
            });
            edges.push(plain_edge(
                format!("uplink:{id}"),
                id,
                INTERNET_ID.into(),
                EdgeKind::Uplink,
                Tone::Purple,
                false,
                tr("Proxy vers Internet"),
                String::new(),
            ));
        }
    }

    // --- Réseaux
    for n in &input.networks {
        let used: &[&str] = vms_on_network
            .get(n.name.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let fwds = input.forwards.iter().filter(|f| **f == n.name).count();
        let mut badges = vec![];
        if !used.is_empty() {
            badges.push(tr(format!("{} VM", used.len())));
        }
        if fwds > 0 {
            badges.push(tr(format!("{fwds} redirection{}", s_if(fwds))));
        }
        let mut state = State::On;
        if needs_helper(n.kind) && !input.helper_ready {
            badges.push(tr("assistant requis"));
            state = State::Warning;
        }
        let kind_text = tr(kind_title(n.kind));
        nodes.push(Node {
            id: network_id(&n.name),
            kind: Kind::Network,
            title: n.name.clone(),
            subtitle: format!(
                "{kind_text}{}",
                if n.subnet.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", n.subnet)
                }
            ),
            icon: network_icon(n.kind).into(),
            tone: network_tone(n.kind),
            state,
            badges,
            accessibility: {
                let mut say = tr(format!("Réseau {}", n.name));
                say.push_str(&format!(", {kind_text}"));
                if !n.subnet.is_empty() {
                    say.push_str(&format!(", {}", n.subnet));
                }
                say.push_str(", ");
                say.push_str(&if used.is_empty() {
                    tr("aucune machine")
                } else {
                    tr(format!("{} machine{}", used.len(), s_if(used.len())))
                });
                if state == State::Warning {
                    say.push_str(&format!(
                        ", {}",
                        tr("l'assistant réseau doit être installé")
                    ));
                }
                say
            },
            column: 1,
            network_kind: Some(n.kind),
        });

        let net_id = network_id(&n.name);
        match n.kind {
            NetKind::Shared => {
                let target = default_iface.map(iface_id).unwrap_or_else(|| MAC_ID.into());
                let to = if nodes.iter().any(|x| x.id == target) {
                    target
                } else {
                    MAC_ID.into()
                };
                edges.push(plain_edge(
                    format!("nat:{}", n.name),
                    net_id.clone(),
                    to,
                    EdgeKind::Nat,
                    Tone::Blue,
                    false,
                    tr(format!("Réseau {}, NAT par le Mac vers Internet", n.name)),
                    String::new(),
                ));
            }
            NetKind::Bridge => {
                if let Some(i) = &n.interface {
                    edges.push(plain_edge(
                        format!("bridge:{}", n.name),
                        net_id.clone(),
                        iface_id(i),
                        EdgeKind::Bridge,
                        Tone::Indigo,
                        !input.helper_ready,
                        {
                            let mut say = tr(format!("Réseau {}", n.name));
                            say.push_str(&format!(", {}", tr(format!("pont sur {i}"))));
                            if !input.helper_ready {
                                say.push_str(&format!(", {}", tr("assistant absent")));
                            }
                            say
                        },
                        String::new(),
                    ));
                }
            }
            NetKind::HostOnly => {
                edges.push(plain_edge(
                    format!("host:{}", n.name),
                    net_id.clone(),
                    MAC_ID.into(),
                    EdgeKind::HostLink,
                    Tone::Brown,
                    !input.helper_ready,
                    tr(format!("Réseau {}, interface hôte seul du Mac", n.name)),
                    String::new(),
                ));
            }
            NetKind::Internal | NetKind::Isolated => {
                if n.kind == NetKind::Internal && fwds > 0 {
                    edges.push(plain_edge(
                        format!("fwd:{}", n.name),
                        net_id.clone(),
                        MAC_ID.into(),
                        EdgeKind::Forwards,
                        Tone::Teal,
                        true,
                        format!(
                            "{}, {}",
                            tr(format!("Réseau {}", n.name)),
                            tr(format!("{fwds} redirection{} vers le Mac", s_if(fwds)))
                        ),
                        String::new(),
                    ));
                }
            }
        }
        if n.kind == NetKind::Shared && fwds > 0 {
            edges.push(plain_edge(
                format!("fwd:{}", n.name),
                net_id,
                MAC_ID.into(),
                EdgeKind::Forwards,
                Tone::Blue,
                true,
                format!(
                    "{}, {}",
                    tr(format!("Réseau {}", n.name)),
                    tr(format!("{fwds} redirection{} vers le Mac", s_if(fwds)))
                ),
                String::new(),
            ));
        }
    }

    // --- Sortie imposée (par réseau et par cible, avec les VM concernées)
    let mut egress_targets: BTreeMap<String, (String, String, Vec<String>)> = BTreeMap::new();
    for vm in &input.vms {
        for nic in input
            .nics
            .get(&vm.name)
            .into_iter()
            .flatten()
            .filter(|n| n.egress.mode != "default")
        {
            let e = &nic.egress;
            let target = if e.mode == "interface" {
                iface_id(&e.host)
            } else {
                proxy_id(&e.mode, &e.host, e.port)
            };
            let key = format!("{}→{target}", nic.network);
            let entry = egress_targets
                .entry(key)
                .or_insert_with(|| (nic.network.clone(), target, vec![]));
            if !entry.2.contains(&vm.name) {
                entry.2.push(vm.name.clone());
            }
        }
    }
    for (key, (network, target, vms)) in &egress_targets {
        if !net_by_name.contains_key(network.as_str()) {
            continue;
        }
        let names = vms.join(", ");
        edges.push(plain_edge(
            format!("egress:{key}"),
            network_id(network),
            target.clone(),
            EdgeKind::Egress,
            Tone::Purple,
            true,
            tr(format!("Sortie imposée du réseau {network} pour {names}")),
            tr(format!("sortie imposée · {names}")),
        ));
    }

    // --- VM et leurs cartes
    for vm in &input.vms {
        let list: &[Nic] = input.nics.get(&vm.name).map(Vec::as_slice).unwrap_or(&[]);
        let stats: &[Stat] = input.stats.get(&vm.name).map(Vec::as_slice).unwrap_or(&[]);
        let mut badges = vec![];
        if list.is_empty() {
            badges.push(tr("réseau historique"));
        }
        let first_ip = list
            .iter()
            .filter_map(|n| n.ip.as_deref())
            .find(|ip| !ip.is_empty());
        let mut subtitle = tr(vm_state_title(&vm.state));
        if let (true, Some(ip)) = (vm.is_running(), first_ip) {
            subtitle.push_str(" · ");
            subtitle.push_str(ip);
        }
        let cut = list.iter().filter(|n| n.link_down).count();
        if cut > 0 {
            badges.push(tr(if cut > 1 {
                format!("{cut} câbles coupés")
            } else {
                "câble coupé".into()
            }));
        }
        nodes.push(Node {
            id: vm_id(&vm.name),
            kind: Kind::Vm,
            title: vm.name.clone(),
            subtitle,
            icon: "display".into(),
            tone: if vm.is_running() {
                Tone::Green
            } else {
                Tone::Gray
            },
            state: vm_node_state(&vm.state),
            badges,
            accessibility: format!(
                "{}, {}, {}",
                tr(format!("Machine virtuelle {}", vm.name)),
                tr(vm_state_title(&vm.state)),
                if list.is_empty() {
                    tr("réseau historique, sans carte Ferrovisor")
                } else {
                    tr(format!("{} carte{}", list.len(), s_if(list.len())))
                }
            ),
            column: 2,
            network_kind: None,
        });
        for nic in list {
            let Some(net) = net_by_name.get(nic.network.as_str()) else {
                continue;
            };
            let st = if vm.is_running() {
                stats.iter().find(|s| s.nic == nic.index)
            } else {
                None
            };
            edges.push(nic_edge(vm, nic, st, net, list.len() > 1, &if_pairs));
        }
    }

    // --- Tunnels
    for vm in &input.vms {
        for t in input.tunnels.get(&vm.name).into_iter().flatten() {
            let tone = if t.is_public { Tone::Red } else { Tone::Purple };
            let title = tr(tunnel_title(
                &t.kind,
                t.hostname.as_deref(),
                t.mode.as_deref(),
            ));
            let state_text = tr(tunnel_state_title(&t.state));
            nodes.push(Node {
                id: tunnel_id(&t.id),
                kind: Kind::Tunnel,
                title: title.clone(),
                subtitle: state_text.clone(),
                icon: if t.is_public {
                    "cloud"
                } else {
                    "point.3.connected.trianglepath.dotted"
                }
                .into(),
                tone,
                state: match t.state.as_str() {
                    "connected" => State::On,
                    "error" => State::Error,
                    "stopped" => State::Off,
                    _ => State::Starting,
                },
                badges: vec![if t.is_public { "public" } else { "tailnet" }.into()],
                accessibility: format!(
                    "{}, {state_text}, {}",
                    tr(format!(
                        "Tunnel {title} vers le port {} de {}",
                        t.port, vm.name
                    )),
                    tr(if t.is_public {
                        "public sur Internet"
                    } else {
                        "réservé à votre tailnet"
                    })
                ),
                column: 3,
                network_kind: None,
            });
            edges.push(plain_edge(
                format!("tunnel:{}", t.id),
                tunnel_id(&t.id),
                vm_id(&vm.name),
                EdgeKind::Tunnel { id: t.id.clone() },
                tone,
                t.state != "connected",
                tr(format!("Tunnel vers le port {} de {}", t.port, vm.name)),
                tr(format!("port {}", t.port)),
            ));
        }
    }
    Graph { nodes, edges }
}

fn nic_edge(
    vm: &Vm,
    nic: &Nic,
    stats: Option<&Stat>,
    network: &Net,
    many: bool,
    interfaces: &[(String, String)],
) -> Edge {
    let mut chips: Vec<Chip> = vec![];
    if nic.link_down {
        chips.push(Chip {
            role: ChipRole::Cable,
            icon: "cable.connector.slash".into(),
            text: tr("Câble débranché"),
            tone: Tone::Orange,
        });
    }
    let template = nic.firewall_template.as_deref();
    if template != Some("allow_all") && !(template.is_none() && nic.firewall_rules == 0) {
        chips.push(Chip {
            role: ChipRole::Firewall,
            icon: "flame".into(),
            text: tr(format!(
                "Pare-feu : {}",
                firewall_title(template, nic.firewall_rules)
            )),
            tone: if template == Some("cut") {
                Tone::Red
            } else {
                Tone::Orange
            },
        });
    }
    if nic.shaping_profile != "none" {
        chips.push(Chip {
            role: ChipRole::Shaping,
            icon: "speedometer".into(),
            text: tr(format!("Lien : {}", nic.shaping_label)),
            tone: Tone::Indigo,
        });
    }
    if nic.egress.mode != "default" {
        chips.push(Chip {
            role: ChipRole::Egress,
            icon: "lock.shield".into(),
            text: tr(format!(
                "Sortie : {}",
                egress_title(
                    &nic.egress.mode,
                    &nic.egress.host,
                    nic.egress.port,
                    interfaces
                )
            )),
            tone: Tone::Purple,
        });
    }
    let rate = stats.map_or(0, |s| s.out_bps.saturating_add(s.in_bps));
    let level = if nic.link_down { 0 } else { rate_level(rate) };
    let ip = nic.ip.as_deref().filter(|ip| !ip.is_empty());
    let label = if vm.is_running() && !nic.link_down && rate >= 1_000 {
        rate_text(rate)
    } else if let Some(ip) = ip {
        ip.to_string()
    } else if many {
        tr(format!("carte {}", nic.index + 1))
    } else {
        String::new()
    };
    let mut say = format!(
        "{}, {}",
        tr(format!(
            "Carte {} de {} sur le réseau {}",
            nic.index + 1,
            vm.name,
            nic.network
        )),
        tr(if nic.link_down {
            "câble débranché"
        } else {
            "câble branché"
        })
    );
    for c in chips.iter().filter(|c| c.role != ChipRole::Cable) {
        say.push_str(", ");
        say.push_str(&lowercase_first(&c.text));
    }
    if let Some(ip) = ip {
        say.push_str(&format!(", {}", tr(format!("adresse {ip}"))));
    }
    if vm.is_running() && !nic.link_down {
        say.push_str(&format!(", {}", tr(format!("débit {}", rate_text(rate)))));
    }
    Edge {
        id: nic_edge_id(&vm.name, nic.index),
        from: vm_id(&vm.name),
        to: network_id(&nic.network),
        kind: EdgeKind::Nic {
            vm: vm.name.clone(),
            index: nic.index,
        },
        tone: network_tone(network.kind),
        dashed: nic.link_down,
        cable_up: !nic.link_down,
        label,
        chips,
        rate_bps: rate,
        rate_level: level,
        accessibility: say,
    }
}

// ------------------------------------------------------------------ Tests

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    pub fn net(name: &str, kind: NetKind, iface: Option<&str>) -> Net {
        Net {
            name: name.into(),
            kind,
            subnet: if kind == NetKind::Bridge {
                String::new()
            } else {
                "10.0.2.0/24".into()
            },
            interface: iface.map(Into::into),
        }
    }

    pub fn shared(name: &str) -> Net {
        net(name, NetKind::Shared, None)
    }

    pub fn egress(mode: &str, host: &str, port: u16) -> Egress {
        Egress {
            mode: mode.into(),
            host: host.into(),
            port,
        }
    }

    /// Carte par défaut : adresse 10.0.2.101, modèle `allow_all`, aucune dégradation.
    pub fn nic(i: u32, network: &str) -> Nic {
        Nic {
            index: i,
            network: network.into(),
            ip: Some("10.0.2.101".into()),
            link_down: false,
            firewall_template: Some("allow_all".into()),
            firewall_rules: 0,
            shaping_profile: "none".into(),
            shaping_label: "Aucun".into(),
            egress: egress("default", "", 0),
        }
    }

    pub fn iface(name: &str, kind: &str, label: &str, up: bool, def: bool) -> Iface {
        Iface {
            name: name.into(),
            kind: kind.into(),
            label: label.into(),
            up,
            addresses: if up {
                vec!["192.168.1.10".into()]
            } else {
                vec![]
            },
            is_default: def,
        }
    }

    pub fn up(name: &str, kind: &str, label: &str) -> Iface {
        iface(name, kind, label, true, false)
    }

    pub fn stat(i: u32, out: u64, inn: u64) -> Stat {
        Stat {
            nic: i,
            out_bps: out,
            in_bps: inn,
        }
    }

    pub fn tunnel(vm: &str, nic: u32, id: &str, public: bool, state: &str) -> Tunnel {
        Tunnel {
            id: id.into(),
            vm: vm.into(),
            nic,
            kind: if public {
                "cloudflare-quick"
            } else {
                "tailscale-serve"
            }
            .into(),
            hostname: None,
            mode: None,
            port: 8080,
            state: state.into(),
            is_public: public,
        }
    }

    pub fn tun(vm: &str) -> Tunnel {
        tunnel(vm, 0, "t1", true, "connected")
    }

    pub fn vm(name: &str, state: VmState) -> Vm {
        Vm {
            name: name.into(),
            state,
        }
    }

    /// Mac typique : Wi-Fi par défaut, Ethernet USB sans lien, WARP et Tailscale.
    pub fn interfaces() -> Vec<Iface> {
        vec![
            iface("en0", "wifi", "Wi-Fi (en0)", true, true),
            iface("en7", "ethernet", "Ethernet USB (en7)", false, false),
            up("utun6", "warp", "Cloudflare WARP (utun6)"),
            up("utun4", "tailscale", "Tailscale (utun4)"),
            up("bridge100", "bridge", "Pont (bridge100)"),
            up("bridge0", "bridge", "Thunderbolt Bridge (bridge0)"),
        ]
    }

    pub fn map<T>(items: Vec<(&str, Vec<T>)>) -> HashMap<String, Vec<T>> {
        items.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
    }

    pub fn sample(running: bool) -> Input {
        Input {
            networks: vec![
                shared("partage"),
                net("lab", NetKind::Internal, None),
                net("hote", NetKind::HostOnly, None),
                net("pontwifi", NetKind::Bridge, Some("en0")),
            ],
            vms: vec![
                vm(
                    "web",
                    if running {
                        VmState::Running
                    } else {
                        VmState::Stopped
                    },
                ),
                vm("vieux", VmState::Stopped),
            ],
            nics: map(vec![
                (
                    "web",
                    vec![
                        nic(0, "partage"),
                        Nic {
                            ip: Some("10.0.3.5".into()),
                            ..nic(1, "lab")
                        },
                    ],
                ),
                ("vieux", vec![]),
            ]),
            stats: if running {
                map(vec![("web", vec![stat(0, 2_000_000, 3_000_000)])])
            } else {
                HashMap::new()
            },
            interfaces: interfaces(),
            tunnels: map(vec![("web", vec![tun("web")])]),
            forwards: vec!["lab".into()],
            helper_ready: true,
        }
    }

    /// Réseaux, VM et tunnel de la disposition de référence.
    pub fn layout_input() -> Input {
        Input {
            networks: vec![
                shared("partage"),
                net("lab", NetKind::Internal, None),
                net("iso", NetKind::Isolated, None),
                net("hote", NetKind::HostOnly, None),
            ],
            vms: vec![
                vm("a", VmState::Running),
                vm("b", VmState::Stopped),
                vm("c", VmState::Stopped),
            ],
            nics: map(vec![
                ("a", vec![nic(0, "partage")]),
                ("b", vec![nic(0, "lab"), nic(1, "partage")]),
                ("c", vec![nic(0, "iso")]),
            ]),
            interfaces: vec![iface("en0", "wifi", "Wi-Fi (en0)", true, true)],
            tunnels: map(vec![("a", vec![tun("a")])]),
            ..Input::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    fn edge<'a>(g: &'a Graph, id: &str) -> Option<&'a Edge> {
        g.edges.iter().find(|e| e.id == id)
    }

    #[test]
    fn noeuds_du_graphe() {
        let g = build(&sample(true));
        let ids: HashSet<&str> = g.nodes.iter().map(|n| n.id.as_str()).collect();
        for id in [
            "internet",
            "mac",
            "net:partage",
            "net:lab",
            "net:hote",
            "net:pontwifi",
            "vm:web",
            "vm:vieux",
            "tun:t1",
        ] {
            assert!(ids.contains(id), "{id}");
        }
        // Interfaces : Wi-Fi, WARP, Tailscale (avec lien) ; l'Ethernet USB sans lien et non
        // référencé est omis.
        assert!(ids.contains("if:en0") && ids.contains("if:utun6") && ids.contains("if:utun4"));
        assert!(!ids.contains("if:en7"));
        // Pont vmnet de l'hôte seul : représenté par le lien réseau → « Ce Mac », pas en interface.
        assert!(!ids.contains("if:bridge100"));
        assert!(ids.contains("if:bridge0"));
        assert_eq!(ids.len(), g.nodes.len(), "identifiants uniques");
        assert_eq!(g.node("net:partage").unwrap().tone, Tone::Blue);
        assert_eq!(g.node("net:lab").unwrap().tone, Tone::Teal);
        assert_eq!(g.node("net:hote").unwrap().tone, Tone::Brown);
        assert_eq!(g.node("net:pontwifi").unwrap().tone, Tone::Indigo);
        assert_eq!(g.node("vm:web").unwrap().state, State::On);
        assert_eq!(g.node("vm:vieux").unwrap().state, State::Off);
        assert!(g
            .node("vm:vieux")
            .unwrap()
            .badges
            .contains(&"réseau historique".to_string()));
        assert_eq!(g.node("vm:web").unwrap().subtitle, "En marche · 10.0.2.101");
        assert_eq!(g.node("tun:t1").unwrap().badges, ["public"]);
        assert!(g
            .node("net:lab")
            .unwrap()
            .badges
            .contains(&"1 redirection".to_string()));
        assert_eq!(g.node("net:partage").unwrap().badges, ["1 VM"]);
    }

    #[test]
    fn colonnes() {
        let g = build(&sample(true));
        let col = |k: Kind| {
            g.nodes
                .iter()
                .filter(move |n| n.kind == k)
                .map(|n| n.column)
        };
        assert!(col(Kind::Network).all(|c| c == 1));
        assert!(col(Kind::Vm).all(|c| c == 2));
        assert!(col(Kind::Tunnel).all(|c| c == 3));
        for k in [Kind::Internet, Kind::Mac, Kind::Iface, Kind::Proxy] {
            assert!(col(k).all(|c| c == 0));
        }
    }

    #[test]
    fn liens_entre_reseaux_et_mac() {
        let g = build(&sample(true));
        let to = |id: &str| edge(&g, id).map(|e| e.to.as_str());
        assert_eq!(
            to("nat:partage"),
            Some("if:en0"),
            "le NAT passe par l'interface de la route par défaut"
        );
        assert_eq!(to("bridge:pontwifi"), Some("if:en0"));
        assert_eq!(to("host:hote"), Some("mac"));
        assert_eq!(edge(&g, "fwd:lab").unwrap().kind, EdgeKind::Forwards);
        assert_eq!(to("uplink:en0"), Some("internet"));
        assert!(edge(&g, "uplink:utun6").is_some() && edge(&g, "uplink:utun4").is_some());
        assert!(edge(&g, "uplink:en7").is_none());
        let t = edge(&g, "tunnel:t1").unwrap();
        assert!(t.from == "tun:t1" && t.to == "vm:web");
        // Tous les liens relient des nœuds qui existent.
        let ids: HashSet<&str> = g.nodes.iter().map(|n| n.id.as_str()).collect();
        assert!(g
            .edges
            .iter()
            .all(|e| ids.contains(e.from.as_str()) && ids.contains(e.to.as_str())));
    }

    #[test]
    fn lien_de_carte_et_debit() {
        let g = build(&sample(true));
        let e = edge(&g, "nic:web#0").unwrap();
        assert!(e.from == "vm:web" && e.to == "net:partage");
        assert_eq!(
            e.kind,
            EdgeKind::Nic {
                vm: "web".into(),
                index: 0
            }
        );
        assert!(e.rate_bps == 5_000_000 && e.rate_level == 3);
        assert_eq!(e.label, "5,0 Mbit/s");
        assert!(e.cable_up && !e.dashed && e.chips.is_empty());
        assert!(g.needs_animation());
        // La carte sans statistiques affiche son adresse et ne s'anime pas.
        let e1 = edge(&g, "nic:web#1").unwrap();
        assert!(e1.rate_level == 0 && e1.label == "10.0.3.5");
        // VM arrêtée : aucun débit, aucune animation.
        let stopped = build(&sample(false));
        assert!(!stopped.needs_animation());
        assert_eq!(edge(&stopped, "nic:web#0").unwrap().rate_bps, 0);
    }

    #[test]
    fn cable_coupe_pare_feu_qualite_sortie() {
        let mut input = sample(true);
        input.nics.insert(
            "web".into(),
            vec![
                Nic {
                    link_down: true,
                    firewall_template: Some("internet_only".into()),
                    shaping_profile: "3g".into(),
                    shaping_label: "3G".into(),
                    egress: egress("interface", "utun4", 0),
                    ..nic(0, "partage")
                },
                Nic {
                    firewall_template: None,
                    firewall_rules: 2,
                    ..nic(1, "lab")
                },
            ],
        );
        let g = build(&input);
        let e = edge(&g, "nic:web#0").unwrap();
        assert!(
            !e.cable_up && e.dashed && e.rate_level == 0,
            "câble coupé : pas d'animation"
        );
        let roles: Vec<ChipRole> = e.chips.iter().map(|c| c.role).collect();
        assert_eq!(
            roles,
            [
                ChipRole::Cable,
                ChipRole::Firewall,
                ChipRole::Shaping,
                ChipRole::Egress
            ]
        );
        assert_eq!(e.chips[1].text, "Pare-feu : Internet seulement");
        assert_eq!(e.chips[2].text, "Lien : 3G");
        assert!(e.chips[3].text.contains("Tailscale"));
        assert!(
            e.accessibility.contains("câble débranché") && e.accessibility.contains("pare-feu")
        );
        let e1 = edge(&g, "nic:web#1").unwrap();
        assert_eq!(
            e1.chips.iter().map(|c| c.role).collect::<Vec<_>>(),
            [ChipRole::Firewall]
        );
        assert_eq!(e1.chips[0].text, "Pare-feu : Personnalisé (2 règles)");
        // Sortie imposée : lien conceptuel du réseau vers l'interface Tailscale.
        let eg = g.edges.iter().find(|e| e.kind == EdgeKind::Egress).unwrap();
        assert!(eg.from == "net:partage" && eg.to == "if:utun4" && eg.dashed);
        assert!(eg.label.contains("web"));
        assert!(g
            .node("vm:web")
            .unwrap()
            .badges
            .contains(&"câble coupé".to_string()));
    }

    #[test]
    fn proxy_devient_un_noeud() {
        let mut input = sample(true);
        input.nics.insert(
            "web".into(),
            vec![Nic {
                egress: egress("socks5", "127.0.0.1", 1080),
                ..nic(0, "partage")
            }],
        );
        let g = build(&input);
        let p = g.nodes.iter().find(|n| n.kind == Kind::Proxy).unwrap();
        assert!(p.id == "proxy:socks5:127.0.0.1:1080" && p.title == "SOCKS5 127.0.0.1:1080");
        assert!(g
            .edges
            .iter()
            .any(|e| e.kind == EdgeKind::Egress && e.to == p.id));
        assert!(g
            .edges
            .iter()
            .any(|e| e.id == format!("uplink:{}", p.id) && e.to == "internet"));
    }

    #[test]
    fn assistant_absent_et_interface_introuvable() {
        let mut input = sample(true);
        input.helper_ready = false;
        input
            .networks
            .push(net("usb", NetKind::Bridge, Some("en9")));
        let g = build(&input);
        let p = g.node("net:pontwifi").unwrap();
        assert!(p.state == State::Warning && p.badges.contains(&"assistant requis".to_string()));
        assert!(edge(&g, "bridge:pontwifi").unwrap().dashed);
        assert_eq!(g.node("net:partage").unwrap().state, State::On);
        let missing = g.node("if:en9").unwrap();
        assert!(missing.state == State::Error && missing.subtitle == "introuvable");
        assert_eq!(edge(&g, "bridge:usb").unwrap().to, "if:en9");
    }

    #[test]
    fn interface_referencee_sans_lien_affichee() {
        let mut input = sample(true);
        input
            .networks
            .push(net("usb", NetKind::Bridge, Some("en7")));
        let g = build(&input);
        let n = g.node("if:en7").unwrap();
        assert!(n.state == State::Off && n.subtitle == "sans lien");
        assert!(edge(&g, "uplink:en7").is_none());
    }

    #[test]
    fn graphe_presque_vide() {
        let g = build(&Input::default());
        let ids: Vec<&str> = g.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["internet", "mac"]);
        assert!(g.edges.is_empty());
    }

    #[test]
    fn nic_sur_reseau_supprime_est_ignoree() {
        let mut input = sample(true);
        input.nics.insert("web".into(), vec![nic(0, "disparu")]);
        let g = build(&input);
        assert!(g.edges.iter().all(|e| !e.is_nic()));
    }

    #[test]
    fn paliers_de_debit() {
        assert!(rate_level(0) == 0 && rate_level(999) == 0);
        assert!(rate_level(1_000) == 1 && rate_level(99_999) == 1);
        assert!(rate_level(100_000) == 2 && rate_level(999_999) == 2);
        assert_eq!(rate_level(1_000_000), 3);
        assert_eq!(rate_level(50_000_000), 4);
        assert_eq!(rate_level(1_000_000_000), 5);
        let widths: Vec<f64> = (0..=5).map(line_width).collect();
        assert!(
            widths.windows(2).all(|w| w[0] < w[1]),
            "l'épaisseur croît avec le débit"
        );
        assert_eq!(line_width(99), *widths.last().unwrap());
        assert_eq!(flow_period(0), 0.0);
        assert!(flow_period(5) < flow_period(1));
    }

    #[test]
    fn accessibilite() {
        let g = build(&sample(true));
        assert!(g
            .node("vm:web")
            .unwrap()
            .accessibility
            .starts_with("Machine virtuelle web, En marche, 2 cartes"));
        assert!(g
            .node("vm:vieux")
            .unwrap()
            .accessibility
            .contains("réseau historique"));
        assert!(g
            .node("net:hote")
            .unwrap()
            .accessibility
            .contains("Hôte seul"));
        assert!(g
            .node("tun:t1")
            .unwrap()
            .accessibility
            .contains("public sur Internet"));
        assert!(g.edges.iter().all(|e| !e.accessibility.is_empty()));
        assert!(g.nodes.iter().all(|n| !n.accessibility.is_empty()));
    }

    #[test]
    fn ponts_vmnet() {
        assert!(is_vmnet_bridge("bridge100") && is_vmnet_bridge("bridge101"));
        assert!(
            !is_vmnet_bridge("bridge0") && !is_vmnet_bridge("bridge") && !is_vmnet_bridge("en0")
        );
        assert!(!is_vmnet_bridge("bridge1x0"));
    }
}
