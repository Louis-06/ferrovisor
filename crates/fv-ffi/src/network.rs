//! Réseaux et cartes réseau des VM exposés à Swift (étape 15a).

use fv_core::network::{CardInfo, LeaseInfo, NetKind, NetworkInfo, NicInfo, ShowInfo};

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
}

impl From<NicInfo> for VmNic {
    fn from(n: NicInfo) -> Self {
        Self {
            index: n.index,
            network: n.network,
            mac: n.mac,
            ip: n.ip.map(|i| i.to_string()),
        }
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
}
