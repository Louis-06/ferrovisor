//! Protocole de commande entre `fv-netd` (utilisateur) et l'assistant réseau `fv-net-helper`
//! (démon root, étape 15e), politique de refus des interfaces, et client. Voir
//! `docs/phase-15e.md`.
//!
//! Le protocole est volontairement minimal : une requête JSON par connexion, sur une ligne de
//! 4 096 octets au plus, avec zéro ou un descripteur joint (`SCM_RIGHTS`). Aucun chemin, aucune
//! commande, aucun nom de fichier ne vient du client. La seule fonction privilégiée : ouvrir une
//! interface vmnet (pont sur une interface physique, ou hôte seul) ou, en repli, une interface
//! BPF, et relayer ses trames sur un socket `SOCK_DGRAM` fourni par le client.

pub mod client;
pub mod policy;

pub use fv_helper_common::{codeid, wire};
use serde::{Deserialize, Serialize};

/// Version du protocole de commande (changée si les messages changent de façon incompatible).
pub const PROTOCOL_VERSION: u32 = 2;
/// Version de l'assistant attendue par cette version de Ferrovisor. L'assistant installé doit
/// avoir la même : sinon `fvctl net-helper status` et l'app demandent la mise à jour.
pub const HELPER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Étiquette launchd (et nom du binaire installé).
pub const LABEL: &str = "io.github.ferrovisor.net-helper";
pub const PLIST_PATH: &str = "/Library/LaunchDaemons/io.github.ferrovisor.net-helper.plist";
pub const BINARY_PATH: &str = "/Library/PrivilegedHelperTools/io.github.ferrovisor.net-helper";
/// Dossier du socket : créé par le démon, propriété de root, jamais modifiable par l'utilisateur
/// (il ne peut donc pas y substituer un faux démon).
pub const SOCKET_DIR: &str = "/var/run/ferrovisor-net";
pub const SOCKET_NAME: &str = "net-helper.sock";
pub const LOG_PATH: &str = "/Library/Logs/Ferrovisor/net-helper.log";

/// Taille maximale d'une requête ou d'une réponse (ligne JSON comprise).
pub const MAX_LINE: usize = wire::MAX_LINE;
/// Nombre maximal d'interfaces ouvertes simultanément.
pub const MAX_LINKS: usize = 4;
/// Longueur maximale de l'étiquette (nom de réseau : journal seulement).
pub const MAX_LABEL: usize = 64;
/// Taille maximale d'un message d'erreur renvoyé au client.
pub const MAX_ERROR_BYTES: usize = 900;
/// Taille maximale d'une trame relayée (Ethernet + marge pour les VLAN et les trames « jumbo »
/// refusées plus loin par le MTU de l'interface).
pub const MAX_FRAME: usize = 65_536;

/// Chemin du socket de l'assistant.
pub fn socket_path() -> std::path::PathBuf {
    std::path::Path::new(SOCKET_DIR).join(SOCKET_NAME)
}

/// Moyen utilisé pour relayer les trames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    /// vmnet.framework (voie normale).
    Vmnet,
    /// BPF sur l'interface (repli, Ethernet filaire seulement).
    Bpf,
}

impl Backend {
    pub fn label(self) -> &'static str {
        match self {
            Backend::Vmnet => "vmnet",
            Backend::Bpf => "BPF",
        }
    }
}

/// Requête (une par connexion).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// Version de l'assistant et du protocole.
    Hello {},
    /// Interfaces vues par l'assistant, avec son verdict (lecture seule).
    Interfaces {},
    /// Interfaces ouvertes en ce moment.
    Links {},
    /// Ouvre un pont sur une interface physique et relaie ses trames sur le descripteur joint
    /// (un socket Unix `SOCK_DGRAM`, dont le client garde l'autre bout).
    OpenBridge {
        /// Nom BSD (`en7`) : doit être une interface Ethernet ou Wi-Fi physique.
        interface: String,
        /// Si vmnet échoue, essayer BPF (Ethernet filaire seulement).
        #[serde(default)]
        bpf_fallback: bool,
        /// Nom du réseau : étiquette de journal uniquement (`[A-Za-z0-9._-]`).
        label: String,
    },
    /// Ouvre une interface « hôte seul » (le Mac y a une adresse, DHCP de vmnet) et relaie ses
    /// trames sur le descripteur joint.
    OpenHostOnly {
        /// `a.b.c.0/24` privé, sans recouvrement avec un réseau du Mac ; absent : choix de vmnet.
        #[serde(default)]
        subnet: Option<String>,
        label: String,
    },
    /// Referme une interface (le relais s'arrête). Inutile si le client ferme son bout : le
    /// relais le voit et s'arrête seul.
    Close { id: String },
}

