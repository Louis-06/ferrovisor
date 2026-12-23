//! `build-app.sh` : assemble `build/Ferrovisor.app` (Rust + UniFFI + SwiftPM, signature ad hoc).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::util::*;
use crate::{checks, guest};

/// Entitlement hyperviseur de `fv-vmm` (le seul binaire qui en a besoin).
const VMM_ENTITLEMENTS: &str = "crates/fv-vmm/hypervisor.entitlements";

/// Version de Ferrovisor : `[workspace.package] version` du `Cargo.toml` racine.
pub fn workspace_version() -> Res<String> {
    let text =
        fs::read_to_string(root().join("Cargo.toml")).map_err(ctx("lecture de Cargo.toml"))?;
    parse_workspace_version(&text)
}

fn parse_workspace_version(text: &str) -> Res<String> {
    let mut in_pkg = false;
    for l in text.lines() {
        let l = l.trim();
        if l.starts_with('[') {
            in_pkg = l == "[workspace.package]";
        } else if in_pkg {
            if let Some(v) = l.strip_prefix("version") {
                let v = v.trim_start().strip_prefix('=').unwrap_or("").trim();
                return Ok(v.trim_matches('"').to_string());
            }
        }
    }
    Err("version introuvable dans [workspace.package] de Cargo.toml".into())
}

/// Emplacement de l'app construite : `FV_APP_OUT` (absolu, ou relatif au dépôt), sinon
/// `build/Ferrovisor.app`.
pub fn app_output() -> PathBuf {
    match std::env::var_os("FV_APP_OUT") {
        Some(p) if !p.is_empty() => {
            let p = PathBuf::from(p);
            if p.is_absolute() {
                p
            } else {
                root().join(p)
            }
        }
        _ => root().join("build/Ferrovisor.app"),
    }
}

pub fn run(args: &[&str]) -> Res<()> {
    if let Some(o) = args.first() {
        return Err(format!("option inconnue : {o}"));
    }
    build(false, &app_output()).map(|_| ())
}

