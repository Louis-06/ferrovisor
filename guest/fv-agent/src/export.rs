//! Fichiers de Windows vers le Mac (phase 4b), côté assistant de session : suivi des fichiers du
//! presse-papiers et du glisser, puis export dans la boîte d'envoi.
//!
//! L'agent garde les chemins complets (`seq` → liste) ; l'hôte ne reçoit que des noms et des
//! tailles. À la demande (`ExportFiles`), les éléments sont copiés avec `CopyFileExW` (progression,
//! annulation) dans `\\10.0.2.4\FerrovisorOutbox\<id>\` : dossiers récursifs, noms Unicode,
//! doublons de nom de premier niveau renumérotés. Les liens symboliques et jonctions de dossiers ne
//! sont pas suivis (boucles), les fichiers spéciaux sont ignorés. La source n'est jamais modifiée.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fv_agent_proto::{ExportSource, FileItem, GuestMessage, LogLevel};
use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::Storage::FileSystem::{
    CopyFileExW, CreateDirectoryW, COPY_FILE_FAIL_IF_EXISTS, PROGRESS_CANCEL, PROGRESS_CONTINUE,
};

use crate::logic::{
    extended_path, file_name_of, files_announcement, unique_names, FilesAnnounce, ProgressThrottle,
    DRAG_HISTORY, MAX_EXPORT_ENTRIES, SIZE_SCAN_TIMEOUT,
};
use crate::win::{log, send, send_log, wide};

/// Fichiers du presse-papiers de Windows : `(numéro de séquence, chemins)`.
static CLIPBOARD: Mutex<Option<(u64, Vec<String>)>> = Mutex::new(None);
/// Des fichiers sont-ils annoncés à l'hôte (pour annoncer leur disparition) ?
static ANNOUNCED: AtomicBool = AtomicBool::new(false);
/// Glissers Windows → Mac récents : `(seq, chemins)`.
static DRAGS: Mutex<VecDeque<(u64, Vec<String>)>> = Mutex::new(VecDeque::new());
/// Exports en cours : identifiant → drapeau d'annulation (`CopyFileExW` lit `*pbCancel`).
static CANCELS: Mutex<Vec<(String, Arc<AtomicI32>)>> = Mutex::new(Vec::new());
/// Un export à la fois (un seul flux SMB vers la boîte d'envoi).
static RUN: Mutex<()> = Mutex::new(());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------------
// Descriptions (noms, tailles) annoncées à l'hôte.

/// Taille d'un dossier, bornée par `deadline` et `MAX_EXPORT_ENTRIES` entrées (liens non suivis).
fn tree_size(path: &std::path::Path, deadline: Instant, seen: &mut usize) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() || *seen > MAX_EXPORT_ENTRIES || Instant::now() > deadline {
        return 0;
    }
    let Ok(rd) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0;
    for e in rd.flatten() {
        *seen += 1;
        total += tree_size(&e.path(), deadline, seen);
        if Instant::now() > deadline {
            break;
        }
    }
    total
}

/// Éléments et taille totale à annoncer pour `paths` (les tailles de dossiers sont partielles si
/// le parcours dépasse `timeout`).
pub fn describe(paths: &[String], timeout: Duration) -> (Vec<FileItem>, u64) {
    let deadline = Instant::now() + timeout;
    let mut seen = 0;
    let items: Vec<FileItem> = paths
        .iter()
        .map(|p| {
            let path = std::path::Path::new(p);
            let is_dir = std::fs::metadata(path).is_ok_and(|m| m.is_dir());
            FileItem {
                name: file_name_of(p).to_string(),
                is_dir,
                size: tree_size(path, deadline, &mut seen),
            }
        })
        .collect();
    let total = items.iter().map(|i| i.size).sum();
    (items, total)
}

// ---------------------------------------------------------------------------------------------
// Presse-papiers et glisser.

/// Le presse-papiers (numéro de séquence `seq`) contient `paths` : mémorisés tout de suite (un
/// export peut être demandé aussitôt), annoncés à l'hôte une fois les tailles calculées (fil
/// dédié : le parcours d'un dossier réseau peut durer).
pub fn clipboard_has_files(seq: u32, paths: Vec<String>, replay: bool) {
    let seq = u64::from(seq);
    log(
        "INFO",
        &format!(
            "presse-papiers : {} fichier(s) ou dossier(s) (séquence {seq})",
            paths.len()
        ),
    );
    *lock(&CLIPBOARD) = Some((seq, paths.clone()));
    ANNOUNCED.store(true, Ordering::SeqCst);
    let spawned = std::thread::Builder::new()
        .name("fv-clip-files".into())
        .spawn(move || {
            let (items, total_size) = describe(&paths, SIZE_SCAN_TIMEOUT);
            // Le presse-papiers a pu changer pendant le calcul : ne pas annoncer du périmé.
            if lock(&CLIPBOARD).as_ref().map(|c| c.0) == Some(seq) {
                send(GuestMessage::ClipboardFiles {
                    seq,
                    items,
                    total_size,
                    replay,
                });
            }
        });
    if let Err(e) = spawned {
        log("ERROR", &format!("fil de description impossible : {e}"));
    }
}

