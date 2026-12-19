//! Configuration réseau de toutes les cartes virtio-net (étape 18a).
//!
//! Une VM peut recevoir une deuxième carte (`fvctl vm-nic … add`) après son installation. Selon la
//! distribution, rien ne configure alors la carte : sous Kali ou Debian installés depuis l'ISO,
//! `ifupdown` ne connaît que la première (`/etc/network/interfaces`) et la seconde reste DOWN ;
//! `cloud-init` n'écrit sa configuration qu'au premier démarrage. L'agent vérifie donc, peu après
//! le démarrage, que chaque carte virtio-net avec un câble branché a une adresse IPv4, et sinon la
//! met en DHCP avec **le gestionnaire réseau de la distribution** :
//!
//! 1. NetworkManager actif et gérant la carte : un profil Ethernet DHCP (`nmcli`) ;
//! 2. sinon `systemd-networkd` actif : un fichier `.network` pour cette carte, par nom et pilote
//!    (jamais par adresse MAC : un clone reçoit une MAC neuve). Un fichier valable pour toute carte
//!    virtio-net aurait aussi capté les cartes que NetworkManager ou netplan configurent (deux
//!    clients DHCP sur la même carte : observé pendant l'essai) ;
//! 3. sinon `ifupdown` (`ifup`) : un fragment dans `/etc/network/interfaces.d/` ;
//! 4. sinon un client DHCP direct (`dhclient`, `dhcpcd`, `udhcpc`).
//!
//! Ne touche jamais une carte qui a déjà une adresse (la configuration de l'installateur reste la
//! référence), ni une carte dont le câble est débranché (`fvctl network cut`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::log::log;

/// Attente après le démarrage de l'agent : le gestionnaire réseau de la distribution a eu le temps
/// de configurer ce qu'il connaît (DHCP compris).
const FIRST_CHECK: Duration = Duration::from_secs(25);
/// Seconde vérification : une carte configurée juste après la première passe a pu être ratée.
const SECOND_CHECK: Duration = Duration::from_secs(45);

const NETWORKD_DIR: &str = "/etc/systemd/network";
const IFUPDOWN_DIR: &str = "/etc/network/interfaces.d";

/// Ce que l'invité sait faire (observé par [`probe`], injecté dans [`choose`] pour les tests).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
    pub nm_active: bool,
    /// NetworkManager gère cette carte (état différent de `unmanaged` / `unavailable`).
    pub nm_manages_nic: bool,
    pub networkd_active: bool,
    pub has_ifup: bool,
    /// Premier client DHCP direct trouvé (`dhclient`, `dhcpcd`, `udhcpc`).
    pub dhcp_client: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    NetworkManager,
    Networkd,
    Ifupdown,
    DhcpClient(String),
    /// Aucun moyen connu : message au journal.
    None,
}

/// Choix du gestionnaire (fonction pure).
pub fn choose(env: &Env) -> Method {
    if env.nm_active && env.nm_manages_nic {
        Method::NetworkManager
    } else if env.networkd_active {
        Method::Networkd
    } else if env.has_ifup {
        Method::Ifupdown
    } else if let Some(c) = &env.dhcp_client {
        Method::DhcpClient(c.clone())
    } else {
        Method::None
    }
}

/// Contenu du fichier `.network` de `systemd-networkd` pour la carte `nic` (nom et pilote). Le
/// préfixe `90-` le range après les fichiers de l'installateur ou de netplan (`10-`, `70-`…), qui
/// l'emportent pour les cartes qu'ils nomment.
pub fn networkd_unit(nic: &str) -> String {
    format!(
        "# Écrit par l'agent Ferrovisor (étape 18a) : DHCP sur une carte virtio-net que personne\n\
         # d'autre ne configurait (carte ajoutée après l'installation).\n\
         [Match]\nName={nic}\nDriver=virtio_net\n\n\
         [Network]\nDHCP=yes\n\n\
         [DHCPv4]\nClientIdentifier=mac\n"
    )
}

