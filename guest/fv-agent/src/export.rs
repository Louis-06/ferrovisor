//! Fichiers de Windows vers le Mac (phase 4b), côté assistant de session : suivi des fichiers du
//! presse-papiers et du glisser, puis export dans la boîte d'envoi.
//!
//! L'agent garde les chemins complets (`seq` → liste) ; l'hôte ne reçoit que des noms et des
//! tailles. À la demande (`ExportFiles`), les éléments sont copiés dans
//! `\\10.0.2.4\FerrovisorOutbox\<id>\` : dossiers récursifs, noms Unicode, doublons de nom de
//! premier niveau renumérotés. Les liens symboliques et jonctions de dossiers ne sont pas suivis
//! (boucles), les fichiers spéciaux sont ignorés. La source n'est jamais modifiée.
//!
//! Seul le **flux de données principal** de chaque fichier est copié (lecture/écriture par blocs
//! de 1 Mio, progression et annulation, date de modification conservée) : `CopyFileExW` tente de
//! recréer aussi les flux NTFS alternatifs (`Zone.Identifier`, la « marque du Web » posée par
//! l'Explorateur sur les fichiers venus du réseau), ce que le partage Samba de macOS refuse
//! (`ERROR_INVALID_PARAMETER`, code 87). Ces flux ne sont jamais propagés vers le Mac.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fv_agent_proto::{ExportSource, FileItem, GuestMessage, LogLevel};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, FILETIME, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, DeleteFileW, GetFileTime, ReadFile, SetFileTime, WriteFile,
    CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_SEQUENTIAL_SCAN, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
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

/// Contexte de la copie : progression et annulation.
struct CopyCtx {
    id: String,
    /// Octets déjà copiés avant le fichier en cours.
    base: u64,
    total: u64,
    cancel: Arc<AtomicI32>,
    throttle: Mutex<ProgressThrottle>,
}

/// Taille des blocs de la copie.
const COPY_BUFFER: usize = 1024 * 1024;

/// Échec de la copie d'un fichier.
#[derive(Debug)]
enum CopyError {
    Cancelled,
    /// `(étape, code Windows)`.
    Win(&'static str, u32),
}

/// Poignée de fichier fermée à la sortie.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: poignée valide obtenue de CreateFileW, fermée une seule fois.
        unsafe { CloseHandle(self.0) };
    }
}

fn last_error() -> u32 {
    // SAFETY: lecture du dernier code d'erreur du fil.
    unsafe { GetLastError() }
}

/// Copie le seul flux de données principal de `src` vers `dst` (créé, jamais écrasé), puis
/// reporte la date de modification. Un fichier incomplet (erreur, annulation) est supprimé.
fn copy_data_stream(src: &str, dst: &str, ctx: &CopyCtx) -> Result<(), CopyError> {
    let (from, to) = (wide(&extended_path(src)), wide(&extended_path(dst)));
    // SAFETY: chemins terminés par NUL ; attributs de sécurité par défaut.
    let input = unsafe {
        CreateFileW(
            from.as_ptr(),
            FILE_GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_SEQUENTIAL_SCAN,
            std::ptr::null_mut(),
        )
    };
    if input == INVALID_HANDLE_VALUE {
        return Err(CopyError::Win("ouverture de la source", last_error()));
    }
    let input = Handle(input);
    // SAFETY: idem ; CREATE_NEW échoue si le fichier existe déjà.
    let output = unsafe {
        CreateFileW(
            to.as_ptr(),
            FILE_GENERIC_WRITE,
            0,
            std::ptr::null(),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_SEQUENTIAL_SCAN,
            std::ptr::null_mut(),
        )
    };
    if output == INVALID_HANDLE_VALUE {
        return Err(CopyError::Win("création de la destination", last_error()));
    }
    let output = Handle(output);
    let result = copy_loop(&input, &output, ctx);
    if result.is_ok() {
        let mut modified = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        // SAFETY: poignées valides ; un échec de date n'est pas une erreur de copie.
        unsafe {
            if GetFileTime(
                input.0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut modified,
            ) != 0
            {
                SetFileTime(output.0, std::ptr::null(), std::ptr::null(), &modified);
            }
        }
    }
    drop(output);
    drop(input);
    if result.is_err() {
        // SAFETY: chemin terminé par NUL ; fichier partiel créé ci-dessus.
        unsafe { DeleteFileW(to.as_ptr()) };
    }
    result
}

