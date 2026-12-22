//! Résolution des outils externes de la machine hôte.
//!
//! Outils utilisés par le moteur natif : `swtpm` (TPM de Windows 11), firmware Ferrovisor, pile 3D
//! (préfixe, voir [`crate::host3d`]), `fv-smbd` ou Samba (`sharing.rs`).
//!
//! Ordre pour `swtpm` (étape 19g) : `FV_SWTPM`, puis `~/.ferrovisor/bin/swtpm` (construit par
//! `cargo xtask tpm --install`), puis les `Resources` de l'app (à côté de l'exécutable), puis
//! `$PATH`. Plus aucun repli silencieux vers `/opt/homebrew` : un `swtpm` de Homebrew trouvé dans
//! le `$PATH` fonctionne encore, mais `fvctl doctor` le signale.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// Commande qui construit et installe le `swtpm` de Ferrovisor.
pub const HINT_BUILD_SWTPM: &str = "cargo xtask tpm --install";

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
            swtpm: non_empty("FV_SWTPM").or_else(|| swtpm_candidates(env, &path_dirs)),
        }
    }
}

/// `~/.ferrovisor/bin/swtpm`, `<Resources>/swtpm` (app : `Contents/MacOS/../Resources`), puis `$PATH`.
fn swtpm_candidates(
    env: &dyn Fn(&str) -> Option<OsString>,
    path_dirs: &[PathBuf],
) -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Some(home) = env("HOME").filter(|h| !h.is_empty()) {
        cands.push(PathBuf::from(home).join(".ferrovisor/bin/swtpm"));
    }
    if let Some(res) = env("FV_RESOURCES_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(app_resources_dir)
    {
        cands.push(res.join("swtpm"));
    }
    cands.extend(path_dirs.iter().map(|d| d.join("swtpm")));
    cands.into_iter().find(|p| is_executable(p))
}

/// `Contents/Resources` de l'app qui contient l'exécutable courant (`None` hors d'une app).
fn app_resources_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let res = exe.parent()?.parent()?.join("Resources");
    res.is_dir().then_some(res)
}

/// Ce `swtpm` vient-il de Homebrew (bouteille précompilée par un tiers) ?
pub fn is_homebrew_swtpm(p: &Path) -> bool {
    let s = p.to_string_lossy();
    s.starts_with("/opt/homebrew/")
        || s.starts_with("/usr/local/Cellar/")
        || s.starts_with("/usr/local/opt/")
        || s.contains("/Cellar/")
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
    /// Serveur SMB de Ferrovisor (étape 19k) : exigé.
    pub smbd: Option<PathBuf>,
    /// Samba (repli facultatif, `windows_backend = samba`).
    pub samba: Option<PathBuf>,
    pub prefix_3d: Option<PathBuf>,
}

impl HostProbe {
    /// Découverte sur cette machine.
    pub fn discover() -> Self {
        Self {
            vmm: crate::native::vmm_binary(),
            firmware: crate::native::native_firmware_dir_for(true),
            swtpm: Tools::discover().swtpm,
            smbd: crate::sharing::smbd_rust_binary(),
            samba: crate::sharing::SambaTools::locate().map(|t| t.smbd),
            prefix_3d: crate::host3d::prefix_3d(),
        }
    }
}

/// Diagnostic de l'environnement, sans VM historique ni 3D (équivaut à `doctor_with` par défaut).
pub fn doctor() -> Vec<DoctorCheck> {
    doctor_with(&DoctorContext::default())
}

/// Diagnostic de l'environnement : `fv-vmm`, firmware Ferrovisor, `swtpm`, `fv-smbd`, et la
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
            &format!("construire swtpm : {HINT_BUILD_SWTPM} (ou définir FV_SWTPM)"),
        ),
        check(
            "fv-smbd",
            &h.smbd,
            "serveur SMB introuvable : cargo build --release -p fv-smbd (ou cargo xtask app) ; \
             FV_SMBD pour un autre emplacement",
        ),
    ];
    // Samba n'est plus exigé : seulement signalé quand il est là (repli `windows_backend = samba`).
    if let Some(p) = &h.samba {
        v.push(DoctorCheck {
            name: "Samba (repli facultatif)".into(),
            ok: true,
            path: Some(p.clone()),
            hint: None,
        });
    }
    // Un `swtpm` de Homebrew fonctionne, mais c'est un binaire précompilé par un tiers : avertir.
    if let Some(c) = v.iter_mut().find(|c| c.name == "swtpm") {
        if c.path.as_deref().is_some_and(is_homebrew_swtpm) {
            c.hint = Some(format!(
                "swtpm de Homebrew : lancer {HINT_BUILD_SWTPM} (binaire précompilé par un tiers)"
            ));
        }
    }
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

