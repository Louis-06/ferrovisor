//! Politique de refus appliquée **par l'assistant lui-même** (jamais déléguée au client) : même si
//! un processus de l'utilisateur demande un pont sur `lo0`, sur un `utun` de VPN ou sur un pont du
//! Mac, le démon refuse. Fonctions pures : la lecture du système (interfaces, adresses) est faite
//! par le démon, qui passe ses résultats ici.

use std::net::Ipv4Addr;

use crate::{Request, MAX_LABEL};

/// Nom d'exécutable autorisé à ouvrir une interface (seul le démon réseau en a besoin).
pub const OPEN_CLIENTS: [&str; 1] = ["fv-netd"];
/// Noms autorisés pour les opérations en lecture seule (`hello`, `interfaces`, `links`). Le dernier
/// est le binaire installé de l'assistant lui-même, lancé en `--selftest` par l'installateur (sous
/// l'utilisateur, jamais root) pour vérifier que le démon répond.
pub const READ_CLIENTS: [&str; 4] = [
    "fv-netd",
    "fvctl",
    "Ferrovisor",
    "io.github.ferrovisor.net-helper",
];

/// Exécutables clients acceptés pour cette requête.
pub fn allowed_clients(req: &Request) -> &'static [&'static str] {
    match req {
        Request::Hello {} | Request::Interfaces {} | Request::Links {} => &READ_CLIENTS,
        Request::OpenBridge { .. } | Request::OpenHostOnly { .. } | Request::Close { .. } => {
            &OPEN_CLIENTS
        }
    }
}

/// Cette requête exige-t-elle, en plus du nom, l'identité exacte du programme ?
pub fn needs_identity(req: &Request) -> bool {
    allowed_clients(req) == OPEN_CLIENTS
}

/// Ce que le système dit d'une interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IfaceClass {
    /// N'existe pas.
    Missing,
    /// Ethernet filaire (USB, Thunderbolt, intégré).
    Ethernet,
    Wifi,
    /// Existe mais n'est pas de type Ethernet (loopback, tunnel, pont…).
    Other,
}

/// Nom d'interface physique plausible : `en` suivi de 1 à 3 chiffres (`en0`, `en7`). Refuse
/// d'emblée `lo0`, `utun*`, `bridge*`, `awdl0`, `llw0`, `gif0`, `vmenet*`… sans interroger le
/// système.
pub fn valid_interface_name(name: &str) -> bool {
    let Some(digits) = name.strip_prefix("en") else {
        return false;
    };
    (1..=3).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
}

/// `Ok(())` si un pont peut être ouvert sur cette interface, sinon la raison du refus.
pub fn evaluate_interface(name: &str, class: IfaceClass) -> Result<(), String> {
    if !valid_interface_name(name) {
        return Err(format!(
            "« {name} » n'est pas une interface Ethernet ou Wi-Fi physique (attendu : en0, en7…)"
        ));
    }
    match class {
        IfaceClass::Missing => Err(format!("l'interface {name} n'existe pas")),
        IfaceClass::Other => Err(format!(
            "{name} n'est pas une interface Ethernet ou Wi-Fi (tunnel, pont, boucle locale…)"
        )),
        IfaceClass::Ethernet | IfaceClass::Wifi => Ok(()),
    }
}

/// Le repli BPF n'est permis que sur l'Ethernet filaire : sur le Wi-Fi, la carte rejette les trames
/// dont l'adresse source n'est pas la sienne.
pub fn bpf_allowed(class: IfaceClass) -> Result<(), String> {
    match class {
        IfaceClass::Ethernet => Ok(()),
        IfaceClass::Wifi => Err(
            "BPF n'est pas permis sur le Wi-Fi (la carte rejette les trames \
                                 d'adresse étrangère) : Ethernet filaire seulement"
                .into(),
        ),
        _ => Err("BPF : interface Ethernet filaire seulement".into()),
    }
}

