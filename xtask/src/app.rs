//! `build-app.sh` : assemble `build/Ferrovisor.app` (Rust + UniFFI + SwiftPM, signature ad hoc).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::util::*;
use crate::{checks, guest};

pub fn run(args: &[&str]) -> Res<()> {
    if let Some(o) = args.first() {
        return Err(format!("option inconnue : {o}"));
    }
    let r = root();

    println!("==> Agent invité Windows");
    guest::windows()?;
    println!("==> Agent invité Linux (aarch64-unknown-linux-musl)");
    guest::linux()?;

    // TPM de Ferrovisor (étape 19l) : libtpms et OpenSSL statiques, puis `target/release/fv-tpmd`
    // (échoue plutôt que d'embarquer un démon sans TPM).
    println!("==> TPM (fv-tpmd)");
    crate::tpm::run(&[])?;

    println!("==> Compilation du cœur Rust");
    crate::util::run(cargo().args([
        "build",
        "--release",
        "-p",
        "fv-ffi",
        "-p",
        "uniffi-bindgen",
        "-p",
        "fv-agent-relay",
        "-p",
        "fv-net",
        "-p",
        "fv-net-helper",
        "-p",
        "fv-net-helper-setup",
        "-p",
        "fv-smbd",
    ]))?;

    println!("==> Génération des bindings Swift");
    let gen = tempfile::Builder::new()
        .prefix("fv-bindings")
        .tempdir()
        .map_err(ctx("dossier temporaire"))?;
    crate::util::run(
        command(r.join("target/release/uniffi-bindgen"))
            .args(["generate", "--library", "target/release/libfv_ffi.a"])
            .args(["--language", "swift", "--out-dir"])
            .arg(gen.path()),
    )?;

    let include = r.join("app/Sources/FerrovisorFFI/include");
    let kit_gen = r.join("app/Sources/FerrovisorKit/Generated");
    let _ = fs::remove_dir_all(&include);
    let _ = fs::remove_dir_all(&kit_gen);
    fs::create_dir_all(&include).map_err(ctx("création de include"))?;
    fs::create_dir_all(&kit_gen).map_err(ctx("création de Generated"))?;
    let mut headers = 0;
    for e in fs::read_dir(gen.path()).map_err(ctx("lecture des bindings"))? {
        let p = e.map_err(ctx("lecture des bindings"))?.path();
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        if name.ends_with(".h") {
            copy_file(&p, &include.join(&name))?;
            headers += 1;
        } else if name.ends_with(".modulemap") {
            copy_file(&p, &include.join("module.modulemap"))?;
        } else if name.ends_with(".swift") {
            copy_file(&p, &kit_gen.join(&name))?;
        }
    }
    if headers == 0 {
        return Err("aucun en-tête généré par uniffi-bindgen".into());
    }
    // ABI C manuelle (accès aux pixels de l'écran), versionnée à côté du code Rust.
    copy_file(
        &r.join("crates/fv-ffi/include/fv_display.h"),
        &include.join("fv_display.h"),
    )?;
    let modmap = include.join("module.modulemap");
    let text = fs::read_to_string(&modmap).map_err(ctx("lecture de module.modulemap"))?;
    let patched = add_display_header(&text);
    if !patched.contains("fv_display.h") {
        return Err("modulemap : fv_display.h non ajouté".into());
    }
    fs::write(&modmap, patched).map_err(ctx("écriture de module.modulemap"))?;

    println!("==> Compilation Swift");
    crate::util::run(command("swift").args(["build", "-c", "release", "--package-path", "app"]))?;

    println!("==> Assemblage de l'application");
    // FV_APP_OUT : autre emplacement de sortie (ne touche pas à une app en cours d'exécution).
    let app: PathBuf = match std::env::var_os("FV_APP_OUT") {
        Some(p) if !p.is_empty() => {
            let p = PathBuf::from(p);
            if p.is_absolute() {
                p
            } else {
                r.join(p)
            }
        }
        _ => r.join("build/Ferrovisor.app"),
    };
    let _ = fs::remove_dir_all(&app);
    for d in ["Contents/MacOS", "Contents/Resources", "Contents/Helpers"] {
        fs::create_dir_all(app.join(d)).map_err(ctx(format!("création de {d}")))?;
    }
    let bin_path = capture(command("swift").args([
        "build",
        "-c",
        "release",
        "--package-path",
        "app",
        "--show-bin-path",
    ]))?;
    let swift_bin = PathBuf::from(bin_path.trim());
    let rel = r.join("target/release");
    copy_file(
        &swift_bin.join("Ferrovisor"),
        &app.join("Contents/MacOS/Ferrovisor"),
    )?;
    // Relais du canal de l'agent (lancé détaché avec chaque VM Windows ; trouvé à côté de l'exécutable).
    copy_file(
        &rel.join("fv-agent-relay"),
        &app.join("Contents/MacOS/fv-agent-relay"),
    )?;
    // Démon réseau (étape 15a) : lancé à la demande par le cœur, trouvé à côté de l'exécutable.
    copy_file(&rel.join("fv-netd"), &app.join("Contents/MacOS/fv-netd"))?;
    // Serveur SMB de Ferrovisor (étape 19k) : lancé par le relais `guestfwd` du moteur, trouvé à
    // côté de l'exécutable (`FV_SMBD` pour un autre emplacement).
    copy_file(&rel.join("fv-smbd"), &app.join("Contents/MacOS/fv-smbd"))?;
    // TPM 2.0 de Windows 11 (étape 19l) : trouvé à côté de l'exécutable (`FV_TPMD` pour un autre).
    copy_file(&rel.join("fv-tpmd"), &app.join("Contents/MacOS/fv-tpmd"))?;
    // Relais du Dock de la Cohérence (phase 6b) : exécutable commun copié dans chaque bundle relais
    // généré à l'exécution (~/Library/Application Support/Ferrovisor/AppProxies).
    copy_file(
        &swift_bin.join("FerrovisorAppProxy"),
        &app.join("Contents/Helpers/FerrovisorAppProxy"),
    )?;
    copy_file(
        &r.join("target/guest/fv-agent.exe"),
        &app.join("Contents/Resources/fv-agent.exe"),
    )?;
    // Agent Linux (étape 16c) : installé dans les VM Linux par cloud-init et par le média FVTOOLS-LINUX.
    copy_file(
        &r.join("target/guest/fv-agent-linux"),
        &app.join("Contents/Resources/fv-agent-linux"),
    )?;
    // Paquet du pilote 3D (phase 7a, sans les .pdb) : installé dans Windows par l'agent.
    let viogpu = r.join("target/guest/viogpu3d-arm64");
    if viogpu.is_dir() {
        let dst = app.join("Contents/Resources/viogpu3d-arm64");
        fs::create_dir_all(&dst).map_err(ctx("création de viogpu3d-arm64"))?;
        let mut entries: Vec<_> = fs::read_dir(&viogpu)
            .map_err(ctx("lecture de viogpu3d-arm64"))?
            .filter_map(Result::ok)
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            // `cp` d'un chemin qui n'est pas un fichier (dossier) échouait : même règle.
            if p.extension().is_some_and(|x| x == "pdb") {
                continue;
            }
            copy_file(&p, &dst.join(e.file_name()))?;
        }
    } else {
        eprintln!(
            "avertissement : target/guest/viogpu3d-arm64 absent, l'app n'embarquera pas le pilote 3D"
        );
    }
    embed_3d_stack(&app)?;
    embed_net_helper(&app, &r)?;
    copy_file(
        &r.join("app/Resources/Info.plist"),
        &app.join("Contents/Info.plist"),
    )?;

    println!("==> Signature ad-hoc");
    sign_adhoc(&app.join("Contents/MacOS/fv-agent-relay"), true, None)?;
    sign_adhoc(&app.join("Contents/MacOS/fv-netd"), true, None)?;
    sign_adhoc(&app.join("Contents/MacOS/fv-smbd"), true, None)?;
    sign_adhoc(&app.join("Contents/MacOS/fv-tpmd"), true, None)?;
    sign_adhoc(&app.join("Contents/Helpers/FerrovisorAppProxy"), true, None)?;
    sign_adhoc(&app, true, Some(&r.join("app/Ferrovisor.entitlements")))?;

    codesign(&[
        "--verify".as_ref(),
        "--deep".as_ref(),
        "--strict".as_ref(),
        app.as_os_str(),
    ])?;
    if !is_executable(&app.join("Contents/MacOS/fv-netd")) {
        return Err("fv-netd absent de l'application".into());
    }
    if !is_executable(&app.join("Contents/MacOS/fv-smbd")) {
        return Err("fv-smbd absent de l'application".into());
    }
    if !is_executable(&app.join("Contents/MacOS/fv-tpmd")) {
        return Err("fv-tpmd absent de l'application".into());
    }
    if !is_executable(&app.join("Contents/Helpers/FerrovisorAppProxy")) {
        return Err("relais du Dock absent de l'application".into());
    }
    let abs = fs::canonicalize(&app).unwrap_or(app);
    println!("Application prête : {}", abs.display());
    Ok(())
}

