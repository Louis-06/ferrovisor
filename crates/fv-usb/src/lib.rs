//! Appareils USB du Mac présentés aux VM.
//!
//! macOS réserve la capture d'un appareil USB aux programmes autorisés par Apple
//! (`com.apple.vm.device-access`), même pour root (mesuré : `docs/phase-9b.md`). Trois voies restent
//! ouvertes à un programme ordinaire, et ce sont les seules employées ici :
//!
//! - **manette** ([`hid`]) : ses rapports sont lus par IOKit et relayés par une manette USB simulée ;
//! - **disque** ([`disk`]) : le disque brut, ouvert avec l'accord demandé par macOS, est présenté
//!   comme une clé USB ;
//! - **appareil sans pilote macOS** ([`direct`]) : ses points de terminaison sont ouverts directement.

pub mod direct;
pub mod disk;
pub mod hid;
mod iokit;

use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Vitesse, avec la valeur du champ « Port Speed » du contrôleur xHCI.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Speed {
    Full = 1,
    Low = 2,
    High = 3,
    Super = 4,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UsbError {
    /// L'appareil refuse la demande (réponse normale du protocole).
    Stall,
    /// Transfert interrompu par [`UsbDevice::abort`].
    Aborted,
    /// Appareil débranché ou erreur de transmission.
    Io,
}

/// Un appareil USB vu par une VM. Les transferts bloquent jusqu'à leur fin ; ils viennent de
/// threads différents selon le point de terminaison, mais un seul à la fois par point.
pub trait UsbDevice: Send + Sync {
    fn speed(&self) -> Speed;
    /// Échange sur le point 0. `data` : octets à envoyer, ou à remplir si le bit 7 de `setup[0]`
    /// est à 1. Renvoie le nombre d'octets échangés.
    fn control(&self, setup: [u8; 8], data: &mut [u8]) -> Result<usize, UsbError>;
    /// Transfert sur le point d'adresse `ep` (bit 7 : entrée).
    fn transfer(&self, ep: u8, data: &mut [u8]) -> Result<usize, UsbError>;
    /// Interrompt le transfert en cours sur `ep` (0 : point de contrôle), s'il y en a un.
    fn abort(&self, ep: u8);
    /// L'invité efface l'erreur du point `ep`.
    fn clear_halt(&self, _ep: u8) {}
    /// L'invité réinitialise la prise.
    fn reset(&self) {}
    /// L'appareil a quitté le Mac.
    fn gone(&self) -> bool {
        false
    }
}

/// Façon de présenter un appareil à une VM.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Gamepad,
    Disk,
    Direct,
    /// Piloté par macOS : ne peut pas passer dans une VM.
    Blocked,
}

/// Un appareil branché au Mac.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct HostDevice {
    /// `hid:…`, `disk:diskN` ou `usb:…` ; valable tant que l'appareil reste branché.
    pub id: String,
    pub name: String,
    pub vendor: u16,
    pub product: u16,
    pub kind: Kind,
    /// Taille d'un disque.
    pub bytes: Option<u64>,
}

/// Appareils branchés, manettes d'abord.
pub fn list() -> Vec<HostDevice> {
    let mut v = hid::list();
    v.extend(disk::list());
    v.extend(direct::list());
    v
}

/// Ouvre l'appareil `id` pour le présenter à une VM.
pub fn open(id: &str) -> Result<Arc<dyn UsbDevice>, String> {
    let entry = |s: &str| {
        u64::from_str_radix(s, 16).map_err(|_| "identifiant d'appareil invalide".to_string())
    };
    match id.split_once(':') {
        Some(("hid", x)) => Ok(Arc::new(hid::Gamepad::open(entry(x)?)?)),
        Some(("disk", x)) => Ok(Arc::new(disk::UsbDisk::open_host(x)?)),
        Some(("usb", x)) => Ok(Arc::new(direct::Direct::open(entry(x)?)?)),
        _ => Err("identifiant d'appareil invalide".into()),
    }
}

/// Copie une réponse, coupée à la place offerte par l'invité.
fn answer(data: &mut [u8], reply: &[u8]) -> Result<usize, UsbError> {
    let n = reply.len().min(data.len());
    data[..n].copy_from_slice(&reply[..n]);
    Ok(n)
}

/// Descripteur de texte USB.
fn text_descriptor(text: &str) -> Vec<u8> {
    let units: Vec<u16> = text.encode_utf16().take(126).collect();
    let mut d = vec![2 + 2 * units.len() as u8, 3];
    d.extend(units.iter().flat_map(|u| u.to_le_bytes()));
    d
}
