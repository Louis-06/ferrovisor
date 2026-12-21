//! `build-vmm.sh` : construit `fv-vmm` et le signe (ad hoc) avec l'entitlement hyperviseur.

use std::fs;

use crate::util::*;

const KEY: &str = "com.apple.security.hypervisor";

pub fn run(args: &[&str]) -> Res<()> {
    let mut install = false;
    for a in args {
        match *a {
            "--install" => install = true,
            o => return Err(format!("option inconnue : {o}")),
        }
    }
    let r = root();
    let profile = std::env::var("CARGO_PROFILE").unwrap_or_else(|_| "release".into());
    let mut build = cargo();
    build.arg("build");
    if profile == "release" {
        build.arg("--release");
    }
    build.args(["-p", "fv-vmm"]);
    crate::util::run(&mut build)?;
    let signed_dir = r.join("target/signed");
    fs::create_dir_all(&signed_dir).map_err(ctx("création de target/signed"))?;
    let signed = signed_dir.join("fv-vmm");
    copy_file(&r.join(format!("target/{profile}/fv-vmm")), &signed)?;
    sign_adhoc(
        &signed,
        false,
        Some(&r.join("crates/fv-vmm/hypervisor.entitlements")),
    )?;
    codesign(&["--verify".as_ref(), "--strict".as_ref(), signed.as_os_str()])?;
    // Lecture du bloc de signature par `fv-macos` (plus de `codesign -d | grep`).
    if !fv_macos::codesign::has_entitlement(&signed, KEY) {
        return Err("entitlement hyperviseur absent de la signature".into());
    }
    println!("OK : target/signed/fv-vmm (signé ad hoc, entitlement {KEY})");
    if install {
        let home = std::env::var("HOME").map_err(|_| "HOME non défini".to_string())?;
        let dir = std::path::Path::new(&home).join(".ferrovisor/bin");
        fs::create_dir_all(&dir).map_err(ctx(format!("création de {}", dir.display())))?;
        let dst = dir.join("fv-vmm");
        copy_file(&signed, &dst)?;
        println!("installé : {}", dst.display());
    }
    Ok(())
}
