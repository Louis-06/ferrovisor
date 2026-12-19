//! Résolution des outils externes.
//!
//! Deux familles (étape 17a du retrait de QEMU) :
//! - **outils hôte communs**, utilisés par le moteur natif : `swtpm`, firmware Ferrovisor, pile 3D
//!   (préfixe, voir [`crate::host3d`]), Samba (`sharing.rs`) ;
//! - **outils QEMU**, réservés aux VM QEMU existantes : `qemu-system-aarch64`, `qemu-img`,
//!   firmware EDK2 de Homebrew et QEMU 3D. Ils disparaîtront en 17j.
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
        match (qemu, qemu_img, swtpm, firmware_code, firmware_vars) {
            (Some(qemu), Some(qemu_img), Some(swtpm), Some(firmware_code), Some(firmware_vars)) => {
                Ok(ResolvedTools {
                    qemu,
                    qemu_img,
                    swtpm,
                    firmware_code,
                    firmware_vars,
                    qemu_3d,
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

/// Ce que le diagnostic doit savoir des VM de l'utilisateur.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DoctorContext {
    /// VM historiques `backend:"qemu"` restantes (« à migrer », jamais démarrées).
    pub legacy_vms: usize,
    /// Au moins une VM utilise la 3D (`gpu = virgl`) : la pile 3D devient exigée.
    pub uses_3d: bool,
}

/// Ce que la machine offre au moteur natif (découvert une fois, injectable dans les tests).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostProbe {
    pub vmm: Option<PathBuf>,
    pub firmware: Option<PathBuf>,
    pub swtpm: Option<PathBuf>,
    pub smbd: Option<PathBuf>,
    pub prefix_3d: Option<PathBuf>,
}

impl HostProbe {
    /// Découverte sur cette machine.
    pub fn discover() -> Self {
        Self {
            vmm: crate::native::vmm_binary(),
            firmware: crate::native::native_firmware_dir_for(true),
            swtpm: Tools::discover().swtpm,
            smbd: crate::sharing::SambaTools::locate().map(|t| t.smbd),
            prefix_3d: crate::host3d::prefix_3d(),
        }
    }
}

/// Diagnostic de l'environnement, sans VM historique ni 3D (équivaut à `doctor_with` par défaut).
pub fn doctor() -> Vec<DoctorCheck> {
    doctor_with(&DoctorContext::default())
}

/// Diagnostic de l'environnement : `fv-vmm`, firmware Ferrovisor, `swtpm`, `smbd` (Samba), et la
/// pile 3D si une VM l'utilise. Aucun outil du moteur historique n'est listé ; s'il reste des VM
/// « à migrer », une ligne d'information le dit.
pub fn doctor_with(ctx: &DoctorContext) -> Vec<DoctorCheck> {
    doctor_for(&HostProbe::discover(), ctx)
}

fn doctor_for(h: &HostProbe, ctx: &DoctorContext) -> Vec<DoctorCheck> {
    let check = |name: &str, path: &Option<PathBuf>, hint: &str| DoctorCheck {
        name: name.to_string(),
        ok: path.is_some(),
        path: path.clone(),
        hint: path.is_none().then(|| hint.to_string()),
    };
    let mut v = vec![
        check(
            "fv-vmm",
            &h.vmm,
            "moteur natif introuvable : scripts/build-vmm.sh (installé dans ~/.ferrovisor/bin) ou FV_VMM",
        ),
        check(
            "firmware Ferrovisor",
            &h.firmware,
            "non construit : scripts/build-firmware.sh (installé dans ~/.ferrovisor/firmware)",
        ),
        check(
            "swtpm",
            &h.swtpm,
            "installer swtpm : brew install swtpm (ou définir FV_SWTPM)",
        ),
        check(
            "smbd",
            &h.smbd,
            "installer Samba : brew install samba (dossier partagé)",
        ),
    ];
    if ctx.uses_3d {
        v.push(check(
            "pile 3D",
            &h.prefix_3d,
            &format!(
                "absente : {} (une VM utilise la 3D)",
                crate::host3d::HINT_3D_STACK
            ),
        ));
    }
    if ctx.legacy_vms > 0 {
        v.push(DoctorCheck {
            name: format!("VM à migrer : {}", ctx.legacy_vms),
            // Information : une VM à migrer n'est pas un outil manquant.
            ok: true,
            path: None,
            hint: Some("fvctl convert-backend NOM --to native (ces VM ne démarrent plus)".into()),
        });
    }
    v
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
    fn recherche_dans_path() {
        let d = tempfile::tempdir().unwrap();
        touch_exec(&d.path().join("swtpm"));
        let path: OsString = d.path().into();
        let env = |k: &str| (k == "PATH").then(|| path.clone());
        let t = Tools::discover_with(&env);
        assert_eq!(t.swtpm, Some(d.path().join("swtpm")));
    }

    #[test]
    fn doctor_liste_les_outils_du_moteur_natif_et_aucun_outil_qemu() {
        let checks = doctor_for(&HostProbe::default(), &DoctorContext::default());
        let names: Vec<&str> = checks.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["fv-vmm", "firmware Ferrovisor", "swtpm", "smbd"]);
        assert!(checks.iter().all(|c| !c.ok && c.hint.is_some()));
        let texte = format!("{checks:?}").to_lowercase();
        assert!(!texte.contains("qemu"), "{texte}");
        // Tout présent : tout est en ordre.
        let p = |s: &str| Some(PathBuf::from(s));
        let h = HostProbe {
            vmm: p("/x/fv-vmm"),
            firmware: p("/x/fw"),
            swtpm: p("/x/swtpm"),
            smbd: p("/x/smbd"),
            prefix_3d: None,
        };
        assert!(doctor_for(&h, &DoctorContext::default())
            .iter()
            .all(|c| c.ok));
        let err = Tools::default().resolve().unwrap_err().to_string();
        assert!(err.contains("swtpm"));
    }

    #[test]
    fn doctor_pile_3d_seulement_si_une_vm_l_utilise() {
        let h = HostProbe::default();
        let sans = doctor_for(&h, &DoctorContext::default());
        assert!(sans.iter().all(|c| c.name != "pile 3D"));
        let avec = doctor_for(
            &h,
            &DoctorContext {
                uses_3d: true,
                ..Default::default()
            },
        );
        let c = avec.iter().find(|c| c.name == "pile 3D").unwrap();
        assert!(!c.ok, "exigée quand une VM l'utilise");
        let h = HostProbe {
            prefix_3d: Some("/x/3d".into()),
            ..HostProbe::default()
        };
        let avec = doctor_for(
            &h,
            &DoctorContext {
                uses_3d: true,
                ..Default::default()
            },
        );
        assert!(avec.iter().find(|c| c.name == "pile 3D").unwrap().ok);
    }

    #[test]
    fn doctor_signale_les_vm_a_migrer_sans_echec() {
        let ctx = DoctorContext {
            legacy_vms: 2,
            uses_3d: false,
        };
        let p = Some(PathBuf::from("/x"));
        let h = HostProbe {
            vmm: p.clone(),
            firmware: p.clone(),
            swtpm: p.clone(),
            smbd: p,
            prefix_3d: None,
        };
        let checks = doctor_for(&h, &ctx);
        let c = checks.last().unwrap();
        assert_eq!(c.name, "VM à migrer : 2");
        assert!(c.ok, "information, pas un outil manquant");
        assert!(c.hint.as_deref().unwrap().contains("convert-backend"));
        assert!(checks.iter().all(|c| c.ok));
    }
}
