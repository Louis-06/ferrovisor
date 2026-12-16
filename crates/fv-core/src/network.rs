//! Réseaux virtuels et cartes des VM (étape 15a) : définitions (`networks.json`), baux, cartes.
//! Les opérations sur les cartes d'une VM exigent qu'elle soit arrêtée.

use std::net::Ipv4Addr;
use std::path::PathBuf;

use fv_config::NetAdapter;
use fv_net::def::NetworkStore;
pub use fv_net::def::{NetKind, NetworkDef};
use fv_net::pkt::parse_mac;
use fv_net::proto::Request;
pub use fv_net::proto::{CardInfo, LeaseInfo, NetworkInfo, ShowInfo};

use crate::{CoreError, Manager};

fn e(s: impl Into<String>) -> CoreError {
    CoreError::Network(s.into())
}

/// Une carte d'une VM, avec son adresse si la VM tourne.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NicInfo {
    pub index: u32,
    pub network: String,
    pub mac: String,
    pub ip: Option<Ipv4Addr>,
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

    fn save_store(&self, s: &NetworkStore) -> Result<(), CoreError> {
        s.save(&self.data_home()).map_err(e)?;
        fv_net::client::reload(&self.data_home());
        Ok(())
    }

    /// Le démon `fv-netd` tourne-t-il ?
    pub fn netd_running(&self) -> bool {
        fv_net::client::is_running(&self.data_home())
    }

    pub fn network_list(&self) -> Result<Vec<NetworkInfo>, CoreError> {
        let home = self.data_home();
        match fv_net::client::request::<Vec<NetworkInfo>>(&home, Request::List) {
            Ok(v) => Ok(v),
            Err(_) => Ok(self
                .store()?
                .networks
                .into_iter()
                .map(|def| {
                    let leases = fv_net::daemon::persisted_leases(&home, &def.name).len();
                    NetworkInfo {
                        def,
                        cards: 0,
                        leases,
                    }
                })
                .collect()),
        }
    }

    /// Détail d'un réseau : baux et cartes (démon arrêté : baux persistés, aucune carte).
    pub fn network_show(&self, name: &str) -> Result<ShowInfo, CoreError> {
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
        let a = def.addressing().map_err(e)?;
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
            })
            .collect();
        Ok(ShowInfo {
            gateway: a.gateway(),
            dns: a.dns(),
            def,
            leases,
            cards: vec![],
            running: false,
        })
    }

    pub fn network_create(
        &self,
        name: &str,
        kind: NetKind,
        subnet: Option<&str>,
        dhcp: Option<bool>,
    ) -> Result<NetworkDef, CoreError> {
        let mut s = self.store()?;
        let subnet = match subnet {
            Some(x) => x.to_string(),
            None => (3..250u8)
                .map(|n| format!("10.0.{n}.0/24"))
                .find(|c| s.networks.iter().all(|d| &d.subnet != c))
                .ok_or_else(|| e("plus de sous-réseau libre"))?,
        };
        // Isolé : DHCP optionnel (désactivé par défaut) ; Interne et Partagé : activé.
        let dhcp = dhcp.unwrap_or(kind != NetKind::Isolated);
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
            .map(|(i, a)| NicInfo {
                index: i as u32,
                network: a.network.clone(),
                mac: a.mac.clone(),
                ip: live
                    .iter()
                    .find(|c| c.vm == config.name && c.nic == i as u32)
                    .and_then(|c| c.ip),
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
        let mut config = b.load()?;
        let store = self.store()?;
        f(&mut config.network.adapters, &store)?;
        b.save(&config)?;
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
            out = Some(NicInfo {
                index: ad.len() as u32,
                network: a.network.clone(),
                mac: a.mac.clone(),
                ip: None,
            });
            ad.push(a);
            Ok(())
        })?;
        Ok(out.expect("carte ajoutée"))
    }

    /// Retire la carte `n` (VM arrêtée) ; on ne retire pas la dernière (utiliser `network use`).
    pub fn vm_nic_remove(&self, vm: &str, n: usize) -> Result<(), CoreError> {
        self.edit_nics(vm, |ad, _| {
            if n >= ad.len() {
                return Err(e(format!("la carte {n} n'existe pas")));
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
                .ok_or_else(|| e(format!("la carte {n} n'existe pas")))?;
            a.network = network.to_string();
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
            out = Some(NicInfo {
                index: 0,
                network: a.network.clone(),
                mac: a.mac.clone(),
                ip: None,
            });
            *ad = vec![a];
            Ok(())
        })?;
        Ok(out.expect("carte"))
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
}
