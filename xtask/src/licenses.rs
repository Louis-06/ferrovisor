//! Licences des logiciels tiers embarqués dans l'app : `Contents/Resources/Licenses`.
//!
//! - `LICENSE.txt`, `NOTICE.txt` : ceux de Ferrovisor ;
//! - `THIRD-PARTY.txt` : composants natifs (textes rangés dans `licenses/` du dépôt), puis chaque
//!   crate Rust liée dans un des binaires livrés (textes lus dans les sources de la crate).
//!
//! Une livraison complète (`cargo xtask dmg`) échoue si un texte manque.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::util::*;

pub const DIR: &str = "Contents/Resources/Licenses";

/// Composant natif : nom, licence, adresse des sources exactes, fichier de `licenses/`.
struct Component {
    name: &'static str,
    license: &'static str,
    source: &'static str,
    file: &'static str,
}

const COMPONENTS: &[Component] = &[
    Component {
        name: "OpenSSL 3.5.10 (fv-tpmd)",
        license: "Apache-2.0",
        source: "https://github.com/openssl/openssl/releases/tag/openssl-3.5.10",
        file: "openssl.txt",
    },
    Component {
        name: "libtpms 0.10.3 (fv-tpmd)",
        license: "BSD-3-Clause and TCG license",
        source: "https://github.com/stefanberger/libtpms/tree/v0.10.3",
        file: "libtpms.txt",
    },
    Component {
        name: "EDK2 edk2-stable202611 (UEFI firmware)",
        license: "BSD-2-Clause-Patent",
        source: "https://github.com/tianocore/edk2/tree/edk2-stable202611 (built by scripts/build-firmware.sh)",
        file: "edk2.txt",
    },
    Component {
        name: "virglrenderer (3D stack)",
        license: "MIT",
        source: "https://github.com/utmapp/virglrenderer/tree/dd0652b13e589c4c124ea79123a3adcd85173f4f, \
                 modified by scripts/lib/virgl-venus-hvf.patch",
        file: "virglrenderer.txt",
    },
    Component {
        name: "DXMT (3D stack, libdxmt-native.dylib: separate, replaceable library)",
        license: "LGPL-2.1-or-later",
        source: "https://github.com/utmapp/dxmt/tree/0df22f61837f39c701f025aac1eb9783ec95a963 merged with \
                 https://github.com/3Shain/dxmt/tree/f9bff574266e135291e00099de2268738b1f72ce and modified by \
                 scripts/lib/dxmt-d3d12-native.patch (built by scripts/build-3d-stack.sh)",
        file: "dxmt.txt",
    },
    Component {
        name: "LLVM 15.0.7 (inside libdxmt-native.dylib), libunwind and compiler-rt (Windows agent)",
        license: "Apache-2.0 WITH LLVM-exception",
        source: "https://github.com/llvm/llvm-project/tree/llvmorg-15.0.7",
        file: "llvm.txt",
    },
    Component {
        name: "libepoxy (3D stack)",
        license: "MIT",
        source: "https://github.com/anholt/libepoxy/tree/d1f952c4565c389d82fd1657153e84e050f35b27",
        file: "libepoxy.txt",
    },
    Component {
        name: "MoltenVK 1.4.2 (3D stack), with SPIRV-Cross, SPIRV-Tools, Volk and cereal",
        license: "Apache-2.0, MIT, BSD-3-Clause",
        source: "https://github.com/KhronosGroup/MoltenVK/tree/db66022459ffb663aa2b50f6b018bc2e124f5edf \
                 (dependency revisions in ExternalRevisions/)",
        file: "moltenvk.txt",
    },
    Component {
        name: "Mesa (Windows 3D driver v0.6 signed by Microsoft, user-mode part)",
        license: "MIT",
        source: "https://github.com/utmapp/mesa/tree/68b837cda82b83e4778f60dc40b471b0545ea9c3",
        file: "mesa.txt",
    },
    Component {
        name: "viogpu3d (Windows 3D driver v0.6 signed by Microsoft: kernel part and resolution service)",
        license: "BSD-3-Clause",
        source: "https://github.com/utmapp/viogpu-wddm/tree/d25bb08c4a9cfb034f4db9ea9e2982a8be02e86b",
        file: "viogpu3d.txt",
    },
    Component {
        name: "musl (Linux agent)",
        license: "MIT",
        source: "https://musl.libc.org",
        file: "musl.txt",
    },
    Component {
        name: "MinGW-w64 runtime (Windows agent)",
        license: "ZPL-2.1, MIT and public domain",
        source: "https://github.com/mingw-w64/mingw-w64",
        file: "mingw-w64.txt",
    },
    Component {
        name: "Rust standard library",
        license: "MIT OR Apache-2.0",
        source: "https://github.com/rust-lang/rust",
        file: "rust-std.txt",
    },
];

