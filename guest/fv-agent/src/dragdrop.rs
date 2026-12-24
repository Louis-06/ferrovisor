//! Glisser-déposer Mac → Windows (phase 4a), dans l'assistant de la session de l'utilisateur.
//!
//! L'hôte clone les éléments déposés dans le partage de transfert (`\\10.0.2.4\FerrovisorTransfer\
//! <id>\…`) puis envoie `DropFiles { id, x, y, paths }`. On rejoue alors un vrai glisser-déposer
//! Windows : un `IDataObject` (`CF_HDROP` + `Preferred DropEffect` = copie) et un `IDropSource`
//! passés à `DoDragDrop`. La cible sous le curseur (Bureau, Explorateur, pièce jointe d'une
//! application…) reçoit un dépôt tout à fait ordinaire. Si elle refuse (fenêtre élevée : UIPI),
//! les éléments sont copiés sur le Bureau de l'utilisateur.
//!
//! # Pourquoi une fenêtre de départ
//!
//! `DoDragDrop` ne fonctionne que si le fil appelant possède la capture de la souris : sans
//! fenêtre au premier plan (l'assistant n'en a aucune), OLE ne reçoit jamais les messages souris
//! de sa capture, `QueryContinueDrag` n'est pas appelé et le relâchement injecté n'arrive pas :
//! blocage infini. On applique donc la technique classique :
//!
//! 1. le fil STA crée une petite fenêtre (8×8 px, `WS_EX_TOPMOST | WS_EX_LAYERED |
//!    WS_EX_TOOLWINDOW`, quasi transparente) **centrée sur le point de dépôt** ;
//! 2. le fil d'entrées place le pointeur dessus et injecte l'appui du bouton gauche : le
//!    `WM_LBUTTONDOWN` est reçu par le fil STA (qui a ainsi la capture et le droit d'appeler
//!    `DoDragDrop`) ;
//! 3. dans ce `WM_LBUTTONDOWN`, le fil STA appelle `DoDragDrop` (boucle modale d'OLE) ;
//! 4. le fil d'entrées masque la fenêtre (asynchrone), sort le pointeur de son emplacement de
//!    quelques pixels (`DragEnter` sur la cible voisine), revient par petits pas (`DragOver`) et
//!    relâche le bouton **exactement au point de dépôt** (`Drop`).
//!
//! # Garde-fous
//!
//! - minuterie indépendante de l'entrée : au-delà de `DRAG_TIMEOUT`, le fil d'entrées lève
//!   l'annulation (le prochain `QueryContinueDrag` rend `DRAGDROP_S_CANCEL`), provoque cet appel
//!   (messages postés, relâchement, mouvement, Échap) puis, à défaut, poste `WM_QUIT` au fil STA ;
//! - **chien de garde** : un fil superviseur (jamais le STA) attend chaque dépôt au plus
//!   `DROP_WATCHDOG` ; au-delà il répond `DropResult { ok: false, "délai dépassé à l'étape … }`,
//!   abandonne le fil STA bloqué et en démarre un neuf pour les dépôts suivants ;
//! - chaque étape est journalisée (INFO) et mémorisée dans une variable atomique.
//!
//! # Objet de données (COM)
//!
//! `DropData` expose `CF_HDROP`, `Preferred DropEffect` et (si [`ENABLE_SHELL_IDLIST`])
//! `Shell IDList Array`, mémorise tout ce que la cible y dépose par `SetData` (« Performed
//! DropEffect », « DropDescription »…) et implémente `IDataObjectAsyncCapability` : la vue de
//! dossier de l'Explorateur copie alors sur son propre fil et signale la fin par `EndOperation`
//! (l'Explorateur de Windows 11 ne l'appelle en pratique jamais). Le `DropResult` part donc dès
//! le retour de `DoDragDrop` (« copie en cours côté cible ») ; l'objet de données reste vivant
//! pour suivre `EndOperation` : échec tardif = WARN, `Log` warn vers l'hôte et repli Bureau (pas
//! de second `DropResult`), succès = INFO, rien au bout de `ASYNC_MAX_WAIT` = objet libéré.
//! Chaque appel COM est
//! journalisé (INFO, une ligne : méthode, fil, format, tymed, lindex, résultat).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::{size_of, zeroed, ManuallyDrop};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use fv_agent_proto::{GuestMessage, LogLevel};
use windows::core::{implement, Error, Result as WinResult, BOOL, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    DATA_S_SAMEFORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
    DV_E_DVASPECT, DV_E_FORMATETC, DV_E_TYMED, E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY, HGLOBAL,
    OLE_E_ADVISENOTSUPPORTED, S_OK,
};
use windows::Win32::System::Com::{
    IAdviseSink, IBindCtx, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA,
    DATADIR_GET, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, OleInitialize, ReleaseStgMedium, CF_HDROP,
    DROPEFFECT, DROPEFFECT_COPY,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl, ILClone, ILFindLastID, ILFree,
    ILGetSize, ILRemoveLastID, SHCreateStdEnumFmtEtc, SHParseDisplayName,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::DataExchange::{GetClipboardFormatNameW, RegisterClipboardFormatW};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SendInput, SetCapture, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_KEYUP, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, VK_ESCAPE,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, SHFileOperationW, SHGetKnownFolderPath, FOF_NOCONFIRMMKDIR, FOF_NOERRORUI,
    FOF_RENAMEONCOLLISION, FO_COPY, SHFILEOPSTRUCTW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClassNameW,
    GetSystemMetrics, GetWindowThreadProcessId, IsWindowVisible, MsgWaitForMultipleObjects,
    PeekMessageW, PostMessageW, PostThreadMessageW, RegisterClassW, SetCursorPos,
    SetLayeredWindowAttributes, SetWindowPos, ShowWindow, TranslateMessage, WindowFromPoint,
    HWND_TOPMOST, LWA_ALPHA, MSG, PM_NOREMOVE, PM_REMOVE, QS_ALLINPUT, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_ASYNCWINDOWPOS, SWP_HIDEWINDOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_SHOWNOACTIVATE,
    WM_APP, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_QUIT, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

use crate::logic::{
    absolute_mouse_coords, async_final, async_timed_out, build_cida, build_dropfiles, changed,
    clamp_to_screen, classify_drag, common_parent, describe_formatetc, describe_setdata_value,
    drag_script, drop_effect_name, drop_window_origin, format_label, hresult_name,
    late_failure_text, outside_dx, tymed_name, utf16_multi_sz, validate_drop_paths,
    watchdog_expired, AsyncFinal, AsyncOp, AsyncPhase, DragOutcome, DragStep, DropStep,
    FormatStore, ASYNC_ACK_MESSAGE, ASYNC_MAX_WAIT, DRAG_FORCE_END_MARGIN, DRAG_TIMEOUT,
    DROP_WINDOW_SIZE, SETDATA_MAX_BYTES,
};
use crate::win::{log, send, send_log, wide};

/// Un dépôt demandé par l'hôte.
struct DropJob {
    id: String,
    x: i32,
    y: i32,
    paths: Vec<String>,
}

/// Résultat d'un dépôt : `(ok, effet, message)` du `DropResult`.
type Done = (bool, u32, String);

/// Ce que le fil STA rend au superviseur à la fin de `perform`.
enum Outcome {
    /// `DropResult` à envoyer tout de suite.
    Final(Done),
}

/// Génère le format `Shell IDList Array` en plus de `CF_HDROP`. Désactivable si l'Explorateur ou le
/// Bureau se comportent moins bien avec (le journal dit « Shell IDList Array : … »).
const ENABLE_SHELL_IDLIST: bool = true;

// ---------------------------------------------------------------------------------------------
// Étape courante (lue par le chien de garde, écrite par tous les fils du dépôt).

static STEP: AtomicU8 = AtomicU8::new(DropStep::Idle as u8);
static STEP_SINCE_MS: AtomicU64 = AtomicU64::new(0);
static CURRENT_ID: Mutex<String> = Mutex::new(String::new());
/// Fenêtre de départ du dépôt en cours (0 si aucune) : le superviseur peut la masquer si le fil
/// STA qui la possède est abandonné.
static CURRENT_HWND: AtomicUsize = AtomicUsize::new(0);

fn now_ms() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn current_step() -> DropStep {
    DropStep::from_u8(STEP.load(Ordering::SeqCst))
}

/// Entre dans l'étape `step` : mémorisée et journalisée (INFO).
fn set_step(step: DropStep) {
    STEP.store(step as u8, Ordering::SeqCst);
    STEP_SINCE_MS.store(now_ms(), Ordering::SeqCst);
    let id = CURRENT_ID.lock().unwrap_or_else(|e| e.into_inner()).clone();
    log("INFO", &format!("dépôt {id} : étape « {} »", step.name()));
}

// ---------------------------------------------------------------------------------------------
// File des dépôts, superviseur et fil STA.

static QUEUE: OnceLock<Mutex<Sender<DropJob>>> = OnceLock::new();

/// Met le dépôt en file pour le superviseur (créé au premier dépôt). Ne bloque jamais.
pub fn queue_drop(id: String, x: i32, y: i32, paths: Vec<String>) {
    log(
        "INFO",
        &format!(
            "dépôt {id} demandé : {} élément(s) en ({x}, {y})",
            paths.len()
        ),
    );
    let tx = QUEUE.get_or_init(|| {
        let (tx, rx) = channel::<DropJob>();
        let spawned = std::thread::Builder::new()
            .name("fv-dragdrop-sup".into())
            .spawn(move || supervisor(rx));
        if let Err(e) = spawned {
            log("ERROR", &format!("fil de glisser-déposer impossible : {e}"));
        }
        Mutex::new(tx)
    });
    let job = DropJob { id, x, y, paths };
    let failed = tx
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .send(job)
        .err()
        .map(|e| e.0);
    if let Some(job) = failed {
        reply(
            &job.id,
            false,
            0,
            "fil de glisser-déposer indisponible".into(),
        );
    }
}

fn reply(id: &str, ok: bool, effect: u32, message: String) {
    log(
        if ok { "INFO" } else { "WARN" },
        &format!("dépôt {id} : ok={ok} effet={effect} {message}"),
    );
    send(GuestMessage::DropResult {
        id: id.to_string(),
        ok,
        effect,
        message,
    });
}

/// Fil STA courant du superviseur.
struct Worker {
    jobs: Sender<DropJob>,
    done: Receiver<Outcome>,
    /// Identifiant du fil STA (0 tant qu'il n'a pas démarré).
    tid: Arc<AtomicU32>,
    /// Levé quand le fil est abandonné : il ne répond plus et s'arrête s'il se débloque.
    abandoned: Arc<AtomicBool>,
}

fn spawn_worker() -> Option<Worker> {
    let (jobs, job_rx) = channel::<DropJob>();
    let (done_tx, done) = channel::<Outcome>();
    let tid = Arc::new(AtomicU32::new(0));
    let abandoned = Arc::new(AtomicBool::new(false));
    let (t, a) = (tid.clone(), abandoned.clone());
    let spawned = std::thread::Builder::new()
        .name("fv-dragdrop".into())
        .spawn(move || worker(job_rx, done_tx, t, a));
    match spawned {
        Ok(_) => Some(Worker {
            jobs,
            done,
            tid,
            abandoned,
        }),
        Err(e) => {
            log(
                "ERROR",
                &format!("fil STA de glisser-déposer impossible : {e}"),
            );
            None
        }
    }
}

/// Fil qui reçoit les dépôts (pas le STA) : un dépôt à la fois, chien de garde sur chacun.
fn supervisor(rx: Receiver<DropJob>) {
    let mut worker: Option<Worker> = None;
    for job in rx {
        if worker.is_none() {
            worker = spawn_worker();
        }
        let Some(w) = worker.as_ref() else {
            reply(
                &job.id,
                false,
                0,
                "fil de glisser-déposer impossible".into(),
            );
            continue;
        };
        let id = job.id.clone();
        *CURRENT_ID.lock().unwrap_or_else(|e| e.into_inner()) = id.clone();
        STEP.store(DropStep::Idle as u8, Ordering::SeqCst);
        STEP_SINCE_MS.store(now_ms(), Ordering::SeqCst);
        let started = Instant::now();
        if w.jobs.send(job).is_err() {
            reply(&id, false, 0, "fil de glisser-déposer disparu".into());
            worker = None;
            continue;
        }
        wake(w.tid.load(Ordering::SeqCst));
        loop {
            match w.done.recv_timeout(Duration::from_millis(250)) {
                Ok(Outcome::Final((ok, effect, message))) => {
                    reply(&id, ok, effect, message);
                    break;
                }
                Err(RecvTimeoutError::Timeout) => {
                    let step = current_step();
                    let since_step = Duration::from_millis(
                        now_ms().saturating_sub(STEP_SINCE_MS.load(Ordering::SeqCst)),
                    );
                    if watchdog_expired(step, started.elapsed(), since_step) {
                        log(
                            "ERROR",
                            &format!(
                                "dépôt {id} : chien de garde après {} s, bloqué à l'étape « {} » : \
                                 fil STA abandonné, un nouveau sera créé",
                                started.elapsed().as_secs(),
                                step.name()
                            ),
                        );
                        reply(
                            &id,
                            false,
                            0,
                            format!("délai dépassé à l'étape « {} »", step.name()),
                        );
                        abandon(w);
                        worker = None;
                        break;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let step = current_step();
                    reply(
                        &id,
                        false,
                        0,
                        format!(
                            "fil de glisser-déposer terminé de façon inattendue à l'étape « {} »",
                            step.name()
                        ),
                    );
                    worker = None;
                    break;
                }
            }
        }
        STEP.store(DropStep::Idle as u8, Ordering::SeqCst);
    }
}

/// Abandonne un fil STA bloqué : plus de réponse de sa part, bouton relâché, fenêtre de départ
/// masquée, `WM_QUIT` posté (la boucle modale d'OLE le traite comme une annulation).
fn abandon(w: &Worker) {
    w.abandoned.store(true, Ordering::SeqCst);
    button(false);
    let hwnd = CURRENT_HWND.swap(0, Ordering::SeqCst) as HWND;
    if !hwnd.is_null() {
        hide_window_async(hwnd);
    }
    let tid = w.tid.load(Ordering::SeqCst);
    if tid != 0 {
        // SAFETY: simple envoi d'un message de fil.
        unsafe { PostThreadMessageW(tid, WM_QUIT, 0, 0) };
    }
}

/// Fil STA : un dépôt à la fois, messages pompés entre deux.
fn worker(
    rx: Receiver<DropJob>,
    done: Sender<Outcome>,
    tid: Arc<AtomicU32>,
    abandoned: Arc<AtomicBool>,
) {
    // SAFETY: initialisation OLE de ce fil (STA) ; jamais défaite : le fil vit autant que le
    // processus (ou est abandonné).
    if let Err(e) = unsafe { OleInitialize(None) } {
        log("ERROR", &format!("OleInitialize a échoué : {e}"));
    }
    create_message_queue();
    // SAFETY: appel sans argument.
    tid.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
    loop {
        if abandoned.load(Ordering::SeqCst) {
            return;
        }
        pump_messages();
        poll_pending();
        // Lu après la distribution des messages : une demande postée ensuite réveille l'attente.
        match rx.try_recv() {
            Ok(job) => {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    perform(&job, &abandoned)
                }))
                .unwrap_or_else(|_| {
                    Outcome::Final((
                        false,
                        0,
                        "panique pendant le dépôt (voir le journal)".into(),
                    ))
                });
                set_step(DropStep::Done);
                if abandoned.load(Ordering::SeqCst) {
                    return;
                }
                let _ = done.send(result);
            }
            Err(TryRecvError::Empty) => {
                // Sans dépôt à suivre, seul un message (COM, demande) a à réveiller le fil.
                let waiting = PENDING.with(|p| !p.borrow().is_empty());
                wait_for_message(if waiting { 20 } else { IDLE_WAIT_MS });
            }
            Err(TryRecvError::Disconnected) => break,
        }
    }
}

