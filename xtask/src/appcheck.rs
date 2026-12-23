//! Contrôle de l'app empaquetée (`cargo xtask verify`) : composants présents et signés, aucune
//! dépendance hors système (pas de `/opt/homebrew`), aucun qemu, firmware conforme.

use std::fs;
use std::path::{Path, PathBuf};

use crate::util::*;
use crate::verify::step;

/// Fichiers exécutables exigés (relatifs à l'app).
pub const REQUIRED_EXEC: &[&str] = &[
    "Contents/MacOS/Ferrovisor",
    "Contents/MacOS/fvctl",
    "Contents/MacOS/fv-vmm",
    "Contents/MacOS/fv-tpmd",
    "Contents/MacOS/fv-smbd",
    "Contents/MacOS/fv-netd",
    "Contents/MacOS/fv-agent-relay",
    "Contents/Helpers/FerrovisorAppProxy",
    "Contents/Resources/fv-agent-linux",
    "Contents/Resources/3d/libexec/virgl_render_server",
    "Contents/Resources/net-helper/fv-net-helper",
    "Contents/Resources/net-helper/fv-net-helper-setup",
];

/// Autres fichiers exigés.
pub const REQUIRED_FILES: &[&str] = &[
    "Contents/Info.plist",
    "Contents/Resources/Licenses/LICENSE.txt",
    "Contents/Resources/Licenses/NOTICE.txt",
    "Contents/Resources/Licenses/THIRD-PARTY.txt",
    "Contents/Resources/AppIcon.icns",
    "Contents/Resources/fv-agent.exe",
    "Contents/Resources/viogpu3d-arm64/viogpu3d.inf",
    "Contents/Resources/viogpu3d-arm64/viogpu3d.cat",
    "Contents/Resources/firmware/ferrovisor-aarch64-code.fd",
    "Contents/Resources/firmware/ferrovisor-aarch64-vars.fd",
    "Contents/Resources/firmware/manifest.json",
    "Contents/Resources/3d/lib/libvirglrenderer.1.dylib",
    "Contents/Resources/3d/lib/libMoltenVK.dylib",
    "Contents/Resources/net-helper/install-net-helper.sh",
    "Contents/Resources/net-helper/uninstall-net-helper.sh",
];

/// Ce fichier commence-t-il par une en-tête Mach-O (ou « fat ») ?
pub fn is_macho(p: &Path) -> bool {
    use std::io::Read;
    let mut b = [0u8; 4];
    fs::File::open(p)
        .and_then(|mut f| f.read_exact(&mut b))
        .is_ok()
        && matches!(
            b,
            [0xcf, 0xfa, 0xed, 0xfe] | [0xce, 0xfa, 0xed, 0xfe] | [0xca, 0xfe, 0xba, 0xbe]
        )
}

/// Une bibliothèque liée est-elle acceptable (système, ou relative à l'app) ?
pub fn lib_allowed(l: &str) -> bool {
    l.starts_with("/usr/lib/")
        || l.starts_with("/System/Library/")
        || l.starts_with("@rpath/")
        || l.starts_with("@loader_path/")
        || l.starts_with("@executable_path/")
}

/// Bibliothèques liées (`otool -L`) et chemins d'exécution (`LC_RPATH`, `otool -l`) d'un Mach-O.
fn linked(p: &Path) -> Res<(Vec<String>, Vec<String>)> {
    let out = capture(command("/usr/bin/otool").arg("-L").arg(p))?;
    let libs: Vec<String> = out
        .lines()
        .skip(1)
        .filter_map(|l| l.split_whitespace().next().map(String::from))
        .collect();
    let out = capture(command("/usr/bin/otool").arg("-l").arg(p))?;
    let mut rpaths = Vec::new();
    let mut in_rpath = false;
    for l in out.lines() {
        let l = l.trim();
        if l.starts_with("cmd ") {
            in_rpath = l == "cmd LC_RPATH";
        } else if in_rpath {
            if let Some(r) = l.strip_prefix("path ") {
                rpaths.push(r.split(" (offset").next().unwrap_or(r).to_string());
            }
        }
    }
    Ok((libs, rpaths))
}

/// Tous les Mach-O de l'app (chemins absolus, triés).
pub fn macho_files(app: &Path) -> Res<Vec<PathBuf>> {
    Ok(list_files(app)?
        .into_iter()
        .map(|r| app.join(r))
        .filter(|p| is_macho(p))
        .collect())
}

fn rel(app: &Path, p: &Path) -> String {
    p.strip_prefix(app).unwrap_or(p).display().to_string()
}

