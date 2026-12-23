//! Éditeur de topologie (étape 19h, lot 2) : graphe, disposition et règles d'action descendus de
//! Swift. La logique est dans `fv_core::logic::topology*` ; ici, seulement les enregistrements
//! UniFFI et les conversions. Les vues SwiftUI n'appellent que ces fonctions.

use std::collections::HashMap;

use fv_backend::VmState as CoreState;
use fv_core::logic::topology as t;
use fv_core::logic::topology_actions as act;
use fv_core::logic::topology_layout as lay;

use crate::network::{NetInterface, NetworkKind, NetworkSummary, PortForwardInfo, VmNic};
use crate::tunnel::TunnelItem;
use crate::VmState;

// ------------------------------------------------------------------ Types du graphe

/// Genre d'un nœud du graphe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TopoKind {
    Internet,
    Mac,
    Iface,
    Proxy,
    Network,
    Vm,
    Tunnel,
}

/// Teinte d'un nœud ou d'un lien (la vue la traduit en couleur ; clair et sombre).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TopoTone {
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TopoState {
    On,
    Off,
    Starting,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TopoChipRole {
    Cable,
    Firewall,
    Shaping,
    Egress,
}

/// Pastille d'un lien de carte (câble, pare-feu, qualité du lien, sortie).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TopoChip {
    pub role: TopoChipRole,
    pub icon: String,
    pub text: String,
    pub tone: TopoTone,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TopoNode {
    pub id: String,
    pub kind: TopoKind,
    pub title: String,
    pub subtitle: String,
    /// Nom d'un symbole SF.
    pub icon: String,
    pub tone: TopoTone,
    pub state: TopoState,
    /// Pastilles de texte (« 2 redirections », « assistant requis »…).
    pub badges: Vec<String>,
    /// Phrase lue par VoiceOver.
    pub accessibility: String,
    /// Colonne de la disposition : 0 Internet/Mac, 1 réseaux, 2 VM, 3 tunnels.
    pub column: u32,
    /// Pour un réseau : son type.
    pub network_kind: Option<NetworkKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum TopoEdgeKind {
    /// Carte d'une VM branchée sur un réseau (VM → réseau).
    Nic {
        vm: String,
        index: u32,
    },
    Uplink,
    Nat,
    Bridge,
    HostLink,
    Forwards,
    Egress,
    Tunnel {
        id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TopoEdge {
    pub id: String,
    pub from: String,
    pub to: String,
    pub kind: TopoEdgeKind,
    pub tone: TopoTone,
    /// Trait pointillé : lien conceptuel, débranché ou inactif.
    pub dashed: bool,
    /// Câble branché (liens de carte) ; faux : le lien est dessiné coupé.
    pub cable_up: bool,
    /// Texte court au milieu du lien (adresse IP, débit en direct).
    pub label: String,
    pub chips: Vec<TopoChip>,
    /// Débit en direct (octets émis + reçus, en bit/s), seulement VM en marche.
    pub rate_bps: u64,
    /// 0 (silence) à 5 : paliers du débit, qui donnent l'épaisseur et l'animation.
    pub rate_level: u32,
    pub accessibility: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TopologyGraph {
    pub nodes: Vec<TopoNode>,
    pub edges: Vec<TopoEdge>,
    /// Y a-t-il au moins un lien qui s'anime (débit non nul sur un câble branché) ?
    pub needs_animation: bool,
}

/// Une VM telle que l'éditeur la voit (nom, état).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TopoVm {
    pub name: String,
    pub state: VmState,
}

/// Débit en direct d'une carte (seule partie des statistiques dont le graphe a besoin : l'app ne
/// fait passer ni les historiques ni les flux).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TopoStat {
    pub nic: u32,
    pub out_bps: u64,
    pub in_bps: u64,
}

/// Tout ce qu'il faut pour dessiner le graphe : l'état déjà chargé par l'app.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct TopologyInput {
    pub networks: Vec<NetworkSummary>,
    pub vms: Vec<TopoVm>,
    pub nics: HashMap<String, Vec<VmNic>>,
    pub stats: HashMap<String, Vec<TopoStat>>,
    pub interfaces: Vec<NetInterface>,
    pub tunnels: HashMap<String, Vec<TunnelItem>>,
    pub forwards: Vec<PortForwardInfo>,
    pub helper_ready: bool,
}

// ------------------------------------------------------------------ Conversions

impl From<t::Kind> for TopoKind {
    fn from(k: t::Kind) -> Self {
        match k {
            t::Kind::Internet => Self::Internet,
            t::Kind::Mac => Self::Mac,
            t::Kind::Iface => Self::Iface,
            t::Kind::Proxy => Self::Proxy,
            t::Kind::Network => Self::Network,
            t::Kind::Vm => Self::Vm,
            t::Kind::Tunnel => Self::Tunnel,
        }
    }
}

impl From<t::Tone> for TopoTone {
    fn from(k: t::Tone) -> Self {
        match k {
            t::Tone::Neutral => Self::Neutral,
            t::Tone::Blue => Self::Blue,
            t::Tone::Teal => Self::Teal,
            t::Tone::Orange => Self::Orange,
            t::Tone::Indigo => Self::Indigo,
            t::Tone::Brown => Self::Brown,
            t::Tone::Green => Self::Green,
            t::Tone::Red => Self::Red,
            t::Tone::Purple => Self::Purple,
            t::Tone::Gray => Self::Gray,
        }
    }
}

impl From<t::State> for TopoState {
    fn from(k: t::State) -> Self {
        match k {
            t::State::On => Self::On,
            t::State::Off => Self::Off,
            t::State::Starting => Self::Starting,
            t::State::Warning => Self::Warning,
            t::State::Error => Self::Error,
        }
    }
}

impl From<t::ChipRole> for TopoChipRole {
    fn from(k: t::ChipRole) -> Self {
        match k {
            t::ChipRole::Cable => Self::Cable,
            t::ChipRole::Firewall => Self::Firewall,
            t::ChipRole::Shaping => Self::Shaping,
            t::ChipRole::Egress => Self::Egress,
        }
    }
}

impl From<t::Chip> for TopoChip {
    fn from(c: t::Chip) -> Self {
        Self {
            role: c.role.into(),
            icon: c.icon,
            text: c.text,
            tone: c.tone.into(),
        }
    }
}

impl From<t::Node> for TopoNode {
    fn from(n: t::Node) -> Self {
        Self {
            id: n.id,
            kind: n.kind.into(),
            title: n.title,
            subtitle: n.subtitle,
            icon: n.icon,
            tone: n.tone.into(),
            state: n.state.into(),
            badges: n.badges,
            accessibility: n.accessibility,
            column: n.column,
            network_kind: n.network_kind.map(Into::into),
        }
    }
}

impl From<t::EdgeKind> for TopoEdgeKind {
    fn from(k: t::EdgeKind) -> Self {
        match k {
            t::EdgeKind::Nic { vm, index } => Self::Nic { vm, index },
            t::EdgeKind::Uplink => Self::Uplink,
            t::EdgeKind::Nat => Self::Nat,
            t::EdgeKind::Bridge => Self::Bridge,
            t::EdgeKind::HostLink => Self::HostLink,
            t::EdgeKind::Forwards => Self::Forwards,
            t::EdgeKind::Egress => Self::Egress,
            t::EdgeKind::Tunnel { id } => Self::Tunnel { id },
        }
    }
}

impl From<t::Edge> for TopoEdge {
    fn from(e: t::Edge) -> Self {
        Self {
            id: e.id,
            from: e.from,
            to: e.to,
            kind: e.kind.into(),
            tone: e.tone.into(),
            dashed: e.dashed,
            cable_up: e.cable_up,
            label: e.label,
            chips: e.chips.into_iter().map(Into::into).collect(),
            rate_bps: e.rate_bps,
            rate_level: e.rate_level,
            accessibility: e.accessibility,
        }
    }
}

impl From<t::Graph> for TopologyGraph {
    fn from(g: t::Graph) -> Self {
        let needs_animation = g.needs_animation();
        Self {
            nodes: g.nodes.into_iter().map(Into::into).collect(),
            edges: g.edges.into_iter().map(Into::into).collect(),
            needs_animation,
        }
    }
}

impl From<TopoKind> for t::Kind {
    fn from(k: TopoKind) -> Self {
        match k {
            TopoKind::Internet => Self::Internet,
            TopoKind::Mac => Self::Mac,
            TopoKind::Iface => Self::Iface,
            TopoKind::Proxy => Self::Proxy,
            TopoKind::Network => Self::Network,
            TopoKind::Vm => Self::Vm,
            TopoKind::Tunnel => Self::Tunnel,
        }
    }
}

impl From<VmState> for CoreState {
    fn from(s: VmState) -> Self {
        match s {
            VmState::Stopped => Self::Stopped,
            VmState::Starting => Self::Starting,
            VmState::Running => Self::Running,
            VmState::Stopping => Self::Stopping,
            VmState::Error { message } => Self::Error(message),
        }
    }
}

fn net(n: &NetworkSummary) -> t::Net {
    t::Net {
        name: n.name.clone(),
        kind: n.kind.into(),
        subnet: n.subnet.clone(),
        interface: n.interface.clone(),
    }
}

fn nic(n: &VmNic) -> t::Nic {
    t::Nic {
        index: n.index,
        network: n.network.clone(),
        ip: n.ip.clone(),
        link_down: n.link_down,
        firewall_template: n.firewall_template.clone(),
        firewall_rules: n.firewall_rules,
        shaping_profile: n.shaping.profile.clone(),
        shaping_label: n.shaping.label.clone(),
        egress: t::Egress {
            mode: n.egress.mode.clone(),
            host: n.egress.host.clone(),
            port: n.egress.port,
        },
    }
}

fn iface(i: &NetInterface) -> t::Iface {
    t::Iface {
        name: i.name.clone(),
        kind: i.kind.clone(),
        label: i.label.clone(),
        up: i.up,
        addresses: i.addresses.clone(),
        is_default: i.is_default,
    }
}

fn tunnel(i: &TunnelItem) -> t::Tunnel {
    t::Tunnel {
        id: i.id.clone(),
        vm: i.vm.clone(),
        nic: i.nic,
        kind: i.kind.clone(),
        hostname: i.hostname.clone(),
        mode: i.mode.clone(),
        port: i.port,
        state: i.state.clone(),
        is_public: i.is_public,
    }
}

fn vm(v: &TopoVm) -> t::Vm {
    t::Vm {
        name: v.name.clone(),
        state: v.state.clone().into(),
    }
}

fn nets(l: &[NetworkSummary]) -> Vec<t::Net> {
    l.iter().map(net).collect()
}

fn nic_list(l: &[VmNic]) -> Vec<t::Nic> {
    l.iter().map(nic).collect()
}

fn tunnel_list(l: &[TunnelItem]) -> Vec<t::Tunnel> {
    l.iter().map(tunnel).collect()
}

impl From<TopoTone> for t::Tone {
    fn from(k: TopoTone) -> Self {
        match k {
            TopoTone::Neutral => Self::Neutral,
            TopoTone::Blue => Self::Blue,
            TopoTone::Teal => Self::Teal,
            TopoTone::Orange => Self::Orange,
            TopoTone::Indigo => Self::Indigo,
            TopoTone::Brown => Self::Brown,
            TopoTone::Green => Self::Green,
            TopoTone::Red => Self::Red,
            TopoTone::Purple => Self::Purple,
            TopoTone::Gray => Self::Gray,
        }
    }
}

impl From<TopoState> for t::State {
    fn from(k: TopoState) -> Self {
        match k {
            TopoState::On => Self::On,
            TopoState::Off => Self::Off,
            TopoState::Starting => Self::Starting,
            TopoState::Warning => Self::Warning,
            TopoState::Error => Self::Error,
        }
    }
}

impl From<TopoChipRole> for t::ChipRole {
    fn from(k: TopoChipRole) -> Self {
        match k {
            TopoChipRole::Cable => Self::Cable,
            TopoChipRole::Firewall => Self::Firewall,
            TopoChipRole::Shaping => Self::Shaping,
            TopoChipRole::Egress => Self::Egress,
        }
    }
}

impl From<TopoEdgeKind> for t::EdgeKind {
    fn from(k: TopoEdgeKind) -> Self {
        match k {
            TopoEdgeKind::Nic { vm, index } => Self::Nic { vm, index },
            TopoEdgeKind::Uplink => Self::Uplink,
            TopoEdgeKind::Nat => Self::Nat,
            TopoEdgeKind::Bridge => Self::Bridge,
            TopoEdgeKind::HostLink => Self::HostLink,
            TopoEdgeKind::Forwards => Self::Forwards,
            TopoEdgeKind::Egress => Self::Egress,
            TopoEdgeKind::Tunnel { id } => Self::Tunnel { id },
        }
    }
}

impl From<&TopoNode> for t::Node {
    fn from(n: &TopoNode) -> Self {
        Self {
            id: n.id.clone(),
            kind: n.kind.into(),
            title: n.title.clone(),
            subtitle: n.subtitle.clone(),
            icon: n.icon.clone(),
            tone: n.tone.into(),
            state: n.state.into(),
            badges: n.badges.clone(),
            accessibility: n.accessibility.clone(),
            column: n.column,
            network_kind: n.network_kind.map(Into::into),
        }
    }
}

impl From<&TopoEdge> for t::Edge {
    fn from(e: &TopoEdge) -> Self {
        Self {
            id: e.id.clone(),
            from: e.from.clone(),
            to: e.to.clone(),
            kind: e.kind.clone().into(),
            tone: e.tone.into(),
            dashed: e.dashed,
            cable_up: e.cable_up,
            label: e.label.clone(),
            chips: e
                .chips
                .iter()
                .map(|c| t::Chip {
                    role: c.role.into(),
                    icon: c.icon.clone(),
                    text: c.text.clone(),
                    tone: c.tone.into(),
                })
                .collect(),
            rate_bps: e.rate_bps,
            rate_level: e.rate_level,
            accessibility: e.accessibility.clone(),
        }
    }
}

fn graph(g: &TopologyGraph) -> t::Graph {
    t::Graph {
        nodes: g.nodes.iter().map(Into::into).collect(),
        edges: g.edges.iter().map(Into::into).collect(),
    }
}

// ------------------------------------------------------------------ Graphe

#[uniffi::export]
pub fn topology_build(input: TopologyInput) -> TopologyGraph {
    let core = t::Input {
        networks: nets(&input.networks),
        vms: input.vms.iter().map(vm).collect(),
        nics: input
            .nics
            .iter()
            .map(|(k, v)| (k.clone(), nic_list(v)))
            .collect(),
        stats: input
            .stats
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.iter()
                        .map(|s| t::Stat {
                            nic: s.nic,
                            out_bps: s.out_bps,
                            in_bps: s.in_bps,
                        })
                        .collect(),
                )
            })
            .collect(),
        interfaces: input.interfaces.iter().map(iface).collect(),
        tunnels: input
            .tunnels
            .iter()
            .map(|(k, v)| (k.clone(), tunnel_list(v)))
            .collect(),
        forwards: input.forwards.iter().map(|f| f.network.clone()).collect(),
        helper_ready: input.helper_ready,
    };
    t::build(&core).into()
}