/// Attente au repos d'un fil STA, par sécurité : une demande le réveille par message.
pub(crate) const IDLE_WAIT_MS: u32 = 1000;

/// Attend un message pour le fil appelant, au plus `ms` millisecondes.
pub(crate) fn wait_for_message(ms: u32) {
    // SAFETY: attente de messages sans handle.
    unsafe { MsgWaitForMultipleObjects(0, null(), 0, ms, QS_ALLINPUT) };
}

/// Crée la file de messages du fil appelant : un `PostThreadMessageW` ne peut alors plus échouer.
pub(crate) fn create_message_queue() {
    // SAFETY: consultation sans retrait sur le fil appelant.
    unsafe {
        let mut msg: MSG = zeroed();
        PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
    }
}

/// Réveille le fil `tid` (0 : pas encore annoncé, il consultera son canal de lui-même).
pub(crate) fn wake(tid: u32) {
    if tid != 0 {
        // SAFETY: simple envoi d'un message de fil sans données.
        unsafe { PostThreadMessageW(tid, WM_APP, 0, 0) };
    }
}

/// Distribue les messages en attente du fil (ceux de COM notamment).
pub(crate) fn pump_messages() {
    // SAFETY: boucle de messages classique sur le fil appelant.
    unsafe {
        let mut msg: MSG = zeroed();
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Exécute un dépôt : glisser-déposer réel, puis repli sur le Bureau si la cible refuse.
fn perform(job: &DropJob, abandoned: &Arc<AtomicBool>) -> Outcome {
    set_step(DropStep::Validate);
    let Some(unc) = crate::share::transfer_unc() else {
        return Outcome::Final((
            false,
            0,
            "partage de transfert non connecté (MountTransfer non reçu)".into(),
        ));
    };
    if let Err(e) = validate_drop_paths(&unc, &job.id, &job.paths) {
        return Outcome::Final((false, 0, e));
    }
    set_step(DropStep::Transfer);
    if let Err(e) = crate::share::ensure_transfer(&job.paths[0]) {
        return Outcome::Final((false, 0, format!("transfert indisponible : {e}")));
    }
    let (outcome, handle) = match drag_and_drop(job, abandoned) {
        Ok(o) => o,
        Err(e) => {
            log("WARN", &format!("glisser-déposer impossible : {e}"));
            return Outcome::Final(fallback_to_desktop(
                &job.paths,
                &format!("glisser-déposer impossible ({e})"),
                true,
            ));
        }
    };
    let done = match outcome {
        DragOutcome::Accepted(effect) => {
            return after_accept(job, effect, handle);
        }
        DragOutcome::Refused => fallback_to_desktop(&job.paths, "la cible a refusé le dépôt", true),
        DragOutcome::Cancelled => fallback_to_desktop(&job.paths, "glisser annulé", true),
        DragOutcome::Failed(hr) => fallback_to_desktop(
            &job.paths,
            &format!("DoDragDrop a échoué (0x{:08X})", hr as u32),
            true,
        ),
    };
    Outcome::Final(done)
}

/// Dépôt accepté par la cible : synchrone (résultat tout de suite) ou asynchrone (la copie de la
/// vue de dossier continue ; l'objet de données et le dossier de transfert restent vivants).
fn after_accept(job: &DropJob, effect: u32, handle: Option<AsyncHandle>) -> Outcome {
    let Some(handle) = handle else {
        return Outcome::Final((true, effect, "déposé".into()));
    };
    let phase = handle.op.lock().unwrap_or_else(|e| e.into_inner()).phase();
    match phase {
        AsyncPhase::NotAsync => Outcome::Final((true, effect, "déposé".into())),
        AsyncPhase::Ended(hr, eff) => {
            log(
                "INFO",
                &format!(
                    "dépôt {} : EndOperation déjà reçu (hresult {}, effet {})",
                    job.id,
                    hresult_name(hr),
                    drop_effect_name(eff)
                ),
            );
            Outcome::Final(finish_async(&job.paths, hr, eff, effect))
        }
        AsyncPhase::Running => {
            log(
                "INFO",
                &format!(
                    "dépôt {} : la cible copie en asynchrone (StartOperation reçu, EndOperation \
                     attendu au plus {} s)",
                    job.id,
                    crate::logic::ASYNC_MAX_WAIT.as_secs()
                ),
            );
            PENDING.with(|p| {
                p.borrow_mut().push(Pending {
                    id: job.id.clone(),
                    paths: job.paths.clone(),
                    drag_effect: effect,
                    since: Instant::now(),
                    handle,
                });
            });
            // Accusé immédiat : l'unique DropResult de ce dépôt.
            Outcome::Final((true, effect, ASYNC_ACK_MESSAGE.into()))
        }
    }
}

/// Résultat final d'une copie asynchrone terminée : succès, ou repli Bureau si elle a échoué.
fn finish_async(paths: &[String], hr: i32, effects: u32, drag_effect: u32) -> Done {
    match async_final(hr, effects, drag_effect) {
        AsyncFinal::Accepted(e) => (true, e, "déposé (copie de la cible terminée)".into()),
        AsyncFinal::Fallback(reason) => fallback_to_desktop(paths, &reason, false),
    }
}

/// Copie asynchrone en attente de `EndOperation` (propre au fil STA).
struct Pending {
    id: String,
    paths: Vec<String>,
    drag_effect: u32,
    since: Instant,
    /// Garde l'objet de données (et donc la cible) vivant jusqu'à la fin.
    handle: AsyncHandle,
}

thread_local! {
    static PENDING: RefCell<Vec<Pending>> = const { RefCell::new(Vec::new()) };
}

/// Appelé à chaque tour du fil STA : suit `EndOperation` des copies déjà accusées. Aucun
/// `DropResult` ici (déjà envoyé) : un échec tardif est journalisé, signalé à l'hôte par un `Log`
/// warn et suivi du repli Bureau ; un succès est seulement journalisé ; l'objet est libéré à la
/// fin du suivi ou après `ASYNC_MAX_WAIT`.
fn poll_pending() {
    let list = PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
    if list.is_empty() {
        return;
    }
    let mut keep = Vec::new();
    for p in list {
        let phase = p
            .handle
            .op
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .phase();
        match phase {
            AsyncPhase::Ended(hr, eff) => {
                let detail = format!(
                    "EndOperation(hresult {}, effet {}) après {} ms",
                    hresult_name(hr),
                    drop_effect_name(eff),
                    p.since.elapsed().as_millis()
                );
                match async_final(hr, eff, p.drag_effect) {
                    AsyncFinal::Accepted(_) => {
                        log(
                            "INFO",
                            &format!("dépôt {} : copie terminée côté cible, {detail}", p.id),
                        );
                    }
                    AsyncFinal::Fallback(reason) => {
                        log("WARN", &format!("dépôt {} : {detail} : {reason}", p.id));
                        let (_, _, fb) = fallback_to_desktop(&p.paths, &reason, false);
                        let text = late_failure_text(&p.id, &reason, &fb);
                        log("WARN", &text);
                        send_log(LogLevel::Warn, &text);
                    }
                }
            }
            _ if async_timed_out(p.since.elapsed()) => {
                log(
                    "INFO",
                    &format!(
                        "dépôt {} : EndOperation jamais reçu en {} s, objet de données libéré",
                        p.id,
                        ASYNC_MAX_WAIT.as_secs()
                    ),
                );
            }
            _ => keep.push(p),
        }
    }
    PENDING.with(|p| {
        let mut p = p.borrow_mut();
        keep.append(&mut p);
        *p = keep;
    });
}

// ---------------------------------------------------------------------------------------------
// Entrées simulées.

pub(crate) fn mouse_input(flags: u32, dx: i32, dy: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

pub(crate) fn send_inputs(inputs: &[INPUT]) -> bool {
    // SAFETY: tableau d'INPUT valide, taille de structure exacte.
    let n = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    n as usize == inputs.len()
}

/// Bureau virtuel : `(x, y, largeur, hauteur)`.
pub(crate) fn virtual_screen() -> (i32, i32, i32, i32) {
    // SAFETY: simples lectures de métriques système.
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// Place le pointeur : position directe, puis déplacement absolu injecté (celui-ci produit les
/// `WM_MOUSEMOVE` que la boucle d'OLE attend).
pub(crate) fn move_pointer(x: i32, y: i32) {
    let (vx, vy, vw, vh) = virtual_screen();
    let (nx, ny) = absolute_mouse_coords(x, y, vx, vy, vw, vh);
    // SAFETY: simple appel système.
    unsafe { SetCursorPos(x, y) };
    send_inputs(&[mouse_input(
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        nx,
        ny,
    )]);
}

pub(crate) fn button(down: bool) {
    send_inputs(&[mouse_input(
        if down {
            MOUSEEVENTF_LEFTDOWN
        } else {
            MOUSEEVENTF_LEFTUP
        },
        0,
        0,
    )]);
}

fn press_escape() {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_ESCAPE,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    send_inputs(&[key(0), key(KEYEVENTF_KEYUP)]);
}

// ---------------------------------------------------------------------------------------------
// COM : IDataObject et IDropSource.

fn register_format(name: &str) -> u16 {
    let name = wide(name);
    // SAFETY: chaîne terminée par NUL.
    unsafe { RegisterClipboardFormatW(name.as_ptr()) as u16 }
}

fn preferred_drop_effect_format() -> u16 {
    register_format("Preferred DropEffect")
}

/// Nom d'un format enregistré (`None` pour les `CF_*` prédéfinis ou inconnus).
fn registered_format_name(cf: u16) -> Option<String> {
    if cf < 0xC000 {
        return None;
    }
    let mut buf = [0u16; 128];
    // SAFETY: tampon de 128 u16 valide.
    let n = unsafe { GetClipboardFormatNameW(cf as u32, buf.as_mut_ptr(), buf.len() as i32) };
    (n > 0).then(|| String::from_utf16_lossy(&buf[..n as usize]))
}

fn label_of(cf: u16) -> String {
    format_label(cf, registered_format_name(cf).as_deref())
}

/// Alloue un `HGLOBAL` déplaçable contenant `bytes`.
pub(crate) fn hglobal_from(bytes: &[u8]) -> WinResult<HGLOBAL> {
    // SAFETY: l'allocation est verrouillée le temps de la copie ; en cas d'échec de verrouillage
    // elle est perdue (fuite négligeable d'un cas pathologique).
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1))?;
        let p = GlobalLock(h);
        if p.is_null() {
            return Err(Error::from(E_OUTOFMEMORY));
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
        let _ = GlobalUnlock(h);
        Ok(h)
    }
}

/// Lit le contenu d'un `HGLOBAL` (taille réelle de l'allocation).
pub(crate) fn bytes_of_hglobal(h: HGLOBAL) -> WinResult<Vec<u8>> {
    // SAFETY: `h` est un HGLOBAL fourni par la cible ; verrouillé le temps de la copie.
    unsafe {
        if h.is_invalid() {
            return Err(Error::from(E_INVALIDARG));
        }
        let size = GlobalSize(h);
        if size > SETDATA_MAX_BYTES {
            return Err(Error::from(E_OUTOFMEMORY));
        }
        let p = GlobalLock(h);
        if p.is_null() {
            return Err(Error::from(E_INVALIDARG));
        }
        let v = std::slice::from_raw_parts(p.cast::<u8>(), size).to_vec();
        let _ = GlobalUnlock(h);
        Ok(v)
    }
}

/// Journalise (INFO, une ligne) un appel COM : méthode, fil appelant, détail, résultat.
fn com_log(object: &str, method: &str, detail: &str, result: &str) {
    // SAFETY: appel sans argument.
    let tid = unsafe { GetCurrentThreadId() };
    let sep = if detail.is_empty() { "" } else { " " };
    log(
        "INFO",
        &format!("COM {object}.{method} fil={tid}{sep}{detail} -> {result}"),
    );
}

fn result_text<T>(r: &WinResult<T>) -> String {
    match r {
        Ok(_) => "S_OK".into(),
        Err(e) => hresult_name(e.code().0),
    }
}

/// Description d'un `FORMATETC` (pointeur éventuellement nul) pour le journal.
fn describe_fe(fe: *const FORMATETC) -> String {
    if fe.is_null() {
        return "FORMATETC nul".into();
    }
    // SAFETY: pointeur non nul fourni par l'appelant COM.
    let fe = unsafe { &*fe };
    describe_formatetc(&label_of(fe.cfFormat), fe.dwAspect, fe.lindex, fe.tymed)
}

/// Données du glisser : `CF_HDROP` (liste UNC), `Preferred DropEffect` (copie), éventuellement
/// `Shell IDList Array`, plus tout ce que la cible y dépose par `SetData`.
#[implement(IDataObject, IDataObjectAsyncCapability)]
struct DropData {
    store: Mutex<FormatStore>,
    asyncop: Arc<Mutex<AsyncOp>>,
}

/// Ce qu'il faut garder après `DoDragDrop` pour suivre une copie asynchrone.
struct AsyncHandle {
    /// Garde l'objet de données vivant (la cible peut s'en servir jusqu'à `EndOperation`).
    _data: IDataObject,
    op: Arc<Mutex<AsyncOp>>,
}

impl DropData {
    fn new(hdrop: Vec<u8>, idlist: Option<Vec<u8>>) -> (Self, Arc<Mutex<AsyncOp>>) {
        let mut store = FormatStore::default();
        store.set(CF_HDROP.0, hdrop);
        store.set(
            preferred_drop_effect_format(),
            u32::to_le_bytes(DROPEFFECT_COPY.0).to_vec(),
        );
        if let Some(cida) = idlist {
            store.set(register_format("Shell IDList Array"), cida);
        }
        let op = Arc::new(Mutex::new(AsyncOp::default()));
        (
            DropData {
                store: Mutex::new(store),
                asyncop: op.clone(),
            },
            op,
        )
    }

    fn store(&self) -> std::sync::MutexGuard<'_, FormatStore> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn op(&self) -> std::sync::MutexGuard<'_, AsyncOp> {
        self.asyncop.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Vérifie le format demandé et renvoie les octets à fournir.
    fn bytes_for(&self, fe: *const FORMATETC) -> WinResult<Vec<u8>> {
        if fe.is_null() {
            return Err(Error::from(E_INVALIDARG));
        }
        // SAFETY: pointeur non nul fourni par l'appelant COM.
        let fe = unsafe { &*fe };
        if fe.dwAspect != DVASPECT_CONTENT.0 {
            return Err(Error::from(DV_E_DVASPECT));
        }
        let Some(data) = self.store().get(fe.cfFormat).map(<[u8]>::to_vec) else {
            return Err(Error::from(DV_E_FORMATETC));
        };
        if fe.tymed & (TYMED_HGLOBAL.0 as u32) == 0 {
            return Err(Error::from(DV_E_TYMED));
        }
        Ok(data)
    }

    /// `SetData` : mémorise le contenu (copie ; le support est libéré si `release`).
    fn store_set(
        &self,
        fe: *const FORMATETC,
        medium: *const STGMEDIUM,
        release: bool,
        detail: &mut String,
    ) -> WinResult<()> {
        if fe.is_null() || medium.is_null() {
            return Err(Error::from(E_INVALIDARG));
        }
        // SAFETY: pointeurs non nuls fournis par l'appelant COM.
        let (fe, med) = unsafe { (&*fe, &*medium) };
        if med.tymed != TYMED_HGLOBAL.0 as u32 {
            // Échec : l'appelant garde la propriété du support.
            return Err(Error::from(DV_E_TYMED));
        }
        // SAFETY: `tymed` vaut HGLOBAL : le champ `hGlobal` de l'union est valide.
        let bytes = bytes_of_hglobal(unsafe { med.u.hGlobal })?;
        detail.push_str(&format!(
            " {}",
            describe_setdata_value(registered_format_name(fe.cfFormat).as_deref(), &bytes)
        ));
        self.store().set(fe.cfFormat, bytes);
        if release {
            // SAFETY: fRelease = TRUE : nous avons pris possession du support.
            unsafe { ReleaseStgMedium(medium as *mut STGMEDIUM) };
        }
        Ok(())
    }
}

#[allow(non_snake_case)]
impl IDataObject_Impl for DropData_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> WinResult<STGMEDIUM> {
        let r = self.bytes_for(pformatetcin).and_then(|bytes| {
            let hglobal = hglobal_from(&bytes)?;
            Ok(STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: hglobal },
                pUnkForRelease: ManuallyDrop::new(None),
            })
        });
        com_log(
            "DropData",
            "GetData",
            &describe_fe(pformatetcin),
            &result_text(&r),
        );
        r
    }

    fn GetDataHere(&self, pformatetc: *const FORMATETC, _: *mut STGMEDIUM) -> WinResult<()> {
        let r: WinResult<()> = Err(Error::from(E_NOTIMPL));
        com_log(
            "DropData",
            "GetDataHere",
            &describe_fe(pformatetc),
            &result_text(&r),
        );
        r
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        let hr = match self.bytes_for(pformatetc) {
            Ok(_) => S_OK,
            Err(e) => e.code(),
        };
        com_log(
            "DropData",
            "QueryGetData",
            &describe_fe(pformatetc),
            &hresult_name(hr.0),
        );
        hr
    }

    fn GetCanonicalFormatEtc(
        &self,
        pformatetcin: *const FORMATETC,
        out: *mut FORMATETC,
    ) -> HRESULT {
        if !out.is_null() {
            // SAFETY: pointeur de sortie fourni par l'appelant COM.
            unsafe { (*out).ptd = null_mut() };
        }
        com_log(
            "DropData",
            "GetCanonicalFormatEtc",
            &describe_fe(pformatetcin),
            &hresult_name(DATA_S_SAMEFORMATETC.0),
        );
        DATA_S_SAMEFORMATETC
    }

    fn SetData(
        &self,
        pformatetc: *const FORMATETC,
        pmedium: *const STGMEDIUM,
        frelease: BOOL,
    ) -> WinResult<()> {
        let mut detail = format!(
            "{} fRelease={} support={}",
            describe_fe(pformatetc),
            frelease.as_bool(),
            if pmedium.is_null() {
                "nul".to_string()
            } else {
                // SAFETY: pointeur non nul fourni par l'appelant COM.
                tymed_name(unsafe { (*pmedium).tymed })
            }
        );
        let r = self.store_set(pformatetc, pmedium, frelease.as_bool(), &mut detail);
        com_log("DropData", "SetData", &detail, &result_text(&r));
        r
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> WinResult<IEnumFORMATETC> {
        let r = if dwdirection != DATADIR_GET.0 as u32 {
            Err(Error::from(E_NOTIMPL))
        } else {
            let formats: Vec<FORMATETC> = self
                .store()
                .formats()
                .into_iter()
                .map(|cf| FORMATETC {
                    cfFormat: cf,
                    ptd: null_mut(),
                    dwAspect: DVASPECT_CONTENT.0,
                    lindex: -1,
                    tymed: TYMED_HGLOBAL.0 as u32,
                })
                .collect();
            // SAFETY: `formats` vit pendant l'appel ; l'énumérateur en fait sa propre copie.
            unsafe { SHCreateStdEnumFmtEtc(&formats) }
        };
        let names: Vec<String> = self.store().formats().into_iter().map(label_of).collect();
        com_log(
            "DropData",
            "EnumFormatEtc",
            &format!(
                "sens={} formats=[{}]",
                if dwdirection == DATADIR_GET.0 as u32 {
                    "GET"
                } else {
                    "SET"
                },
                names.join(", ")
            ),
            &result_text(&r),
        );
        r
    }

    fn DAdvise(
        &self,
        pformatetc: *const FORMATETC,
        _: u32,
        _: windows::core::Ref<IAdviseSink>,
    ) -> WinResult<u32> {
        let r: WinResult<u32> = Err(Error::from(OLE_E_ADVISENOTSUPPORTED));
        com_log(
            "DropData",
            "DAdvise",
            &describe_fe(pformatetc),
            &result_text(&r),
        );
        r
    }

    fn DUnadvise(&self, _: u32) -> WinResult<()> {
        com_log(
            "DropData",
            "DUnadvise",
            "",
            &hresult_name(OLE_E_ADVISENOTSUPPORTED.0),
        );
        Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
    }

    fn EnumDAdvise(&self) -> WinResult<IEnumSTATDATA> {
        com_log(
            "DropData",
            "EnumDAdvise",
            "",
            &hresult_name(OLE_E_ADVISENOTSUPPORTED.0),
        );
        Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
    }
}

#[allow(non_snake_case)]
impl IDataObjectAsyncCapability_Impl for DropData_Impl {
    fn SetAsyncMode(&self, fdoopasync: BOOL) -> WinResult<()> {
        self.op().set_mode(fdoopasync.as_bool());
        com_log(
            "DropData",
            "SetAsyncMode",
            &format!("mode={}", fdoopasync.as_bool()),
            "S_OK",
        );
        Ok(())
    }

    fn GetAsyncMode(&self) -> WinResult<BOOL> {
        com_log("DropData", "GetAsyncMode", "", "S_OK (TRUE)");
        Ok(BOOL(1))
    }

    fn StartOperation(&self, _: windows::core::Ref<IBindCtx>) -> WinResult<()> {
        self.op().start();
        com_log("DropData", "StartOperation", "", "S_OK");
        Ok(())
    }

    fn InOperation(&self) -> WinResult<BOOL> {
        let b = self.op().in_operation();
        com_log("DropData", "InOperation", "", &format!("S_OK ({})", b));
        Ok(BOOL::from(b))
    }

    fn EndOperation(
        &self,
        hresult: HRESULT,
        _: windows::core::Ref<IBindCtx>,
        dweffects: u32,
    ) -> WinResult<()> {
        self.op().end(hresult.0, dweffects);
        com_log(
            "DropData",
            "EndOperation",
            &format!(
                "hresult={} effet={}",
                hresult_name(hresult.0),
                drop_effect_name(dweffects)
            ),
            "S_OK",
        );
        Ok(())
    }
}

/// `Shell IDList Array` des éléments (PIDL du dossier parent commun + PIDL relatifs) ; `None` si
/// un élément ne se laisse pas analyser (le dépôt se fait alors avec `CF_HDROP` seul).
fn build_shell_idlist(paths: &[String]) -> Option<Vec<u8>> {
    let parent_text = common_parent(paths)?;
    // Tous les éléments, absolus ; libérés à la sortie.
    struct Pidls(Vec<*mut ITEMIDLIST>);
    impl Drop for Pidls {
        fn drop(&mut self) {
            for p in &self.0 {
                // SAFETY: PIDL alloués par le shell (SHParseDisplayName / ILClone).
                unsafe { ILFree(Some(*p)) };
            }
        }
    }
    let mut abs = Pidls(Vec::new());
    for p in paths {
        let w = wide(p);
        let mut pidl: *mut ITEMIDLIST = null_mut();
        // SAFETY: chaîne terminée par NUL ; `pidl` reçoit un PIDL à libérer.
        let r = unsafe {
            SHParseDisplayName(PCWSTR(w.as_ptr()), None::<&IBindCtx>, &mut pidl, 0, None)
        };
        if let Err(e) = r {
            log(
                "WARN",
                &format!("Shell IDList Array : SHParseDisplayName « {p} » a échoué : {e}"),
            );
            return None;
        }
        abs.0.push(pidl);
    }
    // SAFETY: PIDL valides ; `ILGetSize` d'un suffixe de PIDL compte jusqu'au terminateur ;
    // le clone du parent est libéré par `Pidls`.
    unsafe {
        let parent = ILClone(abs.0[0]);
        if parent.is_null() {
            return None;
        }
        abs.0.push(parent);
        let _ = ILRemoveLastID(Some(parent));
        let bytes = |p: *const ITEMIDLIST| -> Vec<u8> {
            let n = ILGetSize(Some(p)) as usize;
            std::slice::from_raw_parts(p.cast::<u8>(), n).to_vec()
        };
        let parent_bytes = bytes(parent);
        let children: Vec<Vec<u8>> = abs.0[..paths.len()]
            .iter()
            .map(|p| bytes(ILFindLastID(*p)))
            .collect();
        if children.iter().any(Vec::is_empty) || parent_bytes.is_empty() {
            return None;
        }
        log(
            "INFO",
            &format!(
                "Shell IDList Array : {} élément(s), dossier « {parent_text} », PIDL parent {} octet(s)",
                children.len(),
                parent_bytes.len()
            ),
        );
        Some(build_cida(&parent_bytes, &children))
    }
}

/// État partagé entre le fil STA (fenêtre, `DoDragDrop`) et le fil d'entrées.
struct Shared {
    /// `WM_LBUTTONDOWN` reçu : `DoDragDrop` va être (ou vient d'être) appelé.
    started: AtomicBool,
    /// `DoDragDrop` est revenu (ou le dépôt a échoué avant) : `outcome` est renseigné.
    finished: AtomicBool,
    /// `QueryContinueDrag` a rendu `DRAGDROP_S_DROP` : la cible traite le dépôt.
    dropping: AtomicBool,
    /// Annulation demandée : le prochain `QueryContinueDrag` rend `DRAGDROP_S_CANCEL`.
    cancel: AtomicBool,
    /// Le fil STA est abandonné par le chien de garde.
    abandoned: Arc<AtomicBool>,
    outcome: Mutex<Option<Result<DragOutcome, String>>>,
}

impl Shared {
    fn finish(&self, outcome: Result<DragOutcome, String>) {
        let mut guard = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(outcome);
        }
        self.finished.store(true, Ordering::Release);
    }
}

