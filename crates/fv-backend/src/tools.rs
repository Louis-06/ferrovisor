//! Résolution des outils externes de la machine hôte.
//!
//! Outils utilisés par le moteur natif : le TPM de Windows 11 (`fv-tpmd`, ou l'ancien `swtpm` en
//! repli), firmware Ferrovisor, pile 3D (préfixe, voir [`crate::host3d`]), `fv-smbd` ou Samba
//! (`sharing.rs`).
//!
//! Ordre pour le TPM (étape 19l) : `FV_SWTPM` (force l'ancien `swtpm`), `FV_TPMD`, puis `fv-tpmd`
//! à côté de l'exécutable (app : `Contents/MacOS`) et un cran au-dessus (binaires de test), puis
//! `~/.ferrovisor/bin/fv-tpmd` ; **ensuite seulement** l'ancien `swtpm` : `~/.ferrovisor/bin/swtpm`
//! (étape 19g), `Resources` de l'app, `$PATH`. Plus aucun repli silencieux vers `/opt/homebrew` :
//! un `swtpm` de Homebrew trouvé dans le `$PATH` fonctionne encore, mais `fvctl doctor` le signale.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// Commande qui construit et installe le TPM de Ferrovisor (`fv-tpmd`).
pub const HINT_BUILD_TPM: &str = "cargo xtask tpm --install";

/// Nom du démon TPM de Ferrovisor.
pub const TPMD_NAME: &str = "fv-tpmd";

/// Résultat brut de la découverte (chaque outil peut être absent).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tools {
    /// Programme du TPM : `fv-tpmd`, ou à défaut l'ancien `swtpm` (même ligne de commande).
    pub tpm: Option<PathBuf>,
}

impl Tools {
    /// Découvre les outils à partir de l'environnement du processus.
    pub fn discover() -> Self {
        Self::discover_with(&|k| std::env::var_os(k))
    }

    /// Variante testable : `env` fournit les variables d'environnement.
    pub fn discover_with(env: &dyn Fn(&str) -> Option<OsString>) -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(Path::to_path_buf));
        Self::discover_in(env, exe_dir.as_deref())
    }

    /// Comme [`Tools::discover_with`], avec le dossier de l'exécutable courant donné.
    pub fn discover_in(env: &dyn Fn(&str) -> Option<OsString>, exe_dir: Option<&Path>) -> Self {
        let path_dirs: Vec<PathBuf> = env("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        let non_empty = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        Self {
            tpm: non_empty("FV_SWTPM")
                .or_else(|| non_empty("FV_TPMD"))
                .or_else(|| tpmd_candidates(env, exe_dir))
                .or_else(|| swtpm_candidates(env, &path_dirs)),
        }
    }
}

/// Dossier de développement (`FV_DEV_DIR`, sinon `~/.ferrovisor`) d'après l'environnement donné.
pub(crate) fn dev_dir_in(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    fv_net::dev_dir_from(env("FV_DEV_DIR"), env("HOME"))
}

/// `fv-tpmd` : à côté de l'exécutable (app, fvctl), un cran au-dessus (binaires de test), puis
/// `~/.ferrovisor/bin/fv-tpmd`.
fn tpmd_candidates(
    env: &dyn Fn(&str) -> Option<OsString>,
    exe_dir: Option<&Path>,
) -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Some(dir) = exe_dir {
        cands.push(dir.join(TPMD_NAME));
        if let Some(up) = dir.parent() {
            cands.push(up.join(TPMD_NAME));
        }
    }
    if let Some(d) = dev_dir_in(env) {
        cands.push(d.join("bin").join(TPMD_NAME));
    }
    cands.into_iter().find(|p| is_executable(p))
}

/// Ancien `swtpm` (repli) : `~/.ferrovisor/bin/swtpm`, `<Resources>/swtpm` (app :
/// `Contents/MacOS/../Resources`), puis `$PATH`.
fn swtpm_candidates(
    env: &dyn Fn(&str) -> Option<OsString>,
    path_dirs: &[PathBuf],
) -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Some(d) = dev_dir_in(env) {
        cands.push(d.join("bin/swtpm"));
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

/// `Contenu/Resources` de l'app qui contient l'exécutable courant (`None` hors d'une app).
fn app_resources_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let res = exe.parent()?.parent()?.join("Resources");
    res.is_dir().then_some(res)
}