/// Texte de repli pour les crates publiées sans leur licence (uniffi).
const CRATE_FALLBACK: &[(&str, &str)] = &[("MPL-2.0", "mpl-2.0.txt")];

const TARGETS: &[&str] = &[
    "aarch64-apple-darwin",
    "aarch64-unknown-linux-musl",
    "aarch64-pc-windows-gnullvm",
];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Crate {
    name: String,
    version: String,
    license: String,
    source: String,
    dir: String,
}

/// Crates tierces atteintes depuis le dépôt (sauf `xtask`) par les dépendances normales.
fn crates_of(meta: &Value) -> BTreeSet<Crate> {
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let packages: BTreeMap<String, Value> = list(&meta["packages"])
        .into_iter()
        .map(|p| (text(&p["id"]), p))
        .collect();
    let nodes: BTreeMap<String, Value> = list(&meta["resolve"]["nodes"])
        .into_iter()
        .map(|n| (text(&n["id"]), n))
        .collect();
    let mut todo: Vec<String> = list(&meta["workspace_members"])
        .iter()
        .map(text)
        .filter(|id| packages.get(id).is_some_and(|p| p["name"] != "xtask"))
        .collect();
    let mut seen = BTreeSet::new();
    let mut out = BTreeSet::new();
    while let Some(id) = todo.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(p) = packages.get(&id).filter(|p| !p["source"].is_null()) {
            let manifest = text(&p["manifest_path"]);
            out.insert(Crate {
                name: text(&p["name"]),
                version: text(&p["version"]),
                license: text(&p["license"]),
                source: text(&p["repository"]),
                dir: Path::new(&manifest)
                    .parent()
                    .map(|d| d.display().to_string())
                    .unwrap_or_default(),
            });
        }
        for d in nodes.get(&id).map(|n| list(&n["deps"])).unwrap_or_default() {
            // `kind` nul : dépendance normale (ni construction, ni test).
            if list(&d["dep_kinds"]).iter().any(|k| k["kind"].is_null()) {
                todo.push(text(&d["pkg"]));
            }
        }
    }
    out
}

fn is_license_file(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    [
        "LICENSE",
        "LICENCE",
        "COPYING",
        "COPYRIGHT",
        "NOTICE",
        "UNLICENSE",
    ]
    .iter()
    .any(|p| n.starts_with(p))
}

/// Textes de licence à la racine d'une crate, triés par nom de fichier.
fn crate_texts(dir: &Path) -> Res<Vec<String>> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .map_err(ctx(format!("lecture de {}", dir.display())))?
        .flatten()
        .filter(|e| is_license_file(&e.file_name().to_string_lossy()) && e.path().is_file())
        .map(|e| e.path())
        .collect();
    files.sort();
    files
        .iter()
        .map(|p| {
            let b = fs::read(p).map_err(ctx(format!("lecture de {}", p.display())))?;
            Ok(String::from_utf8_lossy(&b)
                .replace("\r\n", "\n")
                .trim()
                .to_string())
        })
        .collect()
}

const RULE: &str =
    "================================================================================\n";