/// Source du glisser : le glisser se termine au relâchement du bouton gauche (ou sur Échap,
/// annulation explicite ou délai dépassé).
#[implement(IDropSource)]
struct DropSource {
    started: Instant,
    shared: Arc<Shared>,
    /// Dernier `QueryContinueDrag` journalisé (échap, état des touches, résultat) : cette méthode
    /// est appelée en continu, seuls les changements sont journalisés (avec le nombre d'appels).
    last_query: Mutex<Option<(bool, u32, i32)>>,
    query_calls: AtomicU64,
    last_feedback: Mutex<Option<u32>>,
}

#[allow(non_snake_case)]
impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        let hr = if fescapepressed.as_bool()
            || self.shared.cancel.load(Ordering::Acquire)
            || self.started.elapsed() > DRAG_TIMEOUT
        {
            DRAGDROP_S_CANCEL
        } else if grfkeystate.0 & MK_LBUTTON.0 == 0 {
            if !self.shared.dropping.swap(true, Ordering::AcqRel) {
                set_step(DropStep::Delivered);
            }
            DRAGDROP_S_DROP
        } else {
            S_OK
        };
        let calls = self.query_calls.fetch_add(1, Ordering::Relaxed) + 1;
        let key = (fescapepressed.as_bool(), grfkeystate.0, hr.0);
        let fresh = changed(
            &mut *self.last_query.lock().unwrap_or_else(|e| e.into_inner()),
            key,
        );
        if fresh {
            com_log(
                "DropSource",
                "QueryContinueDrag",
                &format!(
                    "échap={} touches=0x{:X} (appel n°{calls})",
                    fescapepressed.as_bool(),
                    grfkeystate.0
                ),
                &hresult_name(hr.0),
            );
        }
        hr
    }

    fn GiveFeedback(&self, dweffect: DROPEFFECT) -> HRESULT {
        let fresh = changed(
            &mut *self.last_feedback.lock().unwrap_or_else(|e| e.into_inner()),
            dweffect.0,
        );
        if fresh {
            com_log(
                "DropSource",
                "GiveFeedback",
                &format!("effet={}", drop_effect_name(dweffect.0)),
                &hresult_name(DRAGDROP_S_USEDEFAULTCURSORS.0),
            );
        }
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

// ---------------------------------------------------------------------------------------------
// Fenêtre de départ.

/// Contexte du glisser, propre au fil STA (accédé par la procédure de fenêtre).
struct DragCtx {
    paths: Vec<String>,
    /// `Shell IDList Array` déjà construit (avant la fenêtre : ne pas retarder le `WM_LBUTTONDOWN`).
    idlist: Option<Vec<u8>>,
    shared: Arc<Shared>,
    began: Cell<bool>,
    /// Objet de données et état asynchrone, laissés ici par `begin_drag` pour `drag_and_drop`.
    handle: RefCell<Option<AsyncHandle>>,
}

thread_local! {
    static CTX: RefCell<Option<Rc<DragCtx>>> = const { RefCell::new(None) };
}

const WINDOW_CLASS: &str = "FerrovisorDropStart";

fn register_window_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: classe de fenêtre minimale ; le nom reste valide (statique via Vec laissé
        // vivre, la classe est enregistrée pour la vie du processus).
        unsafe {
            let class: &'static [u16] = Box::leak(wide(WINDOW_CLASS).into_boxed_slice());
            let mut wc: WNDCLASSW = zeroed();
            wc.lpfnWndProc = Some(drop_wnd_proc);
            wc.hInstance = GetModuleHandleW(null());
            wc.lpszClassName = class.as_ptr();
            wc.hbrBackground = (COLOR_WINDOW + 1) as usize as HBRUSH;
            if RegisterClassW(&wc) == 0 {
                log("WARN", "RegisterClassW (fenêtre de départ) a échoué");
            }
        }
    });
}

