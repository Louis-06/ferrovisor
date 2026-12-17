//! Abstractions du relais : une interface réseau privilégiée (vmnet, BPF, ou un faux dans les
//! tests) et son fournisseur. La politique (interfaces permises, limites, appelants) est dans
//! `server` et `fv-net-proto::policy`, jamais dans le fournisseur.

use std::io;
use std::os::fd::RawFd;

use fv_net_proto::policy::{IfaceClass, LocalNet};
use fv_net_proto::Backend;

/// Une interface ouverte, lue et écrite trame par trame.
pub trait Link: Send {
    /// Descripteur lisible quand des trames sont peut-être disponibles (tube de vmnet, ou le
    /// descripteur BPF lui-même).
    fn wake_fd(&self) -> RawFd;
    /// Vide le tube de réveil (sans effet pour BPF).
    fn drain_wake(&mut self) {}
    /// Plus grande trame acceptée en écriture.
    fn max_packet(&self) -> usize;
    /// Lit une trame dans `buf` : `Ok(None)` s'il n'y en a pas.
    fn read_frame(&mut self, buf: &mut [u8]) -> io::Result<Option<usize>>;
    /// Écrit une trame. `Ok(false)` : refusée (file pleine), à compter comme perte.
    fn write_frame(&mut self, frame: &[u8]) -> io::Result<bool>;
}

/// Ce que l'ouverture apprend de l'interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkMeta {
    pub backend: Backend,
    pub mac: String,
    pub mtu: u32,
    pub max_packet: u32,
    pub start_address: Option<String>,
    pub end_address: Option<String>,
    pub subnet_mask: Option<String>,
}

pub type Opened = (Box<dyn Link>, LinkMeta);

/// Accès au système : interfaces présentes et ouverture. Implémenté par `SystemBackend`
/// (vmnet, BPF) et par un faux dans les tests.
pub trait LinkBackend: Send + Sync {
    /// Interfaces `enN` présentes, avec leur nature.
    fn interfaces(&self) -> Vec<(String, IfaceClass)>;
    fn iface_class(&self, name: &str) -> IfaceClass;
    /// Réseaux IPv4 actuellement présents sur le Mac (adresse, préfixe).
    fn local_nets(&self) -> Vec<LocalNet>;
    fn open_vmnet_bridge(&self, iface: &str) -> Result<Opened, String>;
    fn open_bpf(&self, iface: &str) -> Result<Opened, String>;
    /// `subnet` : `a.b.c` d'un `/24` (déjà validé) ; `None` : choix de vmnet.
    fn open_host_only(&self, subnet: Option<[u8; 3]>) -> Result<Opened, String>;
}
