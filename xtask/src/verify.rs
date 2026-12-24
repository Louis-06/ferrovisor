//! `cargo xtask verify [APP]` : contrôle les artefacts déjà construits, sans rien construire.

use std::fs;
use std::path::Path;

use crate::checks;
use crate::util::*;

pub fn step(label: &str, r: Res<String>, failures: &mut Vec<String>) {
    match r {
        Ok(m) => println!("OK     {label} : {m}"),
        Err(e) => {
            println!("ÉCHEC  {label} : {e}");
            failures.push(label.to_string());
        }
    }
}

fn read(p: &Path) -> Res<Vec<u8>> {
    fs::read(p).map_err(|e| format!("{} illisible ({e}) : à construire d'abord", p.display()))
}

/// Nombre d'instructions AES (`aese`) du binaire. Le drapeau `--cfg aes_armv8` de
/// `.cargo/config.toml` doit survivre aux options de construction reproductible (étape 22b) : sans
/// lui, la signature SMB AES-CMAC est logicielle et 30 fois plus lente.
pub fn aes_instructions(exe: &Path) -> Res<usize> {
    read(exe)?;
    let out = capture(command("/usr/bin/otool").arg("-tv").arg(exe))?;
    let n = out
        .lines()
        .filter(|l| {
            l.split_whitespace()
                .nth(1)
                .is_some_and(|m| m.starts_with("aese"))
        })
        .count();
    if n == 0 {
        Err(format!(
            "aucune instruction aese dans {} : --cfg aes_armv8 perdu ?",
            exe.display()
        ))
    } else {
        Ok(n)
    }
}

pub fn run(args: &[&str]) -> Res<()> {
    let r = root();
    let mut failures = Vec::new();
    step(
        "agent Windows (DLL importées)",
        read(&r.join("target/guest/fv-agent.exe"))
            .and_then(|d| checks::check_pe_allowed_dlls(&d))
            .map(|d| format!("{} DLL, toutes système", d.len())),
        &mut failures,
    );
    step(
        "agent Linux (ELF AArch64 statique)",
        read(&r.join("target/guest/fv-agent-linux"))
            .and_then(|d| checks::check_elf_static_aarch64(&d))
            .map(|()| "statique, AArch64".into()),
        &mut failures,
    );
    step(
        "assistant réseau (Mach-O arm64, bibliothèques système, appel à vmnet)",
        read(&r.join("target/release/fv-net-helper"))
            .and_then(|d| checks::check_net_helper_macho(&d))
            .map(|()| "conforme".into()),
        &mut failures,
    );
    step(
        "fv-tpmd (libtpms et OpenSSL statiques, bibliothèques système seulement)",
        read(&r.join("target/release/fv-tpmd")).and_then(|_| {
            let out = capture(
                command("/usr/bin/otool")
                    .arg("-L")
                    .arg(r.join("target/release/fv-tpmd")),
            )?;
            let libs: Vec<String> = out
                .lines()
                .skip(1)
                .filter_map(|l| l.split_whitespace().next().map(String::from))
                .collect();
            crate::tpm::check_tpmd_libs(&libs)
                .map(|()| format!("{} bibliothèque(s) système", libs.len()))
        }),
        &mut failures,
    );
    step(
        "fv-smbd (instructions AES du processeur : --cfg aes_armv8 conservé)",
        aes_instructions(&r.join("target/release/fv-smbd"))
            .map(|n| format!("{n} instructions aese")),
        &mut failures,
    );
    let vmm = r.join("target/signed/fv-vmm");
    step(
        "fv-vmm (entitlement hyperviseur)",
        if fv_macos::codesign::has_entitlement(&vmm, "com.apple.security.hypervisor") {
            Ok("présent".into())
        } else {
            Err(format!("absent de {}", vmm.display()))
        },
        &mut failures,
    );
    let default_app = r.join("dist/dmg.noindex/Ferrovisor.app");
    let app_arg: Option<&Path> = match args.first() {
        Some(a) => Some(Path::new(a)),
        None => default_app.is_dir().then_some(default_app.as_path()),
    };
    if let Some(app) = app_arg {
        step(
            "signature de l'app (codesign --verify --deep --strict)",
            if quiet_ok(
                command("/usr/bin/codesign")
                    .args(["--verify", "--deep", "--strict"])
                    .arg(app),
            ) {
                Ok("valide".into())
            } else {
                Err(format!("{} : signature invalide", app.display()))
            },
            &mut failures,
        );
        crate::appcheck::audit(app, &mut failures);
    }
    if failures.is_empty() {
        println!("Tous les contrôles sont passés.");
        Ok(())
    } else {
        Err(format!(
            "{} contrôle(s) en échec : {}",
            failures.len(),
            failures.join(", ")
        ))
    }
}
