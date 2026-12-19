//! Résolution des outils externes.
//!
//! Deux familles (étape 17a du retrait de QEMU) :
//! - **outils hôte communs**, utilisés par le moteur natif : `swtpm`, firmware Ferrovisor, pile 3D
//!   (préfixe, voir [`crate::host3d`]), Samba (`sharing.rs`) ;
//! - **outils QEMU**, réservés aux VM QEMU existantes : `qemu-system-aarch64`, `qemu-img`,
//!   firmware EDK2 de Homebrew, QEMU 3D et QEMU usbredir. Ils disparaîtront en 17j.
//!
//! Ordre : variable d'environnement, puis `$PATH`, puis `/opt/homebrew`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::BackendError;

const HOMEBREW_PREFIX: &str = "/opt/homebrew";
const FIRMWARE_CODE: &str = "edk2-aarch64-code.fd";
const FIRMWARE_VARS: &str = "edk2-arm-vars.fd";

/// Résultat brut de la découverte (chaque outil peut être absent).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tools {
    // --- Outils hôte communs ---
    pub swtpm: Option<PathBuf>,
    /// Firmware Ferrovisor (Secure Boot, phase 8) : `scripts/build-firmware.sh`. Facultatif.
    pub ferrovisor_firmware: Option<fv_secureboot::FerrovisorFirmware>,
    // --- Outils QEMU (VM QEMU existantes seulement) ---
    pub qemu: Option<PathBuf>,
    pub qemu_img: Option<PathBuf>,
    /// Firmware EDK2 de Homebrew (VM QEMU sans firmware Ferrovisor).
    pub firmware_code: Option<PathBuf>,
    pub firmware_vars: Option<PathBuf>,
    /// QEMU 3D (phase 7a : virglrenderer + ANGLE, Venus), facultatif : `scripts/build-qemu-3d.sh`.
    pub qemu_3d: Option<PathBuf>,
    /// QEMU avec usbredir (phase 9b) : `scripts/build-qemu-3d-d3d.sh` dans `~/.ferrovisor/qemu-3d-usb`.
    /// Facultatif : utilisé par les VM qui capturent des appareils USB avec pilote macOS.
    pub qemu_usb: Option<PathBuf>,
}

/// Outils tous présents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTools {
    pub qemu: PathBuf,
    pub qemu_img: PathBuf,
    pub swtpm: PathBuf,
    pub firmware_code: PathBuf,
    pub firmware_vars: PathBuf,
    /// QEMU 3D s'il est installé (jamais exigé).
    pub qemu_3d: Option<PathBuf>,
    /// QEMU avec usbredir s'il est construit (jamais exigé).
    pub qemu_usb: Option<PathBuf>,
    /// Firmware Ferrovisor s'il est construit (jamais exigé).
    pub ferrovisor_firmware: Option<fv_secureboot::FerrovisorFirmware>,
}

impl ResolvedTools {
    /// Firmware (code, modèle de variables) d'une VM : celui de Ferrovisor si la VM le demande
    /// (erreur claire s'il n'est pas construit), celui de Homebrew sinon.
    pub fn firmware_for(
        &self,
        cfg: &fv_config::FirmwareConfig,
    ) -> Result<(&Path, &Path), BackendError> {
        if cfg.ferrovisor || cfg.secure_boot {
            let f = self.ferrovisor_firmware.as_ref().ok_or_else(|| {
                BackendError::MissingTools(
                    "firmware Ferrovisor introuvable : cette VM l'utilise (Secure Boot). \
                     Construisez-le avec scripts/build-firmware.sh (installé dans \
                     ~/.ferrovisor/firmware) ou indiquez son dossier avec FV_FIRMWARE_DIR ; \
                     sinon : fvctl firmware <vm> secure-boot off."
                        .into(),
                )
            })?;
            Ok((&f.code, &f.vars))
        } else {
            Ok((&self.firmware_code, &self.firmware_vars))
        }
    }