#[uniffi::export]
pub fn topology_network_id(name: String) -> String {
    t::network_id(&name)
}

#[uniffi::export]
pub fn topology_vm_id(name: String) -> String {
    t::vm_id(&name)
}

#[uniffi::export]
pub fn topology_nic_edge_id(vm: String, index: u32) -> String {
    t::nic_edge_id(&vm, index)
}

#[uniffi::export]
pub fn topology_network_tone(kind: NetworkKind) -> TopoTone {
    t::network_tone(kind.into()).into()
}

#[uniffi::export]
pub fn topology_network_icon(kind: NetworkKind) -> String {
    t::network_icon(kind.into()).into()
}

/// Épaisseur du trait d'un lien de carte selon le palier de débit (0 à 5).
#[uniffi::export]
pub fn topology_line_width(level: u32) -> f64 {
    t::line_width(level)
}

/// Durée en secondes d'un cycle de l'animation des pointillés (0 : pas d'animation).
#[uniffi::export]
pub fn topology_flow_period(level: u32) -> f64 {
    t::flow_period(level)
}

// ------------------------------------------------------------------ Disposition

#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct TopoPoint {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct TopoSize {
    pub width: f64,
    pub height: f64,
}

/// Les deux bouts d'un lien dessiné et son milieu.
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct TopoEdgeEnds {
    pub from: TopoPoint,
    pub to: TopoPoint,
    pub mid: TopoPoint,
}