/// Interface physique vue par l'assistant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperIface {
    pub name: String,
    /// `ethernet` ou `wifi`.
    pub kind: String,
    /// `None` : utilisable ; sinon la raison du refus.
    pub refused: Option<String>,
}

/// Interface ouverte.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkInfo {
    pub id: String,
    pub label: String,
    pub backend: Backend,
    /// Pont : interface physique ; hôte seul : absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// MAC de l'interface vmnet ou de l'interface physique (BPF).
    pub mac: String,
    pub mtu: u32,
    pub max_packet: u32,
    /// Hôte seul : première et dernière adresse et masque donnés par vmnet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subnet_mask: Option<String>,
    /// Trames relayées (mis à jour par `Links`).
    #[serde(default)]
    pub to_guest_frames: u64,
    #[serde(default)]
    pub from_guest_frames: u64,
    #[serde(default)]
    pub dropped_frames: u64,
}

/// Réponse du client au défi de l'assistant (voir [`Response::challenge`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub answer: String,
}

/// Réponse.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proto: Option<u32>,
    /// Le bac à sable est actif dans le démon (`Hello`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandboxed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interfaces: Option<Vec<HelperIface>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<Vec<LinkInfo>>,
    /// Empreinte du seul programme qui peut ouvrir une interface (`Hello`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// Défi à renvoyer avant la vraie réponse : prouve que le programme contrôlé est encore celui qui parle (sinon, un
    /// autre programme pourrait envoyer sa demande puis se remplacer par `fv-netd`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenge: Option<String>,
    /// Interface qui vient d'être ouverte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkInfo>,
}

impl Response {
    pub fn ok() -> Self {
        Self {
            ok: true,
            ..Self::default()
        }
    }
    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(msg.into()),
            ..Self::default()
        }
    }
}

/// Tronque `s` à `max` octets (sur une frontière de caractère), en ajoutant `...` si coupé.
pub fn truncate_utf8(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max.saturating_sub(3);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requetes_strictes() {
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"op":"hello"}"#).unwrap(),
            Request::Hello {}
        );
        let r: Request = serde_json::from_str(
            r#"{"op":"open_bridge","interface":"en7","label":"lab","bpf_fallback":true}"#,
        )
        .unwrap();
        assert!(matches!(
            r,
            Request::OpenBridge {
                bpf_fallback: true,
                ..
            }
        ));
        let r: Request = serde_json::from_str(r#"{"op":"open_host_only","label":"lab"}"#).unwrap();
        assert!(matches!(r, Request::OpenHostOnly { subnet: None, .. }));
        // champ inconnu, opération inconnue, type faux : refusés
        for bad in [
            r#"{"op":"hello","x":1}"#,
            r#"{"op":"exec","cmd":"id"}"#,
            r#"{"op":"open_bridge","interface":"en7","label":"a","path":"/x"}"#,
            r#"{"op":"open_bridge","interface":7,"label":"a"}"#,
            r#"{"op":"open_bridge","label":"a"}"#,
            r#"{"op":"close"}"#,
            r#"{"op":"open_host_only","label":"a","subnet":5}"#,
        ] {
            assert!(serde_json::from_str::<Request>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reponses_bornees() {
        let r = Response {
            ok: true,
            links: Some(
                (0..MAX_LINKS)
                    .map(|i| LinkInfo {
                        id: format!("l{i}"),
                        label: "x".repeat(MAX_LABEL),
                        backend: Backend::Vmnet,
                        interface: Some("en999".into()),
                        mac: "aa:bb:cc:dd:ee:ff".into(),
                        mtu: 1500,
                        max_packet: 1518,
                        start_address: Some("192.168.100.1".into()),
                        end_address: Some("192.168.100.254".into()),
                        subnet_mask: Some("255.255.255.0".into()),
                        to_guest_frames: u64::MAX,
                        from_guest_frames: u64::MAX,
                        dropped_frames: u64::MAX,
                    })
                    .collect(),
            ),
            ..Response::default()
        };
        assert!(serde_json::to_string(&r).unwrap().len() < MAX_LINE);
        assert!(truncate_utf8(&"é".repeat(600), MAX_ERROR_BYTES).len() <= MAX_ERROR_BYTES);
    }
}
