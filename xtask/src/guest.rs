//! Agents invités : `build-guest.sh` (Windows ARM64) et `build-guest-linux.sh` (Linux musl).

use std::fs;
use std::path::{Path, PathBuf};

use crate::checks;
use crate::util::*;

fn publish(src: &Path, name: &str) -> Res<PathBuf> {
    let dir = root().join("target/guest");
    fs::create_dir_all(&dir).map_err(ctx("création de target/guest"))?;
    let dst = dir.join(name);
    copy_file(src, &dst)?;
    Ok(dst)
}

pub fn windows() -> Res<()> {
    let r = root();
    let target = "aarch64-pc-windows-gnullvm";
    let mingw = std::env::var_os("FV_LLVM_MINGW")
        .map(PathBuf::from)
        .unwrap_or_else(|| r.join("../toolchains/llvm-mingw"));
    let clang = mingw.join("bin/aarch64-w64-mingw32-clang");
    if !is_executable(&clang) {
        return Err(format!(
            "llvm-mingw introuvable : {} (voir FV_LLVM_MINGW)",
            clang.display()
        ));
    }
    println!("==> Compilation de fv-agent ({target})");
    run(cargo()
        .env("CARGO_TARGET_AARCH64_PC_WINDOWS_GNULLVM_LINKER", &clang)
        .args(["build", "--release", "-p", "fv-agent", "--target", target]))?;
    let exe = r.join(format!("target/{target}/release/fv-agent.exe"));
    if !exe.is_file() {
        return Err(format!("{} absent", exe.display()));
    }
    println!("==> Vérification des DLL importées");
    let data = fs::read(&exe).map_err(ctx("lecture de fv-agent.exe"))?;
    let dlls = checks::pe_imported_dlls(&data)?;
    for d in &dlls {
        println!("    {d}");
    }
    checks::check_pe_allowed_dlls(&data)?;
    let dst = publish(&exe, "fv-agent.exe")?;
    println!(
        "Agent prêt : {} ({} octets)",
        dst.display(),
        file_size(&dst)?
    );
    // Empreinte annoncée par l'agent dans son Hello (agent_build) : calculée par l'agent lui-même
    // au lancement sur son propre fichier ; l'hôte compare avec celle de ce fichier.
    println!("SHA-256 : {}", sha256_file(&dst)?);
    sondes_3d(&clang)
}

/// Sondes 3D et outil de construction de viogpu3d (crate `fv-3d-tools`, étape 19j) : mêmes outils
/// que l'agent (cible gnullvm, éditeur de liens llvm-mingw), publiés dans `target/guest/3d/`.
/// Les sondes Direct3D ont le droit d'importer `d3d11.dll` et `dxgi.dll` en plus.
fn sondes_3d(clang: &Path) -> Res<()> {
    let r = root();
    let target = "aarch64-pc-windows-gnullvm";
    println!("==> Compilation des sondes 3D et de l'outil viogpu3d (fv-3d-tools, {target})");
    run(cargo()
        .env("CARGO_TARGET_AARCH64_PC_WINDOWS_GNULLVM_LINKER", clang)
        .args([
            "build",
            "--release",
            "-p",
            "fv-3d-tools",
            "--target",
            target,
        ]))?;
    let dir = r.join("target/guest/3d");
    fs::create_dir_all(&dir).map_err(ctx("création de target/guest/3d"))?;
    for (nom, plus) in [
        ("d3d11_probe", &["d3d11.dll", "dxgi.dll"][..]),
        ("d3d11_mapstress", &["d3d11.dll", "dxgi.dll"][..]),
        (
            "d3d11_close",
            &["d3d11.dll", "dxgi.dll", "d3dcompiler_47.dll"][..],
        ),
        (
            "d3d11_lists",
            &["d3d11.dll", "dxgi.dll", "d3dcompiler_47.dll"][..],
        ),
        (
            "d3d11_modes",
            &["d3d11.dll", "dxgi.dll", "user32.dll", "shell32.dll"][..],
        ),
        (
            "d3d11_order",
            &["d3d11.dll", "dxgi.dll", "user32.dll", "gdi32.dll"][..],
        ),
        (
            "d3d11_window",
            &["d3d11.dll", "dxgi.dll", "user32.dll", "gdi32.dll"][..],
        ),
        (
            "d3d12_probe",
            &["d3d12.dll", "dxgi.dll", "d3dcompiler_47.dll"][..],
        ),
        (
            "d3d12_window",
            &[
                "d3d12.dll",
                "dxgi.dll",
                "d3dcompiler_47.dll",
                "user32.dll",
                "gdi32.dll",
            ][..],
        ),
        ("d3d12_models", &["d3d12.dll", "dxgi.dll"][..]),
        ("d3d12_mesh", &["d3d12.dll", "dxgi.dll"][..]),
        ("vk_probe", &[][..]),
        (
            "bench_3d",
            &[
                "d3d11.dll",
                "d3d12.dll",
                "dxgi.dll",
                "d3dcompiler_47.dll",
                "user32.dll",
            ][..],
        ),
        (
            "cadence_3d",
            &["d3d11.dll", "dwmapi.dll", "dxgi.dll", "user32.dll"][..],
        ),
        ("fv_frames", &["advapi32.dll"][..]),
        ("fv_build_viogpu3d", &[][..]),
    ] {
        let exe = r.join(format!("target/{target}/release/{nom}.exe"));
        let data = fs::read(&exe).map_err(ctx(format!("lecture de {nom}.exe")))?;
        let dlls = checks::check_pe_allowed_dlls_plus(&data, plus)
            .map_err(|e| format!("{nom}.exe : {e}"))?;
        let dst = dir.join(format!("{nom}.exe"));
        copy_file(&exe, &dst)?;
        println!(
            "    {nom}.exe ({} octets) : {}",
            file_size(&dst)?,
            dlls.join(" ")
        );
    }
    Ok(())
}

pub fn linux() -> Res<()> {
    let r = root();
    let target = "aarch64-unknown-linux-musl";
    let installed = capture(command("rustup").args(["target", "list", "--installed"]))
        .map_err(|_| "rustup introuvable (la cible Rust ne peut pas être vérifiée)".to_string())?;
    if !installed.lines().any(|l| l.trim() == target) {
        return Err(format!(
            "Cible Rust {target} absente : installez-la avec « rustup target add {target} » (une seule fois),\n\
             puis relancez. Aucun autre outil n'est nécessaire (éditeur de liens rust-lld de Rust)."
        ));
    }
    println!("==> Compilation de fv-agent-linux ({target})");
    run(cargo().args([
        "build",
        "--release",
        "-p",
        "fv-agent-linux",
        "--target",
        target,
    ]))?;
    let bin = r.join(format!("target/{target}/release/fv-agent-linux"));
    if !bin.is_file() {
        return Err(format!("{} absent", bin.display()));
    }
    println!("==> Vérification : exécutable ELF AArch64 statique");
    let data = fs::read(&bin).map_err(ctx("lecture de fv-agent-linux"))?;
    checks::check_elf_static_aarch64(&data).map_err(|e| format!("{} {e}", bin.display()))?;
    let dst = publish(&bin, "fv-agent-linux")?;
    println!(
        "Agent Linux prêt : {} ({} octets)",
        dst.display(),
        file_size(&dst)?
    );
    println!("SHA-256 : {}", sha256_file(&dst)?);
    Ok(())
}
