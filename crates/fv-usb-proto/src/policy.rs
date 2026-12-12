//! Politique de refus appliquée **par l'assistant lui-même** (jamais déléguée au client) : même si
//! un processus de l'utilisateur demande la capture d'un clavier ou du disque du Mac, le démon
//! refuse. La politique côté Ferrovisor (`fv-backend::usb::eligibility`) n'est qu'une aide à
//! l'affichage.

/// Identifiant Apple : caméra, Touch ID, Bluetooth, clavier et pavé tactile internes, iPhone…
pub const APPLE_VENDOR_ID: u16 = 0x05ac;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IfaceInfo {
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
}

/// Ce que l'assistant sait d'un appareil au moment de décider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub vid: u16,
    pub pid: u16,
    pub device_class: u8,
    pub interfaces: Vec<IfaceInfo>,
    /// Interfaces réseau du Mac portées par l'appareil (`en7`), d'après IOKit.
    pub network_interfaces: Vec<String>,
    /// Points de montage des volumes de l'appareil, d'après `getmntinfo`.
    pub mounted: Vec<String>,
    /// IOKit a pu être interrogé sur cet appareil. Sans cela, le démon ne sait pas s'il porte
    /// un réseau ou un volume monté : il refuse (échec fermé).
    pub inspected: bool,
}

/// `Ok(())` si l'appareil peut être capturé, sinon la raison du refus.
pub fn evaluate(d: &DeviceInfo) -> Result<(), String> {
    if d.vid == APPLE_VENDOR_ID {
        return Err(
            "appareil Apple (possiblement interne : caméra, Touch ID, Bluetooth, \
                    clavier) : jamais capturé par l'assistant"
                .into(),
        );
    }
    if d.device_class == 9 || d.interfaces.iter().any(|i| i.class == 9) {
        return Err("concentrateur USB : il porte d'autres appareils du Mac".into());
    }
    if d.interfaces
        .iter()
        .any(|i| i.class == 3 && i.subclass == 1 && matches!(i.protocol, 1 | 2))
    {
        return Err("clavier ou souris (HID « boot ») : le Mac en perdrait l'usage".into());
    }
    if !d.inspected {
        return Err(
            "IOKit n'a pas pu décrire cet appareil (réseau, volumes) : refusé par \
                    prudence"
                .into(),
        );
    }
    if !d.network_interfaces.is_empty() {
        return Err(format!(
            "carte réseau du Mac ({}) : le Mac en perdrait la connexion",
            d.network_interfaces.join(", ")
        ));
    }
    if !d.mounted.is_empty() {
        return Err(format!(
            "volumes montés sur le Mac ({}) : démontez-les d'abord",
            d.mounted.join(", ")
        ));
    }
    Ok(())
}

/// Un appelant est-il autorisé ? `uid` de l'utilisateur installateur uniquement (le démon tourne
/// en root : root lui-même est refusé comme client, ce qui évite qu'un `sudo` hors cadre ne passe
/// par ce canal) ; l'exécutable de l'appelant doit s'appeler comme un des clients de Ferrovisor.
/// Le nom d'exécutable n'est qu'une défense en profondeur : un processus de l'utilisateur peut
/// s'appeler comme il veut (voir `docs/phase-9b.md`, modèle de menace).
pub fn caller_allowed(
    peer_uid: u32,
    allowed_uid: u32,
    peer_exe_name: Option<&str>,
    allowed_names: &[&str],
) -> Result<(), String> {
    if peer_uid != allowed_uid {
        return Err(format!("uid {peer_uid} non autorisé"));
    }
    match peer_exe_name {
        Some(n) if allowed_names.contains(&n) => Ok(()),
        Some(n) => Err(format!("exécutable « {n} » non autorisé")),
        None => Err("exécutable de l'appelant introuvable".into()),
    }
}

/// Noms d'exécutables clients acceptés.
pub const CLIENT_NAMES: [&str; 2] = ["fvctl", "Ferrovisor"];

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_dev() -> DeviceInfo {
        DeviceInfo {
            vid: 0x21c4,
            pid: 0x0809,
            device_class: 0,
            interfaces: vec![IfaceInfo {
                class: 8,
                subclass: 6,
                protocol: 0x50,
            }],
            network_interfaces: vec![],
            mounted: vec![],
            inspected: true,
        }
    }

    #[test]
    fn cle_usb_vide_acceptee() {
        assert!(evaluate(&ok_dev()).is_ok());
    }

    #[test]
    fn refus() {
        let mut d = ok_dev();
        d.vid = APPLE_VENDOR_ID;
        assert!(evaluate(&d).unwrap_err().contains("Apple"));

        let mut d = ok_dev();
        d.device_class = 9;
        assert!(evaluate(&d).unwrap_err().contains("concentrateur"));
        let mut d = ok_dev();
        d.interfaces.push(IfaceInfo {
            class: 9,
            subclass: 0,
            protocol: 0,
        });
        assert!(evaluate(&d).is_err());

        for proto in [1, 2] {
            let mut d = ok_dev();
            d.interfaces.push(IfaceInfo {
                class: 3,
                subclass: 1,
                protocol: proto,
            });
            assert!(evaluate(&d).unwrap_err().contains("clavier"));
        }
        // HID sans « boot » (ex. micro) : accepté
        let mut d = ok_dev();
        d.interfaces.push(IfaceInfo {
            class: 3,
            subclass: 0,
            protocol: 0,
        });
        assert!(evaluate(&d).is_ok());

        let mut d = ok_dev();
        d.network_interfaces = vec!["en7".into()];
        assert!(evaluate(&d).unwrap_err().contains("réseau"));

        let mut d = ok_dev();
        d.mounted = vec!["/Volumes/X".into()];
        assert!(evaluate(&d).unwrap_err().contains("montés"));

        let mut d = ok_dev();
        d.inspected = false;
        assert!(evaluate(&d).unwrap_err().contains("IOKit"));
    }

    #[test]
    fn appelants() {
        let names = &CLIENT_NAMES[..];
        assert!(caller_allowed(501, 501, Some("fvctl"), names).is_ok());
        assert!(caller_allowed(501, 501, Some("Ferrovisor"), names).is_ok());
        assert!(caller_allowed(502, 501, Some("fvctl"), names).is_err());
        assert!(caller_allowed(0, 501, Some("fvctl"), names).is_err());
        assert!(caller_allowed(501, 501, Some("python3"), names).is_err());
        assert!(caller_allowed(501, 501, None, names).is_err());
    }
}