/// Fragment `ifupdown` d'une carte.
pub fn ifupdown_stanza(nic: &str) -> String {
    format!(
        "# Écrit par l'agent Ferrovisor (étape 18a)\nallow-hotplug {nic}\niface {nic} inet dhcp\n"
    )
}

/// Une carte virtio-net à examiner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nic {
    pub name: String,
}

/// Liste des cartes virtio-net dans `sys_net` (`/sys/class/net`) : le pilote est le lien
/// `device/driver`.
pub fn virtio_nics(sys_net: &Path) -> Vec<Nic> {
    let mut v: Vec<Nic> = fs::read_dir(sys_net)
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter(|e| {
                    fs::read_link(e.path().join("device/driver"))
                        .ok()
                        .and_then(|l| l.file_name().map(|n| n == "virtio_net"))
                        .unwrap_or(false)
                })
                .map(|e| e.file_name().to_string_lossy().into_owned())
                // Le nom finit dans des fichiers de configuration (networkd, ifupdown) :
                // seulement des noms d'interface ordinaires.
                .filter(|n| {
                    !n.is_empty()
                        && n.len() <= 15
                        && n.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                })
                .map(|name| Nic { name })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

/// Premier exécutable `name` dans les dossiers habituels.
fn find_bin(name: &str) -> Option<PathBuf> {
    ["/usr/sbin", "/sbin", "/usr/bin", "/bin"]
        .iter()
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
}

/// Exécute `name args…` (sortie ignorée sauf code) ; `true` si le code est 0.
fn run(name: &str, args: &[&str]) -> bool {
    let Some(bin) = find_bin(name) else {
        return false;
    };
    Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Sortie standard de `name args…` (vide si échec).
fn output(name: &str, args: &[&str]) -> String {
    let Some(bin) = find_bin(name) else {
        return String::new();
    };
    Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn unit_active(unit: &str) -> bool {
    run("systemctl", &["is-active", "--quiet", unit])
}

/// La carte a-t-elle une adresse IPv4 globale ?
fn has_ipv4(nic: &str) -> bool {
    !output(
        "ip",
        &["-4", "-o", "addr", "show", "dev", nic, "scope", "global"],
    )
    .trim()
    .is_empty()
}

/// Câble branché ? La lecture de `carrier` échoue tant que la carte est DOWN : on la monte d'abord.
fn has_carrier(nic: &str) -> bool {
    let _ = run("ip", &["link", "set", nic, "up"]);
    for _ in 0..10 {
        if let Ok(c) = fs::read_to_string(format!("/sys/class/net/{nic}/carrier")) {
            return c.trim() == "1";
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    false
}

/// NetworkManager gère-t-il cette carte ? (`nmcli -t -f DEVICE,STATE device`.)
fn nm_manages(nic: &str) -> bool {
    parse_nm_state(
        &output("nmcli", &["-t", "-f", "DEVICE,STATE", "device"]),
        nic,
    )
}

/// Fonction pure : la ligne `nic:état` existe et n'est ni `unmanaged` ni `unavailable`.
pub fn parse_nm_state(nmcli_out: &str, nic: &str) -> bool {
    nmcli_out.lines().any(|l| {
        let mut p = l.splitn(2, ':');
        p.next() == Some(nic)
            && p.next()
                .is_some_and(|s| !s.starts_with("unmanaged") && !s.starts_with("unavailable"))
    })
}

fn probe(nic: &str) -> Env {
    Env {
        nm_active: unit_active("NetworkManager"),
        nm_manages_nic: nm_manages(nic),
        networkd_active: unit_active("systemd-networkd"),
        has_ifup: find_bin("ifup").is_some(),
        dhcp_client: ["dhclient", "dhcpcd", "udhcpc"]
            .iter()
            .find(|c| find_bin(c).is_some())
            .map(|c| (*c).to_string()),
    }
}

/// Applique `method` à `nic` ; `Ok(description)` ou `Err(raison)`.
fn apply(method: &Method, nic: &str) -> Result<String, String> {
    match method {
        Method::NetworkManager => {
            let con = format!("fv-{nic}");
            // Profil neuf (ou existant : `add` échoue, `up` le réutilise).
            let _ = run(
                "nmcli",
                &[
                    "connection",
                    "add",
                    "type",
                    "ethernet",
                    "ifname",
                    nic,
                    "con-name",
                    &con,
                    "ipv4.method",
                    "auto",
                    "ipv6.method",
                    "auto",
                    "autoconnect",
                    "yes",
                ],
            );
            if run("nmcli", &["connection", "up", &con])
                || run("nmcli", &["device", "connect", nic])
            {
                Ok("NetworkManager (profil DHCP)".into())
            } else {
                Err("nmcli connection up refusé".into())
            }
        }
        Method::Networkd => {
            let wanted = networkd_unit(nic);
            let file = format!("{NETWORKD_DIR}/90-ferrovisor-{nic}.network");
            if fs::read_to_string(&file).ok().as_deref() != Some(wanted.as_str()) {
                fs::create_dir_all(NETWORKD_DIR).map_err(|e| e.to_string())?;
                fs::write(&file, &wanted).map_err(|e| format!("{file} : {e}"))?;
            }
            let _ = run("networkctl", &["reload"]);
            let _ = run("networkctl", &["reconfigure", nic]);
            Ok("systemd-networkd (fichier DHCP virtio-net)".into())
        }
        Method::Ifupdown => {
            fs::create_dir_all(IFUPDOWN_DIR).map_err(|e| e.to_string())?;
            let frag = format!("{IFUPDOWN_DIR}/ferrovisor-{nic}");
            fs::write(&frag, ifupdown_stanza(nic)).map_err(|e| format!("{frag} : {e}"))?;
            ensure_interfaces_sources_dir();
            if run("ifup", &[nic]) {
                Ok("ifupdown (fragment interfaces.d)".into())
            } else {
                Err("ifup refusé".into())
            }
        }
        Method::DhcpClient(c) => {
            let ok = match c.as_str() {
                "dhclient" => run("dhclient", &["-1", nic]),
                "dhcpcd" => run("dhcpcd", &["-b", nic]),
                _ => run("udhcpc", &["-i", nic, "-b", "-q"]),
            };
            if ok {
                Ok(format!("{c} (hors gestionnaire : non persistant)"))
            } else {
                Err(format!("{c} sans bail"))
            }
        }
        Method::None => Err("aucun gestionnaire réseau ni client DHCP connu".into()),
    }
}

/// `/etc/network/interfaces` doit inclure `interfaces.d` (Debian et Kali le font déjà).
fn ensure_interfaces_sources_dir() {
    let path = "/etc/network/interfaces";
    let cur = fs::read_to_string(path).unwrap_or_default();
    if !interfaces_includes_dir(&cur) {
        let mut t = cur;
        if !t.is_empty() && !t.ends_with('\n') {
            t.push('\n');
        }
        t.push_str("source /etc/network/interfaces.d/*\n");
        let _ = fs::write(path, t);
    }
}

/// Fonction pure : le fichier `interfaces` inclut-il `interfaces.d` ?
pub fn interfaces_includes_dir(content: &str) -> bool {
    content.lines().any(|l| {
        let l = l.trim();
        !l.starts_with('#')
            && (l.starts_with("source ") || l.starts_with("source-directory "))
            && l.contains("interfaces.d")
    })
}

/// Une passe : configure les cartes virtio-net sans adresse. Renvoie le nombre de cartes traitées.
pub fn configure_missing() -> usize {
    let mut done = 0;
    for nic in virtio_nics(Path::new("/sys/class/net")) {
        if has_ipv4(&nic.name) {
            continue;
        }
        if !has_carrier(&nic.name) {
            log(
                "INFO",
                &format!("réseau : {} sans câble, laissée telle quelle", nic.name),
            );
            continue;
        }
        let method = choose(&probe(&nic.name));
        match apply(&method, &nic.name) {
            Ok(how) => {
                done += 1;
                log(
                    "INFO",
                    &format!("réseau : {} mise en DHCP : {how}", nic.name),
                );
            }
            Err(why) => log(
                "WARN",
                &format!(
                    "réseau : {} sans adresse, configuration impossible : {why}",
                    nic.name
                ),
            ),
        }
    }
    done
}

/// Lance la surveillance (deux passes après le démarrage de l'agent).
pub fn start() {
    let _ = std::thread::Builder::new()
        .name("fv-netcfg".into())
        .spawn(|| {
            std::thread::sleep(FIRST_CHECK);
            configure_missing();
            std::thread::sleep(SECOND_CHECK);
            configure_missing();
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choix_du_gestionnaire() {
        let base = Env::default();
        assert_eq!(choose(&base), Method::None);
        // NetworkManager seulement s'il gère la carte.
        let nm = Env {
            nm_active: true,
            nm_manages_nic: true,
            networkd_active: true,
            has_ifup: true,
            ..base.clone()
        };
        assert_eq!(choose(&nm), Method::NetworkManager);
        let nm_ignore = Env {
            nm_manages_nic: false,
            ..nm.clone()
        };
        assert_eq!(choose(&nm_ignore), Method::Networkd);
        let ifup = Env {
            has_ifup: true,
            dhcp_client: Some("dhclient".into()),
            ..base.clone()
        };
        assert_eq!(choose(&ifup), Method::Ifupdown);
        let brut = Env {
            dhcp_client: Some("udhcpc".into()),
            ..base
        };
        assert_eq!(choose(&brut), Method::DhcpClient("udhcpc".into()));
    }

    #[test]
    fn etat_networkmanager() {
        let out = "eth0:connected\neth1:unmanaged\nlo:connected (externally)\nwlan0:unavailable\n";
        assert!(parse_nm_state(out, "eth0"));
        assert!(!parse_nm_state(out, "eth1"));
        assert!(!parse_nm_state(out, "wlan0"));
        assert!(!parse_nm_state(out, "eth2"));
        assert!(parse_nm_state("enp0s6:disconnected\n", "enp0s6"));
    }

    #[test]
    fn textes_generes() {
        let u = networkd_unit("eth1");
        // Par nom et pilote, jamais par adresse MAC (un clone en reçoit une neuve).
        assert!(
            u.contains("Name=eth1") && u.contains("Driver=virtio_net") && u.contains("DHCP=yes")
        );
        assert!(!u.contains("MACAddress"));
        let s = ifupdown_stanza("eth1");
        assert!(s.contains("allow-hotplug eth1") && s.contains("iface eth1 inet dhcp"));
    }

    #[test]
    fn interfaces_inclut_le_dossier() {
        assert!(interfaces_includes_dir(
            "auto lo\niface lo inet loopback\nsource /etc/network/interfaces.d/*\n"
        ));
        assert!(interfaces_includes_dir(
            "source-directory /etc/network/interfaces.d\n"
        ));
        assert!(!interfaces_includes_dir(
            "auto lo\n# source /etc/network/interfaces.d/*\n"
        ));
        assert!(!interfaces_includes_dir(""));
    }

    #[test]
    fn cartes_virtio_dans_sys() {
        let d = tempfile::tempdir().unwrap();
        let mk = |nic: &str, driver: &str| {
            let p = d.path().join(nic).join("device");
            fs::create_dir_all(&p).unwrap();
            let drv = d.path().join("drivers").join(driver);
            fs::create_dir_all(&drv).unwrap();
            std::os::unix::fs::symlink(&drv, p.join("driver")).unwrap();
        };
        mk("eth1", "virtio_net");
        mk("eth0", "virtio_net");
        mk("wlan0", "iwlwifi");
        fs::create_dir_all(d.path().join("lo")).unwrap();
        let v = virtio_nics(d.path());
        assert_eq!(
            v.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(),
            ["eth0", "eth1"]
        );
    }
}