/// Au démarrage de l'assistant : retient les fichiers déjà dans le presse-papiers, sans les
/// annoncer (`reannounce` le fait, marqué « replay », dès que le lien avec l'hôte est là).
pub fn adopt_clipboard_files(seq: u32, paths: Vec<String>) {
    log(
        "INFO",
        &format!(
            "presse-papiers au démarrage : {} fichier(s) (séquence {seq})",
            paths.len()
        ),
    );
    *lock(&CLIPBOARD) = Some((u64::from(seq), paths));
    ANNOUNCED.store(true, Ordering::SeqCst);
}

/// Un nouveau lien de l'hôte (`Hello`) : lui redire quels fichiers sont dans le presse-papiers
/// (l'annonce n'est faite qu'à chaque changement, l'hôte a pu arriver après).
pub fn reannounce() {
    let current = lock(&CLIPBOARD).clone();
    if let Some((seq, paths)) = current {
        let spawned = std::thread::Builder::new()
            .name("fv-clip-files".into())
            .spawn(move || {
                let (items, total_size) = describe(&paths, SIZE_SCAN_TIMEOUT);
                if lock(&CLIPBOARD).as_ref().map(|c| c.0) == Some(seq) {
                    send(GuestMessage::ClipboardFiles {
                        seq,
                        items,
                        total_size,
                        replay: true,
                    });
                }
            });
        if let Err(e) = spawned {
            log("ERROR", &format!("fil de description impossible : {e}"));
        }
    }
}

/// Le presse-papiers ne contient plus de fichiers : annonce « aucun » si besoin.
pub fn clipboard_without_files(seq: u32) {
    *lock(&CLIPBOARD) = None;
    let had = ANNOUNCED.swap(false, Ordering::SeqCst);
    if files_announcement(had, false) == FilesAnnounce::SendEmpty {
        send(GuestMessage::ClipboardFiles {
            seq: u64::from(seq),
            items: Vec::new(),
            total_size: 0,
            replay: false,
        });
    }
}

/// Mémorise les chemins d'un glisser Windows → Mac (l'export peut suivre la fin du glisser).
pub fn remember_drag(seq: u64, paths: Vec<String>) {
    let mut d = lock(&DRAGS);
    d.retain(|(s, _)| *s != seq);
    d.push_back((seq, paths));
    while d.len() > DRAG_HISTORY {
        d.pop_front();
    }
}

fn source_paths(source: ExportSource) -> Result<Vec<String>, String> {
    match source {
        ExportSource::Clipboard(seq) => match &*lock(&CLIPBOARD) {
            Some((s, p)) if *s == seq => Ok(p.clone()),
            Some(_) => Err("le presse-papiers de Windows a changé depuis la copie".into()),
            None => Err("le presse-papiers de Windows ne contient plus de fichiers".into()),
        },
        ExportSource::Drag(seq) => lock(&DRAGS)
            .iter()
            .find(|(s, _)| *s == seq)
            .map(|(_, p)| p.clone())
            .ok_or_else(|| "glisser inconnu ou trop ancien".to_string()),
    }
}

// ---------------------------------------------------------------------------------------------
// Export.

/// Une entrée du plan : fichier ou dossier à créer sous `<id>\`.
struct Entry {
    src: String,
    rel: String,
    is_dir: bool,
    size: u64,
}

