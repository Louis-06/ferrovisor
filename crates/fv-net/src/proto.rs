//! Protocole de contrôle de `fv-netd` : une requête JSON par ligne, une réponse par ligne, sur
//! `FV_HOME/run/netd.sock`. Versionné (`v`).

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::capture::CaptureSpec;
use crate::def::NetworkDef;
use crate::egress::{EgressConfig, EgressStatus, Secret};
use crate::firewall::{FirewallConfig, FirewallStats};
use crate::portfwd::FwdStatus;
use crate::shaping::{ShapeConfig, ShapeStats};
use crate::uplink::UplinkStatus;

pub const PROTOCOL_VERSION: u32 = 1;

pub fn run_dir(home: &Path) -> PathBuf {
    home.join("run")
}
pub fn control_socket(home: &Path) -> PathBuf {
    run_dir(home).join("netd.sock")
}
pub fn lock_file(home: &Path) -> PathBuf {
    run_dir(home).join("netd.lock")
}
pub fn cards_file(home: &Path) -> PathBuf {
    run_dir(home).join("netd-cards.json")
}
pub fn leases_file(home: &Path) -> PathBuf {
    home.join("leases.json")
}
pub fn log_file(home: &Path) -> PathBuf {
    home.join("logs").join("netd.log")
}