/// Crée la fenêtre de départ : popup de `DROP_WINDOW_SIZE` px centrée sur `(x, y)`, au premier
/// plan, quasi transparente (alpha 2/255), absente de la barre des tâches.
fn create_drop_window(x: i32, y: i32) -> Result<HWND, String> {
    register_window_class();
    let (left, top) = drop_window_origin(x, y);
    let class = wide(WINDOW_CLASS);
    // SAFETY: classe enregistrée ci-dessus ; fenêtre créée et détruite par ce fil.
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TOOLWINDOW,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            left,
            top,
            DROP_WINDOW_SIZE,
            DROP_WINDOW_SIZE,
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if hwnd.is_null() {
            return Err(format!(
                "CreateWindowExW a échoué (code {})",
                windows_sys::Win32::Foundation::GetLastError()
            ));
        }
        SetLayeredWindowAttributes(hwnd, 0, 2, LWA_ALPHA);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            left,
            top,
            DROP_WINDOW_SIZE,
            DROP_WINDOW_SIZE,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        Ok(hwnd)
    }
}

/// Masque la fenêtre sans attendre le fil qui la possède (sûr même si ce fil est dans la boucle
/// modale d'OLE).
fn hide_window_async(hwnd: HWND) {
    // SAFETY: SetWindowPos accepte un handle de fenêtre d'un autre fil ; `SWP_ASYNCWINDOWPOS`
    // évite d'attendre ce fil.
    unsafe {
        SetWindowPos(
            hwnd,
            null_mut(),
            0,
            0,
            0,
            0,
            SWP_HIDEWINDOW
                | SWP_NOMOVE
                | SWP_NOSIZE
                | SWP_NOZORDER
                | SWP_NOACTIVATE
                | SWP_ASYNCWINDOWPOS,
        )
    };
}

