//! Écrans supplémentaires (service) : donne à leurs cartes le pilote 2D viogpudo.
//!
//! Le pilote 3D annonce les mêmes cartes et passe devant, mais il refuse une carte sans 3D. `DiInstallDevice` et `pnputil`
//! changeraient aussi la carte principale : l'installation est donc faite pour une seule carte, par les fonctions de classe.

use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiBuildDriverInfoList, SetupDiCallClassInstaller, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInfo, SetupDiEnumDriverInfoW, SetupDiGetClassDevsW,
    SetupDiGetDeviceInstanceIdW, SetupDiGetDeviceRegistryPropertyW, SetupDiSetSelectedDriverW,
    DIF_INSTALLDEVICE, DIF_INSTALLINTERFACES, DIGCF_ALLCLASSES, DIGCF_PRESENT, HDEVINFO,
    SPDIT_COMPATDRIVER, SPDRP_SERVICE, SP_DEVINFO_DATA, SP_DRVINFO_DATA_V2_W,
};
use windows_sys::Win32::Foundation::GetLastError;

use crate::logic::screen_of_device;
use crate::viogpu::from_wide;
use crate::win::log;
use crate::win::wide;

/// Service du pilote viogpudo.
const SERVICE_2D: &str = "VioGpuDod";

/// Périphériques PCI présents ; libérés à la destruction.
struct Devices(HDEVINFO);

impl Drop for Devices {
    fn drop(&mut self) {
        // SAFETY: liste ouverte par `open`, fermée une fois.
        unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

impl Devices {
    fn open() -> Option<Self> {
        let pci = wide("PCI");
        // SAFETY: chaîne terminée par NUL, vivante pendant l'appel.
        let h = unsafe {
            SetupDiGetClassDevsW(
                std::ptr::null(),
                pci.as_ptr(),
                null_mut(),
                DIGCF_PRESENT | DIGCF_ALLCLASSES,
            )
        };
        (h != -1isize as HDEVINFO).then_some(Self(h))
    }

    /// Cartes des écrans supplémentaires : numéro de l'écran et périphérique.
    fn screens(&self) -> Vec<(u32, SP_DEVINFO_DATA)> {
        let mut out = Vec::new();
        for i in 0.. {
            // SAFETY: structure initialisée avec sa taille, tampon de la longueur annoncée.
            unsafe {
                let mut d: SP_DEVINFO_DATA = zeroed();
                d.cbSize = size_of::<SP_DEVINFO_DATA>() as u32;
                if SetupDiEnumDeviceInfo(self.0, i, &mut d) == 0 {
                    break;
                }
                let mut id = [0u16; 256];
                let n = id.len() as u32;
                if SetupDiGetDeviceInstanceIdW(self.0, &d, id.as_mut_ptr(), n, null_mut()) == 0 {
                    continue;
                }
                let id = from_wide(&id);
                let screen = screen_of_device(&id);
                if screen > 0 && id.to_ascii_uppercase().contains("DEV_1050") {
                    out.push((screen, d));
                }
            }
        }
        out
    }

    fn service(&self, d: &SP_DEVINFO_DATA) -> String {
        let mut buf = [0u16; 128];
        // SAFETY: tampon de la taille annoncée, un NUL gardé à la fin.
        let ok = unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                self.0,
                d,
                SPDRP_SERVICE,
                null_mut(),
                buf.as_mut_ptr().cast(),
                (buf.len() as u32 - 1) * 2,
                null_mut(),
            )
        };
        if ok == 0 {
            String::new()
        } else {
            from_wide(&buf)
        }
    }

    fn install_2d(&self, d: &mut SP_DEVINFO_DATA) -> Result<(), String> {
        let last = |what: &str| format!("{what} (code {:#x})", unsafe { GetLastError() });
        // SAFETY: structures initialisées avec leur taille ; la liste et le périphérique viennent de `open`.
        unsafe {
            if SetupDiBuildDriverInfoList(self.0, d, SPDIT_COMPATDRIVER) == 0 {
                return Err(last("liste des pilotes"));
            }
            for i in 0.. {
                let mut drv: SP_DRVINFO_DATA_V2_W = zeroed();
                drv.cbSize = size_of::<SP_DRVINFO_DATA_V2_W>() as u32;
                if SetupDiEnumDriverInfoW(self.0, d, SPDIT_COMPATDRIVER, i, &mut drv) == 0 {
                    return Err("pilote viogpudo absent de Windows".into());
                }
                if !from_wide(&drv.Description).contains("DOD") {
                    continue;
                }
                if SetupDiSetSelectedDriverW(self.0, d, &mut drv) == 0 {
                    return Err(last("choix du pilote"));
                }
                for step in [DIF_INSTALLINTERFACES, DIF_INSTALLDEVICE] {
                    if SetupDiCallClassInstaller(step, self.0, d) == 0 {
                        return Err(last("installation"));
                    }
                }
                return Ok(());
            }
        }
        unreachable!()
    }
}

pub fn present() -> bool {
    Devices::open().is_some_and(|d| !d.screens().is_empty())
}

/// Donne viogpudo aux cartes supplémentaires qui ne l'ont pas.
pub fn assign_drivers() {
    let Some(devices) = Devices::open() else {
        return;
    };
    for (screen, mut d) in devices.screens() {
        let service = devices.service(&d);
        if service.eq_ignore_ascii_case(SERVICE_2D) {
            continue;
        }
        let r = devices.install_2d(&mut d);
        log(
            if r.is_ok() { "INFO" } else { "WARN" },
            &format!(
                "écran {} : pilote « {service} » → viogpudo : {}",
                screen + 1,
                r.map_or_else(|e| format!("échec : {e}"), |()| "installé".into())
            ),
        );
    }
}