/// Construit l'app dans `app`. `complete` : exige tous les composants (firmware, pile 3D, pilote 3D,
/// assistant réseau) au lieu de seulement avertir (utilisé par `cargo xtask dmg`).
pub fn build(complete: bool, app: &Path) -> Res<PathBuf> {
    let r = root();

    println!("==> Agent invité Windows");
    guest::windows()?;
    println!("==> Agent invité Linux (aarch64-unknown-linux-musl)");
    guest::linux()?;

    // TPM de Ferrovisor (étape 19l) : libtpms et OpenSSL statiques, puis `target/release/fv-tpmd`
    // (échoue plutôt que d'embarquer un démon sans TPM).
    println!("==> TPM (fv-tpmd)");
    crate::tpm::build_tpmd_readonly()?;

    // Moteur natif : construit et signé (entitlement hyperviseur) dans target/signed/fv-vmm.
    println!("==> Moteur natif (fv-vmm)");
    crate::vmm::run(&[])?;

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
        "-p",
        "fvctl",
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
    // Étape 22b : chemins du dépôt et du dossier personnel masqués dans les chemins de débogage et
    // les messages (`-file-prefix-map`), symboles de débogage retirés de l'exécutable (`-Xlinker -S`).
    let mut swift = command("swift");
    swift.args(["build", "-c", "release", "--package-path", "app"]);
    for (from, to) in crate::util::path_remaps() {
        if to == "~" || to == "ferrovisor" {
            swift
                .arg("-Xswiftc")
                .arg("-file-prefix-map")
                .arg("-Xswiftc")
                .arg(format!("{from}={to}"));
        }
    }
    swift.args(["-Xlinker", "-S"]);
    crate::util::run(&mut swift)?;

    println!("==> Assemblage de l'application");
    let app = app.to_path_buf();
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
    // Moteur natif (étape 22a) : signé avec l'entitlement hyperviseur ; `fv-vmm` est cherché à côté
    // de l'exécutable (`FV_VMM` pour un autre emplacement). Re-signé dans l'app, plus bas.
    copy_file(
        &r.join("target/signed/fv-vmm"),
        &app.join("Contents/MacOS/fv-vmm"),
    )?;
    // Outil en ligne de commande (`fvctl`) : même dossier, donc mêmes composants que l'app.
    copy_file(&rel.join("fvctl"), &app.join("Contents/MacOS/fvctl"))?;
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
    embed_firmware(&app, complete)?;
    embed_3d_stack(&app, complete)?;
    embed_net_helper(&app, &r, complete)?;
    crate::licenses::embed(&app, complete)?;
    if complete {
        crate::gpudriver::check(&app.join("Contents/Resources/viogpu3d-arm64")).map_err(|e| {
            format!(
                "{e}\nrangez le pilote signé avec cargo xtask gpu-driver ({})",
                crate::gpudriver::RELEASE
            )
        })?;
    }
    let version = workspace_version()?;
    let plist = fs::read_to_string(r.join("app/Resources/Info.plist"))
        .map_err(ctx("lecture de Info.plist"))?;
    fs::write(
        app.join("Contents/Info.plist"),
        plist_with_version(&plist, &version)?,
    )
    .map_err(ctx("écriture de Info.plist"))?;

    // Langues : les clés sont les textes français du code ; anglais pour toute autre langue.
    let en = fs::read_to_string(r.join("app/Resources/en.lproj/Localizable.strings"))
        .map_err(ctx("lecture des textes anglais"))?;
    let fr = crate::i18n::french_table(&en)?;
    for (lang, text) in [("en", &en), ("fr", &fr)] {
        let dir = app.join(format!("Contents/Resources/{lang}.lproj"));
        fs::create_dir_all(&dir).map_err(ctx("dossier de langue"))?;
        fs::write(dir.join("Localizable.strings"), text).map_err(ctx("textes de l'app"))?;
    }

    // Icône de l'app (dessin source : app/Resources/icone.svg).
    copy_file(
        &r.join("app/Resources/AppIcon.icns"),
        &app.join("Contents/Resources/AppIcon.icns"),
    )?;

    println!("==> Signature ad-hoc");
    sign_adhoc(&app.join("Contents/MacOS/fv-agent-relay"), true, None)?;
    sign_adhoc(&app.join("Contents/MacOS/fv-netd"), true, None)?;
    sign_adhoc(&app.join("Contents/MacOS/fv-smbd"), true, None)?;
    sign_adhoc(&app.join("Contents/MacOS/fv-tpmd"), true, None)?;
    sign_adhoc(&app.join("Contents/Helpers/FerrovisorAppProxy"), true, None)?;
    sign_adhoc(&app.join("Contents/MacOS/fvctl"), true, None)?;
    // `fv-vmm` : seul binaire avec l'entitlement hyperviseur, sans « hardened runtime » (il charge
    // la pile 3D, des bibliothèques ad hoc, par dlopen).
    sign_adhoc(
        &app.join("Contents/MacOS/fv-vmm"),
        false,
        Some(&r.join(VMM_ENTITLEMENTS)),
    )?;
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
    if !fv_macos::codesign::has_entitlement(
        &app.join("Contents/MacOS/fv-vmm"),
        "com.apple.security.hypervisor",
    ) {
        return Err("fv-vmm de l'app : entitlement hyperviseur absent".into());
    }
    let abs = fs::canonicalize(&app).unwrap_or(app);
    println!("Application prête : {}", abs.display());
    Ok(abs)
}