unsafe extern "system" fn drop_wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_LBUTTONDOWN {
        if let Some(ctx) = CTX.with(|c| c.borrow().clone()) {
            begin_drag(hwnd, &ctx);
        }
        return 0;
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// Appelé par le `WM_LBUTTONDOWN` de la fenêtre de départ : le fil STA a la capture, il lance
/// `DoDragDrop` (boucle modale ; revient au relâchement, à l'annulation ou à l'échec).
fn begin_drag(hwnd: HWND, ctx: &DragCtx) {
    if ctx.began.replace(true) {
        return;
    }
    set_step(DropStep::DoDragDrop);
    let (data_impl, op) = DropData::new(build_dropfiles(&ctx.paths), ctx.idlist.clone());
    let data: IDataObject = data_impl.into();
    let source: IDropSource = DropSource {
        started: Instant::now(),
        shared: ctx.shared.clone(),
        last_query: Mutex::new(None),
        query_calls: AtomicU64::new(0),
        last_feedback: Mutex::new(None),
    }
    .into();
    ctx.shared.started.store(true, Ordering::Release);
    let mut effect = DROPEFFECT(0);
    // SAFETY: capture sur notre fenêtre (le bouton est enfoncé), objets COM valides ; `effect`
    // est un pointeur de sortie valide.
    let hr = unsafe {
        SetCapture(hwnd);
        let hr = DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect);
        ReleaseCapture();
        hr
    };
    log(
        "INFO",
        &format!(
            "DoDragDrop est revenu : HRESULT 0x{:08X}, effet {}",
            hr.0 as u32, effect.0
        ),
    );
    *ctx.handle.borrow_mut() = Some(AsyncHandle { _data: data, op });
    ctx.shared.finish(Ok(classify_drag(hr.0, effect.0)));
}

