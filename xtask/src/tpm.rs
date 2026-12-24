//! `cargo xtask tpm [--install] [--with-swtpm]` : construit le TPM 2.0 virtuel de Windows 11.
//!
//! Depuis l'étape 19l, le TPM est `fv-tpmd` (crate `crates/fv-tpmd`) : un démon Rust qui lie
//! `libtpms` et OpenSSL (`libcrypto`) en statique et parle le protocole de contrôle de swtpm. Il ne
//! dépend plus que de `libSystem` : plus de glib, json-glib ni gettext de Homebrew. `swtpm` lui-même
//! (étape 19g) n'est construit que sur demande (`--with-swtpm`), comme point de comparaison ou
//! retour en arrière.
//!
//! Sources officielles, versions figées et vérifiées :
//!   - `libtpms` : dépôt GitHub `stefanberger/libtpms`, étiquette + **commit** vérifié ;
//!   - OpenSSL   : archive officielle (GitHub `openssl/openssl`, aussi publiée sur openssl.org),
//!     **SHA-256** vérifié avant extraction ;
//!   - `swtpm` (seulement avec `--with-swtpm`) : dépôt GitHub `stefanberger/swtpm`, étiquette +
//!     **commit** vérifié.
//!
//! OpenSSL et `libtpms` sont compilés en bibliothèques statiques (`out/libtpms.a`,
//! `openssl-root/lib/libcrypto.a`) puis liées par le `build.rs` de `fv-tpmd` : aucun code précompilé
//! de `libtpms` ni d'OpenSSL n'est livré ni chargé.
//!
//! Pourquoi pas `./configure` : `automake` n'est pas installé et les dépôts n'embarquent pas de
//! `configure`. Les listes de sources viennent donc des `Makefile.am` amont (lus par un mini-analyseur
//! qui évalue les conditions `if`/`else`/`endif`), et les drapeaux reproduisent ceux de `configure.ac`
//! pour `--with-openssl --without-tpm1` (TPM 2.0 seul).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::util::*;

const LIBTPMS_URL: &str = "https://github.com/stefanberger/libtpms.git";
const LIBTPMS_TAG: &str = "v0.10.3";
const LIBTPMS_REV: &str = "e09759c53e2184f5a4865f21aa03ef7036e29bbb";
const LIBTPMS_VERSION: (u32, u32, u32) = (0, 10, 3);

const SWTPM_URL: &str = "https://github.com/stefanberger/swtpm.git";
const SWTPM_TAG: &str = "v0.10.2";
const SWTPM_REV: &str = "32b5a0575991a73398de9749d63cafd847008af2";
const SWTPM_VERSION: (u32, u32, u32) = (0, 10, 2);

const OPENSSL_VERSION: &str = "3.5.10";
const OPENSSL_URL: &str =
    "https://github.com/openssl/openssl/releases/download/openssl-3.5.10/openssl-3.5.10.tar.gz";
/// Publié aussi par `https://www.openssl.org/source/openssl-3.5.10.tar.gz.sha256` (même valeur).
const OPENSSL_SHA256: &str = "809c73022dfbda5dc7c6c6908cb838d59cbbace61c02f4e6b5cbf0b3c456ca03";

/// Modules `pkg-config` de Homebrew encore utilisés (liaison dynamique).
const PKG_MODULES: [&str; 2] = ["glib-2.0", "json-glib-1.0"];

struct Dirs {
    work: PathBuf,
    prefix: PathBuf,
}

impl Dirs {
    fn libtpms(&self) -> PathBuf {
        self.work.join("libtpms")
    }
    fn swtpm(&self) -> PathBuf {
        self.work.join("swtpm")
    }
    fn openssl_src(&self) -> PathBuf {
        self.work.join(format!("openssl-{OPENSSL_VERSION}"))
    }
    fn openssl_root(&self) -> PathBuf {
        self.work.join("openssl-root")
    }
    fn out(&self) -> PathBuf {
        self.work.join("out")
    }
}

