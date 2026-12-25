//! Réseaux virtuels et cartes des VM (étape 15a) : définitions (`networks.json`), baux, cartes.
//! Les opérations sur les cartes d'une VM exigent qu'elle soit arrêtée.

use std::collections::HashSet;
use std::net::Ipv4Addr;
use std::path::PathBuf;

use fv_config::NetAdapter;
use fv_net::def::NetworkStore;
pub use fv_net::def::{FwdProto, PortForward};
pub use fv_net::def::{NetKind, NetworkDef};
use fv_net::editlock::EditLock;
pub use fv_net::egress::{EgressConfig, EgressStatus, IfaceInfo};
pub use fv_net::firewall::{
    parse_template, template_label, Action as FwAction, Direction as FwDirection, FirewallConfig,
    FirewallStats, Proto as FwProto, Rule as FwRule, TEMPLATES as FW_TEMPLATES,
};
use fv_net::pkt::parse_mac;
pub use fv_net::portfwd::FwdStatus;
use fv_net::proto::Request;
pub use fv_net::proto::{
    CardInfo, CardStats, FlowStat, LeaseInfo, NetworkInfo, RatePoint, ShowInfo,
};
pub use fv_net::shaping::{
    parse_profile as parse_shape_profile, profile as shape_profile,
    profile_label as shape_profile_label, DirShape, LaneStats, ShapeConfig, ShapeStats,
    PROFILES as SHAPE_PROFILES,
};
pub use fv_net::uplink::{
    bridgeable_interfaces, helper_state, BridgeIface, HelperState, UplinkStatus,
};

use crate::{CoreError, Manager};

fn e(s: impl Into<String>) -> CoreError {
    CoreError::Network(s.into())
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Une carte d'une VM, avec son adresse si la VM tourne.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NicInfo {
    pub index: u32,
    pub network: String,
    pub mac: String,
    pub ip: Option<Ipv4Addr>,
    /// Câble débranché (coupure réseau).
    pub link_down: bool,
    /// Modèle de pare-feu appliqué (`None` : règles personnalisées), et nombre de règles.
    pub firewall_template: Option<String>,
    pub firewall_rules: usize,
    /// Qualité du lien (étape 15d) et sortie imposée.
    pub shaping: ShapeConfig,
    pub egress: EgressConfig,
}

impl NicInfo {
    fn of(index: u32, a: &NetAdapter, ip: Option<Ipv4Addr>) -> Self {
        Self {
            index,
            network: a.network.clone(),
            mac: a.mac.clone(),
            ip,
            link_down: a.link_down,
            firewall_template: if a.firewall.is_allow_all() {
                Some("allow_all".into())
            } else {
                a.firewall.template.clone()
            },
            firewall_rules: a.firewall.rules.len(),
            shaping: a.shaping.clone(),
            egress: a.egress.clone(),
        }
    }
}

impl Manager {
    /// Dossier de données (contient `VMs/`, `networks.json`, `run/`).
    pub fn data_home(&self) -> PathBuf {
        self.root()
            .parent()
            .map_or_else(fv_net::default_home, PathBuf::from)
    }

    fn store(&self) -> Result<NetworkStore, CoreError> {
        NetworkStore::load(&self.data_home()).map_err(e)
    }

    /// À tenir de la lecture à l'écriture de `networks.json` (l'app et `fvctl` le modifient).
    fn edit_networks(&self) -> Result<EditLock, CoreError> {
        self.edit_file("networks.lock")
    }

    pub(crate) fn edit_file(&self, name: &str) -> Result<EditLock, CoreError> {
        let home = self.data_home();
        std::fs::create_dir_all(&home)
            .and_then(|()| EditLock::acquire(&home.join(name)))
            .map_err(|x| match x.kind() {
                std::io::ErrorKind::WouldBlock => fv_config::ConfigError::Locked.into(),
                _ => e(format!("verrou {name} : {x}")),
            })
    }

    fn save_store(&self, s: &NetworkStore) -> Result<(), CoreError> {
        s.save(&self.data_home()).map_err(e)?;
        fv_net::client::reload(&self.data_home());
        Ok(())
    }

    /// Le démon `fv-netd` tourne-t-il ?
    pub fn netd_running(&self) -> bool {
        fv_net::client::is_running(&self.data_home())
    }

    /// Cartes qui existent : (réseau, MAC en minuscules) de toutes les VM.
    fn existing_cards(&self) -> Result<HashSet<(String, String)>, CoreError> {
        Ok(self
            .list()?
            .iter()
            .flat_map(|v| {
                v.config
                    .network
                    .adapters
                    .iter()
                    .map(|a| (a.network.clone(), a.mac.to_ascii_lowercase()))
            })
            .collect())
    }

    /// Libère les baux DHCP de ces cartes (VM supprimée, carte retirée ou déplacée de réseau).
    pub(crate) fn release_leases(&self, macs: &[String], network: Option<&str>) {
        fv_net::client::release_leases(&self.data_home(), macs, network);
    }

    /// Libère les baux orphelins d'un réseau (cartes qui n'existent plus) ; renvoie leur nombre.
    pub fn network_purge_orphans(&self, name: &str) -> Result<usize, CoreError> {
        let macs: Vec<String> = self
            .network_show_all(name, true)?
            .leases
            .into_iter()
            .filter(|l| l.orphan)
            .map(|l| l.mac)
            .collect();
        self.release_leases(&macs, Some(name));
        Ok(macs.len())
    }

    pub fn network_list(&self) -> Result<Vec<NetworkInfo>, CoreError> {
        let home = self.data_home();
        let mut v = match fv_net::client::request::<Vec<NetworkInfo>>(&home, Request::List) {
            Ok(v) => v,
            Err(_) => self
                .store()?
                .networks
                .into_iter()
                .map(|def| NetworkInfo {
                    def,
                    cards: 0,
                    leases: 0,
                })
                .collect(),
        };
        // Compte des baux actifs de cartes qui existent (les orphelins ne comptent pas).
        let live = self.existing_cards()?;
        let now = unix_now();
        for n in &mut v {
            n.leases = fv_net::daemon::persisted_leases(&home, &n.def.name)
                .iter()
                .filter(|l| {
                    l.expires > now
                        && live.contains(&(n.def.name.clone(), l.mac.to_ascii_lowercase()))
                })
                .count();
        }
        Ok(v)
    }

    /// Détail d'un réseau : baux **des cartes qui existent** et cartes connectées (démon arrêté :
    /// baux persistés, aucune carte). Les baux orphelins (VM supprimée, carte retirée) sont masqués :
    /// voir `network_show_all`.
    pub fn network_show(&self, name: &str) -> Result<ShowInfo, CoreError> {
        self.network_show_all(name, false)
    }

    /// Comme `network_show`, avec les baux orphelins (marqués `orphan`) si `include_orphans`.
    pub fn network_show_all(
        &self,
        name: &str,
        include_orphans: bool,
    ) -> Result<ShowInfo, CoreError> {
        let mut s = self.network_show_raw(name)?;
        let live = self.existing_cards()?;
        for l in &mut s.leases {
            l.orphan = !live.contains(&(name.to_string(), l.mac.to_ascii_lowercase()));
        }
        if !include_orphans {
            s.leases.retain(|l| !l.orphan);
        }
        Ok(s)
    }