/// Étiquette de journal acceptable (nom de réseau ou de VM).
pub fn valid_label(l: &str) -> bool {
    !l.is_empty()
        && l.len() <= MAX_LABEL
        && l.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Identifiant de lien attendu dans `Close` : `l` suivi de chiffres.
pub fn valid_link_id(id: &str) -> bool {
    id.len() <= 12
        && id
            .strip_prefix('l')
            .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

/// `a.b.c.0/24` → `[a, b, c]`.
pub fn parse_subnet24(s: &str) -> Option<[u8; 3]> {
    let ip: Ipv4Addr = s.strip_suffix("/24")?.parse().ok()?;
    let o = ip.octets();
    (o[3] == 0).then_some([o[0], o[1], o[2]])
}

fn is_private(b: [u8; 3]) -> bool {
    b[0] == 10 || (b[0] == 172 && (16..32).contains(&b[1])) || (b[0] == 192 && b[1] == 168)
}

/// Un réseau du Mac : adresse d'une interface et longueur du préfixe.
pub type LocalNet = (Ipv4Addr, u8);

fn overlaps(base: [u8; 3], (ip, prefix): LocalNet) -> bool {
    if prefix == 0 {
        // route par défaut ou interface sans masque : ne décrit aucun réseau précis
        return false;
    }
    let mine = u32::from_be_bytes([base[0], base[1], base[2], 0]);
    // deux plages se recouvrent si elles partagent leur préfixe le plus court (au plus 24 bits)
    let common = u32::from(prefix).min(24);
    let mask = !(u32::MAX >> common);
    (mine & mask) == (u32::from(ip) & mask)
}

/// Le sous-réseau d'un hôte seul doit être privé et ne recouvrir aucun réseau déjà présent sur le
/// Mac (sinon le Mac perdrait une route).
pub fn evaluate_host_subnet(subnet: &str, local: &[LocalNet]) -> Result<[u8; 3], String> {
    let base = parse_subnet24(subnet)
        .ok_or_else(|| format!("sous-réseau « {subnet} » invalide (attendu : a.b.c.0/24)"))?;
    if !is_private(base) {
        return Err(format!(
            "sous-réseau {subnet} refusé : adresses privées seulement (10/8, 172.16/12, 192.168/16)"
        ));
    }
    if let Some((ip, p)) = local.iter().find(|n| overlaps(base, **n)) {
        return Err(format!(
            "sous-réseau {subnet} refusé : recouvre un réseau du Mac ({ip}/{p})"
        ));
    }
    Ok(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noms_d_interface() {
        for ok in ["en0", "en7", "en12", "en123"] {
            assert!(valid_interface_name(ok), "{ok}");
        }
        for bad in [
            "",
            "en",
            "lo0",
            "utun3",
            "bridge100",
            "awdl0",
            "llw0",
            "gif0",
            "vmenet0",
            "en1234",
            "en-1",
            "EN0",
            "en0 ",
            "en0\n",
            "../en0",
            "en0/../x",
            "ens3",
            "en 7",
            "enx",
            "en\u{0663}",
        ] {
            assert!(!valid_interface_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn verdicts_d_interface() {
        assert!(evaluate_interface("en7", IfaceClass::Ethernet).is_ok());
        assert!(evaluate_interface("en0", IfaceClass::Wifi).is_ok());
        assert!(evaluate_interface("en9", IfaceClass::Missing)
            .unwrap_err()
            .contains("n'existe pas"));
        assert!(evaluate_interface("en3", IfaceClass::Other).is_err());
        // le nom est refusé même si le système dit « Ethernet »
        assert!(evaluate_interface("utun2", IfaceClass::Ethernet).is_err());
        assert!(evaluate_interface("lo0", IfaceClass::Ethernet).is_err());
        assert!(evaluate_interface("bridge0", IfaceClass::Ethernet).is_err());
        assert!(bpf_allowed(IfaceClass::Ethernet).is_ok());
        assert!(bpf_allowed(IfaceClass::Wifi).unwrap_err().contains("Wi-Fi"));
        assert!(bpf_allowed(IfaceClass::Other).is_err());
    }

    #[test]
    fn etiquettes_et_identifiants() {
        assert!(valid_label("lab-1_x.y"));
        assert!(!valid_label(""));
        assert!(!valid_label("a b"));
        assert!(!valid_label("a\nb"));
        assert!(!valid_label(&"a".repeat(65)));
        assert!(valid_link_id("l1"));
        assert!(valid_link_id("l12"));
        assert!(!valid_link_id("l"));
        assert!(!valid_link_id("x1"));
        assert!(!valid_link_id("l1/../"));
    }

    #[test]
    fn sous_reseaux_hote_seul() {
        let local = [
            (Ipv4Addr::new(10, 10, 0, 42), 21),
            (Ipv4Addr::new(10, 30, 111, 5), 24),
            (Ipv4Addr::new(192, 168, 64, 1), 24),
            (Ipv4Addr::new(127, 0, 0, 1), 8),
        ];
        assert_eq!(
            evaluate_host_subnet("10.77.0.0/24", &local).unwrap(),
            [10, 77, 0]
        );
        assert!(evaluate_host_subnet("192.168.18.0/24", &local).is_ok());
        // recouvrement avec le Wi-Fi 10.10.0.0/21 (10.10.0.0 – 10.10.7.255)
        assert!(evaluate_host_subnet("10.10.3.0/24", &local)
            .unwrap_err()
            .contains("recouvre"));
        assert!(evaluate_host_subnet("10.30.111.0/24", &local).is_err());
        assert!(evaluate_host_subnet("192.168.64.0/24", &local).is_err());
        // public, mal formé, autre masque
        assert!(evaluate_host_subnet("8.8.8.0/24", &local)
            .unwrap_err()
            .contains("privées"));
        assert!(evaluate_host_subnet("127.0.0.0/24", &local).is_err());
        assert!(evaluate_host_subnet("10.0.0.0/16", &local).is_err());
        assert!(evaluate_host_subnet("10.0.0.5/24", &local).is_err());
        assert!(evaluate_host_subnet("10.0.0/24", &local).is_err());
        assert!(evaluate_host_subnet("172.15.0.0/24", &local).is_err());
        assert!(evaluate_host_subnet("172.16.0.0/24", &local).is_ok());
        // un réseau local plus large qui contient le sous-réseau
        assert!(evaluate_host_subnet("10.5.5.0/24", &[(Ipv4Addr::new(10, 0, 0, 1), 8)]).is_err());
    }

    #[test]
    fn clients_par_operation() {
        assert_eq!(allowed_clients(&Request::Hello {}), &READ_CLIENTS);
        assert!(READ_CLIENTS.contains(&"fvctl"));
        let open = Request::OpenBridge {
            interface: "en7".into(),
            bpf_fallback: false,
            label: "x".into(),
        };
        assert_eq!(allowed_clients(&open), &["fv-netd"]);
        assert_eq!(
            allowed_clients(&Request::Close { id: "l1".into() }),
            &["fv-netd"]
        );
    }
}
