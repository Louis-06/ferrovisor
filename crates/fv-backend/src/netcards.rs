//! Cartes réseau reliées à `fv-netd` (étape 15a) : chemins des sockets de données, connexion au
//! démon au démarrage de la VM, déconnexion à l'arrêt. Communs aux moteurs.

use std::path::{Path, PathBuf};

use fv_config::{VmBundle, VmConfig};
use fv_net::proto::{card_paths, AttachReq, FwdSpec};

use crate::sharing::ShareLaunch;
use crate::BackendError;

/// Une carte prête à être donnée au moteur.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NicLaunch {
    pub index: u32,
    pub network: String,
    pub mac: String,
    /// Socket de données du démon.
    pub daemon_path: PathBuf,
    /// Socket du moteur.
    pub client_path: PathBuf,
    /// Câble débranché au démarrage (coupure réseau persistante).
    pub link_down: bool,
    pub firewall: fv_net::firewall::FirewallConfig,
    pub shaping: fv_net::shaping::ShapeConfig,
    pub egress: fv_net::egress::EgressConfig,
}

/// Dossier de données qui contient ce bundle (`<données>/VMs/<nom>.fvm`).
pub fn data_home(bundle: &VmBundle) -> PathBuf {
    bundle
        .root()
        .parent()
        .and_then(Path::parent)
        .map_or_else(fv_net::default_home, Path::to_path_buf)
}

/// Cartes d'une VM (fonction pure) ; vide pour une VM en mode `user` historique.
pub fn nics(config: &VmConfig, bundle: &VmBundle) -> Vec<NicLaunch> {
    let home = data_home(bundle);
    config
        .network
        .adapters
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let (d, c) = card_paths(&home, &config.id.to_string(), i as u32);
            NicLaunch {
                index: i as u32,
                network: a.network.clone(),
                mac: a.mac.clone(),
                daemon_path: d,
                client_path: c,
                link_down: a.link_down,
                firewall: a.firewall.clone(),
                shaping: a.shaping.clone(),
                egress: a.egress.clone(),
            }
        })
        .collect()
}

/// Mot de passe du proxy de la carte, lu dans le Trousseau (jamais dans la configuration). Absent
/// ou illisible : `None` ; le démon coupe alors la sortie (coupure de sécurité) avec la raison.
fn egress_password(n: &NicLaunch) -> Option<fv_net::egress::Secret> {
    n.egress.user()?;
    fv_net::secret::get(&fv_net::secret::proxy_account(&n.mac))
        .ok()
        .flatten()
        .map(fv_net::egress::Secret)
}

/// Connecte les cartes au démon (lancé au besoin) ; `pidfile` : pid du moteur (le démon libère la
/// carte quand il disparaît). `share` : le `smbd` de la VM, derrière 10.0.2.4 de chaque réseau
/// partagé.
pub fn attach_all(
    bundle: &VmBundle,
    config: &VmConfig,
    pidfile: &Path,
    share: Option<&ShareLaunch>,
) -> Result<(), BackendError> {
    let list = nics(config, bundle);
    if list.is_empty() {
        return Ok(());
    }
    let home = data_home(bundle);
    for n in list {
        let guestfwd = share
            .map(|s| {
                vec![FwdSpec {
                    ip: crate::sharing::SMB_GUEST_ADDR
                        .parse()
                        .expect("adresse Samba"),
                    port: crate::sharing::SMB_PORT,
                    command: s.smbd_command.clone(),
                }]
            })
            .unwrap_or_default();
        let req = AttachReq {
            network: n.network.clone(),
            vm: config.name.clone(),
            nic: n.index,
            mac: n.mac.clone(),
            daemon_path: n.daemon_path.to_string_lossy().into_owned(),
            client_path: n.client_path.to_string_lossy().into_owned(),
            pidfile: Some(pidfile.to_string_lossy().into_owned()),
            guestfwd,
            firewall: n.firewall.clone(),
            link_up: !n.link_down,
            shaping: n.shaping.clone(),
            egress_password: egress_password(&n),
            egress: n.egress.clone(),
        };
        fv_net::client::attach(&home, req)
            .map_err(|e| BackendError::Share(format!("réseau « {} » : {e}", n.network)))?;
    }
    // Tunnels de la VM (étape 15f) : lancés par le démon, qui les arrête avec la dernière carte.
    fv_net::client::tunnels_vm_up(&home, &config.name);
    Ok(())
}

/// Nom de la carte `index` pour le moteur (identifiant du `-netdev` de l'ancien moteur, et de fv-vmm).
pub fn engine_name(index: u32) -> String {
    format!("net{index}")
}

/// Branche ou débranche le câble de la carte `index` d'une VM en marche : commande QMP `set_link`
/// (l'ancien moteur, et fv-vmm qui parle le même protocole). Le démon est prévenu séparément par le cœur.
pub fn set_link_live(bundle: &VmBundle, index: u32, up: bool) -> Result<(), BackendError> {
    let s = std::os::unix::net::UnixStream::connect(bundle.qmp_socket())
        .map_err(|e| BackendError::io("connexion QMP", e))?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .map_err(|e| BackendError::io("délai QMP", e))?;
    crate::qmp::qmp_execute_with(
        s,
        "set_link",
        Some(&serde_json::json!({ "name": engine_name(index), "up": up })),
    )
    .map(|_| ())
}

/// Déconnecte les cartes d'une VM (meilleur effort).
pub fn detach_all(bundle: &VmBundle) {
    let Ok(config) = bundle.load() else { return };
    let home = data_home(bundle);
    for i in 0..config.network.adapters.len() {
        fv_net::client::detach(&home, &config.name, i as u32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fv_config::NetAdapter;

    #[test]
    fn chemins_deterministes_et_courts() {
        let mut c = VmConfig::new("x");
        assert!(
            nics(&c, &VmBundle::at("/h/VMs/x.fvm")).is_empty(),
            "mode user : aucune carte"
        );
        c.network.adapters = vec![NetAdapter::new("partage"), NetAdapter::new("lab")];
        c.network.adapters[1].link_down = true;
        let n = nics(&c, &VmBundle::at("/h/VMs/x.fvm"));
        assert_eq!(n.len(), 2);
        assert_eq!(n[0].daemon_path.parent().unwrap(), Path::new("/h/run"));
        assert_ne!(n[0].daemon_path, n[1].daemon_path);
        assert_eq!(n[1].network, "lab");
        assert!(n[1].link_down && !n[0].link_down);
        assert_eq!(engine_name(1), "net1");
        assert_eq!(n, nics(&c, &VmBundle::at("/h/VMs/x.fvm")));
        assert!(n[0].daemon_path.to_string_lossy().len() < 60);
    }
}
