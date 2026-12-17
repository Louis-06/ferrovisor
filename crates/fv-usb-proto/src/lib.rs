//! Protocole de commande entre Ferrovisor (utilisateur) et l'assistant USB `fv-usb-helper`
//! (démon root, phase 9b), politique de refus des appareils, et client. Voir `docs/phase-9b.md`.
//!
//! Le protocole est volontairement minimal : une requête JSON par connexion, sur une ligne de
//! 4 096 octets au plus, avec zéro ou un descripteur de fichier joint (`SCM_RIGHTS`). Aucun chemin,
//! aucune commande, aucun nom de fichier ne vient du client.

pub mod client;
pub mod policy;
/// Transport commun (ligne JSON + descripteur), partagé avec l'assistant réseau.
pub use fv_helper_common::wire;

use serde::{Deserialize, Serialize};

/// Version du protocole de commande (changée si les messages changent de façon incompatible).
pub const PROTOCOL_VERSION: u32 = 2;
/// Version de l'assistant attendue par cette version de Ferrovisor. L'assistant installé doit
/// avoir la même : sinon `fvctl doctor` et l'app demandent la mise à jour (`install-usb-helper.sh`).
pub const HELPER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Étiquette launchd (et préfixe des noms installés).
pub const LABEL: &str = "io.github.ferrovisor.usb-helper";
pub const PLIST_PATH: &str = "/Library/LaunchDaemons/io.github.ferrovisor.usb-helper.plist";
pub const BINARY_PATH: &str = "/Library/PrivilegedHelperTools/io.github.ferrovisor.usb-helper";
/// Dossier du socket : créé par le démon, propriété de root, jamais modifiable par l'utilisateur
/// (il ne peut donc pas y substituer un faux démon).
pub const SOCKET_DIR: &str = "/var/run/ferrovisor-usb";
pub const SOCKET_NAME: &str = "usb-helper.sock";
pub const LOG_PATH: &str = "/Library/Logs/Ferrovisor/usb-helper.log";

/// Taille maximale d'une requête ou d'une réponse (ligne JSON comprise).
pub const MAX_LINE: usize = fv_helper_common::wire::MAX_LINE;
/// Nombre maximal de sessions de capture simultanées.
pub const MAX_SESSIONS: usize = 8;
/// Taille maximale cumulée des lignes d'un rapport de diagnostic dans une réponse (le détail
/// complet reste dans le journal de l'assistant).
pub const MAX_REPORT_BYTES: usize = 3000;
/// Taille maximale d'un message d'erreur de capture renvoyé au client.
pub const MAX_ERROR_BYTES: usize = 900;
/// Longueur maximale du nom de VM (étiquette de journal seulement).
pub const MAX_VM_NAME: usize = 64;
/// Profondeur maximale de concentrateurs (la spécification USB en autorise 5 niveaux + racine).
pub const MAX_PORT_DEPTH: usize = 7;

/// Chemin du socket de l'assistant.
pub fn socket_path() -> std::path::PathBuf {
    std::path::Path::new(SOCKET_DIR).join(SOCKET_NAME)
}

/// Requête (une par connexion).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// Version de l'assistant et du protocole.
    Hello {},
    /// Appareils vus par l'assistant, avec son verdict.
    List {},
    /// Capture un appareil et le sert en usbredir sur le descripteur joint (une extrémité d'une
    /// `socketpair` dont le client garde l'autre, destinée à QEMU).
    Capture {
        vid: u16,
        pid: u16,
        /// Numéro de bus (octet de poids fort du `locationID` d'IOKit).
        bus: u8,
        /// Ports successifs depuis le bus (`[2, 2]` pour `3-2.2`), de 1 à 15 chacun.
        ports: Vec<u8>,
        /// Nom de la VM : étiquette de journal uniquement (`[A-Za-z0-9._-]`).
        vm: String,
    },
    /// Relâche une capture (l'appareil revient à macOS). Inutile si QEMU meurt : l'assistant le
    /// voit et relâche seul.
    Release { id: String },
    /// Captures en cours.
    Sessions {},
    /// Diagnostic d'un appareil (réservé à l'utilisateur autorisé, mêmes refus que `Capture`) :
    /// l'assistant essaie les étapes de capture dans l'ordre (ouverture, état du pilote,
    /// détachement, réservation des interfaces, restitution à macOS) et rapporte chaque code.
    /// Aucun transfert de données, aucune écriture sur le support.
    Diagnose {
        vid: u16,
        pid: u16,
        bus: u8,
        ports: Vec<u8>,
    },
}

/// Appareil vu par l'assistant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperDevice {
    pub vid: u16,
    pub pid: u16,
    pub bus: u8,
    pub ports: Vec<u8>,
    /// `None` : capturable ; sinon la raison du refus.
    pub refused: Option<String>,
}

/// Capture en cours.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperSession {
    pub id: String,
    pub vid: u16,
    pub pid: u16,
    pub bus: u8,
    pub ports: Vec<u8>,
    pub vm: String,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devices: Option<Vec<HelperDevice>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<HelperSession>>,
    /// Lignes du rapport de diagnostic (bornées : voir [`MAX_REPORT_BYTES`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<Vec<String>>,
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