    /// QEMU d'une VM : celui avec usbredir si la VM capture des appareils USB (`usb.redir`, erreur
    /// claire s'il n'est pas construit), sinon celui de la carte graphique.
    pub fn qemu_for_vm(
        &self,
        gpu: fv_config::GpuMode,
        usb_redir: bool,
    ) -> Result<&Path, BackendError> {
        if !usb_redir {
            return self.qemu_for(gpu);
        }
        self.qemu_usb.as_deref().ok_or_else(|| {
            BackendError::MissingTools(
                "QEMU avec usbredir introuvable : cette VM capture des appareils USB \
                 (fvctl usb <vm> redir on). Construisez-le avec \
                 FV_3D_PREFIX=~/.ferrovisor/qemu-3d-usb FV_3D_SEED=~/.ferrovisor/qemu-3d-next \
                 scripts/build-qemu-3d-d3d.sh usbredir qemu launcher, ou indiquez son lanceur avec \
                 FV_QEMU_USB ; sinon : fvctl usb <vm> redir off."
                    .into(),
            )
        })
    }

    /// QEMU à lancer pour la carte graphique choisie : le QEMU 3D pour `virgl` (erreur claire
    /// s'il n'est pas installé), le QEMU habituel sinon.
    pub fn qemu_for(&self, gpu: fv_config::GpuMode) -> Result<&Path, BackendError> {
        match gpu {
            fv_config::GpuMode::Virtio => Ok(&self.qemu),
            fv_config::GpuMode::Virgl => self.qemu_3d.as_deref().ok_or_else(|| {
                BackendError::MissingTools(
                    "QEMU 3D introuvable : il est nécessaire à l'accélération 3D (expérimental). \
                     Construisez-le avec scripts/build-qemu-3d.sh (installé dans \
                     ~/.ferrovisor/qemu-3d-next) ou indiquez son lanceur avec \
                     FV_QEMU_3D=<chemin de qemu-system-aarch64-d3d> ; sinon repassez la VM en 2D."
                        .into(),
                )
            }),
        }
    }
}

/// Emplacements habituels du QEMU 3D unique (Venus + Neptune/DXMT), relatifs au dossier personnel.
/// Le lanceur `-d3d` pose les variables de DXMT et de MoltenVK avant d'exécuter QEMU.
const QEMU_3D_HOME_PATHS: [&str; 2] = [
    ".ferrovisor/qemu-3d-next/bin/qemu-system-aarch64-d3d",
    "Library/Application Support/Ferrovisor/qemu-3d-next/bin/qemu-system-aarch64-d3d",
];
/// Emplacement habituel du QEMU avec usbredir (phase 9b), relatif au dossier personnel.
const QEMU_USB_HOME_PATH: &str = ".ferrovisor/qemu-3d-usb/bin/qemu-system-aarch64-d3d";
/// Emplacement dans l'app (`Contents/Resources`), relatif au dossier de l'exécutable.
const QEMU_3D_BUNDLE_PATH: &str = "../Resources/qemu-3d/bin/qemu-system-aarch64-d3d";

impl Tools {
    /// Découvre les outils à partir de l'environnement du processus.
    pub fn discover() -> Self {
        Self::discover_with(&|k| std::env::var_os(k))
    }