pub fn run(args: &[&str]) -> Res<()> {
    let mut install = false;
    let mut with_swtpm = false;
    for a in args {
        match *a {
            "--install" => install = true,
            "--with-swtpm" => with_swtpm = true,
            o => return Err(format!("option inconnue : {o}")),
        }
    }
    let home = std::env::var("HOME").map_err(|_| "HOME non défini".to_string())?;
    let dirs = Dirs {
        work: std::env::var_os("FV_TPM_WORK")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(&home).join(".ferrovisor/build-tpm")),
        prefix: std::env::var_os("FV_TPM_PREFIX")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(&home).join(".ferrovisor")),
    };
    if dirs.work.to_string_lossy().contains(' ') {
        return Err("FV_TPM_WORK ne doit pas contenir d'espace".into());
    }
    if dirs
        .work
        .starts_with(Path::new(&home).join("Library/Caches"))
    {
        return Err("FV_TPM_WORK : pas de ~/Library/Caches".into());
    }
    fs::create_dir_all(&dirs.work).map_err(ctx("création du dossier de travail"))?;
    check_tools(with_swtpm)?;
    fetch_git(&dirs, "libtpms", LIBTPMS_URL, LIBTPMS_TAG, LIBTPMS_REV)?;
    if with_swtpm {
        fetch_git(&dirs, "swtpm", SWTPM_URL, SWTPM_TAG, SWTPM_REV)?;
    }
    fetch_openssl(&dirs)?;
    build_openssl(&dirs)?;
    let libtpms_a = build_libtpms(&dirs)?;

    // fv-tpmd : le TPM de Ferrovisor.
    let tpmd = build_tpmd(&dirs)?;
    verify_tpmd(&tpmd)?;
    let tpmd_manifest = tpmd_manifest(&tpmd)?;
    fs::write(dirs.out().join("fv-tpmd.manifest.txt"), &tpmd_manifest).map_err(ctx("manifeste"))?;
    println!("OK : {}", tpmd.display());

    // Ancien swtpm : seulement sur demande.
    let swtpm = if with_swtpm {
        let swtpm = build_swtpm(&dirs, &libtpms_a)?;
        verify(&swtpm)?;
        let manifest = manifest(&swtpm)?;
        fs::write(dirs.out().join("swtpm.manifest.txt"), &manifest).map_err(ctx("manifeste"))?;
        println!("OK : {}", swtpm.display());
        Some((swtpm, manifest))
    } else {
        None
    };

    if install {
        let bin = dirs.prefix.join("bin");
        fs::create_dir_all(&bin).map_err(ctx(format!("création de {}", bin.display())))?;
        install_binary(&tpmd, &bin, "fv-tpmd", &tpmd_manifest)?;
        if let Some((swtpm, manifest)) = &swtpm {
            install_binary(swtpm, &bin, "swtpm", manifest)?;
        }
    }
    Ok(())
}

/// Copie puis renommage : un démon en marche n'est jamais écrasé en place.
fn install_binary(src: &Path, bin: &Path, name: &str, manifest: &str) -> Res<()> {
    let dst = bin.join(name);
    let tmp = bin.join(format!(".{name}.nouveau"));
    copy_file(src, &tmp)?;
    sign_adhoc(&tmp, false, None)?;
    fs::rename(&tmp, &dst).map_err(ctx(format!("installation de {name}")))?;
    fs::write(bin.join(format!("{name}.manifest.txt")), manifest).map_err(ctx("manifeste"))?;
    println!("installé : {}", dst.display());
    Ok(())
}

fn check_tools(with_swtpm: bool) -> Res<()> {
    let mut tools = vec![
        "git", "curl", "perl", "make", "clang", "ar", "ranlib", "tar", "cargo",
    ];
    if with_swtpm {
        tools.push("pkg-config");
    }
    for t in tools {
        if !quiet_ok(command("/usr/bin/env").args(["which", t])) {
            return Err(format!(
                "outil de construction manquant : {t} (non installé automatiquement)"
            ));
        }
    }
    if with_swtpm {
        for m in PKG_MODULES {
            if !quiet_ok(command("pkg-config").args(["--exists", m])) {
                return Err(format!(
                    "bibliothèque manquante pour pkg-config : {m} (swtpm l'utilise ; Homebrew)"
                ));
            }
        }
    }
    Ok(())
}

fn fetch_git(d: &Dirs, name: &str, url: &str, tag: &str, rev: &str) -> Res<()> {
    let src = d.work.join(name);
    println!("==> Sources {name} {tag}");
    if !src.join(".git").is_dir() {
        crate::util::run(
            command("git")
                .args(["clone", "-q", "--depth", "1", "--branch", tag, url])
                .arg(&src),
        )?;
    }
    let head = capture(
        command("git")
            .arg("-C")
            .arg(&src)
            .args(["rev-parse", "HEAD"]),
    )?;
    let tagged = capture(
        command("git")
            .arg("-C")
            .arg(&src)
            .args(["rev-parse", &format!("{tag}^{{commit}}")]),
    )?;
    if head.trim() != rev || tagged.trim() != rev {
        return Err(format!(
            "{name} : le commit ({}) ne correspond pas à {rev}",
            head.trim()
        ));
    }
    let sale = capture(command("git").arg("-C").arg(&src).args([
        "status",
        "--porcelain",
        "--untracked-files=no",
    ]))?;
    if !sale.trim().is_empty() {
        return Err(format!("{name} : l'arbre des sources est modifié"));
    }
    Ok(())
}