impl From<lay::Point> for TopoPoint {
    fn from(p: lay::Point) -> Self {
        Self { x: p.x, y: p.y }
    }
}

impl From<TopoPoint> for lay::Point {
    fn from(p: TopoPoint) -> Self {
        Self { x: p.x, y: p.y }
    }
}

impl From<lay::Size> for TopoSize {
    fn from(s: lay::Size) -> Self {
        Self {
            width: s.width,
            height: s.height,
        }
    }
}

fn positions_out(p: lay::Positions) -> HashMap<String, TopoPoint> {
    p.into_iter().map(|(k, v)| (k, v.into())).collect()
}

fn positions_in(p: &HashMap<String, TopoPoint>) -> lay::Positions {
    p.iter().map(|(k, v)| (k.clone(), (*v).into())).collect()
}

/// Positions automatiques (centre de chaque nœud). Déterministe : même graphe, même disposition.
#[uniffi::export]
pub fn topology_automatic(graph_: TopologyGraph) -> HashMap<String, TopoPoint> {
    positions_out(lay::automatic(&graph(&graph_)))
}

/// Positions finales : l'automatique, sauf pour les nœuds que l'utilisateur a déplacés (et qui
/// existent encore).
#[uniffi::export]
pub fn topology_merged(
    automatic: HashMap<String, TopoPoint>,
    moved: HashMap<String, TopoPoint>,
) -> HashMap<String, TopoPoint> {
    positions_out(lay::merged(
        &positions_in(&automatic),
        &positions_in(&moved),
    ))
}

