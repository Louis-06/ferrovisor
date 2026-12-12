//! USB (phase 9) exposé à Swift : liste des appareils du Mac, connexion à chaud, règles.

use fv_core::usb_types::{Eligibility, UsbSelector};
use fv_core::{UsbAttachOptions, UsbHostEntry};

use crate::{FvError, FvManager};

/// Verdict de sécurité pour connecter un appareil à une VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum UsbVerdict {
    /// Connectable.
    Ok,
    /// Refusé par sécurité (clavier, souris, concentrateur, réseau, Apple).
    Refused,
    /// macOS a un pilote dessus et la capture n'est pas possible : connexion tentée seulement
    /// avec `force`.
    NeedsCapture,
}

/// Un appareil USB du Mac.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct UsbDeviceInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub name: String,
    pub vendor_name: String,
    /// Emplacement `bus-ports` (`20-1.2`) : identité stable tant que l'appareil reste branché.
    pub location: String,
    pub is_storage: bool,
    pub verdict: UsbVerdict,
    /// Raison du refus ou de l'indisponibilité.
    pub reason: Option<String>,
    /// Volumes macOS montés (stockage) : démontés si `unmount`.
    pub mounted: Vec<String>,
    /// Connecté à la VM demandée.
    pub attached: bool,
    /// Désigné par une règle « toujours connecter » de la VM demandée.
    pub rule: bool,
}

impl From<UsbHostEntry> for UsbDeviceInfo {
    fn from(e: UsbHostEntry) -> Self {
        let (verdict, reason) = match &e.eligibility {
            Eligibility::Ok => (UsbVerdict::Ok, None),
            Eligibility::Refused(r) => (UsbVerdict::Refused, Some(r.clone())),
            Eligibility::NeedsCapture(r) => (UsbVerdict::NeedsCapture, Some(r.clone())),
        };
        Self {
            vendor_id: e.device.vendor_id,
            product_id: e.device.product_id,
            name: e.device.display_name(),
            vendor_name: e.device.vendor_name.clone(),
            location: e.device.location(),
            is_storage: e.device.is_storage(),
            verdict,
            reason,
            mounted: e.mounted,
            attached: e.attached,
            rule: e.rule,
        }
    }
}

/// État USB d'une VM.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct UsbStatusInfo {
    pub running: bool,
    pub ports: u8,
    /// Règles « toujours connecter » : `vvvv:pppp`.
    pub rules: Vec<String>,
    pub capture_available: bool,
    pub capture_reason: String,
}

#[uniffi::export]
impl FvManager {
    /// Appareils USB du Mac avec leur verdict ; `vm` : annote ceux déjà connectés à cette VM.
    pub fn usb_host_devices(
        &self,
        vm: Option<String>,
        allow_apple: bool,
    ) -> Result<Vec<UsbDeviceInfo>, FvError> {
        Ok(self
            .manager
            .usb_host_report(vm.as_deref(), allow_apple)?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    /// Connecte l'appareil désigné (`vvvv:pppp` ou `bus-ports`) à la VM en marche ; renvoie
    /// l'identifiant du périphérique.
    pub fn usb_attach(
        &self,
        name: String,
        selector: String,
        unmount: bool,
        allow_apple: bool,
        force: bool,
    ) -> Result<String, FvError> {
        let sel = UsbSelector::parse(&selector).map_err(fv_core::CoreError::from)?;
        let opts = UsbAttachOptions {
            unmount,
            allow_apple,
            force,
        };
        Ok(self.manager.usb_attach(&name, &sel, opts)?.id)
    }

    /// Rend à macOS l'appareil désigné (`vvvv:pppp`, `bus-ports`, identifiant, ou `all`).
    pub fn usb_detach(&self, name: String, target: String) -> Result<(), FvError> {
        self.manager.usb_detach(&name, &target)?;
        Ok(())
    }

    pub fn usb_status(&self, name: String) -> Result<UsbStatusInfo, FvError> {
        let st = self.manager.usb_status(&name)?;
        Ok(UsbStatusInfo {
            running: st.running,
            ports: st.ports,
            rules: st
                .rules
                .iter()
                .map(|r| format!("{:04x}:{:04x}", r.vendor_id, r.product_id))
                .collect(),
            capture_available: st.capture.available,
            capture_reason: st.capture.reason,
        })
    }

    /// Règle « toujours connecter cet appareil à cette VM ».
    pub fn usb_rule_add(
        &self,
        name: String,
        selector: String,
        allow_apple: bool,
    ) -> Result<(), FvError> {
        let sel = UsbSelector::parse(&selector).map_err(fv_core::CoreError::from)?;
        self.manager.usb_rule_add(&name, &sel, allow_apple, false)?;
        Ok(())
    }

    pub fn usb_rule_remove(&self, name: String, selector: String) -> Result<(), FvError> {
        let sel = UsbSelector::parse(&selector).map_err(fv_core::CoreError::from)?;
        self.manager.usb_rule_remove(&name, &sel)?;
        Ok(())
    }
}
