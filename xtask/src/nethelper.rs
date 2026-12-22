//! `build-net-helper.sh` : construit l'assistant réseau privilégié (et, depuis l'étape 19d, son
//! installateur Rust), contrôle le Mach-O et signe ad hoc.

use std::fs;

use crate::checks;
use crate::util::*;

pub fn run() -> Res<()> {
    let r = root();
    println!("==> fv-net-helper (Rust pur, vmnet appelé directement) et fv-net-helper-setup (installateur)");
    cargo_build()?;
    let bin = r.join("target/release/fv-net-helper");
    println!("==> Vérifications");
    // Aucune bibliothèque hors du système : le démon root ne charge rien d'un dossier utilisateur.
    let data = fs::read(&bin).map_err(ctx("lecture de fv-net-helper"))?;
    checks::check_net_helper_macho(&data)?;
    println!("==> Signature ad hoc");
    for b in ["fv-net-helper", "fv-net-helper-setup"] {
        let p = r.join("target/release").join(b);
        sign_adhoc(&p, false, None)?;
        codesign(&["--verify".as_ref(), "--strict".as_ref(), p.as_os_str()])?;
    }
    run_version(&bin)?;
    println!("OK : {}", bin.display());
    println!("Installation (à lancer vous-même) : fvctl net-helper install-command");
    Ok(())
}

fn cargo_build() -> Res<()> {
    crate::util::run(cargo().args([
        "build",
        "--release",
        "-p",
        "fv-net-helper",
        "-p",
        "fv-net-helper-setup",
    ]))
}

fn run_version(bin: &std::path::Path) -> Res<()> {
    crate::util::run(command(bin).arg("--version"))
}
