//! Client du démon : requêtes de contrôle, lancement à la demande, attache de cartes.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;

use crate::proto::*;

pub const DAEMON_BINARY: &str = "fv-netd";

/// Envoie une requête et renvoie les données de la réponse.
pub fn request<T: DeserializeOwned>(home: &Path, req: Request) -> Result<T, String> {
    let s = UnixStream::connect(control_socket(home))
        .map_err(|e| format!("fv-netd injoignable : {e}"))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
    let mut line = serde_json::to_vec(&Envelope {
        v: PROTOCOL_VERSION,
        body: req,
    })
    .map_err(|e| e.to_string())?;
    line.push(b'\n');
    (&s).write_all(&line).map_err(|e| e.to_string())?;
    let mut resp = String::new();
    BufReader::new(&s)
        .read_line(&mut resp)
        .map_err(|e| e.to_string())?;
    let r: Response = serde_json::from_str(&resp).map_err(|e| format!("réponse invalide : {e}"))?;
    if !r.ok {
        return Err(r.error.unwrap_or_else(|| "erreur inconnue".into()));
    }
    serde_json::from_value(r.data).map_err(|e| format!("réponse inattendue : {e}"))
}

/// Le démon répond-il ?
pub fn is_running(home: &Path) -> bool {
    request::<PingInfo>(home, Request::Ping).is_ok()
}

fn is_exe(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Binaire `fv-netd` : `FV_NETD`, à côté de l'exécutable courant (app, fvctl) ou un cran au-dessus
/// (binaires de test), sinon `~/.ferrovisor/bin`.
pub fn daemon_binary() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("FV_NETD").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let mut c = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            c.push(dir.join(DAEMON_BINARY));
            if let Some(up) = dir.parent() {
                c.push(up.join(DAEMON_BINARY));
            }
        }
    }
    if let Some(h) = std::env::var_os("HOME") {
        c.push(PathBuf::from(h).join(".ferrovisor/bin").join(DAEMON_BINARY));
    }
    c.into_iter().find(|p| is_exe(p))
}

/// Démarre `fv-netd` s'il ne tourne pas (détaché, journal dans `FV_HOME/logs/netd.log`).
pub fn ensure_daemon(home: &Path) -> Result<(), String> {
    if is_running(home) {
        return Ok(());
    }
    let bin = daemon_binary()
        .ok_or("fv-netd introuvable (FV_NETD, à côté de l'exécutable ou ~/.ferrovisor/bin)")?;
    let _ = std::fs::create_dir_all(home.join("logs"));
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_file(home))
        .map_err(|e| e.to_string())?;
    Command::new(&bin)
        .arg("--home")
        .arg(home)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone().map_err(|e| e.to_string())?))
        .stderr(Stdio::from(log))
        .process_group(0)
        .spawn()
        .map_err(|e| format!("{} : {e}", bin.display()))?;
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(8) {
        if is_running(home) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    Err(format!(
        "fv-netd n'a pas démarré (voir {})",
        log_file(home).display()
    ))
}

/// Connecte une carte (lance le démon au besoin) ; renvoie le chemin du socket de données.
pub fn attach(home: &Path, req: AttachReq) -> Result<String, String> {
    ensure_daemon(home)?;
    #[derive(serde::Deserialize)]
    struct R {
        socket: String,
    }
    Ok(request::<R>(home, Request::Attach(req))?.socket)
}

/// Déconnecte une carte (sans erreur si le démon n'est pas lancé).
pub fn detach(home: &Path, vm: &str, nic: u32) {
    if is_running(home) {
        let _ = request::<serde_json::Value>(home, Request::Detach { vm: vm.into(), nic });
    }
}

/// Demande au démon de relire `networks.json` (sans erreur s'il est arrêté).
pub fn reload(home: &Path) {
    if is_running(home) {
        let _ = request::<serde_json::Value>(home, Request::Reload);
    }
}

/// Libère les baux DHCP de ces cartes (VM supprimée, carte retirée ou déplacée) : par le démon
/// s'il tourne, sinon directement dans le fichier des baux. Renvoie le nombre de baux retirés.
pub fn release_leases(home: &Path, macs: &[String], network: Option<&str>) -> usize {
    if macs.is_empty() {
        return 0;
    }
    if is_running(home) {
        #[derive(serde::Deserialize)]
        struct R {
            released: usize,
        }
        if let Ok(r) = request::<R>(
            home,
            Request::ReleaseLeases {
                macs: macs.to_vec(),
                network: network.map(String::from),
            },
        ) {
            return r.released;
        }
    }
    let parsed: Vec<crate::pkt::Mac> = macs
        .iter()
        .filter_map(|m| crate::pkt::parse_mac(m))
        .collect();
    crate::daemon::remove_persisted_leases(home, &parsed, network)
}

/// La VM `vm` vient de démarrer (ses cartes sont connectées) : le démon lance ses tunnels
/// « toujours ». Les jetons des tunnels nommés viennent du Trousseau. Sans tunnel défini pour
/// cette VM, rien n'est envoyé. Meilleur effort : un échec n'empêche pas la VM de démarrer.
pub fn tunnels_vm_up(home: &Path, vm: &str) {
    let Ok(store) = crate::tunnel::TunnelStore::load(home) else {
        return;
    };
    let defs: Vec<_> = store.of_vm(vm).collect();
    if defs.is_empty() {
        return;
    }
    let tokens: Vec<(String, crate::egress::Secret)> = defs
        .iter()
        .filter(|d| matches!(d.kind, crate::tunnel::TunnelKind::CloudflareNamed { .. }))
        .filter_map(|d| {
            crate::secret::get_timeout(&crate::tunnel::token_account(&d.id), Duration::from_secs(4))
                .ok()
                .flatten()
                .map(|t| (d.id.clone(), crate::egress::Secret(t)))
        })
        .collect();
    let _ = request::<serde_json::Value>(
        home,
        Request::TunnelsVmUp {
            vm: vm.into(),
            tokens,
        },
    );
}