/// `sed 's|^\([[:space:]]*\)header "fv_ffiFFI.h"|&\n\1header "fv_display.h"|'` : ajoute, sous
/// la ligne `header "fv_ffiFFI.h"`, la même ligne pour `fv_display.h` (même indentation).
pub fn add_display_header(modulemap: &str) -> String {
    let mut out = String::with_capacity(modulemap.len() + 40);
    for seg in modulemap.split_inclusive('\n') {
        out.push_str(seg);
        let line = seg.strip_suffix('\n').unwrap_or(seg);
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.starts_with("header \"fv_ffiFFI.h\"") {
            let indent = &line[..line.len() - trimmed.len()];
            if !seg.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(indent);
            out.push_str("header \"fv_display.h\"\n");
        }
    }
    out
}

/// Pile 3D (étape 17c), FACULTATIVE : rien n'est embarqué par défaut (≈ 58 Mio).
/// `FV_APP_3D=<préfixe>` copie ce préfixe dans `Contents/Resources/3d`.
fn embed_3d_stack(app: &Path) -> Res<()> {
    let Some(prefix) = std::env::var_os("FV_APP_3D").filter(|p| !p.is_empty()) else {
        return Ok(());
    };
    let prefix = PathBuf::from(prefix);
    let shown = prefix.display();
    if !(prefix.join("lib/libvirglrenderer.1.dylib").is_file()
        && prefix.join("libexec/virgl_render_server").is_file())
    {
        return Err(format!(
            "FV_APP_3D ({shown}) n'est pas une pile 3D (scripts/package-3d-stack.sh)"
        ));
    }
    if tree_has_qemu(&prefix)? {
        return Err(format!(
            "FV_APP_3D ({shown}) contient des fichiers qemu : refus (scripts/package-3d-stack.sh <cible>)"
        ));
    }
    let dst = app.join("Contents/Resources/3d");
    copy_tree(&prefix, &dst)?;
    let _ = fs::remove_file(dst.join(".fv-3d-stack"));
    println!("pile 3D embarquée : {shown} -> Contents/Resources/3d");
    Ok(())
}