    /// Variante testable : `env` fournit les variables d'environnement.
    pub fn discover_with(env: &dyn Fn(&str) -> Option<OsString>) -> Self {
        let path_dirs: Vec<PathBuf> = env("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        let non_empty = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);

        let qemu = non_empty("FV_QEMU").or_else(|| find_binary("qemu-system-aarch64", &path_dirs));
        let qemu_img = non_empty("FV_QEMU_IMG")
            .or_else(|| {
                // À côté de qemu si FV_QEMU est fourni.
                non_empty("FV_QEMU")
                    .and_then(|q| q.parent().map(|d| d.join("qemu-img")))
                    .filter(|p| p.is_file())
            })
            .or_else(|| find_binary("qemu-img", &path_dirs));
        let swtpm = non_empty("FV_SWTPM").or_else(|| find_binary("swtpm", &path_dirs));
        let qemu_3d = non_empty("FV_QEMU_3D")
            .or_else(|| {
                let home = non_empty("HOME")?;
                QEMU_3D_HOME_PATHS
                    .iter()
                    .map(|rel| home.join(rel))
                    .find(|p| is_executable(p))
            })
            .or_else(|| {
                let exe = non_empty("FV_EXE_DIR").or_else(|| {
                    std::env::current_exe()
                        .ok()
                        .and_then(|p| p.parent().map(Path::to_path_buf))
                })?;
                Some(exe.join(QEMU_3D_BUNDLE_PATH)).filter(|p| is_executable(p))
            });

        let qemu_usb = non_empty("FV_QEMU_USB").or_else(|| {
            let home = non_empty("HOME")?;
            Some(home.join(QEMU_USB_HOME_PATH)).filter(|p| is_executable(p))
        });

        let mut fw_dirs: Vec<PathBuf> = Vec::new();
        if let Some(d) = non_empty("FV_FIRMWARE_DIR") {
            fw_dirs.push(d);
        }
        if let Some(prefix) = qemu
            .as_deref()
            .and_then(|q| q.parent())
            .and_then(|b| b.parent())
        {
            fw_dirs.push(prefix.join("share/qemu"));
        }
        fw_dirs.push(Path::new(HOMEBREW_PREFIX).join("share/qemu"));
        fw_dirs.push(PathBuf::from("/usr/local/share/qemu"));

        let find_fw = |name: &str| fw_dirs.iter().map(|d| d.join(name)).find(|p| p.is_file());
        Self {
            qemu,
            qemu_img,
            swtpm,
            firmware_code: find_fw(FIRMWARE_CODE),
            firmware_vars: find_fw(FIRMWARE_VARS),
            qemu_3d,
            qemu_usb,
            ferrovisor_firmware: fv_secureboot::FerrovisorFirmware::discover(),
        }
    }

    /// Exige que tous les outils soient présents.
    pub fn resolve(self) -> Result<ResolvedTools, BackendError> {
        let mut missing = Vec::new();
        let mut need = |v: Option<PathBuf>, label: &str| {
            if v.is_none() {
                missing.push(label.to_string());
            }
            v
        };
        let qemu = need(self.qemu, "qemu-system-aarch64");
        let qemu_img = need(self.qemu_img, "qemu-img");
        let swtpm = need(self.swtpm, "swtpm");
        let firmware_code = need(self.firmware_code, FIRMWARE_CODE);
        let firmware_vars = need(self.firmware_vars, FIRMWARE_VARS);
        let qemu_3d = self.qemu_3d;
        let qemu_usb = self.qemu_usb;
        match (qemu, qemu_img, swtpm, firmware_code, firmware_vars) {
            (Some(qemu), Some(qemu_img), Some(swtpm), Some(firmware_code), Some(firmware_vars)) => {
                Ok(ResolvedTools {
                    qemu,
                    qemu_img,
                    swtpm,
                    firmware_code,
                    firmware_vars,
                    qemu_3d,
                    qemu_usb,
                    ferrovisor_firmware: self.ferrovisor_firmware,
                })
            }
            _ => Err(BackendError::MissingTools(missing.join(", "))),
        }
    }
}

fn find_binary(name: &str, path_dirs: &[PathBuf]) -> Option<PathBuf> {
    path_dirs
        .iter()
        .cloned()
        .chain(std::iter::once(Path::new(HOMEBREW_PREFIX).join("bin")))
        .map(|d| d.join(name))
        .find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Une ligne du diagnostic `fvctl doctor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorCheck {
    pub name: String,
    pub ok: bool,
    pub path: Option<PathBuf>,
    pub hint: Option<String>,
}

/// Diagnostic de l'environnement.
///
/// Équivaut à [`doctor_with`] avec les outils QEMU exigés.
pub fn doctor() -> Vec<DoctorCheck> {
    doctor_with(true)
}

/// Diagnostic de l'environnement. `need_qemu` : au moins une VM tourne sous QEMU ; sinon les outils
/// QEMU sont seulement signalés (jamais exigés).
pub fn doctor_with(need_qemu: bool) -> Vec<DoctorCheck> {
    let mut checks = doctor_for(&Tools::discover(), need_qemu);
    // Assistant USB privilégié (phase 9b) : facultatif, jamais bloquant.
    let state = fv_usb_proto::client::probe();
    checks.push(DoctorCheck {
        name: "assistant USB root (facultatif)".into(),
        ok: true,
        path: state
            .is_ready()
            .then(|| PathBuf::from(fv_usb_proto::BINARY_PATH)),
        hint: Some(state.describe()),
    });
    checks
}

fn doctor_for(t: &Tools, need_qemu: bool) -> Vec<DoctorCheck> {
    let check = |name: &str, path: &Option<PathBuf>, hint: &str| DoctorCheck {
        name: name.to_string(),
        ok: path.is_some(),
        path: path.clone(),
        hint: path.is_none().then(|| hint.to_string()),
    };
    // Outil QEMU : exigé seulement s'il reste des VM QEMU, sinon signalé sans échec.
    let qemu_check = |name: &str, path: &Option<PathBuf>, hint: &str| {
        let mut c = check(name, path, hint);
        if !need_qemu {
            c.ok = true;
            c.hint = path
                .is_none()
                .then(|| "inutile : aucune VM n'utilise QEMU".to_string());
        }
        c
    };
    let prefix_3d = crate::host3d::prefix_3d();
    vec![
        check(
            "swtpm",
            &t.swtpm,
            "installer swtpm : brew install swtpm (ou définir FV_SWTPM)",
        ),
        DoctorCheck {
            name: "firmware Ferrovisor (Secure Boot, facultatif)".into(),
            // facultatif : seul Secure Boot l'exige ; ne fait pas échouer le diagnostic
            ok: true,
            path: t.ferrovisor_firmware.as_ref().map(|f| f.code.clone()),
            hint: t.ferrovisor_firmware.is_none().then(|| {
                "non construit : scripts/build-firmware.sh (nécessaire pour Secure Boot)".into()
            }),
        },
        DoctorCheck {
            name: "pile 3D (facultatif)".into(),
            ok: true,
            path: prefix_3d.clone(),
            hint: prefix_3d.is_none().then(|| {
                format!(
                    "absente : {} (nécessaire à l'accélération 3D)",
                    crate::host3d::HINT_3D_STACK
                )
            }),
        },
        qemu_check(
            "qemu-system-aarch64",
            &t.qemu,
            "installer QEMU : brew install qemu (ou définir FV_QEMU) ; requis par les VM QEMU existantes",
        ),
        qemu_check(
            "qemu-img",
            &t.qemu_img,
            "fourni avec QEMU : brew install qemu (ou définir FV_QEMU_IMG) ; requis par les VM QEMU existantes",
        ),
        qemu_check(
            FIRMWARE_CODE,
            &t.firmware_code,
            "firmware EDK2 introuvable : brew install qemu (ou définir FV_FIRMWARE_DIR) ; requis par les VM QEMU existantes",
        ),
        qemu_check(
            FIRMWARE_VARS,
            &t.firmware_vars,
            "gabarit de variables UEFI introuvable : brew install qemu (ou définir FV_FIRMWARE_DIR) ; requis par les VM QEMU existantes",
        ),
        DoctorCheck {
            name: "QEMU usbredir (USB capturé, facultatif)".into(),
            ok: true,
            path: t.qemu_usb.clone(),
            hint: t.qemu_usb.is_none().then(|| {
                "non construit : FV_3D_PREFIX=~/.ferrovisor/qemu-3d-usb FV_3D_SEED=~/.ferrovisor/qemu-3d-next \
                 scripts/build-qemu-3d-d3d.sh usbredir qemu launcher (nécessaire pour capturer des appareils \
                 avec pilote macOS)"
                    .into()
            }),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn touch_exec(p: &Path) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "#!/bin/sh\n").unwrap();
        fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn surcharge_par_variables() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        for n in ["qemu-system-aarch64", "qemu-img", "swtpm"] {
            touch_exec(&bin.join(n));
        }
        let fw = d.path().join("fw");
        fs::create_dir_all(&fw).unwrap();
        fs::write(fw.join(FIRMWARE_CODE), "x").unwrap();
        fs::write(fw.join(FIRMWARE_VARS), "x").unwrap();

        let env = |k: &str| -> Option<OsString> {
            match k {
                "FV_QEMU" => Some(bin.join("qemu-system-aarch64").into()),
                "FV_SWTPM" => Some(bin.join("swtpm").into()),
                "FV_FIRMWARE_DIR" => Some(fw.clone().into()),
                "PATH" => Some("".into()),
                _ => None,
            }
        };
        let t = Tools::discover_with(&env);
        assert_eq!(t.qemu, Some(bin.join("qemu-system-aarch64")));
        assert_eq!(t.qemu_img, Some(bin.join("qemu-img")));
        assert_eq!(t.swtpm, Some(bin.join("swtpm")));
        assert_eq!(t.firmware_code, Some(fw.join(FIRMWARE_CODE)));
        assert!(t.resolve().is_ok());
    }

    #[test]
    fn qemu_3d_dans_le_dossier_personnel() {
        let d = tempfile::tempdir().unwrap();
        let q = d.path().join(QEMU_3D_HOME_PATHS[0]);
        touch_exec(&q);
        let home: OsString = d.path().into();
        let env = |k: &str| (k == "HOME").then(|| home.clone());
        assert_eq!(Tools::discover_with(&env).qemu_3d, Some(q));
        let none: OsString = d.path().join("vide").into();
        let env = |k: &str| (k == "HOME" || k == "FV_EXE_DIR").then(|| none.clone());
        assert_eq!(Tools::discover_with(&env).qemu_3d, None);
    }

    #[test]
    fn qemu_usbredir_decouvert_et_exige() {
        let d = tempfile::tempdir().unwrap();
        let q = d.path().join(QEMU_USB_HOME_PATH);
        touch_exec(&q);
        let home: OsString = d.path().into();
        let env = |k: &str| (k == "HOME").then(|| home.clone());
        assert_eq!(Tools::discover_with(&env).qemu_usb, Some(q.clone()));
        let none: OsString = d.path().join("vide").into();
        let env = |k: &str| (k == "HOME").then(|| none.clone());
        assert_eq!(Tools::discover_with(&env).qemu_usb, None);

        let tools = ResolvedTools {
            qemu: "/q".into(),
            qemu_img: "/i".into(),
            swtpm: "/s".into(),
            firmware_code: "/c".into(),
            firmware_vars: "/v".into(),
            qemu_3d: None,
            qemu_usb: Some("/qu".into()),
            ferrovisor_firmware: None,
        };
        let virtio = fv_config::GpuMode::Virtio;
        // sans USB capturé : le QEMU habituel ; avec : celui d'usbredir
        assert_eq!(tools.qemu_for_vm(virtio, false).unwrap(), Path::new("/q"));
        assert_eq!(tools.qemu_for_vm(virtio, true).unwrap(), Path::new("/qu"));
        let sans = ResolvedTools {
            qemu_usb: None,
            ..tools
        };
        let e = sans.qemu_for_vm(virtio, true).unwrap_err().to_string();
        assert!(e.contains("usbredir") && e.contains("redir off"), "{e}");
    }

    #[test]
    fn recherche_dans_path() {
        let d = tempfile::tempdir().unwrap();
        touch_exec(&d.path().join("swtpm"));
        let path: OsString = d.path().into();
        let env = |k: &str| (k == "PATH").then(|| path.clone());
        let t = Tools::discover_with(&env);
        assert_eq!(t.swtpm, Some(d.path().join("swtpm")));
    }

    #[test]
    fn doctor_signale_les_manques() {
        let checks = doctor_for(&Tools::default(), true);
        assert_eq!(checks.len(), 8);
        assert!(checks
            .iter()
            .filter(|c| !c.name.contains("facultatif"))
            .all(|c| !c.ok && c.hint.is_some()));
        let err = Tools::default().resolve().unwrap_err().to_string();
        assert!(err.contains("swtpm"));
    }

    #[test]
    fn doctor_sans_vm_qemu_n_exige_plus_qemu() {
        let checks = doctor_for(&Tools::default(), false);
        let get = |n: &str| checks.iter().find(|c| c.name == n).unwrap();
        for n in [
            "qemu-system-aarch64",
            "qemu-img",
            FIRMWARE_CODE,
            FIRMWARE_VARS,
        ] {
            assert!(get(n).ok, "{n} ne doit pas être exigé");
            assert!(get(n).hint.as_deref().unwrap().contains("aucune VM"));
        }
        // swtpm reste exigé
        assert!(!get("swtpm").ok);
        // avec des VM QEMU, ils sont exigés
        let checks = doctor_for(&Tools::default(), true);
        assert!(!checks.iter().find(|c| c.name == "qemu-img").unwrap().ok);
    }
}
