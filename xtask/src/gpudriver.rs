//! Pilote 3D Windows signé par Microsoft, livré tel quel dans l'app (projet UTM, `viogpu-wddm`).
//!
//! Il n'est pas reconstruit ici : une reconstruction perdrait la signature. `cargo xtask gpu-driver
//! ARCHIVE` range l'archive publiée dans `target/guest/viogpu3d-arm64` ; l'archive puis chaque
//! fichier doivent avoir l'empreinte épinglée ci-dessous. Une livraison complète et `cargo xtask
//! verify` refusent tout autre contenu.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::util::*;

/// Page de la version d'où vient l'archive.
pub const RELEASE: &str = "https://github.com/utmapp/viogpu-wddm/releases/tag/v0.6";
const ARCHIVE: &str = "viogpu3d-arm64x-signed.zip";
const ARCHIVE_SHA256: &str = "723131a1d0a8b7f01037b7efe3b6ac7b90f034734460885fba0edd7d8c75425f";

const FILES: &[(&str, &str)] = &[
    (
        "neptune_umd.dll",
        "22b235b484210ee881012b107a28abb406a44f1d38424dec7fb096bd35c5c3be",
    ),
    (
        "neptune_umd_arm64.dll",
        "358020d083db0a99c23bcd55bbd134cf310c9bffb832ed1cd61f86eb2510012b",
    ),
    (
        "neptune_umd_ec.dll",
        "be1c181488e5a90188361318261f373a17d3f53131bcf8e0e8aabc64af3dea14",
    ),
    (
        "neptune_umd_x86.dll",
        "94230571c1f8c713797bb4c216f6f06767f9a466f3810161563d03ec3af8655d",
    ),
    (
        "vgpusrv.exe",
        "e2134c7e9c23718f8cf7d6182591605e36e7a12c5227a90c22da250d6a6054ab",
    ),
    (
        "viogpu3d.cat",
        "f939b90f49d7cd25b9170aff31289829c9bb61df11565a89058a7bbb644ecbc9",
    ),
    (
        "viogpu3d.inf",
        "b5b05426e733c81f3991c195be01423f72ad80fac97cdde9b5d2e6198c8602c2",
    ),
    (
        "viogpu3d.sys",
        "24824d4df669987313f06c382e39db2866f408c213b6cbca916a2e01f342d31b",
    ),
    (
        "viogpuap.exe",
        "186208eb304786eaccc3abb605e5765c455b65f25764c848616f3536019b7b00",
    ),
    (
        "virtio_icd.json",
        "4f3e176091710d854581222e72f9e7d25f52eb660e3da1e8475580131c243ed2",
    ),
    (
        "vulkan_virtio.dll",
        "48d77f79a99a7ce23213cdc0c219b202ed3f8323b1250cc9dcdf3217a42f8167",
    ),
    (
        "vulkan_virtio_arm64.dll",
        "daaed348725189f8a411abe2b7034b98b462319cb37630b29716254b73519b32",
    ),
    (
        "vulkan_virtio_ec.dll",
        "b3e6d7a914fc2f9824f05adf52da9d11b9163c2662be956fb2043141b1a698c9",
    ),
];

/// `dir` contient-il exactement le paquet signé attendu ?
pub fn check(dir: &Path) -> Res<()> {
    check_against(dir, FILES)
}

fn check_against(dir: &Path, files: &[(&str, &str)]) -> Res<()> {
    let mut found: BTreeSet<String> = list_files(dir)?
        .into_iter()
        .map(|p| p.display().to_string())
        .collect();
    for (name, sha) in files {
        if !found.remove(*name) {
            return Err(format!("pilote 3D : {name} absent de {}", dir.display()));
        }
        if sha256_file(&dir.join(name))? != *sha {
            return Err(format!("pilote 3D : {name} n'a pas l'empreinte attendue"));
        }
    }
    match found.into_iter().next() {
        Some(extra) => Err(format!("pilote 3D : fichier inattendu {extra}")),
        None => Ok(()),
    }
}

/// `cargo xtask gpu-driver ARCHIVE`.
pub fn run(args: &[&str]) -> Res<()> {
    let [archive] = args else {
        return Err(format!(
            "usage : cargo xtask gpu-driver {ARCHIVE}  (archive de {RELEASE})"
        ));
    };
    let archive = Path::new(archive);
    if sha256_file(archive)? != ARCHIVE_SHA256 {
        return Err(format!(
            "{} n'a pas l'empreinte attendue ({ARCHIVE_SHA256})",
            archive.display()
        ));
    }
    let guest = root().join("target/guest");
    let dst = guest.join("viogpu3d-arm64");
    let tmp = guest.join("viogpu3d-arm64.nouveau");
    if tmp.exists() {
        fs::remove_dir_all(&tmp).map_err(ctx("nettoyage du dossier temporaire"))?;
    }
    fs::create_dir_all(&tmp).map_err(ctx("création du dossier temporaire"))?;
    // `-j` : sans les dossiers de l'archive ; son contenu est déjà garanti par son empreinte.
    run_quiet_unzip(archive, &tmp)?;
    check(&tmp)?;
    if dst.exists() {
        // Un paquet construit par scripts/build-viogpu3d.sh est long à refaire : mis de côté.
        if check(&dst).is_ok() {
            fs::remove_dir_all(&dst).map_err(ctx("remplacement du paquet"))?;
        } else {
            let old = guest.join("viogpu3d-arm64-precedent");
            if old.exists() {
                return Err(format!(
                    "{} existe déjà : déplacez-le ou supprimez-le",
                    old.display()
                ));
            }
            fs::rename(&dst, &old).map_err(ctx("mise de côté de l'ancien paquet"))?;
            println!("==> Ancien paquet mis de côté : {}", old.display());
        }
    }
    fs::rename(&tmp, &dst).map_err(ctx("mise en place du paquet"))?;
    println!("==> Pilote 3D signé : {}", dst.display());
    Ok(())
}

fn run_quiet_unzip(archive: &Path, dst: &Path) -> Res<()> {
    crate::util::run(
        command("/usr/bin/unzip")
            .args(["-q", "-j"])
            .arg(archive)
            .arg("-d")
            .arg(dst),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paquet_exact_exige() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("a.sys"), "a").unwrap();
        let sha = sha256_hex(b"a");
        let files = [("a.sys", sha.as_str())];
        assert!(check_against(d.path(), &files).is_ok());
        // Fichier en trop (certificat de test, par exemple).
        fs::write(d.path().join("fv-test-signing.cer"), "c").unwrap();
        assert!(check_against(d.path(), &files).is_err());
        fs::remove_file(d.path().join("fv-test-signing.cer")).unwrap();
        // Contenu modifié, puis fichier absent.
        fs::write(d.path().join("a.sys"), "b").unwrap();
        assert!(check_against(d.path(), &files).is_err());
        fs::remove_file(d.path().join("a.sys")).unwrap();
        assert!(check_against(d.path(), &files).is_err());
    }

    /// Chaque fichier livré doit être connu du moteur, sinon l'agent ne le recevrait pas.
    #[test]
    fn noms_connus_du_moteur() {
        let src = fs::read_to_string(root().join("crates/fv-backend/src/tools_media.rs")).unwrap();
        for (name, sha) in FILES {
            assert!(src.contains(&format!("\"{name}\"")), "{name}");
            assert_eq!(sha.len(), 64);
        }
    }
}