// ---------------------------------------------------------------------------------------------
// Fil d'entrées.

/// Attend que `flag` soit levé (au plus `ms`) ; `false` si le délai passe ou si `stop` est levé.
fn wait_flag(flag: &AtomicBool, ms: u64, stop: &dyn Fn() -> bool) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if flag.load(Ordering::Acquire) {
            return true;
        }
        if stop() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    flag.load(Ordering::Acquire)
}

/// Attend `ms` millisecondes par tranches ; `false` si `stop` est levé entre-temps.
fn sleep_or_stop(ms: u64, stop: &dyn Fn() -> bool) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if stop() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    !stop()
}

/// Description lisible de la fenêtre sous `(x, y)` (classe et processus) pour le journal.
fn describe_window_at(x: i32, y: i32) -> String {
    // SAFETY: lecture seule ; tampon de 128 u16 pour le nom de classe.
    unsafe {
        let h = WindowFromPoint(POINT { x, y });
        if h.is_null() {
            return "aucune".into();
        }
        let mut class = [0u16; 128];
        let n = GetClassNameW(h, class.as_mut_ptr(), class.len() as i32).max(0) as usize;
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, &mut pid);
        format!(
            "classe « {} », processus {pid}",
            String::from_utf16_lossy(&class[..n])
        )
    }
}