/// Sockets de données d'une carte : (côté démon, côté moteur). Noms courts (limite de 104
/// octets des chemins Unix) : 8 premiers caractères de l'identifiant de VM + numéro de carte.
pub fn card_paths(home: &Path, vm_id: &str, nic: u32) -> (PathBuf, PathBuf) {
    let short: String = vm_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let d = run_dir(home);
    (
        d.join(format!("n{short}-{nic}.d")),
        d.join(format!("n{short}-{nic}.c")),
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FwdSpec {
    pub ip: Ipv4Addr,
    pub port: u16,
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttachReq {
    pub network: String,
    pub vm: String,
    pub nic: u32,
    pub mac: String,
    /// Socket de données créé par le démon.
    pub daemon_path: String,
    /// Socket du moteur (QEMU ou fv-vmm), auquel le démon envoie ses trames.
    pub client_path: String,
    /// Fichier de pid du moteur : la carte est déconnectée quand le processus disparaît.
    #[serde(default)]
    pub pidfile: Option<String>,
    #[serde(default)]
    pub guestfwd: Vec<FwdSpec>,
    /// Pare-feu de la carte (absent : tout autoriser).
    #[serde(default)]
    pub firewall: FirewallConfig,
    /// Câble branché (faux : la carte reste débranchée, ses trames sont abandonnées).
    #[serde(default = "yes")]
    pub link_up: bool,
    /// Qualité du lien de la carte (étape 15d ; absent : aucune dégradation).
    #[serde(default)]
    pub shaping: ShapeConfig,
    /// Sortie imposée (étape 15d ; réseaux Partagés).
    #[serde(default)]
    pub egress: EgressConfig,
    /// Mot de passe du proxy, lu dans le Trousseau par le cœur. Gardé en mémoire par le démon,
    /// jamais écrit dans `netd-cards.json` ni dans un journal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_password: Option<Secret>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // requête de contrôle rare : pas de boîte pour garder le JSON simple
pub enum Request {
    Ping,
    List,
    Show {
        network: String,
    },
    Cards,
    Attach(AttachReq),
    Detach {
        vm: String,
        nic: u32,
    },
    /// Relit `networks.json`.
    Reload,
    /// Remplace le pare-feu d'une carte connectée (à chaud ; compteurs remis à zéro).
    SetFirewall {
        vm: String,
        nic: u32,
        config: FirewallConfig,
    },
    /// Branche ou débranche le câble d'une carte connectée (côté démon ; le moteur est prévenu par
    /// le cœur, voir `fv-backend::netcards::set_link_live`).
    SetLink {
        vm: String,
        nic: u32,
        up: bool,
    },
    /// Remplace la qualité du lien d'une carte connectée, à chaud (étape 15d).
    SetShaping {
        vm: String,
        nic: u32,
        config: ShapeConfig,
    },
    /// Remplace la sortie imposée d'une carte connectée, à chaud ; les flux en cours sont coupés.
    SetEgress {
        vm: String,
        nic: u32,
        config: EgressConfig,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<Secret>,
    },
    /// Statistiques en direct des cartes connectées (filtrables par réseau et par VM).
    Stats {
        #[serde(default)]
        network: Option<String>,
        #[serde(default)]
        vm: Option<String>,
    },
    /// Libère les baux DHCP de ces adresses MAC (VM supprimée, carte retirée ou changée de réseau),
    /// sur tous les réseaux, y compris dans les baux enregistrés sur disque.
    ReleaseLeases {
        macs: Vec<String>,
        /// Un seul réseau (absent : tous).
        #[serde(default)]
        network: Option<String>,
    },
    /// Démarre une capture de trafic (étape 15c).
    CaptureStart(CaptureSpec),
    CaptureList,
    /// Arrête la capture ; son tampon reste lisible jusqu'à `CaptureRemove`.
    CaptureStop {
        id: u32,
    },
    CaptureRemove {
        id: u32,
    },
    /// Paquets numérotés à partir de `after` (inclus), au plus `max` lignes retenues par `filter`
    /// (filtre d'affichage). La réponse donne `next` pour continuer en direct.
    CaptureRead {
        id: u32,
        #[serde(default)]
        after: u64,
        #[serde(default = "default_page")]
        max: u32,
        #[serde(default)]
        filter: String,
    },
    CapturePacket {
        id: u32,
        seq: u64,
    },
    CaptureFollow {
        id: u32,
        seq: u64,
    },
    CaptureExport {
        id: u32,
        path: String,
        #[serde(default)]
        filter: String,
        #[serde(default)]
        overwrite: bool,
    },
    /// La VM vient de démarrer : lance ses tunnels « toujours » (étape 15f). `tokens` : jetons des
    /// tunnels nommés (id, jeton), lus au Trousseau par le cœur ; jamais écrits sur le disque.
    TunnelsVmUp {
        vm: String,
        #[serde(default)]
        tokens: Vec<(String, Secret)>,
    },
    TunnelStart {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<Secret>,
    },
    TunnelStop {
        id: String,
    },
    /// État d'exécution des tunnels lancés.
    TunnelStatuses,
    /// Relit `tunnels.json` : arrête les tunnels supprimés.
    TunnelsSync,
    /// Secrets que le démon n'a pas (il a redémarré : jamais écrits sur disque, jamais relus au
    /// Trousseau par lui) ; un client les renvoie, voir `client::resume_secrets`.
    PendingSecrets,
    Shutdown,
}

fn default_page() -> u32 {
    500
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope<T> {
    pub v: u32,
    #[serde(flatten)]
    pub body: T,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub v: u32,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub data: serde_json::Value,
}

impl Response {
    pub fn ok(data: impl Serialize) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            ok: true,
            error: None,
            data: serde_json::to_value(data).unwrap_or_default(),
        }
    }
    pub fn err(e: impl Into<String>) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            ok: false,
            error: Some(e.into()),
            data: serde_json::Value::Null,
        }
    }
}

/// Carte dont la sortie par proxy attend son mot de passe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingCard {
    pub vm: String,
    pub nic: u32,
    pub mac: String,
    pub config: crate::egress::EgressConfig,
}

/// Réponse à `PendingSecrets`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PendingSecrets {
    pub cards: Vec<PendingCard>,
    /// Tunnels nommés « toujours » qui attendent leur jeton.
    pub tunnels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PingInfo {
    pub version: u32,
    pub pid: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CardInfo {
    pub network: String,
    pub vm: String,
    pub nic: u32,
    pub mac: String,
    pub ip: Option<Ipv4Addr>,
    pub rx_frames: u64,
    pub tx_frames: u64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub dropped: u64,
    /// Trames bloquées par le pare-feu de la carte.
    #[serde(default)]
    pub fw_blocked: u64,
    /// Câble branché.
    #[serde(default = "yes")]
    pub link_up: bool,
}

/// Un point de la courbe de débit (une seconde).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RatePoint {
    /// Bits par seconde, de la VM vers le réseau et du réseau vers la VM.
    pub out_bps: u64,
    pub in_bps: u64,
}

