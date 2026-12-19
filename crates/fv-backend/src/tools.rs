//! Résolution des outils externes de la machine hôte.
//!
//! Outils utilisés par le moteur natif : `swtpm` (TPM de Windows 11), firmware Ferrovisor, pile 3D
//! (préfixe, voir [`crate::host3d`]), Samba (`sharing.rs`).
//!
//! Ordre : variable d'environnement, puis `$PATH`, puis `/opt/homebrew`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Serialize;

const HOMEBREW_PREFIX: &str = "/opt/homebrew";

/// Résultat brut de la découverte (chaque outil peut être absent).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tools {
    pub swtpm: Option<PathBuf>,
}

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
        Self {
            swtpm: non_empty("FV_SWTPM").or_else(|| find_binary("swtpm", &path_dirs)),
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
    fn surcharge_par_variable() {
        let d = tempfile::tempdir().unwrap();
        let swtpm = d.path().join("bin/swtpm");
        touch_exec(&swtpm);
        let sw: OsString = swtpm.clone().into();
        let env = |k: &str| match k {
            "FV_SWTPM" => Some(sw.clone()),
            "PATH" => Some("".into()),
            _ => None,
        };
        assert_eq!(Tools::discover_with(&env).swtpm, Some(swtpm));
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