/// Force la fin d'un glisser qui ne se termine pas, **sans dépendre d'une entrée utilisateur** :
/// annulation levée (le prochain `QueryContinueDrag` la lit), appel provoqué par des messages
/// souris postés au fil STA et à la fenêtre, relâchement, petit mouvement et Échap injectés, puis,
/// à défaut, `WM_QUIT` au fil STA.
fn force_end(shared: &Shared, hwnd: HWND, sta_tid: u32, x: i32, y: i32) {
    log(
        "WARN",
        &format!(
            "le glisser dure plus de {} s : fin forcée",
            DRAG_TIMEOUT.as_secs()
        ),
    );
    shared.cancel.store(true, Ordering::Release);
    let lp = (((y as u32) & 0xFFFF) << 16 | ((x as u32) & 0xFFFF)) as LPARAM;
    // SAFETY: simples envois de messages.
    unsafe {
        PostThreadMessageW(sta_tid, WM_MOUSEMOVE, 0, lp);
        PostMessageW(hwnd, WM_MOUSEMOVE, 0, lp);
    }
    button(false);
    move_pointer(x + 1, y);
    move_pointer(x, y);
    press_escape();
    let abandoned = shared.abandoned.clone();
    let stop = move || abandoned.load(Ordering::Acquire);
    if !wait_flag(
        &shared.finished,
        DRAG_FORCE_END_MARGIN.as_millis() as u64,
        &stop,
    ) {
        log(
            "WARN",
            "DoDragDrop ne rend pas la main : WM_QUIT posté au fil STA",
        );
        // SAFETY: simple envoi d'un message de fil.
        unsafe { PostThreadMessageW(sta_tid, WM_QUIT, 0, 0) };
    }
}