/// Plan de copie : les éléments de premier niveau (`names`, uniques) et tout leur contenu.
/// Renvoie aussi le nombre d'entrées ignorées (liens vers des dossiers, fichiers spéciaux).
fn plan(paths: &[String], names: &[String]) -> Result<(Vec<Entry>, u64, usize), String> {
    fn walk(
        src: &std::path::Path,
        rel: String,
        out: &mut Vec<Entry>,
        skipped: &mut usize,
    ) -> Result<(), String> {
        if out.len() > MAX_EXPORT_ENTRIES {
            return Err(format!("trop d'éléments (plus de {MAX_EXPORT_ENTRIES})"));
        }
        let link = std::fs::symlink_metadata(src)
            .map_err(|e| format!("« {} » illisible : {e}", src.display()))?;
        // Un lien (ou une jonction) vers un dossier n'est pas suivi : boucles, sorties du dossier.
        let meta = if link.file_type().is_symlink() {
            match std::fs::metadata(src) {
                Ok(m) if m.is_file() => m,
                _ => {
                    *skipped += 1;
                    return Ok(());
                }
            }
        } else {
            link
        };
        let src_s = src.to_string_lossy().into_owned();
        if meta.is_dir() {
            out.push(Entry {
                src: src_s,
                rel: rel.clone(),
                is_dir: true,
                size: 0,
            });
            let mut kids: Vec<_> = std::fs::read_dir(src)
                .map_err(|e| format!("dossier « {} » illisible : {e}", src.display()))?
                .flatten()
                .map(|e| e.file_name())
                .collect();
            kids.sort();
            for k in kids {
                let child = format!("{rel}\\{}", k.to_string_lossy());
                walk(&src.join(&k), child, out, skipped)?;
            }
        } else if meta.is_file() {
            out.push(Entry {
                src: src_s,
                rel,
                is_dir: false,
                size: meta.len(),
            });
        } else {
            *skipped += 1;
        }
        Ok(())
    }
    let mut entries = Vec::new();
    let mut skipped = 0;
    for (p, name) in paths.iter().zip(names) {
        // Un élément de premier niveau illisible est une erreur franche (pas un oubli discret).
        std::fs::metadata(p).map_err(|e| format!("« {p} » inaccessible : {e}"))?;
        walk(
            std::path::Path::new(p),
            name.clone(),
            &mut entries,
            &mut skipped,
        )?;
    }
    let total = entries.iter().map(|e| e.size).sum();
    Ok((entries, total, skipped))
}

/// Contexte de la routine de progression de `CopyFileExW`.
struct CopyCtx {
    id: String,
    /// Octets déjà copiés avant le fichier en cours.
    base: u64,
    total: u64,
    cancel: Arc<AtomicI32>,
    throttle: Mutex<ProgressThrottle>,
}

unsafe extern "system" fn copy_progress(
    _total_size: i64,
    transferred: i64,
    _stream_size: i64,
    _stream_transferred: i64,
    _stream: u32,
    _reason: u32,
    _src: *mut c_void,
    _dst: *mut c_void,
    data: *const c_void,
) -> u32 {
    // SAFETY: `data` est le `CopyCtx` passé à CopyFileExW, vivant pendant tout l'appel.
    let ctx = &*(data as *const CopyCtx);
    if ctx.cancel.load(Ordering::SeqCst) != 0 {
        return PROGRESS_CANCEL;
    }
    if lock(&ctx.throttle).due(Instant::now()) {
        send(GuestMessage::ExportProgress {
            id: ctx.id.clone(),
            done_bytes: ctx.base + transferred.max(0) as u64,
            total_bytes: ctx.total,
        });
    }
    PROGRESS_CONTINUE
}

const ERROR_ALREADY_EXISTS: u32 = 183;
const ERROR_REQUEST_ABORTED: u32 = 1235;

fn create_dir(path: &str) -> Result<(), String> {
    let w = wide(&extended_path(path));
    // SAFETY: chaîne terminée par NUL ; attributs de sécurité par défaut.
    if unsafe { CreateDirectoryW(w.as_ptr(), std::ptr::null()) } != 0 {
        return Ok(());
    }
    // SAFETY: lecture du dernier code d'erreur du fil.
    match unsafe { GetLastError() } {
        ERROR_ALREADY_EXISTS => Ok(()),
        e => Err(format!("création de « {path} » impossible (code {e})")),
    }
}

fn step(id: &str, text: &str) {
    log("INFO", &format!("export {id} : étape « {text} »"));
}

/// Résultat d'un export : `(ok, message, noms des éléments de premier niveau)`.
type Done = (bool, String, Vec<String>);