fn fetch_openssl(d: &Dirs) -> Res<()> {
    println!("==> Sources OpenSSL {OPENSSL_VERSION}");
    let dl = d.work.join("dl");
    fs::create_dir_all(&dl).map_err(ctx("création de dl"))?;
    let tgz = dl.join(format!("openssl-{OPENSSL_VERSION}.tar.gz"));
    if !tgz.exists() {
        // Un téléchargement interrompu ne doit pas passer pour l'archive.
        let part = dl.join("openssl.part");
        crate::util::run(
            command("curl")
                .args(["-fsSL", "--proto", "=https", "-o"])
                .arg(&part)
                .arg(OPENSSL_URL),
        )?;
        fs::rename(&part, &tgz).map_err(ctx("mise en place de l'archive"))?;
    }
    let got = sha256_file(&tgz)?;
    if got != OPENSSL_SHA256 {
        return Err(format!(
            "OpenSSL : SHA-256 {got} différent de {OPENSSL_SHA256} (archive {})",
            tgz.display()
        ));
    }
    let src = d.openssl_src();
    if !src.join("Configure").is_file() {
        let _ = fs::remove_dir_all(&src);
        crate::util::run(command("tar").arg("xzf").arg(&tgz).arg("-C").arg(&d.work))?;
    }
    Ok(())
}

fn jobs() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get())
}

const OPENSSL_MARKER: &str = "chemins-neutres-22b";

