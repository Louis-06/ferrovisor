//! Cartes réseau reliées à `fv-netd` (étape 15a) : chemins des sockets de données, connexion au
//! démon au démarrage de la VM, déconnexion à l'arrêt. Communs aux moteurs QEMU et natif.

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
            }
        })
        .collect()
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
        };
        fv_net::client::attach(&home, req)
            .map_err(|e| BackendError::Share(format!("réseau « {} » : {e}", n.network)))?;
    }
    Ok(())
}

/// Numéro de descripteur sous lequel QEMU reçoit le socket de la carte `index` (hérité).
pub const QEMU_FD_BASE: i32 = 200;

/// Crée, côté moteur QEMU, le socket datagramme de chaque carte : lié à `client_path`, tampons de
/// 4 Mio (le tampon de réception par défaut de macOS, 4 Kio, ferait perdre ou retarder presque
/// toutes les trames du démon vers QEMU) et connecté au socket du démon. QEMU l'hérite via
/// `local.type=fd` ; à appeler après `attach_all` (le socket du démon doit exister).
pub fn open_engine_sockets(
    bundle: &VmBundle,
    config: &VmConfig,
) -> Result<Vec<(i32, std::os::unix::net::UnixDatagram)>, BackendError> {
    let mut out = Vec::new();
    for n in nics(config, bundle) {
        let _ = std::fs::remove_file(&n.client_path);
        let s = std::os::unix::net::UnixDatagram::bind(&n.client_path)
            .map_err(|e| BackendError::Share(format!("socket de la carte {} : {e}", n.index)))?;
        {
            use std::os::fd::AsRawFd;
            for opt in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
                let v: libc::c_int = 4 << 20;
                // SAFETY: descripteur valide, option entière.
                unsafe {
                    libc::setsockopt(
                        s.as_raw_fd(),
                        libc::SOL_SOCKET,
                        opt,
                        &v as *const _ as *const libc::c_void,
                        std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                    );
                }
            }
        }
        s.connect(&n.daemon_path)
            .map_err(|e| BackendError::Share(format!("connexion de la carte {} : {e}", n.index)))?;
        out.push((QEMU_FD_BASE + n.index as i32, s));
    }
    Ok(out)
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
        let n = nics(&c, &VmBundle::at("/h/VMs/x.fvm"));
        assert_eq!(n.len(), 2);
        assert_eq!(n[0].daemon_path.parent().unwrap(), Path::new("/h/run"));
        assert_ne!(n[0].daemon_path, n[1].daemon_path);
        assert_eq!(n[1].network, "lab");
        assert_eq!(n, nics(&c, &VmBundle::at("/h/VMs/x.fvm")));
        assert!(n[0].daemon_path.to_string_lossy().len() < 60);
    }
}