/// Ce programme TPM est-il `fv-tpmd` (et non l'ancien `swtpm`) ?
pub fn is_tpmd(p: &Path) -> bool {
    p.file_name().is_some_and(|n| n == TPMD_NAME)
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
    /// VM historiques `backend:"qemu"` restantes (ancien moteur, jamais démarrées).
    pub legacy_vms: usize,
    /// Au moins une VM utilise la 3D (`gpu = virgl`) : la pile 3D devient exigée.
    pub uses_3d: bool,
}

/// Ce que la machine offre au moteur natif (découvert une fois, injectable dans les tests).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostProbe {
    pub vmm: Option<PathBuf>,
    pub firmware: Option<PathBuf>,
    pub tpm: Option<PathBuf>,
    /// Serveur SMB de Ferrovisor (étape 19k) : exigé.
    pub smbd: Option<PathBuf>,
    /// Samba (repli facultatif, `windows_backend = samba`).
    pub samba: Option<PathBuf>,
    pub prefix_3d: Option<PathBuf>,
    /// Démon réseau `fv-netd`.
    pub netd: Option<PathBuf>,
    /// Relais du canal de l'agent invité.
    pub relay: Option<PathBuf>,
    /// Agent invité Windows (`fv-agent.exe`).
    pub agent_windows: Option<PathBuf>,
    /// Agent invité Linux (`fv-agent-linux`).
    pub agent_linux: Option<PathBuf>,
    /// Paquet du pilote graphique 3D de Windows.
    pub gpu_driver: Option<PathBuf>,
}

impl HostProbe {
    /// Découverte sur cette machine.
    pub fn discover() -> Self {
        Self {
            vmm: crate::native::vmm_binary(),
            firmware: crate::native::native_firmware_dir_for(true),
            tpm: Tools::discover().tpm,
            smbd: crate::sharing::smbd_rust_binary(),
            samba: crate::sharing::SambaTools::locate().map(|t| t.smbd),
            prefix_3d: crate::host3d::prefix_3d(),
            netd: fv_net::client::daemon_binary(),
            relay: crate::common::relay_binary(),
            agent_windows: crate::tools_media::find_agent_exe(),
            agent_linux: crate::tools_media::find_linux_agent(),
            gpu_driver: crate::tools_media::find_gpu_driver_dir(),
        }
    }
}

/// Diagnostic de l'environnement, sans VM historique ni 3D (équivaut à `doctor_with` par défaut).
pub fn doctor() -> Vec<DoctorCheck> {
    doctor_with(&DoctorContext::default())
}