/// Fichiers texte de l'app qui contiennent un chemin personnel (`/Users/`, `/Volumes/`).
pub fn personal_paths(app: &Path) -> Res<Vec<String>> {
    let mut bad = Vec::new();
    for r in list_files(app)? {
        let p = app.join(&r);
        let Ok(m) = fs::metadata(&p) else { continue };
        if !m.is_file() || m.len() > 2_000_000 || is_macho(&p) {
            continue;
        }
        let Ok(b) = fs::read(&p) else { continue };
        if b.contains(&0) {
            continue;
        }
        let t = String::from_utf8_lossy(&b);
        if t.contains("/Users/") || t.contains("/Volumes/") {
            bad.push(r.display().to_string());
        }
    }
    Ok(bad)
}

/// Chemin public laissé par les constructeurs de llvm-mingw dans leur libunwind, liée à l'agent Windows. Il commence
/// comme le dossier personnel des Mac de GitHub (`/Users/runner`), sans venir de la machine qui construit.
const LLVM_MINGW_PATH: &[u8] = b"/Users/runner/work/llvm-mingw/llvm-mingw/";

/// Fichiers de l'app dont les octets contiennent `home` (le dossier personnel de la machine qui
/// construit, lu à l'exécution). Le contenu compressé du firmware n'est pas décompressé ici :
/// `scripts/build-firmware.sh` compile hors du dossier personnel.
pub fn home_in_binaries(app: &Path, home: &str) -> Res<Vec<String>> {
    let mut bad = Vec::new();
    if home.len() < 2 {
        return Ok(bad);
    }
    let needle = home.as_bytes();
    for r in list_files(app)? {
        let p = app.join(&r);
        let Ok(m) = fs::metadata(&p) else { continue };
        if !m.is_file() {
            continue;
        }
        let Ok(b) = fs::read(&p) else { continue };
        if b.windows(needle.len())
            .enumerate()
            .any(|(i, w)| w == needle && !b[i..].starts_with(LLVM_MINGW_PATH))
        {
            bad.push(r.display().to_string());
        }
    }
    Ok(bad)
}

