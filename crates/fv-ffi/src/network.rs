//! Réseaux et cartes réseau des VM exposés à Swift (étape 15a).

use fv_core::network::{
    CardInfo, CardStats, FirewallConfig, FirewallStats, FwAction, FwDirection, FwProto, FwRule,
    FwdProto, FwdStatus, LeaseInfo, NetKind, NetworkInfo, NicInfo, ShowInfo,
};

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
}

impl From<NetKind> for NetworkKind {
    fn from(k: NetKind) -> Self {
        match k {
            NetKind::Shared => Self::Shared,
            NetKind::Internal => Self::Internal,
            NetKind::Isolated => Self::Isolated,
        }
    }
}

impl From<NetworkKind> for NetKind {
    fn from(k: NetworkKind) -> Self {
        match k {
            NetworkKind::Shared => Self::Shared,
            NetworkKind::Internal => Self::Internal,
            NetworkKind::Isolated => Self::Isolated,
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
        }
    }
}

/// Une carte réseau d'une VM.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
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
    pub active: bool,
    pub target_ip: Option<String>,
    /// État lisible (« active », « la VM … n'a pas encore d'adresse », port pris, etc.).
    pub message: String,
    pub accepted: u64,
    pub active_conns: u32,
    pub bytes_in: u64,
    pub bytes_out: u64,
}

fn forward_info(network: String, st: FwdStatus) -> PortForwardInfo {
    PortForwardInfo {
        network,
        proto: st.forward.proto.label().into(),
        listen: st.forward.listen.to_string(),
        port: st.forward.port,
        target: st.forward.target,
        target_port: st.forward.target_port,
        active: st.active,
        target_ip: st.target_ip.map(|i| i.to_string()),
        message: st.message,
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
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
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
    FvError::InvalidConfig { message: msg }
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
                message: format!("adresse IPv4 invalide : {s}"),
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