/// Diagnostic de l'environnement : `fv-vmm`, firmware Ferrovisor, `fv-tpmd`, `fv-smbd`, et la
/// pile 3D si une VM l'utilise. Aucun outil du moteur historique n'est listé ; s'il reste des VM
/// de l'ancien moteur, une ligne d'information le dit.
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
            "moteur natif introuvable : il est livré dans l'app (Contents/MacOS) ; en développement, \
             scripts/build-vmm.sh (installé dans ~/.ferrovisor/bin) ou FV_VMM",
        ),
        check(
            "firmware Ferrovisor",
            &h.firmware,
            "introuvable : il est livré dans l'app (Contents/Resources/firmware) ; en développement, \
             scripts/build-firmware.sh (installé dans ~/.ferrovisor/firmware)",
        ),
        check(
            "fv-tpmd",
            &h.tpm,
            &format!("construire le TPM : {HINT_BUILD_TPM} (ou définir FV_TPMD)"),
        ),
        check(
            "fv-smbd",
            &h.smbd,
            "serveur SMB introuvable : il est livré dans l'app (Contents/MacOS) ; en développement, \
             cargo build --release -p fv-smbd (ou cargo xtask app) ; FV_SMBD pour un autre emplacement",
        ),
        check(
            "fv-netd",
            &h.netd,
            "démon réseau introuvable : il est livré dans l'app (Contents/MacOS) ; en développement, \
             cargo build --release -p fv-net (ou cargo xtask app) ; FV_NETD pour un autre emplacement",
        ),
        check(
            "relais d'agent",
            &h.relay,
            "fv-agent-relay introuvable : il est livré dans l'app (Contents/MacOS) ; en développement, \
             cargo build --release -p fv-agent-relay ; FV_AGENT_RELAY pour un autre emplacement",
        ),
        check(
            "agent invité Windows",
            &h.agent_windows,
            "fv-agent.exe introuvable : il est livré dans l'app (Contents/Resources) ; en développement, \
             cargo xtask guest-win ; FV_AGENT_EXE pour un autre emplacement",
        ),
        check(
            "agent invité Linux",
            &h.agent_linux,
            "fv-agent-linux introuvable : il est livré dans l'app (Contents/Resources) ; en développement, \
             cargo xtask guest-linux ; FV_AGENT_LINUX pour un autre emplacement",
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
    // L'ancien `swtpm` fonctionne encore (même protocole, même état), mais dépend de glib : le
    // dire. Celui de Homebrew est en plus un binaire précompilé par un tiers.
    if let Some(c) = v.iter_mut().find(|c| c.name == "fv-tpmd") {
        if let Some(p) = c.path.as_deref().filter(|p| !is_tpmd(p)) {
            c.hint = Some(if is_homebrew_swtpm(p) {
                format!(
                    "swtpm de Homebrew : lancer {HINT_BUILD_TPM} (binaire précompilé par un tiers)"
                )
            } else {
                format!("ancien swtpm (dépend de glib) : lancer {HINT_BUILD_TPM} pour installer fv-tpmd")
            });
        }
    }
    // Pile 3D et pilote graphique 3D de Windows : exigés seulement si une VM utilise la 3D ;
    // sinon simple information quand ils manquent (le bandeau « outils manquants » reste muet).
    let optional = |name: &str, path: &Option<PathBuf>, hint: String| {
        let mut c = check(name, path, &hint);
        if !ctx.uses_3d {
            c.ok = true;
        }
        c
    };
    v.push(optional(
        "pile 3D",
        &h.prefix_3d,
        format!(
            "absente : {} (exigée par les VM en 3D)",
            crate::host3d::HINT_3D_STACK
        ),
    ));
    v.push(optional(
        "pilote 3D de Windows",
        &h.gpu_driver,
        "paquet viogpu3d-arm64 introuvable : il est livré dans l'app (Contents/Resources) ; \
         en développement, scripts/build-viogpu3d.sh ; FV_GPU_DRIVER_DIR (exigé par les VM Windows en 3D)"
            .to_string(),
    ));
    if ctx.legacy_vms > 0 {
        v.push(DoctorCheck {
            name: format!("VM de l'ancien moteur : {}", ctx.legacy_vms),
            // Information : une VM de l'ancien moteur n'est pas un outil manquant.
            ok: true,
            path: None,
            hint: Some(
                "ces VM ne démarrent plus ; les convertir avec la version 1.0.0-alpha.1 : \
                 fvctl convert-backend NOM --to native"
                    .into(),
            ),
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
        "fv-tpmd" => Some(HINT_BUILD_TPM),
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

    fn env_of<'a>(vars: &'a [(&'a str, OsString)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |k| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone())
    }

    #[test]
    fn surcharge_par_variable() {
        let d = tempfile::tempdir().unwrap();
        let swtpm = d.path().join("bin/swtpm");
        let tpmd = d.path().join("bin/fv-tpmd");
        touch_exec(&swtpm);
        touch_exec(&tpmd);
        // FV_SWTPM force l'ancien binaire, même si fv-tpmd existe.
        let vars = [
            ("FV_SWTPM", swtpm.clone().into()),
            ("FV_TPMD", tpmd.clone().into()),
            ("PATH", "".into()),
        ];
        assert_eq!(
            Tools::discover_in(&env_of(&vars), None).tpm,
            Some(swtpm.clone())
        );
        // FV_TPMD seul.
        let vars = [("FV_TPMD", tpmd.clone().into()), ("PATH", "".into())];
        assert_eq!(Tools::discover_in(&env_of(&vars), None).tpm, Some(tpmd));
    }

    #[test]
    fn recherche_de_l_ancien_swtpm_dans_path() {
        let d = tempfile::tempdir().unwrap();
        touch_exec(&d.path().join("swtpm"));
        let vars = [("PATH", d.path().into())];
        let t = Tools::discover_in(&env_of(&vars), None);
        assert_eq!(t.tpm, Some(d.path().join("swtpm")));
    }

    #[test]
    fn ordre_variable_tpmd_puis_swtpm() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let exe_dir = d.path().join("app/Contents/MacOS");
        let res = d.path().join("res");
        let pathdir = d.path().join("pathdir");
        let vars = [
            ("HOME", home.clone().into()),
            ("FV_RESOURCES_DIR", res.clone().into()),
            ("PATH", pathdir.clone().into()),
        ];
        let env = env_of(&vars);
        let find = || Tools::discover_in(&env, Some(&exe_dir)).tpm;
        // Ancien swtpm seul : PATH, puis Resources, puis ~/.ferrovisor/bin/swtpm.
        let (p, r, h) = (
            pathdir.join("swtpm"),
            res.join("swtpm"),
            home.join(".ferrovisor/bin/swtpm"),
        );
        touch_exec(&p);
        assert_eq!(find(), Some(p.clone()));
        touch_exec(&r);
        assert_eq!(find(), Some(r.clone()));
        touch_exec(&h);
        assert_eq!(find(), Some(h.clone()));
        // fv-tpmd passe devant tous les swtpm : ~/.ferrovisor/bin, puis l'app.
        let home_tpmd = home.join(".ferrovisor/bin/fv-tpmd");
        touch_exec(&home_tpmd);
        assert_eq!(find(), Some(home_tpmd.clone()));
        let app_tpmd = exe_dir.join("fv-tpmd");
        touch_exec(&app_tpmd);
        assert_eq!(find(), Some(app_tpmd.clone()));
        assert!(is_tpmd(&app_tpmd) && !is_tpmd(&h));
        // Binaires de test : un cran au-dessus du dossier de l'exécutable.
        let up = d.path().join("app/Contents/fv-tpmd");
        fs::remove_file(&app_tpmd).unwrap();
        touch_exec(&up);
        assert_eq!(find(), Some(up));
    }

    #[test]
    fn plus_de_repli_silencieux_vers_homebrew() {
        // Ni variable, ni ~/.ferrovisor, ni PATH : rien, même si /opt/homebrew/bin/swtpm existe.
        let d = tempfile::tempdir().unwrap();
        let vars = [
            ("HOME", d.path().into()),
            ("FV_RESOURCES_DIR", d.path().join("absent").into()),
            ("PATH", "".into()),
        ];
        assert_eq!(Tools::discover_in(&env_of(&vars), None).tpm, None);
    }

    #[test]
    fn doctor_tpm_ne_conseille_plus_brew() {
        let checks = doctor_for(&HostProbe::default(), &DoctorContext::default());
        let c = checks.iter().find(|c| c.name == "fv-tpmd").unwrap();
        let hint = c.hint.as_deref().unwrap();
        assert!(hint.contains("cargo xtask tpm --install"), "{hint}");
        assert!(!hint.contains("brew"), "{hint}");
    }

    #[test]
    fn doctor_avertit_pour_un_ancien_swtpm() {
        let h = HostProbe {
            tpm: Some("/opt/homebrew/bin/swtpm".into()),
            ..HostProbe::default()
        };
        let checks = doctor_for(&h, &DoctorContext::default());
        let c = checks.iter().find(|c| c.name == "fv-tpmd").unwrap();
        assert!(c.ok, "il fonctionne encore");
        let hint = c.hint.as_deref().unwrap();
        assert!(hint.contains("Homebrew") && hint.contains("cargo xtask tpm --install"));
        // L'ancien swtpm de ~/.ferrovisor : avertissement (glib), pas de mention de Homebrew.
        let h = HostProbe {
            tpm: Some("/Users/x/.ferrovisor/bin/swtpm".into()),
            ..HostProbe::default()
        };
        let checks = doctor_for(&h, &DoctorContext::default());
        let c = checks.iter().find(|c| c.name == "fv-tpmd").unwrap();
        let hint = c.hint.as_deref().unwrap();
        assert!(
            c.ok && hint.contains("glib") && !hint.contains("Homebrew"),
            "{hint}"
        );
        // fv-tpmd : aucun avertissement.
        let h = HostProbe {
            tpm: Some("/Users/x/.ferrovisor/bin/fv-tpmd".into()),
            ..HostProbe::default()
        };
        let checks = doctor_for(&h, &DoctorContext::default());
        let c = checks.iter().find(|c| c.name == "fv-tpmd").unwrap();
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
        assert_eq!(
            names,
            [
                "fv-vmm",
                "firmware Ferrovisor",
                "fv-tpmd",
                "fv-smbd",
                "fv-netd",
                "relais d'agent",
                "agent invité Windows",
                "agent invité Linux",
                "pile 3D",
                "pilote 3D de Windows",
            ]
        );
        // Tout manque : les composants de base sont exigés, la 3D reste facultative sans VM 3D.
        for c in &checks {
            let facultatif = c.name == "pile 3D" || c.name == "pilote 3D de Windows";
            assert_eq!(c.ok, facultatif, "{}", c.name);
            assert!(c.hint.is_some(), "{}", c.name);
        }
        let texte = format!("{checks:?}").to_lowercase();
        assert!(!texte.contains("qemu"), "{texte}");
        // Tout présent : tout est en ordre.
        let p = |s: &str| Some(PathBuf::from(s));
        let h = HostProbe {
            vmm: p("/x/fv-vmm"),
            firmware: p("/x/fw"),
            tpm: p("/x/fv-tpmd"),
            smbd: p("/x/fv-smbd"),
            netd: p("/x/fv-netd"),
            relay: p("/x/fv-agent-relay"),
            agent_windows: p("/x/fv-agent.exe"),
            agent_linux: p("/x/fv-agent-linux"),
            ..HostProbe::default()
        };
        assert!(doctor_for(&h, &DoctorContext::default())
            .iter()
            .all(|c| c.ok));
    }

    #[test]
    fn doctor_pile_3d_seulement_si_une_vm_l_utilise() {
        let h = HostProbe::default();
        let sans = doctor_for(&h, &DoctorContext::default());
        assert!(
            sans.iter().find(|c| c.name == "pile 3D").unwrap().ok,
            "facultative sans VM 3D"
        );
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
            tpm: p.clone(),
            smbd: p.clone(),
            netd: p.clone(),
            relay: p.clone(),
            agent_windows: p.clone(),
            agent_linux: p,
            ..HostProbe::default()
        };
        let checks = doctor_for(&h, &ctx);
        let c = checks.last().unwrap();
        assert_eq!(c.name, "VM de l'ancien moteur : 2");
        assert!(c.ok, "information, pas un outil manquant");
        assert!(c.hint.as_deref().unwrap().contains("convert-backend"));
        assert!(checks.iter().all(|c| c.ok));
    }
    #[test]
    fn commande_des_outils_manquants() {
        // Installable par Homebrew.
        assert_eq!(missing_tools_command(&["smbd"]), "brew install samba");
        // Étape 19g : plus de `brew install` pour le TPM.
        assert_eq!(
            missing_tools_command(&["fv-tpmd", "smbd"]),
            "brew install samba ; cargo xtask tpm --install"
        );
        assert!(!missing_tools_command(&["fv-tpmd"]).contains("brew"));
        // Outils construits par Ferrovisor.
        assert_eq!(
            missing_tools_command(&["fv-vmm", "firmware Ferrovisor"]),
            "scripts/build-vmm.sh ; scripts/build-firmware.sh"
        );
        assert_eq!(
            missing_tools_command(&["fv-tpmd", "pile 3D"]),
            "cargo xtask tpm --install ; scripts/build-3d-stack.sh"
        );
        // Aucun outil de l'ancien moteur n'est réclamé.
        let tout = [
            "fv-vmm",
            "firmware Ferrovisor",
            "fv-tpmd",
            "smbd",
            "pile 3D",
        ];
        assert!(!missing_tools_command(&tout).to_lowercase().contains("qemu"));
        assert_eq!(missing_tools_command::<&str>(&[]), "");
    }
}