fn tree_has_qemu(dir: &Path) -> Res<bool> {
    for e in fs::read_dir(dir).map_err(ctx(format!("lecture de {}", dir.display())))? {
        let e = e.map_err(ctx("lecture"))?;
        if e.file_name()
            .to_string_lossy()
            .to_lowercase()
            .contains("qemu")
        {
            return Ok(true);
        }
        if e.file_type().map_err(ctx("type"))?.is_dir() && tree_has_qemu(&e.path())? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Assistant réseau privilégié (étape 15e) : binaire (signé ad hoc), installateur Rust (étape 19d)
/// et scripts d'installation en repli, embarqués pour le bouton « Installer l'assistant réseau… »
/// (demande de mot de passe de macOS).
fn embed_net_helper(app: &Path, r: &Path) -> Res<()> {
    let bin = r.join("target/release/fv-net-helper");
    let built = is_executable(&bin) && fs::read(&bin).is_ok_and(|d| checks::has_vmnet_symbol(&d));
    if !built {
        eprintln!(
            "avertissement : assistant réseau non construit (cargo xtask net-helper), l'app ne pourra pas l'installer"
        );
        return Ok(());
    }
    let dir = app.join("Contents/Resources/net-helper");
    fs::create_dir_all(&dir).map_err(ctx("création de net-helper"))?;
    copy_file(&bin, &dir.join("fv-net-helper"))?;
    // Installateur Rust (sans shell) : utilisé par l'app ; les scripts ci-dessous ne servent qu'en repli.
    let setup = r.join("target/release/fv-net-helper-setup");
    if is_executable(&setup) {
        copy_file(&setup, &dir.join("fv-net-helper-setup"))?;
    } else {
        eprintln!(
            "avertissement : fv-net-helper-setup non construit, l'app utilisera les scripts shell"
        );
    }
    for s in ["install-net-helper.sh", "uninstall-net-helper.sh"] {
        copy_file(&r.join("scripts").join(s), &dir.join(s))?;
    }
    sign_adhoc(&dir.join("fv-net-helper"), false, None)?;
    if dir.join("fv-net-helper-setup").is_file() {
        sign_adhoc(&dir.join("fv-net-helper-setup"), false, None)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Manifeste d'une app : sert à comparer deux constructions (liste, droits, SHA-256).
// ---------------------------------------------------------------------------------------------

/// Une ligne par fichier : `mode  sha256  chemin` (liens : `lien -> cible`).
pub fn manifest(app: &Path) -> Res<Vec<String>> {
    let mut lines = Vec::new();
    for rel in list_files(app)? {
        let p = app.join(&rel);
        let meta = fs::symlink_metadata(&p).map_err(ctx(format!("{}", p.display())))?;
        if meta.file_type().is_symlink() {
            let t = fs::read_link(&p).map_err(ctx("lecture d'un lien"))?;
            lines.push(format!("lien  {} -> {}", rel.display(), t.display()));
        } else {
            lines.push(format!(
                "{:04o}  {}  {}",
                meta.permissions().mode() & 0o7777,
                sha256_file(&p)?,
                rel.display()
            ));
        }
    }
    Ok(lines)
}

pub fn manifest_cmd(args: &[&str]) -> Res<()> {
    let [dir] = args else {
        return Err("usage : cargo xtask manifest DOSSIER_DE_L_APP".into());
    };
    for l in manifest(Path::new(dir))? {
        println!("{l}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modulemap_gagne_l_en_tete_d_affichage_comme_avec_sed() {
        let src = "module FerrovisorFFI {\n    header \"fv_ffiFFI.h\"\n    export *\n}\n";
        assert_eq!(
            add_display_header(src),
            "module FerrovisorFFI {\n    header \"fv_ffiFFI.h\"\n    header \"fv_display.h\"\n    export *\n}\n"
        );
        // Indentation par tabulation conservée ; autres lignes intactes ; sans en-tête : inchangé.
        assert_eq!(
            add_display_header("\theader \"fv_ffiFFI.h\"\n"),
            "\theader \"fv_ffiFFI.h\"\n\theader \"fv_display.h\"\n"
        );
        assert_eq!(add_display_header("module X {}\n"), "module X {}\n");
        // Dernière ligne sans saut de ligne.
        assert_eq!(
            add_display_header("  header \"fv_ffiFFI.h\""),
            "  header \"fv_ffiFFI.h\"\n  header \"fv_display.h\"\n"
        );
    }

    #[test]
    fn manifeste_liste_droits_empreintes_et_liens() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("a/b")).unwrap();
        fs::write(d.path().join("a/b/f"), "x").unwrap();
        fs::set_permissions(d.path().join("a/b/f"), fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("b/f", d.path().join("a/lien")).unwrap();
        let m = manifest(d.path()).unwrap();
        assert_eq!(m.len(), 2);
        assert!(m[1].starts_with("lien  a/lien -> b/f"), "{m:?}");
        assert!(
            m[0].starts_with(
                "0755  2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881  a/b/f"
            ),
            "{m:?}"
        );
    }

    #[test]
    fn la_pile_3d_avec_qemu_est_detectee() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("lib")).unwrap();
        fs::write(d.path().join("lib/libx.dylib"), "").unwrap();
        assert!(!tree_has_qemu(d.path()).unwrap());
        fs::create_dir_all(d.path().join("share/QEMU")).unwrap();
        assert!(tree_has_qemu(d.path()).unwrap());
    }
}