    fn network_show_raw(&self, name: &str) -> Result<ShowInfo, CoreError> {
        let home = self.data_home();
        if let Ok(s) = fv_net::client::request::<ShowInfo>(
            &home,
            Request::Show {
                network: name.into(),
            },
        ) {
            return Ok(s);
        }
        let def = self
            .store()?
            .get(name)
            .cloned()
            .ok_or_else(|| e(format!("réseau « {name} » inconnu")))?;
        let (gateway, dns) = if def.kind.is_passive() {
            (Ipv4Addr::UNSPECIFIED, Ipv4Addr::UNSPECIFIED)
        } else {
            let a = def.addressing().map_err(e)?;
            (a.gateway(), a.dns())
        };
        let uplink = def.kind.is_passive().then(|| fv_net::uplink::UplinkStatus {
            interface: def.interface.clone(),
            message: "interface non ouverte (aucune VM connectée)".into(),
            ..Default::default()
        });
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let leases = fv_net::daemon::persisted_leases(&home, name)
            .into_iter()
            .map(|l| LeaseInfo {
                mac: l.mac,
                ip: l.ip,
                hostname: l.hostname,
                vm: None,
                expires: l.expires,
                active: l.expires > now,
                orphan: false,
            })
            .collect();
        Ok(ShowInfo {
            gateway,
            dns,
            uplink,
            leases,
            cards: vec![],
            running: false,
            forwards: def
                .forwards
                .iter()
                .map(|f| FwdStatus {
                    forward: f.clone(),
                    active: false,
                    target_ip: f.target_ip(),
                    message: "inactive : le démon réseau n'est pas lancé (aucune VM démarrée)"
                        .into(),
                    accepted: 0,
                    active_conns: 0,
                    bytes_in: 0,
                    bytes_out: 0,
                })
                .collect(),
            def,
        })
    }

    pub fn network_create(
        &self,
        name: &str,
        kind: NetKind,
        subnet: Option<&str>,
        dhcp: Option<bool>,
    ) -> Result<NetworkDef, CoreError> {
        self.network_create_ext(name, kind, subnet, dhcp, None, false)
    }

    /// Création complète : `interface` et `bpf_fallback` pour un pont (étape 15e). Un pont exige
    /// une interface physique ; un hôte seul prend un sous-réseau libre si aucun n'est donné.
    pub fn network_create_ext(
        &self,
        name: &str,
        kind: NetKind,
        subnet: Option<&str>,
        dhcp: Option<bool>,
        interface: Option<&str>,
        bpf_fallback: bool,
    ) -> Result<NetworkDef, CoreError> {
        let _edit = self.edit_networks()?;
        let mut s = self.store()?;
        if kind == NetKind::Bridge {
            if subnet.is_some() || dhcp == Some(true) {
                return Err(e("pont : ni sous-réseau ni DHCP (c'est le réseau réel)"));
            }
            let i = interface
                .ok_or_else(|| e("pont : interface physique requise (--interface en7)"))?;
            let mut def = NetworkDef::bridge(name, i);
            def.bpf_fallback = bpf_fallback;
            s.create(def.clone()).map_err(e)?;
            self.save_store(&s)?;
            return Ok(def);
        }
        if interface.is_some() || bpf_fallback {
            return Err(e("l'interface physique ne sert qu'aux réseaux en pont"));
        }
        let subnet = match subnet {
            Some(x) => x.to_string(),
            None => (3..250u8)
                .map(|n| format!("10.0.{n}.0/24"))
                .find(|c| s.networks.iter().all(|d| &d.subnet != c))
                .ok_or_else(|| e("plus de sous-réseau libre"))?,
        };
        // Isolé : DHCP optionnel (désactivé par défaut) ; Interne et Partagé : activé.
        let dhcp = if kind == NetKind::HostOnly {
            true // DHCP de vmnet
        } else {
            dhcp.unwrap_or(kind != NetKind::Isolated)
        };
        let def = NetworkDef::new(name, kind, &subnet, dhcp);
        s.create(def.clone()).map_err(e)?;
        self.save_store(&s)?;
        Ok(def)
    }

    pub fn network_delete(&self, name: &str) -> Result<(), CoreError> {
        for vm in self.list()? {
            if vm.config.network.adapters.iter().any(|a| a.network == name) {
                return Err(e(format!(
                    "le réseau « {name} » est utilisé par la VM « {} »",
                    vm.config.name
                )));
            }
        }
        let _edit = self.edit_networks()?;
        let mut s = self.store()?;
        s.delete(name).map_err(e)?;
        self.save_store(&s)
    }

    /// Réserve `ip` pour la carte `mac` (nom `ip` = `None` : retire la réservation).
    pub fn network_reserve(
        &self,
        name: &str,
        mac: &str,
        ip: Option<Ipv4Addr>,
    ) -> Result<(), CoreError> {
        let m = parse_mac(mac).ok_or_else(|| e(format!("adresse MAC invalide : {mac}")))?;
        let _edit = self.edit_networks()?;
        let mut s = self.store()?;
        match ip {
            Some(ip) => s.reserve(name, &m, ip).map_err(e)?,
            None => s.unreserve(name, &m).map_err(e)?,
        }
        self.save_store(&s)
    }