/// Écrit le dossier des licences. Renvoie les textes manquants.
fn write(root: &Path, dst: &Path, crates: &BTreeSet<Crate>) -> Res<Vec<String>> {
    fs::create_dir_all(dst).map_err(ctx("création de Licenses"))?;
    copy_file(&root.join("LICENSE"), &dst.join("LICENSE.txt"))?;
    copy_file(&root.join("NOTICE"), &dst.join("NOTICE.txt"))?;
    let texts = root.join("licenses");
    let mut missing = Vec::new();
    let mut out = String::from(
        "Third-party software included in Ferrovisor\n\n\
         Ferrovisor itself is licensed under Apache-2.0 (LICENSE.txt, NOTICE.txt).\n\
         The software below keeps its own license.\n\n",
    );
    for c in COMPONENTS {
        out.push_str(&format!(
            "{RULE}{}\nLicense: {}\nSource: {}\n{RULE}\n",
            c.name, c.license, c.source
        ));
        match fs::read_to_string(texts.join(c.file)) {
            Ok(t) => out.push_str(&format!("{}\n\n", t.trim())),
            Err(_) => missing.push(format!("licenses/{} ({})", c.file, c.name)),
        }
    }
    // Un même texte sert à beaucoup de crates : il n'est écrit qu'une fois, après leur liste.
    let mut by_text: BTreeMap<Vec<String>, Vec<&Crate>> = BTreeMap::new();
    for c in crates {
        let mut t = crate_texts(Path::new(&c.dir))?;
        if t.is_empty() {
            match CRATE_FALLBACK.iter().find(|(l, _)| *l == c.license) {
                Some((_, f)) => match fs::read_to_string(texts.join(f)) {
                    Ok(s) => t.push(s.trim().to_string()),
                    Err(_) => missing.push(format!("licenses/{f} (crate {})", c.name)),
                },
                None => missing.push(format!("crate {} {} ({})", c.name, c.version, c.license)),
            }
        }
        by_text.entry(t).or_default().push(c);
    }
    out.push_str(&format!("{RULE}Rust crates\n{RULE}\n"));
    for (t, list) in &by_text {
        for c in list {
            out.push_str(&format!(
                "- {} {}: {} ({})\n",
                c.name, c.version, c.license, c.source
            ));
        }
        out.push('\n');
        for s in t {
            out.push_str(&format!("{s}\n\n"));
        }
        out.push_str(RULE);
    }
    fs::write(dst.join("THIRD-PARTY.txt"), out).map_err(ctx("écriture de THIRD-PARTY.txt"))?;
    Ok(missing)
}

pub fn embed(app: &Path, complete: bool) -> Res<()> {
    let mut crates = BTreeSet::new();
    for t in TARGETS {
        let json = capture(cargo().args([
            "metadata",
            "--format-version",
            "1",
            "--locked",
            "--filter-platform",
            t,
        ]))?;
        let meta: Value = serde_json::from_str(&json).map_err(ctx("cargo metadata"))?;
        crates.extend(crates_of(&meta));
    }
    let missing = write(&root(), &app.join(DIR), &crates)?;
    if !missing.is_empty() {
        let msg = format!("textes de licence manquants : {}", missing.join(", "));
        if complete {
            return Err(msg);
        }
        eprintln!("avertissement : {msg}");
    }
    println!("licences embarquées : {} crates -> {DIR}", crates.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn seules_les_dependances_livrees_sont_listees() {
        let pkg = |id: &str, name: &str, source: Value| {
            json!({"id": id, "name": name, "version": "1.0.0", "license": "MIT", "source": source,
                   "repository": null, "manifest_path": format!("/r/{name}/Cargo.toml")})
        };
        let dep = |id: &str, kind: Value| json!({"pkg": id, "dep_kinds": [{"kind": kind}]});
        let reg = json!("registry");
        let meta = json!({
            "workspace_members": ["app", "x"],
            "packages": [pkg("app", "app", Value::Null), pkg("x", "xtask", Value::Null),
                pkg("a", "a", reg.clone()), pkg("b", "b", reg.clone()), pkg("c", "c", reg.clone()),
                pkg("d", "d", reg)],
            "resolve": {"nodes": [
                {"id": "app", "deps": [dep("a", Value::Null), dep("c", json!("dev"))]},
                {"id": "x", "deps": [dep("d", Value::Null)]},
                {"id": "a", "deps": [dep("b", Value::Null)]},
                {"id": "b", "deps": [dep("a", Value::Null)]},
            ]}
        });
        let names: Vec<String> = crates_of(&meta).into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["a", "b"]);
    }

    #[test]
    fn un_texte_absent_est_signale() {
        let d = tempfile::tempdir().unwrap();
        for f in ["LICENSE", "NOTICE"] {
            fs::write(d.path().join(f), "x").unwrap();
        }
        let krate = d.path().join("k");
        fs::create_dir(&krate).unwrap();
        fs::write(krate.join("LICENSE-MIT"), "texte MIT\r\n").unwrap();
        let mk = |name: &str, dir: &Path| Crate {
            name: name.into(),
            version: "1".into(),
            license: "MIT".into(),
            source: String::new(),
            dir: dir.display().to_string(),
        };
        let vide = d.path().join("v");
        fs::create_dir(&vide).unwrap();
        let out = d.path().join("out");
        let missing = write(
            d.path(),
            &out,
            &[mk("bonne", &krate), mk("nue", &vide)].into(),
        )
        .unwrap();
        assert_eq!(missing.len(), COMPONENTS.len() + 1);
        assert!(missing.last().unwrap().contains("nue"));
        let t = fs::read_to_string(out.join("THIRD-PARTY.txt")).unwrap();
        assert!(t.contains("- bonne 1: MIT") && t.contains("texte MIT\n"));
    }
}