/// Borne un rapport à [`MAX_REPORT_BYTES`] : les premières lignes sont gardées, la coupure est
/// signalée par une dernière ligne.
pub fn bound_report(lines: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut total = 0usize;
    for (i, l) in lines.iter().enumerate() {
        let l = truncate_utf8(l, 220);
        // +6 : guillemets, virgule et échappements éventuels du JSON
        if total + l.len() + 6 > MAX_REPORT_BYTES {
            out.push(format!(
                "... {} ligne(s) omise(s) (voir le journal de l'assistant)",
                lines.len() - i
            ));
            break;
        }
        total += l.len() + 6;
        out.push(l);
    }
    out
}

/// `locationID` d'IOKit : bus dans l'octet de poids fort, puis un quartet par niveau de port.
pub fn location_id(bus: u8, ports: &[u8]) -> u32 {
    let mut loc = u32::from(bus) << 24;
    for (i, p) in ports.iter().take(5).enumerate() {
        loc |= u32::from(*p & 0xf) << (20 - 4 * i);
    }
    loc
}

/// `1.2` -> `[1, 2]`.
pub fn parse_ports(s: &str) -> Option<Vec<u8>> {
    let v: Option<Vec<u8>> = s.split('.').map(|p| p.parse::<u8>().ok()).collect();
    v.filter(|v| valid_ports(v))
}

/// Chemin de ports valable : 1 à 7 niveaux, chacun de 1 à 15.
pub fn valid_ports(ports: &[u8]) -> bool {
    !ports.is_empty() && ports.len() <= MAX_PORT_DEPTH && ports.iter().all(|p| (1..=15).contains(p))
}

/// Nom de VM acceptable pour le journal.
pub fn valid_vm_name(vm: &str) -> bool {
    !vm.is_empty()
        && vm.len() <= MAX_VM_NAME
        && vm
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emplacement_comme_iokit() {
        // 0x03220000 -> 3-2.2 (voir fv-backend::usb::port_path)
        assert_eq!(location_id(3, &[2, 2]), 0x0322_0000);
        assert_eq!(location_id(0, &[1]), 0x0010_0000);
        assert_eq!(parse_ports("1.2"), Some(vec![1, 2]));
        assert_eq!(parse_ports("0"), None);
        assert_eq!(parse_ports("1.16"), None);
        assert_eq!(parse_ports(""), None);
        assert_eq!(parse_ports("1.2.3.4.5.6.7.8"), None);
    }

    #[test]
    fn rapport_borne() {
        let lines: Vec<String> = (0..200)
            .map(|i| format!("ligne {i} {}", "é".repeat(50)))
            .collect();
        let b = bound_report(&lines);
        assert!(b.last().unwrap().contains("omise"));
        let json = serde_json::to_string(&Response {
            ok: true,
            report: Some(b),
            ..Response::default()
        })
        .unwrap();
        assert!(json.len() < MAX_LINE, "{}", json.len());
        // petit rapport : intact
        let small = vec!["a".to_string(), "b".to_string()];
        assert_eq!(bound_report(&small), small);
        assert_eq!(truncate_utf8("aéb", 3), "...");
        assert_eq!(truncate_utf8("court", 10), "court");
        assert!(truncate_utf8(&"é".repeat(600), MAX_ERROR_BYTES).len() <= MAX_ERROR_BYTES);
    }

    #[test]
    fn diagnose_strict() {
        let ok: Request = serde_json::from_str(
            r#"{"op":"diagnose","vid":8644,"pid":2057,"bus":3,"ports":[2,3]}"#,
        )
        .unwrap();
        assert!(matches!(ok, Request::Diagnose { vid: 8644, .. }));
        assert!(serde_json::from_str::<Request>(
            r#"{"op":"diagnose","vid":1,"pid":2,"bus":3,"ports":[1],"cmd":"id"}"#
        )
        .is_err());
    }

    #[test]
    fn noms_de_vm() {
        assert!(valid_vm_name("win11-test"));
        assert!(!valid_vm_name(""));
        assert!(!valid_vm_name("a b"));
        assert!(!valid_vm_name("a\nb"));
        assert!(!valid_vm_name(&"a".repeat(65)));
    }

    #[test]
    fn requetes_strictes() {
        let ok: Request = serde_json::from_str(r#"{"op":"hello"}"#).unwrap();
        assert_eq!(ok, Request::Hello {});
        // champ inconnu, opération inconnue : refusés
        assert!(serde_json::from_str::<Request>(r#"{"op":"hello","x":1}"#).is_err());
        assert!(serde_json::from_str::<Request>(r#"{"op":"exec","cmd":"id"}"#).is_err());
        assert!(serde_json::from_str::<Request>(
            r#"{"op":"capture","vid":1,"pid":2,"bus":3,"ports":[1],"vm":"a","path":"/x"}"#
        )
        .is_err());
        // hors bornes
        assert!(serde_json::from_str::<Request>(
            r#"{"op":"capture","vid":70000,"pid":2,"bus":3,"ports":[1],"vm":"a"}"#
        )
        .is_err());
    }
}