/// Un flux suivi par le NAT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowStat {
    pub tcp: bool,
    pub guest_port: u16,
    pub dst: Ipv4Addr,
    pub dst_port: u16,
    /// Octets de la VM vers la destination, et inverse.
    pub out_bytes: u64,
    pub in_bytes: u64,
    pub age_secs: u64,
}

/// Statistiques d'une carte. Sens : « sortant » = de la VM vers le réseau, « entrant » = vers la VM.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CardStats {
    pub network: String,
    pub vm: String,
    pub nic: u32,
    pub mac: String,
    pub ip: Option<Ipv4Addr>,
    pub link_up: bool,
    pub out_frames: u64,
    pub out_bytes: u64,
    pub in_frames: u64,
    pub in_bytes: u64,
    /// Pertes : file pleine ou moteur injoignable, câble débranché, pare-feu.
    pub drops_queue: u64,
    pub drops_link: u64,
    pub drops_firewall: u64,
    /// Débits instantanés (dernière seconde) en bits par seconde.
    pub out_bps: u64,
    pub in_bps: u64,
    /// Soixante dernières secondes, la plus récente en dernier.
    pub history: Vec<RatePoint>,
    /// Flux NAT actifs (TCP et UDP) et les principaux (octets décroissants, 20 au plus).
    pub connections: u32,
    pub flows: Vec<FlowStat>,
    pub firewall: FirewallStats,
    /// Lien dégradé (absent : aucune dégradation).
    #[serde(default)]
    pub shaping: Option<ShapeStats>,
    /// Sortie imposée et état de la coupure de sécurité (absent : sortie normale).
    #[serde(default)]
    pub egress: Option<EgressStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseInfo {
    pub mac: String,
    pub ip: Ipv4Addr,
    pub hostname: Option<String>,
    pub vm: Option<String>,
    pub expires: u64,
    pub active: bool,
    /// Bail d'une carte qui n'existe plus (VM supprimée, carte retirée ou déplacée). Le démon ne
    /// connaît pas les VM : c'est le cœur qui renseigne ce champ.
    #[serde(default)]
    pub orphan: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetworkInfo {
    pub def: NetworkDef,
    pub cards: usize,
    pub leases: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShowInfo {
    pub def: NetworkDef,
    pub gateway: Ipv4Addr,
    pub dns: Ipv4Addr,
    pub leases: Vec<LeaseInfo>,
    pub cards: Vec<CardInfo>,
    /// Le démon tourne (sinon, baux lus sur disque, aucune carte connectée).
    pub running: bool,
    /// Redirections de ports du réseau et leur état.
    #[serde(default)]
    pub forwards: Vec<FwdStatus>,
    /// Pont et hôte seul (étape 15e) : état de l'interface ouverte par l'assistant privilégié.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uplink: Option<UplinkStatus>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requetes_versionnees_et_stables() {
        let e = Envelope {
            v: PROTOCOL_VERSION,
            body: Request::Show {
                network: "partage".into(),
            },
        };
        let s = serde_json::to_string(&e).unwrap();
        assert_eq!(s, r#"{"v":1,"cmd":"show","network":"partage"}"#);
        let back: Envelope<Request> = serde_json::from_str(&s).unwrap();
        assert_eq!(back.body, e.body);
        let a: Envelope<Request> = serde_json::from_str(
            r#"{"v":1,"cmd":"attach","network":"n","vm":"v","nic":0,"mac":"52:54:00:00:00:01","daemon_path":"/a","client_path":"/b"}"#,
        )
        .unwrap();
        assert!(
            matches!(a.body, Request::Attach(r) if r.guestfwd.is_empty() && r.pidfile.is_none())
        );
        assert!(serde_json::from_str::<Envelope<Request>>(r#"{"v":1,"cmd":"inconnue"}"#).is_err());
    }

    #[test]
    fn chemins_courts() {
        let (d, c) = card_paths(Path::new("/h"), "1234abcd-5678-90ef", 1);
        assert_eq!(d, Path::new("/h/run/n1234abcd-1.d"));
        assert_eq!(c, Path::new("/h/run/n1234abcd-1.c"));
    }
}