/// Scénario du fil d'entrées : pointeur sur la fenêtre, appui du bouton (reçu par la fenêtre,
/// qui lance `DoDragDrop`), puis le script de déplacement et le relâchement au point exact.
fn input_script(shared: &Shared, hwnd: HWND, sta_tid: u32, x: i32, y: i32, dx: i32) {
    let abandoned = shared.abandoned.clone();
    let stop = move || abandoned.load(Ordering::Acquire);

    set_step(DropStep::Pointer);
    move_pointer(x, y);
    // La fenêtre doit être sous le pointeur avant l'appui.
    let mut on_window = false;
    let end = Instant::now() + Duration::from_millis(1000);
    while Instant::now() < end {
        // SAFETY: lecture seule.
        if unsafe { WindowFromPoint(POINT { x, y }) } == hwnd {
            on_window = true;
            break;
        }
        if stop() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if !on_window {
        log(
            "WARN",
            &format!(
                "la fenêtre de départ n'est pas sous le pointeur ({}) : appui tenté quand même",
                describe_window_at(x, y)
            ),
        );
    }
    if !sleep_or_stop(30, &stop) {
        return;
    }

    set_step(DropStep::Button);
    button(true);
    if !wait_flag(&shared.started, 2000, &stop) {
        button(false);
        shared.finish(Err(format!(
            "le bouton n'est pas arrivé à la fenêtre de départ en 2 s (sous le pointeur : {})",
            describe_window_at(x, y)
        )));
        return;
    }
    let t0 = Instant::now();
    set_step(DropStep::Moving);
    for (delay, step) in drag_script(x, y, dx) {
        if !sleep_or_stop(delay, &stop) {
            return;
        }
        match step {
            DragStep::Hide => {
                hide_window_async(hwnd);
                let end = Instant::now() + Duration::from_millis(400);
                // SAFETY: lecture seule.
                while unsafe { IsWindowVisible(hwnd) } != 0 && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(5));
                }
                // SAFETY: lecture seule.
                if unsafe { IsWindowVisible(hwnd) } != 0 {
                    log(
                        "WARN",
                        "la fenêtre de départ est encore visible après 400 ms",
                    );
                }
            }
            DragStep::MoveTo(px, py) => move_pointer(px, py),
            DragStep::ButtonUp => {
                set_step(DropStep::Releasing);
                button(false);
            }
        }
    }
    // Filet : si le glisser ne se termine pas (et que la cible n'a pas déjà le dépôt en main),
    // la fin est forcée au bout de `DRAG_TIMEOUT`.
    loop {
        if shared.finished.load(Ordering::Acquire)
            || shared.dropping.load(Ordering::Acquire)
            || stop()
        {
            return;
        }
        if t0.elapsed() > DRAG_TIMEOUT {
            force_end(shared, hwnd, sta_tid, x, y);
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

// ---------------------------------------------------------------------------------------------
// Le glisser-déposer lui-même.

/// Crée la fenêtre de départ, laisse le fil d'entrées appuyer dessus (ce qui lance `DoDragDrop`
/// dans la fenêtre) et pompe les messages jusqu'à la fin. Le bouton est toujours relâché à la
/// sortie.
fn drag_and_drop(
    job: &DropJob,
    abandoned: &Arc<AtomicBool>,
) -> Result<(DragOutcome, Option<AsyncHandle>), String> {
    let idlist = if ENABLE_SHELL_IDLIST {
        let l = build_shell_idlist(&job.paths);
        if l.is_none() {
            log(
                "WARN",
                "Shell IDList Array : non disponible, CF_HDROP seul est proposé",
            );
        }
        l
    } else {
        log(
            "INFO",
            "Shell IDList Array : désactivé (ENABLE_SHELL_IDLIST)",
        );
        None
    };
    set_step(DropStep::Window);
    let (vx, vy, vw, vh) = virtual_screen();
    let (px, py) = clamp_to_screen(job.x, job.y, vx, vy, vw, vh);
    let dx = outside_dx(px, vx, vw);
    let hwnd = create_drop_window(px, py)?;
    CURRENT_HWND.store(hwnd as usize, Ordering::SeqCst);
    log(
        "INFO",
        &format!(
            "fenêtre de départ {DROP_WINDOW_SIZE}×{DROP_WINDOW_SIZE} centrée en ({px}, {py}) \
             (demandé : ({}, {}))",
            job.x, job.y
        ),
    );
    let shared = Arc::new(Shared {
        started: AtomicBool::new(false),
        finished: AtomicBool::new(false),
        dropping: AtomicBool::new(false),
        cancel: AtomicBool::new(false),
        abandoned: abandoned.clone(),
        outcome: Mutex::new(None),
    });
    let ctx = Rc::new(DragCtx {
        paths: job.paths.clone(),
        idlist,
        shared: shared.clone(),
        began: Cell::new(false),
        handle: RefCell::new(None),
    });
    CTX.with(|c| *c.borrow_mut() = Some(ctx.clone()));

    // SAFETY: appel sans argument.
    let sta_tid = unsafe { GetCurrentThreadId() };
    let hwnd_addr = hwnd as usize;
    let helper = {
        let shared = shared.clone();
        std::thread::Builder::new()
            .name("fv-dragdrop-input".into())
            .spawn(move || input_script(&shared, hwnd_addr as HWND, sta_tid, px, py, dx))
    };
    let helper = match helper {
        Ok(h) => Some(h),
        Err(e) => {
            shared.finish(Err(format!("fil d'entrées impossible : {e}")));
            None
        }
    };

    // Boucle de messages du fil STA : le `WM_LBUTTONDOWN` de la fenêtre lance `DoDragDrop`, qui
    // ne revient qu'à la fin du glisser. Délai de sécurité si rien ne se passe.
    let hard = Instant::now() + DRAG_TIMEOUT + DRAG_FORCE_END_MARGIN + Duration::from_secs(3);
    while !shared.finished.load(Ordering::Acquire) {
        if Instant::now() > hard {
            shared.finish(Err("le glisser ne s'est pas terminé dans le délai".into()));
            break;
        }
        // SAFETY: attente de messages sans handle ; réveil toutes les 20 ms au plus.
        unsafe { MsgWaitForMultipleObjects(0, null(), 0, 20, QS_ALLINPUT) };
        pump_messages();
    }
    shared.cancel.store(true, Ordering::Release);
    if let Some(h) = helper {
        let _ = h.join();
    }
    button(false);
    CURRENT_HWND.store(0, Ordering::SeqCst);
    CTX.with(|c| *c.borrow_mut() = None);
    // SAFETY: fenêtre créée par ce fil.
    unsafe { DestroyWindow(hwnd) };
    // Un WM_QUIT (posté par le filet) ne doit pas rester dans la file du fil.
    // SAFETY: boucle de messages classique sur le fil appelant.
    unsafe {
        let mut msg: MSG = zeroed();
        while PeekMessageW(&mut msg, null_mut(), WM_QUIT, WM_QUIT, PM_REMOVE) != 0 {}
    }
    let outcome = shared
        .outcome
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_else(|| Err("aucun résultat du glisser".into()));
    let handle = ctx.handle.borrow_mut().take();
    outcome.map(|o| (o, handle))
}

// ---------------------------------------------------------------------------------------------
// Repli : copie sur le Bureau.

fn desktop_dir() -> Option<String> {
    let mut out: *mut u16 = null_mut();
    // SAFETY: `out` reçoit une chaîne allouée par COM, libérée par CoTaskMemFree ci-dessous.
    unsafe {
        let hr = SHGetKnownFolderPath(&FOLDERID_Desktop, 0, null_mut(), &mut out);
        if hr < 0 || out.is_null() {
            if !out.is_null() {
                CoTaskMemFree(out as *const c_void);
            }
            return None;
        }
        let mut len = 0;
        while *out.add(len) != 0 {
            len += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(out, len));
        CoTaskMemFree(out as *const c_void);
        Some(s)
    }
}

/// Copie les éléments sur le Bureau de l'utilisateur (`SHFileOperationW`, collisions renommées).
fn fallback_to_desktop(paths: &[String], reason: &str, track_step: bool) -> Done {
    if track_step {
        set_step(DropStep::Fallback);
    }
    log("INFO", &format!("repli sur le Bureau : {reason}"));
    let Some(desktop) = desktop_dir() else {
        return (
            false,
            0,
            format!("{reason} ; Bureau introuvable pour le repli"),
        );
    };
    let from = utf16_multi_sz(paths);
    let to = utf16_multi_sz(std::slice::from_ref(&desktop));
    // SAFETY: structure remplie avec des listes terminées par un double NUL, valides pendant
    // l'appel (synchrone).
    let rc = unsafe {
        let mut op: SHFILEOPSTRUCTW = zeroed();
        op.wFunc = FO_COPY;
        op.pFrom = from.as_ptr();
        op.pTo = to.as_ptr();
        op.fFlags = (FOF_NOCONFIRMMKDIR | FOF_RENAMEONCOLLISION | FOF_NOERRORUI) as _;
        let rc = SHFileOperationW(&mut op);
        if rc == 0 && op.fAnyOperationsAborted != 0 {
            -1
        } else {
            rc
        }
    };
    if rc == 0 {
        (
            true,
            0,
            format!("{reason} : éléments copiés sur le Bureau ({desktop})"),
        )
    } else {
        (
            false,
            0,
            format!("{reason} ; la copie sur le Bureau a échoué (code {rc})"),
        )
    }
}
