//! Pile 3D de l'hôte (virglrenderer, serveur de rendu, DXMT) : un **préfixe** autonome.
//!
//! Le moteur natif charge `<préfixe>/lib/libvirglrenderer.1.dylib` et lance
//! `<préfixe>/libexec/virgl_render_server`.
//!
//! Ordre de recherche :
//! 1. `FV_3D_PREFIX` (pris tel quel, même s'il n'existe pas : l'erreur dira ce qui manque) ;
//! 2. dans l'app : `Contents/Resources/3d` (pile livrée avec la version de l'app) ;
//! 3. `~/.ferrovisor/3d` (`$FV_DEV_DIR/3d` si `FV_DEV_DIR` est défini : repli de développement).
//!
//! Pour les points 2 et 3, le dossier doit exister. Le même ordre est suivi par `fv-vmm`
//! (`virgl::candidate_prefixes`).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Préfixe de développement de la pile 3D, relatif au dossier personnel (`FV_DEV_DIR/3d` s'il est défini).
pub const PREFIX_3D_HOME: &str = ".ferrovisor/3d";
/// Dossier dans l'app (`Contents/Resources`), relatif au dossier de l'exécutable.
const PREFIX_3D_BUNDLE: &str = "../Resources/3d";

/// Texte d'aide commun : où trouver ou construire la pile 3D aujourd'hui.
pub const HINT_3D_STACK: &str =
    "elle est livrée dans l'app (Contents/Resources/3d) ; en développement, construisez-la avec \
scripts/build-3d-stack.sh (elle s'installe dans ~/.ferrovisor/3d), ou \
extrayez-la d'une pile déjà construite avec scripts/package-3d-stack.sh <préfixe>, puis \
indiquez son préfixe avec FV_3D_PREFIX (ou placez-la dans ~/.ferrovisor/3d)";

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
    let dev = fv_net::dev_dir_from(env("FV_DEV_DIR"), env("HOME"));
    let exe_dir = non_empty("FV_EXE_DIR").or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
    });
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(e) = &exe_dir {
        candidates.push(e.join(PREFIX_3D_BUNDLE));
    }
    if let Some(d) = &dev {
        candidates.push(d.join("3d"));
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
        let vars = [
            ("HOME", d.path().into()),
            ("FV_EXE_DIR", d.path().join("x").into()),
        ];
        assert_eq!(prefix_3d_with(&env_of(&vars)), Some(p));
    }

    #[test]
    fn les_anciens_emplacements_ne_sont_plus_cherches() {
        let d = tempfile::tempdir().unwrap();
        for old in [
            ".ferrovisor/qemu-3d-next",
            "Library/Application Support/Ferrovisor/qemu-3d-next",
        ] {
            fs::create_dir_all(d.path().join(old)).unwrap();
        }
        let vars = [
            ("HOME", d.path().into()),
            ("FV_EXE_DIR", d.path().join("x").into()),
        ];
        assert_eq!(prefix_3d_with(&env_of(&vars)), None);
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
    fn l_application_passe_avant_le_dossier_personnel() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("Contents/MacOS");
        fs::create_dir_all(&exe).unwrap();
        fs::create_dir_all(d.path().join("Contents/Resources/3d")).unwrap();
        fs::create_dir_all(d.path().join(PREFIX_3D_HOME)).unwrap();
        let vars = [
            ("HOME", d.path().into()),
            ("FV_EXE_DIR", exe.clone().into()),
        ];
        assert_eq!(
            prefix_3d_with(&env_of(&vars)),
            Some(exe.join("../Resources/3d"))
        );
        // la variable reste prioritaire sur l'app
        let vars = [
            ("HOME", d.path().into()),
            ("FV_EXE_DIR", exe.into()),
            ("FV_3D_PREFIX", "/essai".into()),
        ];
        assert_eq!(
            prefix_3d_with(&env_of(&vars)),
            Some(PathBuf::from("/essai"))
        );
    }

    #[test]
    fn absence() {
        let d = tempfile::tempdir().unwrap();
        let vars = [
            ("HOME", d.path().join("vide").into()),
            ("FV_EXE_DIR", d.path().join("x").into()),
            ("FV_3D_PREFIX", "".into()),
        ];
        assert_eq!(prefix_3d_with(&env_of(&vars)), None);
    }
}
