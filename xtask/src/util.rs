//! Outils communs : chemins, lancement de programmes, copies, empreintes.

use std::ffi::OsStr;
use std::fmt::Display;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

pub type Res<T> = Result<T, String>;

pub fn ctx<E: Display>(what: impl Into<String>) -> impl FnOnce(E) -> String {
    let what = what.into();
    move |e| format!("{what} : {e}")
}

/// Racine du dépôt (le dossier qui contient `xtask/`).
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask est dans le dépôt")
        .to_path_buf()
}

/// Les scripts d'origine ajoutaient la toolchain Rust de Homebrew en tête du `PATH`.
const RUSTUP_BIN: &str = "/opt/homebrew/opt/rustup/bin";

fn path_with_rustup() -> String {
    let old = std::env::var("PATH").unwrap_or_default();
    if Path::new(RUSTUP_BIN).is_dir() {
        format!("{RUSTUP_BIN}:{old}")
    } else {
        old
    }
}

/// Commande préparée : `PATH` comme dans les scripts, répertoire courant = racine du dépôt.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut c = Command::new(program);
    c.env("PATH", path_with_rustup()).current_dir(root());
    c
}

/// `cargo` (celui qui a lancé xtask, sinon celui du PATH). Les constructions passent par
/// `--config target.'cfg(all())'.rustflags=[...]` (étape 22b) : les drapeaux de `.cargo/config.toml`
/// (`--cfg aes_armv8`, ceux de la cible musl) sont conservés, car cargo concatène les tableaux de
/// plusieurs sources au lieu de les remplacer (ce que ferait `RUSTFLAGS`).
pub fn cargo() -> Command {
    let mut c = command(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    if let Some(cfg) = remap_config(&path_remaps()) {
        c.arg("--config").arg(cfg);
    }
    c
}

/// Paires (préfixe réel, remplacement) à masquer dans les binaires : calculées à l'exécution,
/// du plus général au plus précis (rustc retient la dernière qui correspond).
pub fn path_remaps() -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = Vec::new();
    let mut add = |from: String, to: &str| {
        if from.len() > 1 && !v.iter().any(|(f, _)| *f == from) {
            v.push((from, to.to_string()));
        }
    };
    let home = std::env::var("HOME").unwrap_or_default();
    add(home.clone(), "~");
    let cargo_home = std::env::var("CARGO_HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| format!("{home}/.cargo"));
    add(cargo_home, "cargo");
    if let Ok(sysroot) = capture(command("rustc").args(["--print", "sysroot"])) {
        add(sysroot.trim().to_string(), "rustc");
    }
    add(root().display().to_string(), "ferrovisor");
    v
}

/// Valeur TOML de `--config` : `target.'cfg(all())'.rustflags=[...]` avec les `--remap-path-prefix`.
pub fn remap_config(remaps: &[(String, String)]) -> Option<String> {
    if remaps.is_empty() {
        return None;
    }
    let items: Vec<String> = remaps
        .iter()
        .map(|(from, to)| {
            let flag = format!("--remap-path-prefix={from}={to}");
            format!("\"{}\"", flag.replace('\\', "\\\\").replace('"', "\\\""))
        })
        .collect();
    Some(format!(
        "target.'cfg(all())'.rustflags=[{}]",
        items.join(", ")
    ))
}

pub fn run(c: &mut Command) -> Res<()> {
    let desc = format!("{c:?}");
    let st = c.status().map_err(ctx(format!("lancement de {desc}")))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("échec ({st}) : {desc}"))
    }
}