// Chaque contrôle est un petit bloc dont les erreurs `?` deviennent un résultat de `step`.
#[allow(clippy::redundant_closure_call)]
pub fn audit(app: &Path, failures: &mut Vec<String>) {
    // 1. Composants présents (et exécutables).
    step(
        "app : composants présents",
        (|| {
            let mut missing = Vec::new();
            for f in REQUIRED_EXEC {
                if !is_executable(&app.join(f)) {
                    missing.push(*f);
                }
            }
            for f in REQUIRED_FILES {
                if !app.join(f).is_file() {
                    missing.push(*f);
                }
            }
            if missing.is_empty() {
                Ok(format!(
                    "{} fichiers",
                    REQUIRED_EXEC.len() + REQUIRED_FILES.len()
                ))
            } else {
                Err(format!("manquants : {}", missing.join(", ")))
            }
        })(),
        failures,
    );
    // 2. Signature de chaque Mach-O + entitlement de fv-vmm.
    step(
        "app : chaque Mach-O est signé",
        (|| {
            let files = macho_files(app)?;
            let bad: Vec<String> = files
                .iter()
                .filter(|p| {
                    !quiet_ok(
                        command("/usr/bin/codesign")
                            .args(["--verify", "--strict"])
                            .arg(p),
                    )
                })
                .map(|p| rel(app, p))
                .collect();
            if bad.is_empty() {
                Ok(format!("{} Mach-O", files.len()))
            } else {
                Err(format!("signature invalide : {}", bad.join(", ")))
            }
        })(),
        failures,
    );
    step(
        "app : fv-vmm porte l'entitlement hyperviseur (et lui seul)",
        (|| {
            let key = "com.apple.security.hypervisor";
            if !fv_macos::codesign::has_entitlement(&app.join("Contents/MacOS/fv-vmm"), key) {
                return Err("absent de fv-vmm".into());
            }
            let autres: Vec<String> = macho_files(app)?
                .into_iter()
                .filter(|p| !p.ends_with("Contents/MacOS/fv-vmm"))
                .filter(|p| fv_macos::codesign::has_entitlement(p, key))
                .map(|p| rel(app, &p))
                .collect();
            if autres.is_empty() {
                Ok("présent sur fv-vmm uniquement".into())
            } else {
                Err(format!("aussi sur : {}", autres.join(", ")))
            }
        })(),
        failures,
    );
    // 3. Dépendances : rien hors système / app, rien de Homebrew, pas de qemu.
    step(
        "app : aucune dépendance à /opt/homebrew ni /usr/local (otool -L sur tous les Mach-O)",
        (|| {
            let files = macho_files(app)?;
            let mut bad = Vec::new();
            for p in &files {
                let (libs, rpaths) = linked(p)?;
                for l in &libs {
                    let local = l
                        .strip_prefix("@loader_path/")
                        .map(|n| p.parent().unwrap().join(n));
                    if !lib_allowed(l) || local.is_some_and(|f| !f.exists()) {
                        bad.push(format!("{} -> {l}", rel(app, p)));
                    }
                }
                for r in &rpaths {
                    if r.starts_with("/opt/homebrew") || r.starts_with("/usr/local") {
                        bad.push(format!("{} (LC_RPATH) -> {r}", rel(app, p)));
                    }
                }
            }
            if bad.is_empty() {
                Ok(format!("{} Mach-O contrôlés", files.len()))
            } else {
                Err(bad.join(" ; "))
            }
        })(),
        failures,
    );
    step(
        "app : aucun qemu",
        (|| {
            let bad: Vec<String> = list_files(app)?
                .into_iter()
                .filter(|r| r.to_string_lossy().to_lowercase().contains("qemu"))
                .map(|r| r.display().to_string())
                .collect();
            if bad.is_empty() {
                Ok("aucun fichier".into())
            } else {
                Err(bad.join(", "))
            }
        })(),
        failures,
    );
    // 4. Firmware conforme à son manifeste.
    step(
        "app : firmware de production (Secure Boot, AHCI, empreintes)",
        crate::app::check_firmware_manifest(&app.join("Contents/Resources/firmware"))
            .map(|()| "conforme au manifeste".into()),
        failures,
    );
    step(
        "app : pilote 3D Windows signé (empreintes épinglées)",
        crate::gpudriver::check(&app.join("Contents/Resources/viogpu3d-arm64"))
            .map(|()| "paquet exact".into()),
        failures,
    );
    // 5. Aucun chemin personnel dans les fichiers texte.
    step(
        "app : aucun chemin personnel dans les fichiers texte",
        personal_paths(app).and_then(|b| {
            if b.is_empty() {
                Ok("aucun".into())
            } else {
                Err(b.join(", "))
            }
        }),
        failures,
    );
    // 6. Aucun exécutable ne contient le dossier personnel de la machine (valeur lue à l'exécution).
    step(
        "app : aucun dossier personnel dans les exécutables",
        std::env::var("HOME")
            .map_err(|_| "HOME non défini".to_string())
            .and_then(|h| home_in_binaries(app, &h))
            .and_then(|bad| {
                if bad.is_empty() {
                    Ok("aucun".into())
                } else {
                    Err(bad.join(", "))
                }
            }),
        failures,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bibliotheques_autorisees() {
        assert!(lib_allowed("/usr/lib/libSystem.B.dylib"));
        assert!(lib_allowed(
            "/System/Library/Frameworks/Metal.framework/Versions/A/Metal"
        ));
        assert!(lib_allowed("@loader_path/libepoxy.0.dylib"));
        assert!(!lib_allowed(
            "/opt/homebrew/opt/glib/lib/libglib-2.0.0.dylib"
        ));
        assert!(!lib_allowed("/usr/local/lib/libx.dylib"));
    }

    #[test]
    fn macho_detecte_par_l_en_tete() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a");
        fs::write(&a, [0xcf, 0xfa, 0xed, 0xfe, 0, 0]).unwrap();
        let b = d.path().join("b");
        fs::write(&b, "texte").unwrap();
        assert!(is_macho(&a) && !is_macho(&b));
    }

    #[test]
    fn chemins_personnels_dans_les_textes() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("ok.txt"), "rien").unwrap();
        fs::write(d.path().join("mal.txt"), "voir /Users/x/y").unwrap();
        fs::write(
            d.path().join("bin"),
            [0u8, b'/', b'U', b's', b'e', b'r', b's', b'/'],
        )
        .unwrap();
        assert_eq!(
            personal_paths(d.path()).unwrap(),
            vec!["mal.txt".to_string()]
        );
    }

    #[test]
    fn dossier_personnel_dans_les_binaires() {
        let d = tempfile::tempdir().unwrap();
        let home = "/Users/exemple-test";
        fs::create_dir_all(d.path().join("Contents/MacOS")).unwrap();
        fs::create_dir_all(d.path().join("Contents/Resources/firmware")).unwrap();
        fs::write(d.path().join("Contents/MacOS/propre"), b"\0abc\0").unwrap();
        fs::write(
            d.path().join("Contents/MacOS/sale"),
            format!("\0{home}/x\0"),
        )
        .unwrap();
        fs::write(
            d.path().join("Contents/Resources/firmware/code"),
            format!("\0{home}/y\0"),
        )
        .unwrap();
        assert_eq!(
            home_in_binaries(d.path(), home).unwrap(),
            ["Contents/MacOS/sale", "Contents/Resources/firmware/code"]
        );
        // Construction chez GitHub : seul le chemin de llvm-mingw est admis.
        let agent = d.path().join("Contents/MacOS/propre");
        let mingw = "/Users/runner/work/llvm-mingw/llvm-mingw/x.hpp\0";
        fs::write(&agent, mingw).unwrap();
        let runner = |d: &Path| home_in_binaries(d, "/Users/runner").unwrap();
        assert!(runner(d.path()).is_empty());
        fs::write(&agent, format!("{mingw}/Users/runner/work/autre")).unwrap();
        assert_eq!(runner(d.path()), ["Contents/MacOS/propre"]);
    }
}
