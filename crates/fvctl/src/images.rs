//! `fvctl images` et le téléchargement automatique de `fvctl create --cloud` (étape 16b).

use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use fv_catalog::{CacheState, Entry, FetchOptions, Phase, Progress};
use fv_core::{CoreError, Manager};
use serde_json::json;

use crate::{fmt_bytes, print_json, ImagesCommand};

/// Mis à `true` par Ctrl-C pendant un téléchargement : le `.part` reste, la reprise est possible.
static CANCEL: AtomicBool = AtomicBool::new(false);

extern "C" fn on_sigint(_: libc::c_int) {
    CANCEL.store(true, Ordering::Relaxed);
}

/// Ctrl-C redevient ordinaire à la destruction : le reste de la commande ne lit pas `CANCEL`.
struct CtrlC;

impl Drop for CtrlC {
    fn drop(&mut self) {
        // SAFETY: rétablit l'action par défaut.
        unsafe {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
        }
    }
}

#[must_use]
fn catch_ctrl_c() -> CtrlC {
    // SAFETY: le gestionnaire n'écrit qu'un booléen atomique (async-signal-safe).
    unsafe {
        libc::signal(libc::SIGINT, on_sigint as *const () as libc::sighandler_t);
    }
    CtrlC
}

fn state_label(s: CacheState) -> String {
    match s {
        CacheState::Absent => t!("absente"),
        CacheState::Partial { bytes } => t!("partielle ({})", fmt_bytes(bytes)),
        CacheState::Present { .. } => t!("en cache"),
        CacheState::WrongSize { bytes } => t!("taille inattendue ({})", fmt_bytes(bytes)),
    }
}

fn state_key(s: CacheState) -> &'static str {
    match s {
        CacheState::Absent => "absent",
        CacheState::Partial { .. } => "partial",
        CacheState::Present { .. } => "cached",
        CacheState::WrongSize { .. } => "wrong_size",
    }
}

/// Entrée désignée par un identifiant (`ubuntu-26.04`) ou une distribution (`kali`).
pub fn resolve(spec: &str) -> Result<&'static Entry, CoreError> {
    if let Some(e) = fv_catalog::find(spec) {
        return Ok(e);
    }
    if let Some(d) = fv_config::LinuxDistro::parse(spec) {
        if let Some(e) = fv_catalog::find_distro(d, None) {
            return Ok(e);
        }
    }
    Err(fv_catalog::CatalogError::Unknown(spec.into()).into())
}

fn entry_json(e: &Entry, s: CacheState, path: &std::path::Path) -> serde_json::Value {
    json!({
        "id": e.id, "distro": e.distro.label(), "version": e.version, "name": e.name,
        "file": e.file_name, "url": e.urls[0], "size": e.size,
        "checksum": format!("{}:{}", e.checksum.algorithm(), e.checksum.hex()),
        "signature_key": e.signature.map(|s| s.fingerprint),
        "state": state_key(s), "path": path,
        "min_disk_gib": e.min_disk_gib, "admin_groups": e.admin_groups,
        "default_user": e.default_user, "secure_boot": e.secure_boot, "rolling": e.rolling,
    })
}

/// Affiche la progression (une ligne qui se réécrit sur un terminal, des jalons sinon).
struct Meter {
    tty: bool,
    quiet: bool,
    last_pct: i64,
    last_phase: Option<Phase>,
}

impl Meter {
    fn new(quiet: bool) -> Self {
        Self {
            tty: std::io::stderr().is_terminal(),
            quiet,
            last_pct: -1,
            last_phase: None,
        }
    }

    fn show(&mut self, p: &Progress) {
        if self.quiet {
            return;
        }
        let pct = p.fraction().map_or(0, |f| (f * 100.0) as i64);
        let step = if self.tty { 1 } else { 10 };
        if self.last_phase == Some(p.phase) && pct / step == self.last_pct / step {
            return;
        }
        if self.last_phase != Some(p.phase) && self.tty && self.last_phase.is_some() {
            eprintln!();
        }
        self.last_phase = Some(p.phase);
        self.last_pct = pct;
        let what = match p.phase {
            Phase::Connecting => t!("Connexion"),
            Phase::Downloading => t!("Téléchargement"),
            Phase::Verifying => t!("Vérification de la somme"),
            Phase::Extracting => t!("Extraction"),
        };
        let rate = if p.phase == Phase::Downloading && p.bytes_per_sec > 0.0 {
            format!(" ({}/s)", fmt_bytes(p.bytes_per_sec as u64))
        } else {
            String::new()
        };
        let src = if p.source.is_empty() {
            String::new()
        } else {
            format!(" {}", t!("depuis {}", p.source))
        };
        let line = format!(
            "{what}{src}{}{} / {} ({pct} %){rate}",
            t!(" : "),
            fmt_bytes(p.done),
            fmt_bytes(p.total)
        );
        if self.tty {
            eprint!("\r\x1b[K{line}");
            let _ = std::io::stderr().flush();
        } else {
            eprintln!("{line}");
        }
    }

