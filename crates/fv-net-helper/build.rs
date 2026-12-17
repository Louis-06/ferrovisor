//! Compile le shim C de vmnet (callbacks par blocs Objective-C) et le lie, avec vmnet.framework.
//! Aucune bibliothèque tierce : seulement `cc` (Xcode) et les frameworks du système.
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=csrc/shim.c");
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let obj = out.join("shim.o");
    let lib = out.join("libfvvmnet.a");
    let st = Command::new("cc")
        .args([
            "-O2",
            "-fblocks",
            "-Wall",
            "-Wextra",
            "-Wno-unused-parameter",
            "-c",
        ])
        .arg("csrc/shim.c")
        .arg("-o")
        .arg(&obj)
        .status()
        .expect("cc introuvable (outils de ligne de commande Xcode)");
    assert!(st.success(), "compilation de csrc/shim.c échouée");
    let _ = std::fs::remove_file(&lib);
    let st = Command::new("ar")
        .arg("rcs")
        .arg(&lib)
        .arg(&obj)
        .status()
        .expect("ar introuvable");
    assert!(st.success(), "ar échoué");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=fvvmnet");
    println!("cargo:rustc-link-lib=framework=vmnet");
}