fn copy_loop(input: &Handle, output: &Handle, ctx: &CopyCtx) -> Result<(), CopyError> {
    let mut buf = vec![0u8; COPY_BUFFER];
    let mut done = 0u64;
    loop {
        if ctx.cancel.load(Ordering::SeqCst) != 0 {
            return Err(CopyError::Cancelled);
        }
        let mut read = 0u32;
        // SAFETY: tampon valide pour `COPY_BUFFER` octets, appel synchrone (pas de OVERLAPPED).
        let ok = unsafe {
            ReadFile(
                input.0,
                buf.as_mut_ptr(),
                COPY_BUFFER as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(CopyError::Win("lecture de la source", last_error()));
        }
        if read == 0 {
            return Ok(());
        }
        let mut offset = 0usize;
        while offset < read as usize {
            let mut written = 0u32;
            // SAFETY: `buf[offset..read]` est initialisé ; appel synchrone.
            let ok = unsafe {
                WriteFile(
                    output.0,
                    buf.as_ptr().add(offset),
                    read - offset as u32,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(CopyError::Win("écriture de la destination", last_error()));
            }
            if written == 0 {
                return Err(CopyError::Win("écriture de la destination", 0));
            }
            offset += written as usize;
        }
        done += u64::from(read);
        if lock(&ctx.throttle).due(Instant::now()) {
            send(GuestMessage::ExportProgress {
                id: ctx.id.clone(),
                done_bytes: ctx.base + done,
                total_bytes: ctx.total,
            });
        }
    }
}

const ERROR_ALREADY_EXISTS: u32 = 183;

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
        match copy_data_stream(&e.src, &dst, &ctx) {
            Ok(()) => {}
            Err(CopyError::Cancelled) => return fail("annulé".into()),
            Err(CopyError::Win(stage, code)) => {
                return fail(format!(
                    "copie de « {} » impossible ({stage}, code Windows {code})",
                    e.rel
                ));
            }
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

/// Test (`HostMessage::TestStreamFile`) : crée `%TEMP%\FerrovisorTest\<name>` (`size` octets,
/// contenu `test_file_byte`) avec un flux alternatif `:Zone.Identifier`, puis l'annonce comme
/// fichier du presse-papiers (reproduit un fichier venu du réseau, marqué par l'Explorateur).
pub fn make_test_stream_file(name: String, size: u64) {
    use std::io::Write;
    let spawned = std::thread::Builder::new()
        .name("fv-testfile".into())
        .spawn(move || {
            let fail = |m: String| {
                log("WARN", &format!("fichier de test : {m}"));
                send_log(LogLevel::Warn, &format!("fichier de test : {m}"));
            };
            if name.is_empty() || name.contains(['\\', '/', ':']) {
                return fail(format!("nom invalide « {name} »"));
            }
            let dir = std::env::temp_dir().join("FerrovisorTest");
            if let Err(e) = std::fs::create_dir_all(&dir) {
                return fail(format!("dossier impossible : {e}"));
            }
            let path = dir.join(&name);
            let write = || -> std::io::Result<()> {
                let mut f = std::io::BufWriter::new(std::fs::File::create(&path)?);
                let mut buf = Vec::with_capacity(COPY_BUFFER);
                let mut i = 0u64;
                while i < size {
                    buf.clear();
                    let n = (size - i).min(COPY_BUFFER as u64);
                    buf.extend((i..i + n).map(fv_agent_proto::test_file_byte));
                    f.write_all(&buf)?;
                    i += n;
                }
                f.flush()?;
                let mut stream = path.clone().into_os_string();
                stream.push(":Zone.Identifier");
                std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n")
            };
            if let Err(e) = write() {
                return fail(format!("création impossible : {e}"));
            }
            static NEXT: AtomicI32 = AtomicI32::new(0);
            let seq = 0xFFFF_0000u32 + NEXT.fetch_add(1, Ordering::SeqCst) as u32;
            log(
                "INFO",
                &format!(
                    "fichier de test {} ({size} octets, flux Zone.Identifier) annoncé, séquence {seq}",
                    path.display()
                ),
            );
            clipboard_has_files(seq, vec![path.to_string_lossy().into_owned()], false);
        });
    if let Err(e) = spawned {
        log("ERROR", &format!("fil du fichier de test impossible : {e}"));
    }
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