/// Paquet Homebrew d'un outil du diagnostic (`None` : pas un paquet Homebrew). Depuis l'étape 17h,
/// seul `smbd` (fourni par `samba`) s'installe ainsi.
fn brew_package(name: &str) -> Option<&'static str> {
    (name == "smbd").then_some("samba")
}

/// Commande de construction d'un outil du diagnostic (`None` : aucune).
fn build_command(name: &str) -> Option<&'static str> {
    match name {
        "fv-vmm" => Some("scripts/build-vmm.sh"),
        "swtpm" => Some(HINT_BUILD_SWTPM),
        "firmware Ferrovisor" => Some("scripts/build-firmware.sh"),
        "pile 3D" => Some("scripts/build-3d-stack.sh"),
        _ => None,
    }
}

/// Commande(s) à copier pour les outils manquants du diagnostic (noms de [`DoctorCheck`]) : le
/// `brew install` d'abord, puis les commandes de construction, séparés par « ; ». Vide si rien
/// d'installable. Utilisée par le bandeau « Outils manquants » de l'app et par `fvctl doctor`.
pub fn missing_tools_command<S: AsRef<str>>(missing: &[S]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let packages: Vec<&str> = missing
        .iter()
        .filter_map(|n| brew_package(n.as_ref()))
        .collect();
    if !packages.is_empty() {
        parts.push(format!("brew install {}", packages.join(" ")));
    }
    parts.extend(
        missing
            .iter()
            .filter_map(|n| build_command(n.as_ref()))
            .map(String::from),
    );
    parts.join(" ; ")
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
    fn ordre_variable_puis_ferrovisor_puis_resources_puis_path() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let res = d.path().join("res");
        let pathdir = d.path().join("pathdir");
        let (h, r, p) = (
            home.join(".ferrovisor/bin/swtpm"),
            res.join("swtpm"),
            pathdir.join("swtpm"),
        );
        let env_var = d.path().join("env/swtpm");
        let home_os: OsString = home.clone().into();
        let res_os: OsString = res.clone().into();
        let path_os: OsString = pathdir.clone().into();
        let env_os: OsString = env_var.clone().into();
        let with_env = std::cell::Cell::new(false);
        let env = |k: &str| match k {
            "HOME" => Some(home_os.clone()),
            "FV_RESOURCES_DIR" => Some(res_os.clone()),
            "PATH" => Some(path_os.clone()),
            "FV_SWTPM" if with_env.get() => Some(env_os.clone()),
            _ => None,
        };
        touch_exec(&p);
        assert_eq!(Tools::discover_with(&env).swtpm, Some(p.clone()));
        touch_exec(&r);
        assert_eq!(Tools::discover_with(&env).swtpm, Some(r.clone()));
        touch_exec(&h);
        assert_eq!(Tools::discover_with(&env).swtpm, Some(h.clone()));
        with_env.set(true);
        assert_eq!(Tools::discover_with(&env).swtpm, Some(env_var));
    }

    #[test]
    fn plus_de_repli_silencieux_vers_homebrew() {
        // Ni FV_SWTPM, ni ~/.ferrovisor, ni PATH : rien, même si /opt/homebrew/bin/swtpm existe.
        let d = tempfile::tempdir().unwrap();
        let home: OsString = d.path().into();
        let env = |k: &str| match k {
            "HOME" => Some(home.clone()),
            "FV_RESOURCES_DIR" => Some(d.path().join("absent").into()),
            "PATH" => Some("".into()),
            _ => None,
        };
        assert_eq!(Tools::discover_with(&env).swtpm, None);
    }

    #[test]
    fn doctor_swtpm_ne_conseille_plus_brew() {
        let checks = doctor_for(&HostProbe::default(), &DoctorContext::default());
        let c = checks.iter().find(|c| c.name == "swtpm").unwrap();
        let hint = c.hint.as_deref().unwrap();
        assert!(hint.contains("cargo xtask tpm --install"), "{hint}");
        assert!(!hint.contains("brew"), "{hint}");
    }

    #[test]
    fn doctor_avertit_pour_un_swtpm_de_homebrew() {
        let h = HostProbe {
            swtpm: Some("/opt/homebrew/bin/swtpm".into()),
            ..HostProbe::default()
        };
        let checks = doctor_for(&h, &DoctorContext::default());
        let c = checks.iter().find(|c| c.name == "swtpm").unwrap();
        assert!(c.ok, "il fonctionne encore");
        let hint = c.hint.as_deref().unwrap();
        assert!(hint.contains("Homebrew") && hint.contains("cargo xtask tpm --install"));
        // Celui de ~/.ferrovisor : aucun avertissement.
        let h = HostProbe {
            swtpm: Some("/Users/x/.ferrovisor/bin/swtpm".into()),
            ..HostProbe::default()
        };
        let checks = doctor_for(&h, &DoctorContext::default());
        let c = checks.iter().find(|c| c.name == "swtpm").unwrap();
        assert!(c.ok && c.hint.is_none());
        assert!(is_homebrew_swtpm(Path::new(
            "/opt/homebrew/Cellar/swtpm/0.10.2_1/bin/swtpm"
        )));
        assert!(!is_homebrew_swtpm(Path::new("/usr/bin/swtpm")));
    }

    #[test]
    fn doctor_liste_les_outils_du_moteur_natif_et_aucun_outil_qemu() {
        let checks = doctor_for(&HostProbe::default(), &DoctorContext::default());
        let names: Vec<&str> = checks.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["fv-vmm", "firmware Ferrovisor", "swtpm", "fv-smbd"]);
        assert!(checks.iter().all(|c| !c.ok && c.hint.is_some()));
        let texte = format!("{checks:?}").to_lowercase();
        assert!(!texte.contains("qemu"), "{texte}");
        // Tout présent : tout est en ordre.
        let p = |s: &str| Some(PathBuf::from(s));
        let h = HostProbe {
            vmm: p("/x/fv-vmm"),
            firmware: p("/x/fw"),
            swtpm: p("/x/swtpm"),
            smbd: p("/x/fv-smbd"),
            samba: None,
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
            samba: None,
            prefix_3d: None,
        };
        let checks = doctor_for(&h, &ctx);
        let c = checks.last().unwrap();
        assert_eq!(c.name, "VM à migrer : 2");
        assert!(c.ok, "information, pas un outil manquant");
        assert!(c.hint.as_deref().unwrap().contains("convert-backend"));
        assert!(checks.iter().all(|c| c.ok));
    }
    #[test]
    fn commande_des_outils_manquants() {
        // Installable par Homebrew.
        assert_eq!(missing_tools_command(&["smbd"]), "brew install samba");
        // Étape 19g : plus de `brew install swtpm`.
        assert_eq!(
            missing_tools_command(&["swtpm", "smbd"]),
            "brew install samba ; cargo xtask tpm --install"
        );
        assert!(!missing_tools_command(&["swtpm"]).contains("brew"));
        // Outils construits par Ferrovisor.
        assert_eq!(
            missing_tools_command(&["fv-vmm", "firmware Ferrovisor"]),
            "scripts/build-vmm.sh ; scripts/build-firmware.sh"
        );
        assert_eq!(
            missing_tools_command(&["swtpm", "pile 3D"]),
            "cargo xtask tpm --install ; scripts/build-3d-stack.sh"
        );
        // Aucun outil de l'ancien moteur n'est réclamé.
        let tout = ["fv-vmm", "firmware Ferrovisor", "swtpm", "smbd", "pile 3D"];
        assert!(!missing_tools_command(&tout).to_lowercase().contains("qemu"));
        assert_eq!(missing_tools_command::<&str>(&[]), "");
    }
}