/// Étendue du canevas : tous les nœuds plus la marge.
#[uniffi::export]
pub fn topology_canvas_size(positions: HashMap<String, TopoPoint>) -> TopoSize {
    lay::canvas_size(&positions_in(&positions)).into()
}

/// Taille d'un nœud.
#[uniffi::export]
pub fn topology_node_size() -> TopoSize {
    lay::node_size().into()
}

/// Nœud sous le point (le dernier de la liste gagne : dessiné au-dessus), en excluant
/// éventuellement un nœud.
#[uniffi::export]
pub fn topology_node_at(
    point: TopoPoint,
    graph_: TopologyGraph,
    positions: HashMap<String, TopoPoint>,
    excluding: Option<String>,
) -> Option<TopoNode> {
    let g = graph(&graph_);
    let found = lay::node_at(
        point.into(),
        &g,
        &positions_in(&positions),
        excluding.as_deref(),
    )
    .map(|n| n.id.clone())?;
    graph_.nodes.into_iter().find(|n| n.id == found)
}

/// Bouts et milieu de chaque lien dont les deux nœuds ont une position (un seul appel par rendu).
#[uniffi::export]
pub fn topology_edge_ends(
    graph_: TopologyGraph,
    positions: HashMap<String, TopoPoint>,
) -> HashMap<String, TopoEdgeEnds> {
    lay::edge_ends(&graph(&graph_), &positions_in(&positions))
        .into_iter()
        .map(|(k, e)| {
            (
                k,
                TopoEdgeEnds {
                    from: e.from.into(),
                    to: e.to.into(),
                    mid: e.mid.into(),
                },
            )
        })
        .collect()
}

