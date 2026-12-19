//! Test d'intégration facultatif : démarre un Windows 11 ARM déjà installé jusqu'au bureau.
//!
//! Il faut un disque brut Windows (p. ex. celui d'une VM convertie par `fvctl convert-backend`) et les
//! variables UEFI correspondantes ; le test travaille sur un **clone APFS** (`cp -c`), l'original
//! n'est jamais modifié. Sans `FV_VMM_WINDOWS_DISK` le test est ignoré (même avec `FV_VMM_REQUIRE`).
//!
//! * `FV_VMM_WINDOWS_DISK`  : disque brut (démarré en NVMe)
//! * `FV_VMM_WINDOWS_VARS`  : variables UEFI (entrée « Windows Boot Manager »)
//! * `FV_VMM_WINDOWS_CODE`  : firmware (défaut `~/.ferrovisor/firmware/ferrovisor-aarch64-code.fd`)
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Délai maximal pour voir le bureau (≈ 10 s en pratique).
const DESKTOP_TIMEOUT: Duration = Duration::from_secs(150);

/// Statistiques d'une capture : (luminance moyenne, nombre de couleurs distinctes).
fn stats(png_path: &Path) -> Option<(f64, usize)> {
    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(png_path).ok()?));
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let bpp = info.color_type.samples();
    let mut colors = std::collections::HashSet::new();
    let (mut sum, mut n) = (0u64, 0u64);
    for px in buf[..info.buffer_size()].chunks_exact(bpp) {
        let (r, g, b) = (
            u64::from(px[0]),
            u64::from(px[1 % bpp]),
            u64::from(px[2 % bpp]),
        );
        sum += (r * 299 + g * 587 + b * 114) / 1000;
        n += 1;
        colors.insert((px[0], px[1 % bpp], px[2 % bpp]));
    }
    (n > 0).then(|| (sum as f64 / n as f64, colors.len()))
}

/// Vrai pour un écran de bureau (fond d'écran clair et riche) ; faux pour un écran noir ou
/// quasi noir portant du texte (firmware, écran d'arrêt BSOD, réparation).
fn looks_like_desktop(mean_luma: f64, colors: usize) -> bool {
    mean_luma > 25.0 && colors > 2000
}

#[test]
fn critere_de_bureau() {
    assert!(looks_like_desktop(60.0, 30_000));
    assert!(!looks_like_desktop(2.0, 40)); // BSOD / WinRE : noir, peu de couleurs
    assert!(!looks_like_desktop(60.0, 100)); // aplat uni
}

#[test]
fn windows_installe_atteint_le_bureau() {
    let (Some(disk), Some(vars)) = (
        std::env::var_os("FV_VMM_WINDOWS_DISK").map(PathBuf::from),
        std::env::var_os("FV_VMM_WINDOWS_VARS").map(PathBuf::from),
    ) else {
        eprintln!("IGNORÉ : FV_VMM_WINDOWS_DISK / FV_VMM_WINDOWS_VARS non définis");
        return;
    };
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let code = std::env::var_os("FV_VMM_WINDOWS_CODE")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".ferrovisor/firmware/ferrovisor-aarch64-code.fd"));
    assert!(code.is_file(), "firmware absent : {}", code.display());

    let dir = tempfile::tempdir_in(disk.parent().unwrap()).unwrap();
    let clone = dir.path().join("disk.raw");
    let st = Command::new("cp")
        .arg("-c")
        .arg(&disk)
        .arg(&clone)
        .status()
        .unwrap();
    assert!(st.success(), "clonage APFS impossible (même volume requis)");
    let vars_copy = dir.path().join("vars.fd");
    std::fs::copy(&vars, &vars_copy).unwrap();

    // Binaire signé ad hoc (le binaire de `target/` n'est pas touché).
    let vmm = dir.path().join("fv-vmm");
    std::fs::copy(env!("CARGO_BIN_EXE_fv-vmm"), &vmm).unwrap();
    let ent = Path::new(env!("CARGO_MANIFEST_DIR")).join("hypervisor.entitlements");
    assert!(Command::new("codesign")
        .args(["--force", "-s", "-", "--entitlements"])
        .arg(&ent)
        .arg(&vmm)
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success());

    let shot = dir.path().join("ecran.png");
    let mut child = Command::new(&vmm)
        .arg("--code")
        .arg(&code)
        .arg("--vars")
        .arg(&vars_copy)
        .args([
            "--cpus", "4", "--memory", "4096", "--serial", "none", "--nvme",
        ])
        .arg(&clone)
        .arg("--screenshot")
        .arg(&shot)
        .args(["--screenshot-every", "5", "--timeout", "200"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .expect("lancement de fv-vmm");
    let t0 = Instant::now();
    let mut last = None;
    let mut ok = false;
    while t0.elapsed() < DESKTOP_TIMEOUT {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("fv-vmm s'est arrêté prématurément : {status}");
        }
        std::thread::sleep(Duration::from_secs(5));
        if let Some((l, c)) = stats(&shot) {
            last = Some((l, c));
            if looks_like_desktop(l, c) {
                ok = true;
                break;
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        ok,
        "bureau Windows non atteint (dernière capture : {last:?})"
    );
}