    fn finish(&self) {
        if !self.quiet && self.tty && self.last_phase.is_some() {
            eprintln!();
        }
    }
}

/// Télécharge `e` dans le cache (ou le vérifie s'il y est déjà).
pub fn pull(manager: &Manager, e: &Entry, quiet: bool) -> Result<std::path::PathBuf, CoreError> {
    CANCEL.store(false, Ordering::Relaxed);
    let _ctrl_c = catch_ctrl_c();
    let meter = std::cell::RefCell::new(Meter::new(quiet));
    let r = manager.fetch_image(
        e.id,
        &FetchOptions {
            progress: &|p| meter.borrow_mut().show(p),
            cancel: &CANCEL,
            test_base: None,
        },
    );
    meter.borrow().finish();
    r
}

/// `create --cloud` : contrôle le compte AVANT de télécharger, puis garantit l'image dans le
/// cache. Renvoie l'identifiant du catalogue.
pub fn prepare_cloud(
    manager: &Manager,
    distro: fv_config::LinuxDistro,
    version: Option<&str>,
    user: Option<&str>,
    password: Option<&str>,
    json_out: bool,
) -> Result<String, CoreError> {
    let bad = |m: String| CoreError::BackendChoice(m);
    let e = fv_catalog::find_distro(distro, version).ok_or_else(|| {
        let wanted = version.map(|v| format!(" {v}")).unwrap_or_default();
        let wanted = format!("{}{wanted}", distro.label());
        bad(format!(
            "pas d'image cloud « {wanted} » au catalogue (fvctl images list) ; --distro doit être \
             ubuntu, debian, fedora ou kali"
        ))
    })?;
    let user = user.ok_or_else(|| bad("--cloud exige --user".into()))?;
    if password.is_none() {
        return Err(bad(
            "--cloud exige --password-stdin ou --password-file".into()
        ));
    }
    if user == e.default_user {
        return Err(bad(format!(
            "le compte « {user} » est celui que l'image {} crée elle-même : choisissez un autre nom",
            e.name
        )));
    }
    // Le cache est vérifié (somme) par `create` ; ici on télécharge seulement s'il manque.
    if !matches!(manager.image_cache().state(e), CacheState::Present { .. }) {
        pull(manager, e, json_out)?;
    }
    Ok(e.id.to_string())
}

pub fn run(
    manager: &Manager,
    command: ImagesCommand,
    json_out: bool,
) -> Result<std::process::ExitCode, CoreError> {
    match command {
        ImagesCommand::List => {
            let rows = manager.images();
            if json_out {
                print_json(&json!(rows
                    .iter()
                    .map(|(e, s)| entry_json(e, *s, &manager.image_cache().path_of(e)))
                    .collect::<Vec<_>>()));
            } else {
                dire!("Cache : {}", manager.image_cache().dir().display());
                println!(
                    "{:<14} {:<40} {:>10}  {:<10} CACHE",
                    t!("IDENTIFIANT"),
                    "IMAGE",
                    t!("TAILLE"),
                    t!("SOMME")
                );
                for (e, s) in rows {
                    println!(
                        "{:<14} {:<40} {:>10}  {:<10} {}{}",
                        e.id,
                        e.name,
                        fmt_bytes(e.size),
                        e.checksum.algorithm(),
                        state_label(s),
                        if e.rolling {
                            t!("  (adresse « latest »)")
                        } else {
                            String::new()
                        }
                    );
                }
            }
        }
        ImagesCommand::Pull { image } => {
            let e = resolve(&image)?;
            let t = Instant::now();
            let path = pull(manager, e, json_out)?;
            if json_out {
                print_json(
                    &json!({"id": e.id, "path": path, "seconds": t.elapsed().as_secs_f64()}),
                );
            } else {
                dire!(
                    "{} : {} vérifiée ({}), en {:.1} s.",
                    e.id,
                    path.display(),
                    e.checksum.algorithm(),
                    t.elapsed().as_secs_f64()
                );
            }
        }
        ImagesCommand::Verify { image } => {
            let e = resolve(&image)?;
            let t = Instant::now();
            CANCEL.store(false, Ordering::Relaxed);
            let _ctrl_c = catch_ctrl_c();
            let meter = std::cell::RefCell::new(Meter::new(json_out));
            let r = manager.verify_image(e.id, &CANCEL, &|p| meter.borrow_mut().show(p));
            meter.borrow().finish();
            r?;
            if json_out {
                print_json(&json!({"id": e.id, "ok": true, "seconds": t.elapsed().as_secs_f64()}));
            } else {
                dire!(
                    "{} : somme {} correcte ({:.1} s).",
                    e.id,
                    e.checksum.algorithm(),
                    t.elapsed().as_secs_f64()
                );
            }
        }
        ImagesCommand::Remove { image } => {
            let e = resolve(&image)?;
            let freed = manager.remove_image(e.id)?;
            if json_out {
                print_json(&json!({"id": e.id, "freed": freed}));
            } else {
                dire!("{} : {} libérés.", e.id, fmt_bytes(freed));
            }
        }
    }
    Ok(std::process::ExitCode::SUCCESS)
}