/// Centre d'un nœud en cours de déplacement : jamais au-delà du bord haut ou gauche du canevas.
#[uniffi::export]
pub fn topology_clamp_node_center(p: TopoPoint) -> TopoPoint {
    lay::clamp_node_center(p.into()).into()
}

/// Poignée « + » d'une VM (ajouter une carte), d'après le centre de son nœud.
#[uniffi::export]
pub fn topology_add_handle_point(center: TopoPoint) -> TopoPoint {
    lay::add_handle_point(center.into()).into()
}

#[uniffi::export]
pub fn topology_clamp_zoom(zoom: f64) -> f64 {
    lay::clamp_zoom(zoom)
}

/// Zoom qui fait tenir tout le graphe dans une fenêtre de `viewport` (jamais au-dessus de 1).
#[uniffi::export]
pub fn topology_fit_zoom(canvas: TopoSize, viewport: TopoSize) -> f64 {
    lay::fit_zoom(
        lay::Size {
            width: canvas.width,
            height: canvas.height,
        },
        lay::Size {
            width: viewport.width,
            height: viewport.height,
        },
    )
}

// ------------------------------------------------------------------ Actions

/// Permis (avec des notes à lire) ou refusé (une phrase claire).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TopoVerdict {
    pub allowed: bool,
    pub refusal: Option<String>,
    pub notes: Vec<String>,
}

impl From<act::Verdict> for TopoVerdict {
    fn from(v: act::Verdict) -> Self {
        Self {
            allowed: v.allowed,
            refusal: fv_i18n::tr_opt(v.refusal),
            notes: fv_i18n::tr_all(v.notes),
        }
    }
}