    /// Cartes d'une VM (adresse IP si elle tourne). Mode `user` historique : liste vide.
    pub fn vm_nics(&self, vm: &str) -> Result<Vec<NicInfo>, CoreError> {
        let b = self.existing_bundle(vm)?;
        let config = b.load()?;
        let live: Vec<CardInfo> =
            fv_net::client::request(&self.data_home(), Request::Cards).unwrap_or_default();
        Ok(config
            .network
            .adapters
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let ip = live
                    .iter()
                    .find(|c| c.vm == config.name && c.nic == i as u32)
                    .and_then(|c| c.ip);
                NicInfo::of(i as u32, a, ip)
            })
            .collect())
    }

    fn edit_nics(
        &self,
        vm: &str,
        f: impl FnOnce(&mut Vec<NetAdapter>, &NetworkStore) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        let b = self.existing_bundle(vm)?;
        let _lock = crate::snapshot::OpLock::acquire(&b, vm)?;
        if self.backend.status(&b) != fv_backend::VmState::Stopped {
            return Err(CoreError::Running(vm.to_string()));
        }
        let _edit = b.edit_lock()?;
        let mut config = b.load()?;
        let store = self.store()?;
        let before: Vec<(String, String)> = config
            .network
            .adapters
            .iter()
            .map(|a| (a.network.clone(), a.mac.clone()))
            .collect();
        f(&mut config.network.adapters, &store)?;
        // Les tunnels sont liés à un réseau de carte : pas de changement tant qu'ils existent.
        let now: Vec<(String, String)> = config
            .network
            .adapters
            .iter()
            .map(|a| (a.network.clone(), a.mac.clone()))
            .collect();
        self.tunnels_block_nic_change(&config.name, &before, &now)?;
        b.save(&config)?;
        // Une carte retirée, ou déplacée sur un autre réseau, ne garde pas son bail.
        let after: Vec<(String, String)> = config
            .network
            .adapters
            .iter()
            .map(|a| (a.network.clone(), a.mac.clone()))
            .collect();
        for (net, mac) in before.iter().filter(|c| !after.contains(c)) {
            self.release_leases(std::slice::from_ref(mac), Some(net));
        }
        for (_, mac) in before.iter().filter(|c| !after.iter().any(|x| x.1 == c.1)) {
            let _ = fv_net::secret::delete(&fv_net::secret::proxy_account(mac));
        }
        Ok(())
    }

    fn check_network(store: &NetworkStore, network: &str) -> Result<(), CoreError> {
        store.get(network).map(|_| ()).ok_or_else(|| {
            e(format!(
                "réseau « {network} » inconnu (voir `fvctl network list`)"
            ))
        })
    }

    /// Ajoute une carte (VM arrêtée). Une VM en mode `user` historique est d'abord migrée : sa
    /// carte historique devient une carte du réseau « partage ».
    pub fn vm_nic_add(&self, vm: &str, network: &str) -> Result<NicInfo, CoreError> {
        let mut out = None;
        self.edit_nics(vm, |ad, s| {
            Self::check_network(s, network)?;
            if ad.len() >= 4 {
                return Err(e("4 cartes au plus par VM"));
            }
            if ad.is_empty() {
                ad.push(NetAdapter::new(fv_config::DEFAULT_NETWORK));
            }
            let a = NetAdapter::new(network);
            out = Some(NicInfo::of(ad.len() as u32, &a, None));
            ad.push(a);
            Ok(())
        })?;
        Ok(out.expect("carte ajoutée"))
    }

    /// Retire la carte `n` (VM arrêtée) ; on ne retire pas la dernière (utiliser `network use`).
    pub fn vm_nic_remove(&self, vm: &str, n: usize) -> Result<(), CoreError> {
        self.edit_nics(vm, |ad, _| {
            if n >= ad.len() {
                return Err(e(format!("la carte {} n'existe pas", n + 1)));
            }
            if ad.len() == 1 {
                return Err(e("une VM garde au moins une carte"));
            }
            ad.remove(n);
            Ok(())
        })
    }

    /// Branche la carte `n` sur un autre réseau (VM arrêtée) ; l'adresse MAC reste la même.
    pub fn vm_nic_set(&self, vm: &str, n: usize, network: &str) -> Result<(), CoreError> {
        self.edit_nics(vm, |ad, s| {
            Self::check_network(s, network)?;
            let a = ad
                .get_mut(n)
                .ok_or_else(|| e(format!("la carte {} n'existe pas", n + 1)))?;
            a.network = network.to_string();
            // La sortie imposée n'existe que sur les réseaux Partagés (avec NAT).
            if !s.get(network).is_some_and(|d| d.has_nat()) {
                a.egress = EgressConfig::Default;
            }
            Ok(())
        })
    }

    /// Migration explicite d'une VM (y compris en mode `user` historique) vers une carte unique
    /// sur `network` (VM arrêtée) : son adresse change (DHCP du réseau choisi).
    pub fn network_use(&self, vm: &str, network: &str) -> Result<NicInfo, CoreError> {
        let mut out = None;
        self.edit_nics(vm, |ad, s| {
            Self::check_network(s, network)?;
            let mac = ad.first().map(|a| a.mac.clone());
            let mut a = NetAdapter::new(network);
            if let Some(m) = mac {
                a.mac = m;
            }
            out = Some(NicInfo::of(0, &a, None));
            *ad = vec![a];
            Ok(())
        })?;
        Ok(out.expect("carte"))
    }

    // -- Redirections de ports (étape 15b) ----------------------------------------------------

    /// Ajoute une redirection `listen:port` du Mac vers `target:target_port` du réseau `network`.
    /// `listen` : `None` = 127.0.0.1 ; 0.0.0.0 exige `confirm_expose` (le port est alors joignable
    /// de tout le réseau local du Mac). Refus : port du Mac déjà redirigé ou déjà pris par un autre
    /// programme, VM inconnue, hors du réseau, ou en mode `user` historique.
    #[allow(clippy::too_many_arguments)]
    pub fn forward_add(
        &self,
        network: &str,
        proto: FwdProto,
        port: u16,
        target: &str,
        target_port: u16,
        listen: Option<Ipv4Addr>,
        confirm_expose: bool,
    ) -> Result<PortForward, CoreError> {
        self.forward_add_inner(
            network,
            proto,
            port,
            target,
            target_port,
            listen,
            confirm_expose,
            None,
        )
    }

    /// Redirection TCP 127.0.0.1 créée pour un tunnel (étape 15f), marquée par `label`.
    pub(crate) fn forward_add_labeled(
        &self,
        network: &str,
        port: u16,
        target: &str,
        target_port: u16,
        label: Option<String>,
    ) -> Result<PortForward, CoreError> {
        self.forward_add_inner(
            network,
            FwdProto::Tcp,
            port,
            target,
            target_port,
            None,
            false,
            label,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn forward_add_inner(
        &self,
        network: &str,
        proto: FwdProto,
        port: u16,
        target: &str,
        target_port: u16,
        listen: Option<Ipv4Addr>,
        confirm_expose: bool,
        label: Option<String>,
    ) -> Result<PortForward, CoreError> {
        let mut f = PortForward::new(proto, port, target, target_port);
        f.label = label;
        if let Some(l) = listen {
            f.listen = l;
        }
        if f.listen.is_unspecified() && !confirm_expose {
            return Err(e(format!(
                "ATTENTION : écouter sur 0.0.0.0 rend le port {port} joignable depuis tout le réseau \
                 local du Mac (Wi-Fi, Ethernet), pas seulement depuis ce Mac. Confirmez explicitement \
                 (fvctl : --confirm-exposure) ; sinon utilisez 127.0.0.1 (défaut)."
            )));
        }
        let _edit = self.edit_networks()?;
        let mut s = self.store()?;
        let def = s
            .get(network)
            .cloned()
            .ok_or_else(|| e(format!("réseau « {network} » inconnu")))?;
        if !matches!(def.kind, NetKind::Shared | NetKind::Internal) {
            return Err(e(
                "les redirections de ports ne servent que sur les réseaux Partagé et Interne",
            ));
        }
        if f.target_ip().is_none() {
            // Nom de VM : elle doit exister, être sur ce réseau et ne pas être en mode `user`.
            let vm = self
                .list()?
                .into_iter()
                .find(|v| v.config.name == target)
                .ok_or_else(|| {
                    e(format!(
                        "VM « {target} » inconnue (donnez un nom de VM existante ou une adresse IPv4)"
                    ))
                })?;
            if vm.config.network.adapters.is_empty() {
                return Err(e(format!(
                    "la VM « {target} » est en mode réseau `user` historique : les redirections de ports \
                     ne la concernent pas (migrez-la d'abord : fvctl network use {target} {network})"
                )));
            }
            if !vm
                .config
                .network
                .adapters
                .iter()
                .any(|a| a.network == network)
            {
                return Err(e(format!(
                    "la VM « {target} » n'a aucune carte sur le réseau « {network} »"
                )));
            }
        }
        // Port déjà pris sur le Mac par un autre programme (les doublons de Ferrovisor sont
        // détectés par le magasin, avec l'indication de la redirection en cause).
        s.add_forward(network, f.clone()).map_err(e)?;
        fv_net::portfwd::test_bind(&f).map_err(e)?;
        self.save_store(&s)?;
        Ok(f)
    }

    /// Supprime la redirection du port `port` du Mac.
    pub fn forward_remove(&self, proto: FwdProto, port: u16) -> Result<PortForward, CoreError> {
        // Une redirection créée pour un tunnel disparaît avec lui.
        if let Some(l) = self
            .store()?
            .networks
            .iter()
            .flat_map(|d| d.forwards.iter())
            .find(|f| f.proto == proto && f.port == port)
            .and_then(|f| f.label.clone())
        {
            return Err(e(format!(
                "la redirection du port {port} appartient à un tunnel ({l}) : supprimez le tunnel \
                 (fvctl tunnel remove {})",
                l.trim_start_matches("tunnel:")
            )));
        }
        self.forward_remove_internal(proto, port)
    }

    pub(crate) fn forward_remove_internal(
        &self,
        proto: FwdProto,
        port: u16,
    ) -> Result<PortForward, CoreError> {
        let _edit = self.edit_networks()?;
        let mut s = self.store()?;
        let f = s.remove_forward(proto, port).map_err(e)?;
        self.save_store(&s)?;
        Ok(f)
    }

    /// Redirections (de tous les réseaux, ou d'un seul) avec leur état.
    pub fn forward_list(
        &self,
        network: Option<&str>,
    ) -> Result<Vec<(String, FwdStatus)>, CoreError> {
        let mut out = Vec::new();
        for d in self.store()?.networks {
            if network.is_some_and(|n| n != d.name) || d.forwards.is_empty() {
                continue;
            }
            for st in self.network_show(&d.name)?.forwards {
                out.push((d.name.clone(), st));
            }
        }
        Ok(out)
    }

    // -- Pare-feu, câble, statistiques par carte ----------------------------------------------

    /// Modifie une carte, VM arrêtée ou en marche ; si elle tourne, `live` est appelé avec la
    /// configuration enregistrée pour la répercuter à chaud.
    fn edit_nic(
        &self,
        vm: &str,
        n: usize,
        f: impl FnOnce(&mut NetAdapter, &NetworkStore) -> Result<(), CoreError>,
    ) -> Result<(NetAdapter, bool), CoreError> {
        let b = self.existing_bundle(vm)?;
        let _lock = crate::snapshot::OpLock::acquire(&b, vm)?;
        let _edit = b.edit_lock()?;
        let mut config = b.load()?;
        if config.network.adapters.is_empty() {
            return Err(e(format!(
                "la VM « {vm} » est en mode réseau `user` historique : pare-feu, coupure et \
                 statistiques ne la concernent pas (migrez-la : fvctl network use {vm} partage)"
            )));
        }
        let store = self.store()?;
        let a = config
            .network
            .adapters
            .get_mut(n)
            .ok_or_else(|| e(format!("la carte {} n'existe pas", n + 1)))?;
        f(a, &store)?;
        let a = a.clone();
        b.save(&config)?;
        Ok((a, self.backend.status(&b) != fv_backend::VmState::Stopped))
    }

    /// Pare-feu enregistré de la carte `n`.
    pub fn nic_firewall(&self, vm: &str, n: usize) -> Result<FirewallConfig, CoreError> {
        let b = self.existing_bundle(vm)?;
        let config = b.load()?;
        config
            .network
            .adapters
            .get(n)
            .map(|a| a.firewall.clone())
            .ok_or_else(|| {
                e(format!(
                    "la carte {} n'existe pas (ou VM en mode `user` historique)",
                    n + 1
                ))
            })
    }

    fn push_firewall(&self, vm: &str, n: usize, a: &NetAdapter, running: bool) {
        if running {
            let _ = fv_net::client::request::<serde_json::Value>(
                &self.data_home(),
                Request::SetFirewall {
                    vm: vm.to_string(),
                    nic: n as u32,
                    config: a.firewall.clone(),
                },
            );
        }
    }

    /// Applique un modèle (`allow_all`, `internet_only`, `local_blocked`, `cut`, ou son libellé)
    /// avec l'adressage du réseau de la carte.
    pub fn nic_firewall_template(
        &self,
        vm: &str,
        n: usize,
        template: &str,
    ) -> Result<FirewallConfig, CoreError> {
        let id = parse_template(template).ok_or_else(|| {
            e(format!(
                "modèle « {template} » inconnu (allow_all, internet_only, local_blocked, cut)"
            ))
        })?;
        let (a, running) = self.edit_nic(vm, n, |a, store| {
            let def = store
                .get(&a.network)
                .ok_or_else(|| e(format!("réseau « {} » inconnu", a.network)))?;
            // Pont, hôte seul : pas de passerelle de Ferrovisor, donc seuls « tout autoriser » et
            // « coupé » ont un sens ; des règles personnalisées restent possibles.
            let addr = if def.kind.is_passive() {
                if !matches!(id, "allow_all" | "cut") {
                    return Err(e(
                        "sur un pont ou un réseau hôte seul, seuls les modèles « tout autoriser » \
                         et « coupé » existent (pas de passerelle Ferrovisor) ; ajoutez des règles \
                         personnalisées",
                    ));
                }
                fv_net::def::Addressing { base: [0, 0, 0] }
            } else {
                def.addressing().map_err(e)?
            };
            a.firewall = FirewallConfig::from_template(id, &addr).expect("modèle connu");
            Ok(())
        })?;
        self.push_firewall(vm, n, &a, running);
        Ok(a.firewall)
    }

    /// Ajoute une règle (à la position `at`, 0 = en premier ; `None` = à la fin). Les règles
    /// personnalisées effacent le nom de modèle.
    pub fn nic_firewall_add_rule(
        &self,
        vm: &str,
        n: usize,
        rule: FwRule,
        at: Option<usize>,
    ) -> Result<FirewallConfig, CoreError> {
        let (a, running) = self.edit_nic(vm, n, |a, _| {
            let mut c = a.firewall.clone();
            let at = at.unwrap_or(c.rules.len()).min(c.rules.len());
            c.rules.insert(at, rule);
            c.template = None;
            c.validate().map_err(e)?;
            a.firewall = c;
            Ok(())
        })?;
        self.push_firewall(vm, n, &a, running);
        Ok(a.firewall)
    }

    /// Retire la règle numéro `index` (à partir de 0).
    pub fn nic_firewall_remove_rule(
        &self,
        vm: &str,
        n: usize,
        index: usize,
    ) -> Result<FirewallConfig, CoreError> {
        let (a, running) = self.edit_nic(vm, n, |a, _| {
            if index >= a.firewall.rules.len() {
                return Err(e(format!("la règle {} n'existe pas", index + 1)));
            }
            a.firewall.rules.remove(index);
            a.firewall.template = None;
            Ok(())
        })?;
        self.push_firewall(vm, n, &a, running);
        Ok(a.firewall)
    }

    /// Politique par défaut (`entrant`, `sortant`) et blocage des autres protocoles.
    pub fn nic_firewall_defaults(
        &self,
        vm: &str,
        n: usize,
        default_in: Option<FwAction>,
        default_out: Option<FwAction>,
        block_other: Option<bool>,
    ) -> Result<FirewallConfig, CoreError> {
        let (a, running) = self.edit_nic(vm, n, |a, _| {
            if let Some(x) = default_in {
                a.firewall.default_in = x;
            }
            if let Some(x) = default_out {
                a.firewall.default_out = x;
            }
            if let Some(x) = block_other {
                a.firewall.block_other = x;
            }
            a.firewall.template = None;
            Ok(())
        })?;
        self.push_firewall(vm, n, &a, running);
        Ok(a.firewall)
    }

    /// Coupure réseau en un clic : débranche (`up = false`) ou rebranche le câble de la carte `n`,
    /// à chaud (Windows voit « câble débranché ») ; l'état est enregistré (la VM redémarre
    /// débranchée si elle l'était).
    pub fn nic_set_link(&self, vm: &str, n: usize, up: bool) -> Result<NicInfo, CoreError> {
        let (a, running) = self.edit_nic(vm, n, |a, _| {
            a.link_down = !up;
            Ok(())
        })?;
        if running {
            let b = self.existing_bundle(vm)?;
            fv_backend::netcards::set_link_live(&b, n as u32, up).map_err(|x| {
                e(format!(
                    "le moteur n'a pas pris le changement de câble : {x}"
                ))
            })?;
            let _ = fv_net::client::request::<serde_json::Value>(
                &self.data_home(),
                Request::SetLink {
                    vm: vm.to_string(),
                    nic: n as u32,
                    up,
                },
            );
        }
        Ok(NicInfo::of(n as u32, &a, None))
    }

    /// Statistiques en direct des cartes connectées (réseau et/ou VM facultatifs).
    pub fn network_stats(
        &self,
        network: Option<&str>,
        vm: Option<&str>,
    ) -> Result<Vec<CardStats>, CoreError> {
        // Après un redémarrage du démon, rend les secrets (mot de passe de proxy) qu'il n'a plus.
        fv_net::client::resume_secrets(&self.data_home());
        fv_net::client::request(
            &self.data_home(),
            Request::Stats {
                network: network.map(String::from),
                vm: vm.map(String::from),
            },
        )
        .map_err(e)
    }

    // -- Lien dégradé et sortie imposée (étape 15d) ---------------------------------------------

    /// Qualité du lien enregistrée de la carte `n`.
    pub fn nic_shaping(&self, vm: &str, n: usize) -> Result<ShapeConfig, CoreError> {
        let b = self.existing_bundle(vm)?;
        let config = b.load()?;
        config
            .network
            .adapters
            .get(n)
            .map(|a| a.shaping.clone())
            .ok_or_else(|| {
                e(format!(
                    "la carte {} n'existe pas (ou VM en mode `user` historique)",
                    n + 1
                ))
            })
    }

    /// Remplace la qualité du lien (validée), appliquée à chaud si la VM tourne. Sans profil
    /// nommé, un réglage non vide devient « personnalisé ».
    pub fn nic_shaping_set(
        &self,
        vm: &str,
        n: usize,
        mut cfg: ShapeConfig,
    ) -> Result<ShapeConfig, CoreError> {
        cfg.validate().map_err(e)?;
        if cfg.is_none() || cfg.profile.as_deref() == Some("none") {
            cfg.profile = None;
        }
        let (a, running) = self.edit_nic(vm, n, |a, _| {
            a.shaping = cfg;
            Ok(())
        })?;
        if running {
            fv_net::client::request::<serde_json::Value>(
                &self.data_home(),
                Request::SetShaping {
                    vm: vm.to_string(),
                    nic: n as u32,
                    config: a.shaping.clone(),
                },
            )
            .map_err(e)?;
        }
        Ok(a.shaping)
    }

    /// Applique un profil prêt (`none`, `3g`, `4g`, `wifi_poor`, `satellite`, `lossy10`, ou son
    /// libellé).
    pub fn nic_shaping_profile(
        &self,
        vm: &str,
        n: usize,
        profile: &str,
    ) -> Result<ShapeConfig, CoreError> {
        let id = parse_shape_profile(profile).ok_or_else(|| {
            e(format!(
                "profil « {profile} » inconnu (none, 3g, 4g, wifi_poor, satellite, lossy10)"
            ))
        })?;
        let cfg = shape_profile(id).ok_or_else(|| {
            e("« personnalisé » n'est pas un profil : donnez les réglages (latence, gigue, perte, débit)")
        })?;
        self.nic_shaping_set(vm, n, cfg)
    }

    /// Interfaces du Mac utilisables comme sortie (lecture seule).
    pub fn network_interfaces(&self) -> Vec<IfaceInfo> {
        fv_net::egress::list_interfaces()
    }

    /// Sortie imposée enregistrée de la carte `n`.
    pub fn nic_egress(&self, vm: &str, n: usize) -> Result<EgressConfig, CoreError> {
        let b = self.existing_bundle(vm)?;
        let config = b.load()?;
        config
            .network
            .adapters
            .get(n)
            .map(|a| a.egress.clone())
            .ok_or_else(|| {
                e(format!(
                    "la carte {} n'existe pas (ou VM en mode `user` historique)",
                    n + 1
                ))
            })
    }

    /// Impose une sortie à la carte `n` (réseaux Partagés), à chaud si la VM tourne : les flux en
    /// cours sont coupés. `password` : mot de passe du proxy, rangé dans le Trousseau macOS (jamais
    /// dans la configuration) ; `None` pour garder celui qui y est déjà.
    pub fn nic_egress_set(
        &self,
        vm: &str,
        n: usize,
        cfg: EgressConfig,
        password: Option<&str>,
    ) -> Result<EgressConfig, CoreError> {
        cfg.validate().map_err(e)?;
        let mut mac = String::new();
        let (a, running) = self.edit_nic(vm, n, |a, store| {
            if !cfg.is_default() && !store.get(&a.network).is_some_and(|d| d.has_nat()) {
                return Err(e(format!(
                    "la sortie par interface ou proxy n'existe que sur les réseaux Partagés (la carte est sur « {} »)",
                    a.network
                )));
            }
            mac = a.mac.clone();
            a.egress = cfg.clone();
            Ok(())
        })?;
        let account = fv_net::secret::proxy_account(&mac);
        match (cfg.user().is_some(), password) {
            (true, Some(p)) => {
                fv_net::secret::set(&account, p).map_err(|x| e(format!("Trousseau : {x}")))?
            }
            (false, _) => {
                let _ = fv_net::secret::delete(&account);
            }
            (true, None) => {}
        }
        if running {
            let pw = if cfg.user().is_some() {
                fv_net::secret::get(&account)
                    .ok()
                    .flatten()
                    .map(fv_net::egress::Secret)
            } else {
                None
            };
            fv_net::client::request::<serde_json::Value>(
                &self.data_home(),
                Request::SetEgress {
                    vm: vm.to_string(),
                    nic: n as u32,
                    config: a.egress.clone(),
                    password: pw,
                },
            )
            .map_err(e)?;
        }
        Ok(a.egress)
    }

    /// Un mot de passe de proxy est-il enregistré dans le Trousseau pour cette carte ?
    pub fn nic_egress_has_password(&self, vm: &str, n: usize) -> Result<bool, CoreError> {
        let b = self.existing_bundle(vm)?;
        let config = b.load()?;
        let a = config
            .network
            .adapters
            .get(n)
            .ok_or_else(|| e(format!("la carte {} n'existe pas", n + 1)))?;
        Ok(fv_net::secret::get(&fv_net::secret::proxy_account(&a.mac))
            .map_err(|x| e(format!("Trousseau : {x}")))?
            .is_some())
    }

    /// Retour explicite au mode `user` historique (VM arrêtée).
    pub fn network_use_legacy(&self, vm: &str) -> Result<(), CoreError> {
        self.edit_nics(vm, |ad, _| {
            ad.clear();
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CaptureSpec, CaptureTarget};
    use crate::testutil::{manager, req};

    fn noop(_: fv_backend::Progress) {}

    #[test]
    fn nouvelle_vm_sur_partage_et_cartes_modifiables() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        m.create(req("a")).unwrap();
        let nics = m.vm_nics("a").unwrap();
        assert_eq!((nics.len(), nics[0].network.as_str()), (1, "partage"));
        assert!(nics[0].mac.starts_with("52:54:00:"));
        m.network_create("lab", NetKind::Isolated, None, Some(true))
            .unwrap();
        let n = m.vm_nic_add("a", "lab").unwrap();
        assert_eq!(n.index, 1);
        assert!(m.vm_nic_add("a", "inconnu").is_err());
        m.vm_nic_set("a", 1, "partage").unwrap();
        assert_eq!(m.vm_nics("a").unwrap()[1].network, "partage");
        m.vm_nic_remove("a", 1).unwrap();
        assert!(m.vm_nic_remove("a", 0).is_err(), "la dernière carte reste");
        assert!(m.vm_nic_remove("a", 5).is_err());
        // Un réseau utilisé ne peut pas être supprimé.
        m.vm_nic_set("a", 0, "lab").unwrap();
        assert!(m.network_delete("lab").is_err());
        m.network_use("a", "partage").unwrap();
        m.network_delete("lab").unwrap();
    }

    fn write_leases(m: &Manager, net: &str, macs: &[(&str, &str)]) {
        let leases: Vec<serde_json::Value> = macs
            .iter()
            .map(|(mac, ip)| {
                serde_json::json!({ "mac": mac, "ip": ip, "hostname": null, "expires": unix_now() + 3600 })
            })
            .collect();
        let mut all: serde_json::Map<String, serde_json::Value> =
            std::fs::read_to_string(fv_net::proto::leases_file(&m.data_home()))
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();
        all.insert(net.into(), leases.into());
        std::fs::write(
            fv_net::proto::leases_file(&m.data_home()),
            serde_json::to_vec(&all).unwrap(),
        )
        .unwrap();
    }

    fn lease_macs(m: &Manager, net: &str) -> Vec<String> {
        fv_net::daemon::persisted_leases(&m.data_home(), net)
            .into_iter()
            .map(|l| l.mac)
            .collect()
    }

    #[test]
    fn baux_liberes_a_la_suppression_au_retrait_et_orphelins_masques() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        m.create(req("a")).unwrap();
        m.create(req("b")).unwrap();
        m.network_create("lab", NetKind::Internal, None, None)
            .unwrap();
        let ma = m.vm_nics("a").unwrap()[0].mac.clone();
        let mb = m.vm_nics("b").unwrap()[0].mac.clone();
        let ghost = "52:54:00:99:99:99";
        write_leases(
            &m,
            "partage",
            &[(&ma, "10.0.2.20"), (&mb, "10.0.2.21"), (ghost, "10.0.2.22")],
        );
        // Par défaut : seulement les baux de cartes qui existent ; --all montre l'orphelin, marqué.
        let s = m.network_show("partage").unwrap();
        assert_eq!(s.leases.len(), 2);
        assert!(s.leases.iter().all(|l| !l.orphan));
        let all = m.network_show_all("partage", true).unwrap();
        assert_eq!(all.leases.len(), 3);
        assert_eq!(all.leases.iter().filter(|l| l.orphan).count(), 1);
        assert_eq!(
            m.network_list().unwrap()[0].leases,
            2,
            "les orphelins ne comptent pas"
        );
        // Suppression d'une VM : son bail est libéré (fichier des baux, démon absent).
        m.delete("a").unwrap();
        assert!(!lease_macs(&m, "partage").contains(&ma));
        assert!(lease_macs(&m, "partage").contains(&mb));
        // Carte déplacée sur un autre réseau : bail de l'ancien réseau libéré.
        m.vm_nic_set("b", 0, "lab").unwrap();
        assert_eq!(lease_macs(&m, "partage"), vec![ghost.to_string()]);
        // Purge des orphelins restants.
        assert_eq!(m.network_purge_orphans("partage").unwrap(), 1);
        assert!(lease_macs(&m, "partage").is_empty());
        // Carte retirée (VM à deux cartes) : son bail part aussi.
        m.vm_nic_add("b", "partage").unwrap();
        let mb2 = m.vm_nics("b").unwrap()[1].mac.clone();
        write_leases(&m, "partage", &[(&mb2, "10.0.2.30")]);
        m.vm_nic_remove("b", 1).unwrap();
        assert!(lease_macs(&m, "partage").is_empty());
        // Même carte, même réseau : le bail est conservé (adresse stable).
        let mb = m.vm_nics("b").unwrap()[0].mac.clone();
        write_leases(&m, "lab", &[(&mb, "10.0.3.9")]);
        m.vm_nic_set("b", 0, "lab").unwrap();
        assert_eq!(lease_macs(&m, "lab"), vec![mb]);
    }

    #[test]
    fn lien_degrade_profils_validation_et_persistance() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        m.create(req("a")).unwrap();
        m.create(req("old")).unwrap();
        m.network_use_legacy("old").unwrap();
        assert!(m.nic_shaping("a", 0).unwrap().is_none());
        let c = m.nic_shaping_profile("a", 0, "Satellite").unwrap();
        assert_eq!(c.profile.as_deref(), Some("satellite"));
        assert_eq!(c.out.latency_ms, 300);
        assert_eq!(m.nic_shaping("a", 0).unwrap(), c, "persistant");
        assert_eq!(m.vm_nics("a").unwrap()[0].shaping.profile_id(), "satellite");
        let custom = ShapeConfig {
            profile: None,
            out: DirShape {
                latency_ms: 50,
                loss_pct: 2.5,
                ..Default::default()
            },
            inn: DirShape {
                rate_kbit: 5000,
                ..Default::default()
            },
        };
        m.nic_shaping_set("a", 0, custom.clone()).unwrap();
        assert_eq!(m.nic_shaping("a", 0).unwrap().profile_id(), "custom");
        assert!(m
            .nic_shaping_set(
                "a",
                0,
                ShapeConfig {
                    profile: None,
                    out: DirShape {
                        loss_pct: 120.0,
                        ..Default::default()
                    },
                    inn: DirShape::default()
                }
            )
            .is_err());
        assert_eq!(
            m.nic_shaping("a", 0).unwrap(),
            custom,
            "un réglage invalide ne change rien"
        );
        assert!(m.nic_shaping_profile("a", 0, "inconnu").is_err());
        assert!(m.nic_shaping_profile("a", 0, "custom").is_err());
        m.nic_shaping_profile("a", 0, "none").unwrap();
        assert!(m.nic_shaping("a", 0).unwrap().is_none());
        // VM en mode `user` historique : refus explicite.
        assert!(m.nic_shaping_profile("old", 0, "3g").is_err());
        assert!(m
            .nic_egress_set("old", 0, EgressConfig::Default, None)
            .is_err());
    }

    #[test]
    fn sortie_imposee_partage_seulement_et_mot_de_passe_au_trousseau() {
        std::env::set_var("FV_SECRET_BACKEND", "memory");
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        m.create(req("a")).unwrap();
        let mac = m.vm_nics("a").unwrap()[0].mac.clone();
        let cfg = EgressConfig::Socks5 {
            host: "127.0.0.1".into(),
            port: 1080,
            user: Some("louis".into()),
            dns: None,
        };
        m.nic_egress_set("a", 0, cfg.clone(), Some("mot-de-passe-secret-42"))
            .unwrap();
        assert_eq!(m.nic_egress("a", 0).unwrap(), cfg);
        assert!(m.nic_egress_has_password("a", 0).unwrap());
        // Le mot de passe est dans le Trousseau, jamais dans les fichiers de la VM.
        let acc = fv_net::secret::proxy_account(&mac);
        assert_eq!(
            fv_net::secret::get(&acc).unwrap().as_deref(),
            Some("mot-de-passe-secret-42")
        );
        fn scan(dir: &std::path::Path, needle: &str, hits: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    scan(&p, needle, hits);
                } else if std::fs::read(&p)
                    .is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
                {
                    hits.push(p.display().to_string());
                }
            }
        }
        let mut hits = vec![];
        scan(d.path(), "mot-de-passe-secret-42", &mut hits);
        assert!(hits.is_empty(), "mot de passe en clair dans : {hits:?}");
        // Garder le mot de passe quand on ne le redonne pas ; le retirer avec la sortie normale.
        m.nic_egress_set(
            "a",
            0,
            EgressConfig::Socks5 {
                host: "h".into(),
                port: 9,
                user: Some("louis".into()),
                dns: None,
            },
            None,
        )
        .unwrap();
        assert!(m.nic_egress_has_password("a", 0).unwrap());
        m.nic_egress_set(
            "a",
            0,
            EgressConfig::Interface {
                name: "en0".into(),
                dns: None,
            },
            None,
        )
        .unwrap();
        assert!(
            !m.nic_egress_has_password("a", 0).unwrap(),
            "plus d'utilisateur : mot de passe supprimé"
        );
        assert!(m
            .nic_egress_set(
                "a",
                0,
                EgressConfig::Interface {
                    name: "a b".into(),
                    dns: None
                },
                None
            )
            .is_err());
        // Réseau Interne : refusé ; et changer la carte de réseau remet la sortie normale.
        m.network_create("lab", NetKind::Internal, None, None)
            .unwrap();
        m.vm_nic_set("a", 0, "lab").unwrap();
        assert!(m.nic_egress("a", 0).unwrap().is_default());
        assert!(m
            .nic_egress_set(
                "a",
                0,
                EgressConfig::Interface {
                    name: "en0".into(),
                    dns: None
                },
                None
            )
            .is_err());
        // Suppression de la VM : mot de passe supprimé.
        m.vm_nic_set("a", 0, "partage").unwrap();
        m.nic_egress_set("a", 0, cfg, Some("x")).unwrap();
        assert!(fv_net::secret::get(&acc).unwrap().is_some());
        m.delete("a").unwrap();
        assert_eq!(fv_net::secret::get(&acc).unwrap(), None);
    }

    #[test]
    fn cible_de_capture_vm_ou_reseau() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        m.create(req("a")).unwrap();
        m.create(req("old")).unwrap();
        m.network_use_legacy("old").unwrap();
        assert_eq!(
            m.capture_target("a", None).unwrap(),
            CaptureTarget::Vm {
                vm: "a".into(),
                nic: None
            }
        );
        assert_eq!(
            m.capture_target("a", Some(0)).unwrap(),
            CaptureTarget::Vm {
                vm: "a".into(),
                nic: Some(0)
            }
        );
        assert_eq!(
            m.capture_target("partage", None).unwrap(),
            CaptureTarget::Network {
                network: "partage".into()
            }
        );
        assert!(m
            .capture_target("a", Some(1))
            .unwrap_err()
            .to_string()
            .contains("1 carte"));
        assert!(m.capture_target("partage", Some(0)).is_err());
        assert!(m
            .capture_target("old", None)
            .unwrap_err()
            .to_string()
            .contains("historique"));
        assert!(m
            .capture_target("nope", None)
            .unwrap_err()
            .to_string()
            .contains("ni une VM ni un réseau"));
        // Ambiguïté : une VM et un réseau portent le même nom.
        m.network_create("a", NetKind::Internal, None, None)
            .unwrap();
        assert!(m
            .capture_target("a", None)
            .unwrap_err()
            .to_string()
            .contains("vm:a"));
        assert!(matches!(
            m.capture_target("net:a", None).unwrap(),
            CaptureTarget::Network { .. }
        ));
        assert!(matches!(
            m.capture_target("vm:a", None).unwrap(),
            CaptureTarget::Vm { .. }
        ));
        // Démon arrêté : pas de capture, message clair.
        let err = m.capture_start(CaptureSpec::new(CaptureTarget::Network {
            network: "partage".into(),
        }));
        assert!(err
            .unwrap_err()
            .to_string()
            .contains("démon réseau ne tourne pas"));
        assert!(m.capture_list().unwrap().is_empty());
    }

    #[test]
    fn vm_historique_inchangee_jusqu_a_la_migration_explicite() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        m.create(req("old")).unwrap();
        m.network_use_legacy("old").unwrap();
        assert!(m.vm_nics("old").unwrap().is_empty());
        let json =
            std::fs::read_to_string(m.existing_bundle("old").unwrap().config_path()).unwrap();
        assert!(!json.contains("adapters"), "config historique sans cartes");
        // Ajouter une carte migre : la carte historique devient « partage » + la nouvelle.
        m.network_create("lab", NetKind::Internal, None, None)
            .unwrap();
        m.vm_nic_add("old", "lab").unwrap();
        let n = m.vm_nics("old").unwrap();
        assert_eq!(
            (n[0].network.as_str(), n[1].network.as_str()),
            ("partage", "lab")
        );
    }

    #[test]
    fn clone_regenere_les_mac_et_vm_demarree_refusee() {
        let d = tempfile::tempdir().unwrap();
        let (m, fake) = manager(d.path());
        m.create(req("a")).unwrap();
        m.clone_vm("a", "b", crate::CloneOptions::default(), &noop)
            .unwrap();
        assert_ne!(
            m.vm_nics("a").unwrap()[0].mac,
            m.vm_nics("b").unwrap()[0].mac
        );
        assert_eq!(m.vm_nics("b").unwrap()[0].network, "partage");
        m.start("a").unwrap();
        let _ = &fake;
        assert!(matches!(
            m.vm_nic_add("a", "partage"),
            Err(CoreError::Running(_))
        ));
        assert!(matches!(
            m.network_use("a", "partage"),
            Err(CoreError::Running(_))
        ));
    }

    #[test]
    fn reservations_et_creation() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        let def = m.network_create("x", NetKind::Shared, None, None).unwrap();
        assert_eq!(def.subnet, "10.0.3.0/24");
        assert!(def.dhcp);
        assert!(m.network_create("x", NetKind::Shared, None, None).is_err());
        m.network_reserve(
            "partage",
            "52:54:00:00:00:09",
            Some(Ipv4Addr::new(10, 0, 2, 77)),
        )
        .unwrap();
        assert!(m
            .network_reserve(
                "partage",
                "52:54:00:00:00:09",
                Some(Ipv4Addr::new(10, 9, 2, 77))
            )
            .is_err());
        let s = m.network_show("partage").unwrap();
        assert!(!s.running, "démon absent dans ce test");
        assert_eq!(s.def.reservations.len(), 1);
        assert_eq!(m.network_list().unwrap().len(), 2);
        m.network_reserve("partage", "52:54:00:00:00:09", None)
            .unwrap();
        assert!(m
            .network_show("partage")
            .unwrap()
            .def
            .reservations
            .is_empty());
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    #[test]
    fn redirections_persistees_conflits_et_exposition() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        m.create(req("web")).unwrap();
        m.create(req("old")).unwrap();
        m.network_use_legacy("old").unwrap();
        let p = free_port();
        let f = m
            .forward_add("partage", FwdProto::Tcp, p, "web", 80, None, false)
            .unwrap();
        assert_eq!(f.listen, Ipv4Addr::LOCALHOST);
        // Persistée dans le réseau et listée avec un état (démon absent).
        let l = m.forward_list(None).unwrap();
        assert_eq!((l.len(), l[0].0.as_str()), (1, "partage"));
        assert!(!l[0].1.active && l[0].1.message.contains("inactive"));
        // Doublon (même port, même protocole) : refusé ; autre protocole : accepté.
        let e1 = m
            .forward_add("partage", FwdProto::Tcp, p, "web", 81, None, false)
            .unwrap_err()
            .to_string();
        assert!(e1.contains("déjà redirigé"), "{e1}");
        m.forward_add("partage", FwdProto::Udp, p, "web", 81, None, false)
            .unwrap();
        // Port déjà pris sur le Mac par un autre programme.
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let bp = busy.local_addr().unwrap().port();
        let e2 = m
            .forward_add("partage", FwdProto::Tcp, bp, "web", 80, None, false)
            .unwrap_err()
            .to_string();
        assert!(e2.contains("déjà utilisé sur le Mac"), "{e2}");
        // 0.0.0.0 : refusé sans confirmation explicite, avec avertissement.
        let e3 = m
            .forward_add(
                "partage",
                FwdProto::Tcp,
                free_port(),
                "web",
                80,
                Some(Ipv4Addr::UNSPECIFIED),
                false,
            )
            .unwrap_err()
            .to_string();
        assert!(e3.contains("0.0.0.0") && e3.contains("ATTENTION"), "{e3}");
        let w = free_port();
        let f = m
            .forward_add(
                "partage",
                FwdProto::Tcp,
                w,
                "10.0.2.150",
                22,
                Some(Ipv4Addr::UNSPECIFIED),
                true,
            )
            .unwrap();
        assert!(f.listen.is_unspecified());
        // 0.0.0.0 conflit aussi avec 127.0.0.1 sur le même port.
        assert!(m
            .forward_add("partage", FwdProto::Tcp, w, "web", 1, None, false)
            .is_err());
        // Cibles refusées : VM inconnue, VM historique (mode user), IP hors réseau, mauvaise adresse.
        for (t, frag) in [
            ("nope", "inconnue"),
            ("old", "historique"),
            ("10.9.9.9", "hors du sous-réseau"),
        ] {
            let e = m
                .forward_add("partage", FwdProto::Tcp, free_port(), t, 80, None, false)
                .unwrap_err()
                .to_string();
            assert!(e.contains(frag), "{t} : {e}");
        }
        // Réseau isolé : pas de redirections.
        m.network_create("iso", NetKind::Isolated, None, None)
            .unwrap();
        assert!(m
            .forward_add(
                "iso",
                FwdProto::Tcp,
                free_port(),
                "10.0.3.5",
                80,
                None,
                false
            )
            .is_err());
        // Retrait.
        m.forward_remove(FwdProto::Tcp, p).unwrap();
        assert!(m.forward_remove(FwdProto::Tcp, p).is_err());
        assert_eq!(m.forward_list(Some("partage")).unwrap().len(), 2);
    }

    #[test]
    fn pare_feu_et_cable_par_carte_persistes() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        m.create(req("a")).unwrap();
        m.create(req("old")).unwrap();
        m.network_use_legacy("old").unwrap();
        let n0 = &m.vm_nics("a").unwrap()[0];
        assert_eq!(n0.firewall_template.as_deref(), Some("allow_all"));
        assert!(!n0.link_down);
        // Modèle puis règle personnalisée (efface le nom du modèle).
        let c = m
            .nic_firewall_template("a", 0, "Internet seulement")
            .unwrap();
        assert_eq!(c.template.as_deref(), Some("internet_only"));
        assert!(c.rules.len() > 8);
        assert_eq!(
            m.vm_nics("a").unwrap()[0].firewall_template.as_deref(),
            Some("internet_only")
        );
        let c = m
            .nic_firewall_add_rule(
                "a",
                0,
                FwRule::new(FwDirection::Out, FwAction::Block)
                    .proto(FwProto::Tcp)
                    .ports("25"),
                Some(0),
            )
            .unwrap();
        assert!(c.template.is_none() && c.rules[0].ports.as_deref() == Some("25"));
        assert!(m
            .nic_firewall_add_rule(
                "a",
                0,
                FwRule::new(FwDirection::Out, FwAction::Block).net("nimporte"),
                None
            )
            .is_err());
        let n = c.rules.len();
        m.nic_firewall_remove_rule("a", 0, 0).unwrap();
        assert_eq!(m.nic_firewall("a", 0).unwrap().rules.len(), n - 1);
        assert!(m.nic_firewall_remove_rule("a", 0, 999).is_err());
        assert!(m.nic_firewall_template("a", 0, "zzz").is_err());
        m.nic_firewall_defaults("a", 0, Some(FwAction::Block), None, Some(true))
            .unwrap();
        assert_eq!(m.nic_firewall("a", 0).unwrap().default_in, FwAction::Block);
        m.nic_firewall_template("a", 0, "allow_all").unwrap();
        assert!(m.nic_firewall("a", 0).unwrap().is_allow_all());
        // Coupure : persistée (VM arrêtée : aucun moteur à prévenir).
        let n = m.nic_set_link("a", 0, false).unwrap();
        assert!(n.link_down);
        assert!(m.vm_nics("a").unwrap()[0].link_down);
        let json = std::fs::read_to_string(m.existing_bundle("a").unwrap().config_path()).unwrap();
        assert!(json.contains("link_down"));
        m.nic_set_link("a", 0, true).unwrap();
        assert!(!m.vm_nics("a").unwrap()[0].link_down);
        assert!(m.nic_set_link("a", 7, false).is_err());
        // VM en mode user : message explicite.
        for r in [
            m.nic_set_link("old", 0, false).unwrap_err().to_string(),
            m.nic_firewall_template("old", 0, "cut")
                .unwrap_err()
                .to_string(),
        ] {
            assert!(r.contains("historique"), "{r}");
        }
        // Statistiques : démon absent.
        assert!(m.network_stats(None, None).is_err());
    }
}