/// Remplace la version de l'app (`CFBundleShortVersionString`) dans le modèle d'Info.plist.
pub fn plist_with_version(plist: &str, version: &str) -> Res<String> {
    let key = "<key>CFBundleShortVersionString</key><string>";
    let start = plist
        .find(key)
        .ok_or("Info.plist : CFBundleShortVersionString absent")?
        + key.len();
    let end = start
        + plist[start..]
            .find("</string>")
            .ok_or("Info.plist : valeur de version mal formée")?;
    Ok(format!("{}{}{}", &plist[..start], version, &plist[end..]))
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

/// Firmware EDK2 de production (Secure Boot, TPM, lecteur de CD-ROM AHCI), copié en lecture seule
/// dans `Contents/Resources/firmware` : `FV_APP_FIRMWARE=<dossier>`, sinon `~/.ferrovisor/firmware`
/// (installé par `scripts/build-firmware.sh`). Les empreintes de `manifest.json` sont vérifiées :
/// le firmware d'une VM déjà créée doit rester identique octet pour octet.
fn embed_firmware(app: &Path, complete: bool) -> Res<()> {
    let src = match std::env::var_os("FV_APP_FIRMWARE").filter(|p| !p.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => PathBuf::from(std::env::var_os("HOME").ok_or("HOME non défini")?)
            .join(".ferrovisor/firmware"),
    };
    let names = [
        "ferrovisor-aarch64-code.fd",
        "ferrovisor-aarch64-vars.fd",
        "manifest.json",
    ];
    if !names.iter().all(|n| src.join(n).is_file()) {
        let msg = format!(
            "firmware de production absent de {} : scripts/build-firmware.sh (ou FV_APP_FIRMWARE)",
            src.display()
        );
        if complete {
            return Err(msg);
        }
        eprintln!("avertissement : {msg} ; l'app ne l'embarquera pas");
        return Ok(());
    }
    check_firmware_manifest(&src)?;
    let dst = app.join("Contents/Resources/firmware");
    fs::create_dir_all(&dst).map_err(ctx("création de firmware"))?;
    for n in names {
        let to = dst.join(n);
        copy_file(&src.join(n), &to)?;
        fs::set_permissions(&to, fs::Permissions::from_mode(0o444))
            .map_err(ctx("droits du firmware"))?;
    }
    println!(
        "firmware embarqué : {} -> Contents/Resources/firmware",
        src.display()
    );
    Ok(())
}

/// Contrôle `manifest.json` d'un dossier de firmware : Secure Boot, lecteur AHCI, empreintes.
pub fn check_firmware_manifest(dir: &Path) -> Res<()> {
    let text = fs::read_to_string(dir.join("manifest.json")).map_err(ctx("manifest.json"))?;
    let m: serde_json::Value = serde_json::from_str(&text).map_err(ctx("manifest.json"))?;
    if m["secure_boot"] != serde_json::Value::Bool(true) {
        return Err("firmware : Secure Boot absent du manifeste (variante de test ?)".into());
    }
    if m["cdrom_ahci"] != serde_json::Value::Bool(true) {
        return Err("firmware : lecteur de CD-ROM AHCI absent du manifeste".into());
    }
    for (key, file) in [
        ("code_sha256", "ferrovisor-aarch64-code.fd"),
        ("vars_sha256", "ferrovisor-aarch64-vars.fd"),
    ] {
        let want = m[key].as_str().unwrap_or("");
        let got = sha256_file(&dir.join(file))?;
        if want != got {
            return Err(format!(
                "firmware : {file} ne correspond pas à {key} du manifeste"
            ));
        }
    }
    Ok(())
}

/// Pile 3D (étape 17c, 22a) : copiée dans `Contents/Resources/3d` depuis `FV_APP_3D=<préfixe>`, sinon
/// `~/.ferrovisor/3d` (≈ 58 Mio). `FV_APP_3D=aucune` : sans pile 3D (déconseillé).
fn embed_3d_stack(app: &Path, complete: bool) -> Res<()> {
    let explicit = std::env::var_os("FV_APP_3D").filter(|p| !p.is_empty());
    if explicit.as_deref().is_some_and(|p| p == "aucune") {
        if complete {
            return Err("FV_APP_3D=aucune : la livraison complète exige la pile 3D".into());
        }
        return Ok(());
    }
    let prefix = match explicit {
        Some(p) => PathBuf::from(p),
        None => {
            PathBuf::from(std::env::var_os("HOME").ok_or("HOME non défini")?).join(".ferrovisor/3d")
        }
    };
    let shown = prefix.display();
    if !(prefix.join("lib/libvirglrenderer.1.dylib").is_file()
        && prefix.join("libexec/virgl_render_server").is_file())
    {
        let msg = format!(
            "pile 3D absente ou incomplète ({shown}) : scripts/build-3d-stack.sh ou FV_APP_3D"
        );
        if complete || std::env::var_os("FV_APP_3D").is_some() {
            return Err(msg);
        }
        eprintln!("avertissement : {msg} ; l'app ne l'embarquera pas");
        return Ok(());
    }
    if tree_has_qemu(&prefix)? {
        return Err(format!(
            "FV_APP_3D ({shown}) contient des fichiers qemu : refus (scripts/package-3d-stack.sh <cible>)"
        ));
    }
    let dst = app.join("Contents/Resources/3d");
    copy_tree(&prefix, &dst)?;
    let _ = fs::remove_file(dst.join(".fv-3d-stack"));
    if let Some(home) = std::env::var_os("HOME") {
        let n = neutralize_home(&dst, &home.to_string_lossy())?;
        if n > 0 {
            println!("pile 3D : chemins personnels neutralisés dans {n} fichiers");
        }
    }
    println!("pile 3D embarquée : {shown} -> Contents/Resources/3d");
    Ok(())
}

/// Même texte, dossier personnel masqué **à longueur égale** (`exemple` → `xxxxxxx`) : les
/// décalages d'un binaire ne bougent pas. `None` s'il n'y a rien à remplacer.
pub fn mask_home(data: &[u8], home: &str) -> Option<Vec<u8>> {
    let (dir, user) = home.rsplit_once('/')?;
    if user.is_empty() {
        return None;
    }
    let (from, to) = (
        home.as_bytes(),
        format!("{dir}/{}", "x".repeat(user.len())).into_bytes(),
    );
    let mut out = data.to_vec();
    let mut found = false;
    let mut i = 0;
    while i + from.len() <= out.len() {
        if out[i..].starts_with(from) {
            out[i..i + from.len()].copy_from_slice(&to);
            found = true;
            i += from.len();
        } else {
            i += 1;
        }
    }
    found.then_some(out)
}

/// Masque le dossier personnel dans la copie de la pile 3D (noms de fichiers sources des messages
/// d'erreur et chemin d'installation, que `fv-vmm` remplace toujours), re-signe les Mach-O changés
/// et met à jour leurs empreintes dans `MANIFEST.txt`. Renvoie le nombre de fichiers changés.
fn neutralize_home(dir: &Path, home: &str) -> Res<usize> {
    let mut n = 0;
    for r in list_files(dir)? {
        let p = dir.join(&r);
        let data = fs::read(&p).map_err(ctx(format!("lecture de {}", p.display())))?;
        let Some(clean) = mask_home(&data, home) else {
            continue;
        };
        let before = sha256_hex(&data);
        fs::write(&p, clean).map_err(ctx(format!("écriture de {}", p.display())))?;
        if crate::appcheck::is_macho(&p) {
            sign_adhoc(&p, false, None)?;
        }
        let after = sha256_file(&p)?;
        let manifest = dir.join("MANIFEST.txt");
        if let Ok(t) = fs::read_to_string(&manifest) {
            fs::write(&manifest, t.replace(&before[..16], &after[..16]))
                .map_err(ctx("écriture de MANIFEST.txt"))?;
        }
        n += 1;
    }
    Ok(n)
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
fn embed_net_helper(app: &Path, r: &Path, complete: bool) -> Res<()> {
    let bin = r.join("target/release/fv-net-helper");
    let built = is_executable(&bin) && fs::read(&bin).is_ok_and(|d| checks::has_vmnet_symbol(&d));
    if !built && complete {
        return Err("assistant réseau non construit : cargo xtask net-helper".into());
    }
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
    } else if complete {
        return Err("fv-net-helper-setup non construit : cargo xtask net-helper".into());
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
    fn version_de_l_espace_de_travail_et_de_l_info_plist() {
        let t = "[workspace]\nresolver = \"2\"\n[workspace.package]\nversion = \"1.0.0-alpha.1\"\nedition = \"2021\"\n";
        assert_eq!(parse_workspace_version(t).unwrap(), "1.0.0-alpha.1");
        assert!(parse_workspace_version("[package]\nversion = \"2\"\n").is_err());
        let p = "<dict><key>CFBundleShortVersionString</key><string>0.1.0</string></dict>";
        assert_eq!(
            plist_with_version(p, "1.0.0-alpha.1").unwrap(),
            "<dict><key>CFBundleShortVersionString</key><string>1.0.0-alpha.1</string></dict>"
        );
        assert!(plist_with_version("<dict/>", "1").is_err());
    }

    #[test]
    fn dossier_personnel_masque_a_longueur_egale() {
        let home = "/Users/exemple";
        let masked = home.replace("exemple", "xxxxxxx");
        let text = |h: &str| format!("\0{h}/a\0{h}/b\0").into_bytes();
        assert_eq!(mask_home(&text(home), home), Some(text(&masked)));
        assert!(mask_home(b"/Users/x/autre", home).is_none());
        assert!(mask_home(b"/", "/").is_none());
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