/// Ce que fait un lâcher de lien sur un nœud.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum TopoDrop {
    Move {
        vm: String,
        index: u32,
        to: String,
    },
    Add {
        vm: String,
        to: String,
    },
    /// Rien à faire (lâché dans le vide, sur le même réseau).
    Nothing,
    Refused {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TopoDropResult {
    pub drop: TopoDrop,
    pub verdict: TopoVerdict,
}

/// Brancher la carte `nic` de la VM sur le réseau `target`.
#[uniffi::export]
pub fn topology_move_nic(
    vm_: TopoVm,
    nic_: VmNic,
    to: String,
    networks: Vec<NetworkSummary>,
    tunnels: Vec<TunnelItem>,
    helper_ready: bool,
) -> TopoVerdict {
    act::move_nic(
        &vm(&vm_),
        &nic(&nic_),
        &to,
        &nets(&networks),
        &tunnel_list(&tunnels),
        helper_ready,
    )
    .into()
}

/// Ajouter une carte à la VM, branchée sur `target`.
#[uniffi::export]
pub fn topology_add_nic(
    vm_: TopoVm,
    nics: Vec<VmNic>,
    to: String,
    networks: Vec<NetworkSummary>,
    helper_ready: bool,
) -> TopoVerdict {
    act::add_nic(
        &vm(&vm_),
        &nic_list(&nics),
        &to,
        &nets(&networks),
        helper_ready,
    )
    .into()
}

/// Retirer une carte (jamais la dernière).
#[uniffi::export]
pub fn topology_remove_nic(
    vm_: TopoVm,
    nics: Vec<VmNic>,
    nic_: VmNic,
    tunnels: Vec<TunnelItem>,
) -> TopoVerdict {
    act::remove_nic(
        &vm(&vm_),
        &nic_list(&nics),
        &nic(&nic_),
        &tunnel_list(&tunnels),
    )
    .into()
}

/// Couper ou rebrancher le câble : permis à chaud, pas sur un réseau historique (`nic` absent).
#[uniffi::export]
pub fn topology_cable_verdict(vm_: TopoVm, nic_: Option<VmNic>) -> TopoVerdict {
    act::toggle_cable(&vm(&vm_), nic_.as_ref().map(nic).as_ref()).into()
}

/// Supprimer un réseau.
#[uniffi::export]
pub fn topology_delete_network(name: String, used_by: Vec<String>) -> TopoVerdict {
    act::delete_network(&name, &used_by).into()
}

/// Capture, statistiques : exigent au moins une carte Ferrovisor.
#[uniffi::export]
pub fn topology_inspect(nics: Vec<VmNic>) -> TopoVerdict {
    act::inspect(&nic_list(&nics)).into()
}

/// Interprète le lâcher d'un lien tiré depuis une VM. `existing` : la carte déplacée (lien
/// existant) ; `None` : on ajoute une carte. `drop_node` : nœud sous le pointeur.
#[uniffi::export]
pub fn topology_drop_action(
    vm_: TopoVm,
    nics: Vec<VmNic>,
    existing: Option<u32>,
    drop_node: Option<TopoNode>,
    networks: Vec<NetworkSummary>,
    tunnels: Vec<TunnelItem>,
    helper_ready: bool,
) -> TopoDropResult {
    let node = drop_node.as_ref().map(t::Node::from);
    let (d, v) = act::drop_action(
        &vm(&vm_),
        &nic_list(&nics),
        existing,
        node.as_ref(),
        &nets(&networks),
        &tunnel_list(&tunnels),
        helper_ready,
    );
    TopoDropResult {
        drop: match d {
            act::LinkDrop::Move { vm, index, to } => TopoDrop::Move { vm, index, to },
            act::LinkDrop::Add { vm, to } => TopoDrop::Add { vm, to },
            act::LinkDrop::Nothing => TopoDrop::Nothing,
            act::LinkDrop::Refused(message) => TopoDrop::Refused {
                message: fv_i18n::tr(message),
            },
        },
        verdict: v.into(),
    }
}

#[uniffi::export]
pub fn topology_move_done(vm: String, nic_: VmNic, to: String) -> String {
    fv_i18n::tr(act::move_done(&vm, &nic(&nic_), &to))
}

#[uniffi::export]
pub fn topology_add_done(vm: String, to: String) -> String {
    fv_i18n::tr(act::add_done(&vm, &to))
}

#[uniffi::export]
pub fn topology_remove_confirm_title(vm: String, nic_: VmNic) -> String {
    fv_i18n::tr(act::remove_confirm_title(&vm, &nic(&nic_)))
}

#[uniffi::export]
pub fn topology_delete_network_confirm_title(name: String) -> String {
    fv_i18n::tr(act::delete_network_confirm_title(&name))
}