fn build_openssl(d: &Dirs) -> Res<()> {
    let root = d.openssl_root();
    // Marqueur « chemins neutres » (étape 22b) : un OpenSSL construit avant, avec le dossier
    // personnel dans OPENSSLDIR, est reconstruit.
    let ok = fs::read_to_string(root.join(".fv-ok")).is_ok_and(|m| m.trim() == OPENSSL_MARKER);
    if root.join("lib/libcrypto.a").is_file() && ok {
        println!("==> OpenSSL déjà construit");
        return Ok(());
    }
    println!("==> OpenSSL {OPENSSL_VERSION} (statique, libcrypto seule)");
    let src = d.openssl_src();
    let _ = fs::remove_dir_all(&root);
    // Objets d'une construction antérieure (autres chemins gravés) : repartir de zéro.
    let _ = command("make").current_dir(&src).arg("clean").output();
    crate::util::run(
        command("perl")
            .current_dir(&src)
            .arg("Configure")
            .args([
                "darwin64-arm64-cc",
                "no-shared",
                "no-apps",
                "no-docs",
                "no-tests",
                "no-legacy",
                "no-engine",
                "no-module",
                "no-dso",
                "no-ssl3",
                "no-comp",
                "no-afalgeng",
            ])
            // Chemins neutres : OPENSSLDIR et MODULESDIR sont gravés dans libcrypto, donc dans
            // `fv-tpmd` ; rien de personnel ne doit s'y retrouver. Installation dans un dossier
            // d'étape (DESTDIR), puis copie dans `openssl-root`.
            .args(["--prefix=/usr/local", "--openssldir=/etc/ssl"]),
    )?;
    crate::util::run(
        command("make")
            .current_dir(&src)
            .arg(format!("-j{}", jobs()))
            .arg("build_libs"),
    )?;
    let stage = d.work.join("openssl-stage");
    let _ = fs::remove_dir_all(&stage);
    crate::util::run(
        command("make")
            .current_dir(&src)
            .arg("install_dev")
            .arg(format!("DESTDIR={}", stage.display())),
    )?;
    for sub in ["lib", "include"] {
        fs::create_dir_all(&root).map_err(ctx("création de openssl-root"))?;
        crate::util::run(
            command("cp")
                .arg("-R")
                .arg(stage.join("usr/local").join(sub))
                .arg(&root),
        )?;
    }
    let _ = fs::remove_dir_all(&stage);
    fs::write(root.join(".fv-ok"), OPENSSL_MARKER).map_err(ctx("marqueur OpenSSL"))?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Mini-analyseur de Makefile.am : `VAR = a b \` / `VAR += c`, `if NOM` / `else` / `endif`.

fn am_sources(makefile: &Path, var: &str, truthy: &[&str]) -> Res<Vec<String>> {
    let text =
        fs::read_to_string(makefile).map_err(ctx(format!("lecture de {}", makefile.display())))?;
    let mut logical: Vec<String> = Vec::new();
    let mut cur = String::new();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("");
        if let Some(stripped) = line.trim_end().strip_suffix('\\') {
            cur.push_str(stripped);
            cur.push(' ');
        } else {
            cur.push_str(line);
            logical.push(std::mem::take(&mut cur));
        }
    }
    let mut stack: Vec<bool> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for l in logical {
        let t = l.trim();
        if let Some(c) = t.strip_prefix("if ") {
            let c = c.trim();
            let v = match c.strip_prefix('!') {
                Some(n) => !truthy.contains(&n),
                None => truthy.contains(&c),
            };
            stack.push(v);
        } else if t == "else" {
            let v = stack.pop().ok_or("else sans if")?;
            stack.push(!v);
        } else if t == "endif" {
            stack.pop().ok_or("endif sans if")?;
        } else if stack.iter().all(|b| *b) {
            let (name, rest, append) = if let Some((n, r)) = t.split_once("+=") {
                (n.trim(), r, true)
            } else if let Some((n, r)) = t.split_once('=') {
                (n.trim(), r, false)
            } else {
                continue;
            };
            if name != var {
                continue;
            }
            if !append {
                out.clear();
            }
            out.extend(
                rest.split_whitespace()
                    .filter(|s| s.ends_with(".c"))
                    .map(String::from),
            );
        }
    }
    if out.is_empty() {
        return Err(format!(
            "{} : variable {var} introuvable ou vide",
            makefile.display()
        ));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Compilation parallèle.

struct Unit {
    src: PathBuf,
    obj: PathBuf,
    flags: Vec<String>,
}

fn compile(units: &[Unit]) -> Res<()> {
    let next = AtomicUsize::new(0);
    let errors: Mutex<Vec<String>> = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..jobs() {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(u) = units.get(i) else { break };
                if !errors.lock().unwrap().is_empty() {
                    break;
                }
                let fresh = match (fs::metadata(&u.obj), fs::metadata(&u.src)) {
                    (Ok(o), Ok(c)) => o.modified().ok() >= c.modified().ok(),
                    _ => false,
                };
                if fresh {
                    continue;
                }
                if let Some(p) = u.obj.parent() {
                    let _ = fs::create_dir_all(p);
                }
                let out = command("clang")
                    .args(&u.flags)
                    .arg("-c")
                    .arg(&u.src)
                    .arg("-o")
                    .arg(&u.obj)
                    .output();
                match out {
                    Ok(o) if o.status.success() => {}
                    Ok(o) => errors.lock().unwrap().push(format!(
                        "compilation de {} :\n{}",
                        u.src.display(),
                        String::from_utf8_lossy(&o.stderr)
                    )),
                    Err(e) => errors.lock().unwrap().push(format!("clang : {e}")),
                }
            });
        }
    });
    let e = errors.into_inner().unwrap();
    if e.is_empty() {
        Ok(())
    } else {
        Err(e.join("\n"))
    }
}

fn obj_for(base: &Path, objdir: &Path, src: &Path) -> PathBuf {
    let rel = src.strip_prefix(base).unwrap_or(src);
    let mut name = rel.to_string_lossy().replace('/', "__");
    name.push_str(".o");
    objdir.join(name)
}

fn base_flags() -> Vec<String> {
    [
        "-O2",
        "-fstack-protector-strong",
        "-D_FORTIFY_SOURCE=2",
        "-fno-common",
        "-w",
    ]
    .map(String::from)
    .to_vec()
}

fn build_libtpms(d: &Dirs) -> Res<PathBuf> {
    println!("==> libtpms {LIBTPMS_TAG} (TPM 2.0, OpenSSL, statique)");
    let top = d.libtpms();
    let src = top.join("src");
    let gen_dir = d.work.join("gen/libtpms");
    fs::create_dir_all(&gen_dir).map_err(ctx("création de gen/libtpms"))?;
    let ver = LIBTPMS_TAG.trim_start_matches('v');
    // Équivalent de config.h (AC_DEFINE de configure.ac : WITH_TPM2 et OpenSSL ; sans TPM 1.2).
    fs::write(
        gen_dir.join("config.h"),
        format!(
            "#define PACKAGE_VERSION \"{ver}\"\n#define VERSION \"{ver}\"\n#define PACKAGE \"libtpms\"\n\
             #define WITH_TPM2 1\n#define USE_OPENSSL_CRYPTO_LIBRARY 1\n#define HAVE_CONFIG_H 1\n"
        ),
    )
    .map_err(ctx("config.h de libtpms"))?;

    let mk = src.join("Makefile.am");
    let truthy = ["WITH_TPM2", "LIBTPMS_USE_OPENSSL"];
    let mut srcs = am_sources(&mk, "libtpms_tpm2_la_SOURCES", &truthy)?;
    srcs.extend(am_sources(&mk, "libtpms_la_SOURCES", &truthy)?);
    // Sans TPM 1.2 : `disabled_interface.c` fournit l'interface TPM 1.2 vide.
    let mut seen = HashSet::new();
    srcs.retain(|x| seen.insert(x.clone()));

    let mut flags = base_flags();
    flags.extend([
        "-include".to_string(),
        "tpm_library_conf.h".to_string(),
        format!("-I{}", gen_dir.display()),
        format!("-I{}", src.display()),
        format!("-I{}", top.join("include").display()),
        format!("-I{}", top.join("include/libtpms").display()),
        format!("-I{}", src.join("tpm2").display()),
        format!("-I{}", src.join("tpm2/crypto").display()),
        format!("-I{}", src.join("tpm2/crypto/openssl").display()),
        format!("-I{}", d.openssl_root().join("include").display()),
        "-DTPM_LIBTPMS_CALLBACKS".into(),
        "-DTPM_NV_DISK".into(),
        "-D_POSIX_".into(),
        "-DTPM_POSIX".into(),
        "-DOPENSSL_SUPPRESS_DEPRECATED".into(),
        // Fonctions OpenSSL 3 (configure.ac : tous les AC_CHECK_LIB réussissent avec OpenSSL 3).
        "-DUSE_OPENSSL_FUNCTIONS_SYMMETRIC=1".into(),
        "-DUSE_OPENSSL_FUNCTIONS_EC=1".into(),
        "-DUSE_OPENSSL_FUNCTIONS_ECDSA=1".into(),
        "-DUSE_OPENSSL_FUNCTIONS_RSA=1".into(),
        "-DUSE_OPENSSL_FUNCTIONS_SSKDF=1".into(),
        "-DUSE_EC_POINT_GET_AFFINE_COORDINATES_API=1".into(),
    ]);
    let objdir = d.work.join("obj/libtpms");
    let units: Vec<Unit> = srcs
        .iter()
        .map(|f| {
            let p = src.join(f);
            Unit {
                obj: obj_for(&src, &objdir, &p),
                src: p,
                flags: flags.clone(),
            }
        })
        .collect();
    println!("    {} fichiers", units.len());
    compile(&units)?;
    let lib = d.out().join("libtpms.a");
    fs::create_dir_all(d.out()).map_err(ctx("création de out"))?;
    let _ = fs::remove_file(&lib);
    let mut ar = command("ar");
    ar.arg("rcs").arg(&lib);
    for u in &units {
        ar.arg(&u.obj);
    }
    crate::util::run(&mut ar)?;
    Ok(lib)
}

fn pkg_config(args: &[&str]) -> Res<Vec<String>> {
    let mut c = command("pkg-config");
    c.args(args).args(PKG_MODULES);
    Ok(capture(&mut c)?
        .split_whitespace()
        .map(String::from)
        .collect())
}

fn build_swtpm(d: &Dirs, libtpms_a: &Path) -> Res<PathBuf> {
    println!("==> swtpm {SWTPM_TAG} (mode socket)");
    let top = d.swtpm();
    let src = top.join("src");
    let gen_dir = d.work.join("gen/swtpm");
    fs::create_dir_all(&gen_dir).map_err(ctx("création de gen/swtpm"))?;
    let (ma, mi, mc) = SWTPM_VERSION;
    // include/swtpm.h : substitution de swtpm.h.in.
    let h = fs::read_to_string(top.join("include/swtpm.h.in")).map_err(ctx("swtpm.h.in"))?;
    fs::write(
        gen_dir.join("swtpm.h"),
        h.replace("@SWTPM_VER_MAJOR@", &ma.to_string())
            .replace("@SWTPM_VER_MINOR@", &mi.to_string())
            .replace("@SWTPM_VER_MICRO@", &mc.to_string()),
    )
    .map_err(ctx("swtpm.h"))?;
    // config.h : ni CUSE, ni chardev (Linux), ni seccomp, ni vtpm-proxy, ni FIPS.
    fs::write(
        gen_dir.join("config.h"),
        format!(
            "#define PACKAGE_VERSION \"{ma}.{mi}.{mc}\"\n#define VERSION \"{ma}.{mi}.{mc}\"\n\
             #define PACKAGE \"swtpm\"\n#define HAVE_CONFIG_H 1\n"
        ),
    )
    .map_err(ctx("config.h de swtpm"))?;

    let mk = src.join("swtpm/Makefile.am");
    let mut lib_srcs = am_sources(&mk, "libswtpm_libtpms_la_SOURCES", &[])?;
    let bin_srcs = am_sources(&mk, "swtpm_SOURCES", &[])?;
    let mut seen = HashSet::new();
    lib_srcs.retain(|x| seen.insert(x.clone()));

    let cflags_glib = pkg_config(&["--cflags"])?;
    let mut common = base_flags();
    common.extend([
        format!("-I{}", gen_dir.display()),
        format!("-I{}", top.join("include").display()),
        format!("-I{}", top.join("include/swtpm").display()),
        format!("-I{}", src.join("utils").display()),
        // En-têtes de libtpms et d'OpenSSL construits ici, avant ceux de Homebrew (glib).
        format!("-I{}", d.libtpms().join("include").display()),
        format!("-I{}", d.openssl_root().join("include").display()),
    ]);
    common.extend(cflags_glib);

    let objdir = d.work.join("obj/swtpm");
    let mut units = Vec::new();
    for f in &lib_srcs {
        let p = src.join("swtpm").join(f);
        units.push(Unit {
            obj: obj_for(&src, &objdir, &p),
            src: p,
            flags: common.clone(),
        });
    }
    for f in &bin_srcs {
        let p = src.join("swtpm").join(f);
        let mut flags = common.clone();
        flags.push("-DHAVE_SWTPM_CUSE_MAIN".into());
        units.push(Unit {
            obj: obj_for(&src, &objdir, &p),
            src: p,
            flags,
        });
    }
    println!("    {} fichiers", units.len());
    compile(&units)?;
    let exe = d.out().join("swtpm");
    let _ = fs::remove_file(&exe);
    let mut link = command("clang");
    link.arg("-o").arg(&exe);
    for u in &units {
        link.arg(&u.obj);
    }
    link.arg(libtpms_a)
        .arg(d.openssl_root().join("lib/libcrypto.a"));
    link.args(pkg_config(&["--libs"])?);
    link.arg("-Wl,-dead_strip");
    crate::util::run(&mut link)?;
    sign_adhoc(&exe, false, None)?;
    Ok(exe)
}

// ---------------------------------------------------------------------------------------------

// ---------------------------------------------------------------------------------------------
// fv-tpmd.

/// Compile `fv-tpmd` (release) en le liant aux archives construites ci-dessus. `FV_TPM_REQUIRE=1` :
/// sans elles, la compilation échoue au lieu de produire un démon vide.
/// Recompile `fv-tpmd` à partir des bibliothèques statiques déjà construites, sans rien écrire hors
/// de `target/` (le dossier de travail est seulement lu). Sans ces bibliothèques : construction
/// complète (`cargo xtask tpm`). Utilisé par `cargo xtask app`.
pub fn build_tpmd_readonly() -> Res<()> {
    let work = std::env::var_os("FV_TPM_WORK")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".ferrovisor/build-tpm"))
        });
    let ready = work.as_ref().is_some_and(|w| {
        w.join("out/libtpms.a").is_file()
            && w.join("openssl-root/lib/libcrypto.a").is_file()
            && fs::read_to_string(w.join("openssl-root/.fv-ok"))
                .is_ok_and(|m| m.trim() == OPENSSL_MARKER)
    });
    let Some(work) = work.filter(|_| ready) else {
        return run(&[]);
    };
    let mut c = cargo();
    c.args(["build", "--release", "-p", "fv-tpmd"])
        .env("FV_TPM_WORK", &work)
        .env("FV_TPM_REQUIRE", "1");
    crate::util::run(&mut c)?;
    let exe = root().join("target/release/fv-tpmd");
    verify_tpmd(&exe)?;
    println!(
        "OK : {} (libtpms et OpenSSL déjà construits)",
        exe.display()
    );
    Ok(())
}

fn build_tpmd(d: &Dirs) -> Res<PathBuf> {
    println!("==> fv-tpmd (Rust, libtpms et OpenSSL statiques)");
    crate::util::run(
        cargo()
            .args(["build", "--release", "-p", "fv-tpmd"])
            .env("FV_TPM_WORK", &d.work)
            .env("FV_TPM_REQUIRE", "1"),
    )?;
    let exe = root().join("target/release/fv-tpmd");
    if !is_executable(&exe) {
        return Err(format!(
            "{} introuvable après la compilation",
            exe.display()
        ));
    }
    Ok(exe)
}

/// Le démon ne doit dépendre que des bibliothèques du système (`libSystem`, `libiconv` de la
/// bibliothèque standard de Rust) : ni Homebrew, ni `libtpms`/OpenSSL dynamiques.
pub fn check_tpmd_libs(libs: &[String]) -> Res<()> {
    if !libs.iter().any(|l| l.ends_with("/libSystem.B.dylib")) {
        return Err("libSystem absente de la liste des bibliothèques chargées".into());
    }
    for l in libs {
        let lower = l.to_lowercase();
        if lower.contains("libtpms") || lower.contains("libcrypto") || lower.contains("libssl") {
            return Err(format!(
                "lien dynamique inattendu : {l} (libtpms et OpenSSL doivent être statiques)"
            ));
        }
        if !(l.starts_with("/usr/lib/") || l.starts_with("/System/")) {
            return Err(format!(
                "bibliothèque hors système : {l} (fv-tpmd ne doit rien tirer de Homebrew)"
            ));
        }
    }
    Ok(())
}

fn verify_tpmd(bin: &Path) -> Res<()> {
    println!("==> Vérification de fv-tpmd");
    let libs = linked_libs(bin)?;
    for l in &libs {
        println!("    charge : {l}");
    }
    check_tpmd_libs(&libs)?;
    let v = capture(command(bin).arg("--version"))?;
    let want = format!(
        "libtpms {}.{}.{}",
        LIBTPMS_VERSION.0, LIBTPMS_VERSION.1, LIBTPMS_VERSION.2
    );
    if !v.contains(&want) {
        return Err(format!(
            "version inattendue : {} (attendu : {want})",
            v.trim()
        ));
    }
    println!("    {}", v.trim());
    let caps = capture(command(bin).args(["socket", "--tpm2", "--print-capabilities"]))?;
    if !caps.contains("tpm-2.0") {
        return Err(format!("capacités inattendues : {}", caps.trim()));
    }
    codesign(&["--verify".as_ref(), "--strict".as_ref(), bin.as_os_str()])?;
    Ok(())
}

fn tpmd_manifest(bin: &Path) -> Res<String> {
    let mut t = String::new();
    t.push_str("fv-tpmd construit par `cargo xtask tpm` (étape 19l)\n");
    t.push_str(&format!("libtpms {LIBTPMS_TAG}  commit {LIBTPMS_REV}\n"));
    t.push_str(&format!(
        "OpenSSL {OPENSSL_VERSION}  sha256 {OPENSSL_SHA256}\n"
    ));
    t.push_str(&format!("taille du binaire : {} octets\n", file_size(bin)?));
    t.push_str("liaison statique : libtpms, libcrypto (OpenSSL)\n");
    t.push_str("liaison dynamique : bibliothèques du système seulement (aucune de Homebrew)\n");
    for l in linked_libs(bin)? {
        t.push_str(&format!("  charge {l}\n"));
    }
    Ok(t)
}

/// Bibliothèques chargées (`otool -L`), sans la première ligne (le nom du binaire).
fn linked_libs(bin: &Path) -> Res<Vec<String>> {
    let out = capture(command("/usr/bin/otool").arg("-L").arg(bin))?;
    Ok(out
        .lines()
        .skip(1)
        .filter_map(|l| l.split_whitespace().next().map(String::from))
        .collect())
}

fn verify(bin: &Path) -> Res<()> {
    println!("==> Vérification");
    let libs = linked_libs(bin)?;
    for l in &libs {
        println!("    charge : {l}");
        let lower = l.to_lowercase();
        if lower.contains("libtpms") || lower.contains("libcrypto") || lower.contains("libssl") {
            return Err(format!(
                "lien dynamique inattendu : {l} (libtpms et OpenSSL doivent être statiques)"
            ));
        }
        let systeme = l.starts_with("/usr/lib/") || l.starts_with("/System/");
        let brew = l.starts_with("/opt/homebrew/");
        if !systeme && !brew {
            return Err(format!("bibliothèque inattendue : {l}"));
        }
    }
    let v = capture(command(bin).arg("--version"))?;
    let want = format!(
        "{}.{}.{}",
        SWTPM_VERSION.0, SWTPM_VERSION.1, SWTPM_VERSION.2
    );
    if !v.contains(&format!("version {want}")) {
        return Err(format!("version inattendue : {v}"));
    }
    println!("    {}", v.trim());
    let caps = capture(command(bin).args(["socket", "--tpm2", "--print-capabilities"]))?;
    if !caps.contains("tpm-2.0") && !caps.contains("tpm2") {
        println!("    capacités : {}", caps.trim());
    }
    codesign(&["--verify".as_ref(), "--strict".as_ref(), bin.as_os_str()])?;
    Ok(())
}

fn manifest(bin: &Path) -> Res<String> {
    let mut t = String::new();
    t.push_str("swtpm construit par `cargo xtask tpm` (étape 19g)\n");
    t.push_str(&format!("swtpm   {SWTPM_TAG}  commit {SWTPM_REV}\n"));
    t.push_str(&format!("libtpms {LIBTPMS_TAG}  commit {LIBTPMS_REV}\n"));
    t.push_str(&format!(
        "OpenSSL {OPENSSL_VERSION}  sha256 {OPENSSL_SHA256}\n"
    ));
    t.push_str(&format!("taille du binaire : {} octets\n", file_size(bin)?));
    t.push_str("liaison statique : libtpms, libcrypto (OpenSSL)\n");
    t.push_str("liaison dynamique (Homebrew) : glib, json-glib et leurs dépendances\n");
    for l in linked_libs(bin)? {
        t.push_str(&format!("  charge {l}\n"));
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_makefile(text: &str) -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("Makefile.am");
        fs::write(&p, text).unwrap();
        (d, p)
    }

    #[test]
    fn makefile_am_conditions_et_continuations() {
        let (_d, p) = tmp_makefile(
            "x_SOURCES = a.c \\\n\tb.c \\\n\t\\\n\tc.h\n\
             if WITH_A\nx_SOURCES += d.c # commentaire\nelse\nx_SOURCES += e.c\nendif\n\
             if WITH_B\nif WITH_A\nx_SOURCES += f.c\nendif\nendif\n\
             y_SOURCES = z.c\n",
        );
        assert_eq!(
            am_sources(&p, "x_SOURCES", &["WITH_A"]).unwrap(),
            ["a.c", "b.c", "d.c"]
        );
        assert_eq!(
            am_sources(&p, "x_SOURCES", &[]).unwrap(),
            ["a.c", "b.c", "e.c"]
        );
        assert_eq!(
            am_sources(&p, "x_SOURCES", &["WITH_A", "WITH_B"]).unwrap(),
            ["a.c", "b.c", "d.c", "f.c"]
        );
        assert_eq!(am_sources(&p, "y_SOURCES", &[]).unwrap(), ["z.c"]);
        assert!(am_sources(&p, "absente", &[]).is_err());
    }

    #[test]
    fn fv_tpmd_ne_depend_que_du_systeme() {
        let ok = |l: &[&str]| check_tpmd_libs(&l.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(ok(&["/usr/lib/libiconv.2.dylib", "/usr/lib/libSystem.B.dylib"]).is_ok());
        assert!(ok(&[
            "/usr/lib/libSystem.B.dylib",
            "/System/Library/Frameworks/Security.framework/Security"
        ])
        .is_ok());
        // Homebrew, bibliothèques dynamiques de libtpms/OpenSSL, absence de libSystem : refus.
        assert!(ok(&[
            "/usr/lib/libSystem.B.dylib",
            "/opt/homebrew/opt/glib/lib/libglib-2.0.0.dylib"
        ])
        .is_err());
        assert!(ok(&["/usr/lib/libSystem.B.dylib", "/usr/lib/libcrypto.3.dylib"]).is_err());
        assert!(ok(&[
            "/usr/lib/libSystem.B.dylib",
            "/usr/local/lib/libtpms.0.dylib"
        ])
        .is_err());
        assert!(ok(&["/usr/lib/libiconv.2.dylib"]).is_err());
        assert!(ok(&[]).is_err());
    }

    #[test]
    fn empreintes_et_versions_epinglees() {
        assert!(LIBTPMS_TAG.ends_with(&format!(
            "{}.{}.{}",
            LIBTPMS_VERSION.0, LIBTPMS_VERSION.1, LIBTPMS_VERSION.2
        )));
        // Un commit git complet (40 hexadécimaux), une empreinte SHA-256 complète (64).
        for r in [LIBTPMS_REV, SWTPM_REV] {
            assert!(r.len() == 40 && r.chars().all(|c| c.is_ascii_hexdigit()));
        }
        assert!(
            OPENSSL_SHA256.len() == 64 && OPENSSL_SHA256.chars().all(|c| c.is_ascii_hexdigit())
        );
        assert!(OPENSSL_URL.contains(OPENSSL_VERSION) && OPENSSL_URL.starts_with("https://"));
        assert!(SWTPM_TAG.ends_with(&format!(
            "{}.{}.{}",
            SWTPM_VERSION.0, SWTPM_VERSION.1, SWTPM_VERSION.2
        )));
    }
}