fn run(id: &str, source: ExportSource, cancel: &Arc<AtomicI32>) -> Done {
    let fail = |m: String| -> Done { (false, m, Vec::new()) };
    if cancel.load(Ordering::SeqCst) != 0 {
        return fail("annulé".into());
    }
    step(id, "recherche des fichiers");
    let paths = match source_paths(source) {
        Ok(p) if !p.is_empty() => p,
        Ok(_) => return fail("aucun fichier à copier".into()),
        Err(e) => return fail(e),
    };
    step(id, "connexion à la boîte d'envoi");
    let outbox = match crate::share::ensure_outbox() {
        Ok(u) => u,
        Err(e) => return fail(format!("boîte d'envoi indisponible : {e}")),
    };
    step(id, "plan de copie");
    let raw: Vec<String> = paths.iter().map(|p| file_name_of(p).to_string()).collect();
    if raw.iter().any(String::is_empty) {
        return fail("élément sans nom (racine de lecteur ?) : copie refusée".into());
    }
    let names = unique_names(&raw);
    let (entries, total, skipped) = match plan(&paths, &names) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    log(
        "INFO",
        &format!(
            "export {id} : {} entrée(s), {total} octet(s), {skipped} ignorée(s)",
            entries.len()
        ),
    );
    let root = format!(r"{outbox}\{id}");
    step(id, "création du dossier d'export");
    if let Err(e) = create_dir(&root) {
        return fail(e);
    }
    step(id, "copie");
    let ctx = CopyCtx {
        id: id.to_string(),
        base: 0,
        total,
        cancel: cancel.clone(),
        throttle: Mutex::new(ProgressThrottle::new()),
    };
    let mut ctx = ctx;
    send(GuestMessage::ExportProgress {
        id: id.to_string(),
        done_bytes: 0,
        total_bytes: total,
    });
    for e in &entries {
        if cancel.load(Ordering::SeqCst) != 0 {
            return fail("annulé".into());
        }
        let dst = format!(r"{root}\{}", e.rel);
        if e.is_dir {
            if let Err(err) = create_dir(&dst) {
                return fail(err);
            }
            continue;
        }
        let (from, to) = (wide(&extended_path(&e.src)), wide(&extended_path(&dst)));
        let mut cancel_flag = 0i32;
        // SAFETY: chemins terminés par NUL, contexte et drapeau valides pendant l'appel.
        let ok = unsafe {
            CopyFileExW(
                from.as_ptr(),
                to.as_ptr(),
                Some(copy_progress),
                std::ptr::from_ref(&ctx).cast(),
                &mut cancel_flag,
                COPY_FILE_FAIL_IF_EXISTS,
            )
        };
        if ok == 0 {
            // SAFETY: lecture du dernier code d'erreur du fil.
            let code = unsafe { GetLastError() };
            if code == ERROR_REQUEST_ABORTED || cancel.load(Ordering::SeqCst) != 0 {
                return fail("annulé".into());
            }
            return fail(format!(
                "copie de « {} » impossible (code Windows {code})",
                e.rel
            ));
        }
        ctx.base += e.size;
        if lock(&ctx.throttle).due(Instant::now()) {
            send(GuestMessage::ExportProgress {
                id: id.to_string(),
                done_bytes: ctx.base,
                total_bytes: total,
            });
        }
    }
    send(GuestMessage::ExportProgress {
        id: id.to_string(),
        done_bytes: total,
        total_bytes: total,
    });
    let message = if skipped > 0 {
        format!("{skipped} lien(s) ou fichier(s) spéciaux ignoré(s)")
    } else {
        String::new()
    };
    (true, message, names)
}

/// Met l'export en file (un à la fois). La réponse est toujours un `ExportResult`.
pub fn queue_export(id: String, source: ExportSource) {
    log("INFO", &format!("export {id} demandé ({source:?})"));
    let cancel = Arc::new(AtomicI32::new(0));
    lock(&CANCELS).push((id.clone(), cancel.clone()));
    let (tid, tcancel) = (id.clone(), cancel);
    let spawned = std::thread::Builder::new()
        .name("fv-export".into())
        .spawn(move || {
            let _one = lock(&RUN);
            let started = Instant::now();
            let (ok, message, items) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(&tid, source, &tcancel)
                }))
                .unwrap_or_else(|_| {
                    (
                        false,
                        "panique pendant l'export (voir le journal)".into(),
                        vec![],
                    )
                });
            lock(&CANCELS).retain(|(i, _)| *i != tid);
            log(
                if ok { "INFO" } else { "WARN" },
                &format!(
                    "export {tid} : ok={ok} en {:.1} s {message}",
                    started.elapsed().as_secs_f32()
                ),
            );
            if !ok {
                send_log(LogLevel::Warn, &format!("export {tid} : {message}"));
            }
            send(GuestMessage::ExportResult {
                id: tid,
                ok,
                message,
                items,
            });
        });
    if let Err(e) = spawned {
        lock(&CANCELS).retain(|(i, _)| *i != id);
        log("ERROR", &format!("fil d'export impossible : {e}"));
        send(GuestMessage::ExportResult {
            id,
            ok: false,
            message: format!("fil d'export impossible : {e}"),
            items: Vec::new(),
        });
    }
}

/// Annule un export (en file ou en cours) : la copie en cours s'interrompt à la prochaine
/// progression, `ExportResult { ok: false }` suit.
pub fn cancel_export(id: &str) {
    if let Some((_, flag)) = lock(&CANCELS).iter().find(|(i, _)| i == id) {
        flag.store(1, Ordering::SeqCst);
        log("INFO", &format!("export {id} : annulation demandée"));
    }
}
