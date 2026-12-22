//! Liaison statique de `libtpms` et d'OpenSSL (`libcrypto`), construites par `cargo xtask tpm`
//! (étape 19l). Les deux archives se trouvent dans le dossier de travail de xtask :
//! `$FV_TPM_WORK` (défaut `~/.ferrovisor/build-tpm`), sous `out/libtpms.a` et
//! `openssl-root/lib/libcrypto.a`. Elles sont seulement lues.
//!
//! Sans elles, le démon se compile quand même (utile pour `cargo check`, `clippy` et les tests du
//! protocole) mais il refuse de démarrer un TPM ; `FV_TPM_REQUIRE=1` (positionné par xtask)
//! transforme leur absence en erreur de compilation, pour ne jamais livrer un démon vide.

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=FV_TPM_WORK");
    println!("cargo:rerun-if-env-changed=FV_TPM_REQUIRE");
    println!("cargo:rerun-if-env-changed=HOME");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-check-cfg=cfg(fv_libtpms)");

    let work = std::env::var_os("FV_TPM_WORK")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".ferrovisor/build-tpm"))
        });
    let require = std::env::var("FV_TPM_REQUIRE").is_ok_and(|v| v == "1");

    let libs = work.as_ref().and_then(|w| {
        let out = w.join("out");
        let ssl = w.join("openssl-root/lib");
        (out.join("libtpms.a").is_file() && ssl.join("libcrypto.a").is_file()).then_some((out, ssl))
    });
    match libs {
        Some((out, ssl)) => {
            println!("cargo:rerun-if-changed={}", out.join("libtpms.a").display());
            println!(
                "cargo:rerun-if-changed={}",
                ssl.join("libcrypto.a").display()
            );
            println!("cargo:rustc-link-search=native={}", out.display());
            println!("cargo:rustc-link-search=native={}", ssl.display());
            println!("cargo:rustc-link-lib=static=tpms");
            println!("cargo:rustc-link-lib=static=crypto");
            println!("cargo:rustc-cfg=fv_libtpms");
        }
        None if require => panic!(
            "libtpms.a ou libcrypto.a introuvable (FV_TPM_REQUIRE=1) : lancer `cargo xtask tpm` \
             (dossier cherché : {})",
            work.map_or_else(|| "?".into(), |w| w.display().to_string())
        ),
        None => println!(
            "cargo:warning=fv-tpmd : libtpms/OpenSSL statiques absentes, démon compilé sans TPM \
             (cargo xtask tpm les construit)"
        ),
    }
}
