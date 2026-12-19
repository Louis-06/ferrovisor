//! Pile 3D de l'hôte (virglrenderer, serveur de rendu, DXMT) : un **préfixe**, indépendant de QEMU.
//!
//! Le moteur natif charge `<préfixe>/lib/libvirglrenderer.1.dylib` et lance
//! `<préfixe>/libexec/virgl_render_server`. Il ne cherche plus le lanceur `qemu-system-aarch64-d3d`
//! (étape 17a du retrait de QEMU).
//!
//! Ordre de recherche :
//! 1. `FV_3D_PREFIX` (pris tel quel, même s'il n'existe pas : l'erreur dira ce qui manque) ;
//! 2. `FV_QEMU_3D` (repli de compatibilité : le préfixe est deux niveaux au-dessus du lanceur) ;
//! 3. `~/.ferrovisor/3d` ;
//! 4. dans l'app : `Contents/Resources/3d`, puis `Contents/Resources/qemu-3d` ;
//! 5. repli provisoire, tant que la pile n'est pas relogée (17c) : `~/.ferrovisor/qemu-3d-next`,
//!    puis `~/Library/Application Support/Ferrovisor/qemu-3d-next`.
//!
//! Pour les points 3 à 5, le dossier doit exister.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Préfixe par défaut de la pile 3D, relatif au dossier personnel.
pub const PREFIX_3D_HOME: &str = ".ferrovisor/3d";
/// Préfixes de repli (anciens emplacements, construits par `scripts/build-qemu-3d-d3d.sh`).
const PREFIX_3D_FALLBACKS: [&str; 2] = [
    ".ferrovisor/qemu-3d-next",
    "Library/Application Support/Ferrovisor/qemu-3d-next",
];
/// Dossiers dans l'app (`Contents/Resources`), relatifs au dossier de l'exécutable.
const PREFIX_3D_BUNDLE: [&str; 2] = ["../Resources/3d", "../Resources/qemu-3d"];

/// Texte d'aide commun : où trouver ou construire la pile 3D aujourd'hui.
pub const HINT_3D_STACK: &str =
    "construisez-la avec scripts/build-qemu-3d-d3d.sh (elle s'installe \
dans ~/.ferrovisor/qemu-3d-next, repli provisoire du préfixe ~/.ferrovisor/3d) ou indiquez son \
préfixe avec FV_3D_PREFIX";

/// Préfixe de la pile 3D d'après l'environnement du processus.
pub fn prefix_3d() -> Option<PathBuf> {
    prefix_3d_with(&|k| std::env::var_os(k))
}

/// Variante testable : `env` fournit les variables d'environnement.
pub fn prefix_3d_with(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let non_empty = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(p) = non_empty("FV_3D_PREFIX") {
        return Some(p);
    }
    if let Some(prefix) = non_empty("FV_QEMU_3D")
        .as_deref()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(Path::to_path_buf)
    {
        return Some(prefix);
    }
    let home = non_empty("HOME");
    let exe_dir = non_empty("FV_EXE_DIR").or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
    });
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(h) = &home {
        candidates.push(h.join(PREFIX_3D_HOME));
    }
    if let Some(e) = &exe_dir {
        candidates.extend(PREFIX_3D_BUNDLE.iter().map(|r| e.join(r)));
    }
    if let Some(h) = &home {
        candidates.extend(PREFIX_3D_FALLBACKS.iter().map(|r| h.join(r)));
    }
    candidates.into_iter().find(|p| p.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn env_of<'a>(vars: &'a [(&'a str, OsString)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |k| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone())
    }

    #[test]
    fn variable_prioritaire_meme_inexistante() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join(PREFIX_3D_HOME)).unwrap();
        let vars = [
            ("HOME", d.path().into()),
            ("FV_3D_PREFIX", "/nulle/part".into()),
        ];
        assert_eq!(
            prefix_3d_with(&env_of(&vars)),
            Some(PathBuf::from("/nulle/part"))
        );
    }

    #[test]
    fn defaut_dans_le_dossier_personnel() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(PREFIX_3D_HOME);
        fs::create_dir_all(&p).unwrap();
        // le repli existe aussi : le défaut gagne
        fs::create_dir_all(d.path().join(PREFIX_3D_FALLBACKS[0])).unwrap();
        let vars = [
            ("HOME", d.path().into()),
            ("FV_EXE_DIR", d.path().join("x").into()),
        ];
        assert_eq!(prefix_3d_with(&env_of(&vars)), Some(p));
    }

    #[test]
    fn repli_sur_qemu_3d_next() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(PREFIX_3D_FALLBACKS[0]);
        fs::create_dir_all(&p).unwrap();
        let vars = [
            ("HOME", d.path().into()),
            ("FV_EXE_DIR", d.path().join("x").into()),
        ];
        assert_eq!(prefix_3d_with(&env_of(&vars)), Some(p));
    }

    #[test]
    fn repli_application_support() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(PREFIX_3D_FALLBACKS[1]);
        fs::create_dir_all(&p).unwrap();
        let vars = [
            ("HOME", d.path().into()),
            ("FV_EXE_DIR", d.path().join("x").into()),
        ];
        assert_eq!(prefix_3d_with(&env_of(&vars)), Some(p));
    }

    #[test]
    fn compatibilite_fv_qemu_3d() {
        let vars = [
            ("HOME", "/vide".into()),
            ("FV_QEMU_3D", "/opt/pile/bin/qemu-system-aarch64-d3d".into()),
        ];
        assert_eq!(
            prefix_3d_with(&env_of(&vars)),
            Some(PathBuf::from("/opt/pile"))
        );
        // FV_3D_PREFIX l'emporte
        let vars = [
            ("FV_3D_PREFIX", "/a".into()),
            ("FV_QEMU_3D", "/opt/pile/bin/q".into()),
        ];
        assert_eq!(prefix_3d_with(&env_of(&vars)), Some(PathBuf::from("/a")));
    }

    #[test]
    fn dans_l_application() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("Contents/MacOS");
        fs::create_dir_all(&exe).unwrap();
        fs::create_dir_all(d.path().join("Contents/Resources/3d")).unwrap();
        let vars = [
            ("HOME", d.path().join("vide").into()),
            ("FV_EXE_DIR", exe.clone().into()),
        ];
        assert_eq!(
            prefix_3d_with(&env_of(&vars)),
            Some(exe.join("../Resources/3d"))
        );
    }

    #[test]
    fn absence() {
        let d = tempfile::tempdir().unwrap();
        let vars = [
            ("HOME", d.path().join("vide").into()),
            ("FV_EXE_DIR", d.path().join("x").into()),
            ("FV_3D_PREFIX", "".into()),
            ("FV_QEMU_3D", "".into()),
        ];
        assert_eq!(prefix_3d_with(&env_of(&vars)), None);
    }
}