/// Lance et renvoie la sortie standard (erreurs affichées telles quelles).
pub fn capture(c: &mut Command) -> Res<String> {
    let desc = format!("{c:?}");
    let out = c
        .stderr(Stdio::inherit())
        .output()
        .map_err(ctx(format!("lancement de {desc}")))?;
    if !out.status.success() {
        return Err(format!("échec ({}) : {desc}", out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Lance en silence : vrai si le code de sortie est 0.
pub fn quiet_ok(c: &mut Command) -> bool {
    c.stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn sha256_file(p: &Path) -> Res<String> {
    Ok(sha256_hex(
        &fs::read(p).map_err(ctx(format!("lecture de {}", p.display())))?,
    ))
}

pub fn is_executable(p: &Path) -> bool {
    fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub fn copy_file(from: &Path, to: &Path) -> Res<()> {
    fs::copy(from, to).map_err(ctx(format!(
        "copie de {} vers {}",
        from.display(),
        to.display()
    )))?;
    Ok(())
}

/// `cp -R SRC/. DST/` : récursif, les liens symboliques sont copiés comme liens.
pub fn copy_tree(src: &Path, dst: &Path) -> Res<()> {
    fs::create_dir_all(dst).map_err(ctx(format!("création de {}", dst.display())))?;
    for entry in fs::read_dir(src).map_err(ctx(format!("lecture de {}", src.display())))? {
        let entry = entry.map_err(ctx("lecture d'un dossier"))?;
        let (from, to) = (entry.path(), dst.join(entry.file_name()));
        let ft = entry.file_type().map_err(ctx("type de fichier"))?;
        if ft.is_symlink() {
            let target = fs::read_link(&from).map_err(ctx("lecture d'un lien"))?;
            let _ = fs::remove_file(&to);
            std::os::unix::fs::symlink(target, &to).map_err(ctx("création d'un lien"))?;
        } else if ft.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            copy_file(&from, &to)?;
        }
    }
    Ok(())
}

/// Chemins de fichiers (relatifs) sous `dir`, triés, récursivement, liens non suivis.
pub fn list_files(dir: &Path) -> Res<Vec<PathBuf>> {
    fn walk(base: &Path, cur: &Path, out: &mut Vec<PathBuf>) -> Res<()> {
        for e in fs::read_dir(cur).map_err(ctx(format!("lecture de {}", cur.display())))? {
            let e = e.map_err(ctx("lecture d'un dossier"))?;
            let p = e.path();
            if e.file_type().map_err(ctx("type"))?.is_dir() {
                walk(base, &p, out)?;
            } else {
                out.push(p.strip_prefix(base).unwrap().to_path_buf());
            }
        }
        Ok(())
    }
    let mut v = Vec::new();
    walk(dir, dir, &mut v)?;
    v.sort();
    Ok(v)
}

/// `codesign` (outil d'Apple, appelé tel quel).
pub fn codesign(args: &[&OsStr]) -> Res<()> {
    run(command("/usr/bin/codesign").args(args))
}

pub fn sign_adhoc(path: &Path, runtime: bool, entitlements: Option<&Path>) -> Res<()> {
    let mut a: Vec<&OsStr> = vec![OsStr::new("--force")];
    if runtime {
        a.extend([OsStr::new("--options"), OsStr::new("runtime")]);
    }
    if let Some(e) = entitlements {
        a.extend([OsStr::new("--entitlements"), e.as_os_str()]);
    }
    a.extend([OsStr::new("-s"), OsStr::new("-"), path.as_os_str()]);
    codesign(&a)
}

pub fn file_size(p: &Path) -> Res<u64> {
    Ok(fs::metadata(p)
        .map_err(ctx(format!("{}", p.display())))?
        .len())
}

#[cfg(test)]
mod remap_tests {
    use super::*;

    #[test]
    fn config_cargo_des_remplacements() {
        assert_eq!(remap_config(&[]), None);
        let v = vec![
            ("/h".to_string(), "~".to_string()),
            ("/h/a b\"c".to_string(), "x".to_string()),
        ];
        assert_eq!(
            remap_config(&v).unwrap(),
            "target.'cfg(all())'.rustflags=[\"--remap-path-prefix=/h=~\", \"--remap-path-prefix=/h/a b\\\"c=x\"]"
        );
    }

    #[test]
    fn remplacements_calcules_a_l_execution() {
        let v = path_remaps();
        // La racine du dépôt est toujours masquée, et en dernier (rustc retient la dernière).
        assert_eq!(v.last().unwrap().1, "ferrovisor");
        assert_eq!(v.last().unwrap().0, root().display().to_string());
    }
}
