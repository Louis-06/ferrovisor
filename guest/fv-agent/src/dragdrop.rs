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

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::{size_of, zeroed, ManuallyDrop};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use fv_agent_proto::GuestMessage;
use windows::core::{implement, Error, Result as WinResult, BOOL, HRESULT};
use windows::Win32::Foundation::{
    DATA_S_SAMEFORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
    DV_E_DVASPECT, DV_E_FORMATETC, DV_E_TYMED, E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY, HGLOBAL,
    OLE_E_ADVISENOTSUPPORTED, S_OK,
};
use windows::Win32::System::Com::{
    IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, DATADIR_GET,
    DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, OleInitialize, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::SHCreateStdEnumFmtEtc;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW;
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
    HWND_TOPMOST, LWA_ALPHA, MSG, PM_REMOVE, QS_ALLINPUT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_ASYNCWINDOWPOS, SWP_HIDEWINDOW, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_SHOWNOACTIVATE, WM_LBUTTONDOWN,
    WM_MOUSEMOVE, WM_QUIT, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::logic::{
    absolute_mouse_coords, build_dropfiles, clamp_to_screen, classify_drag, drag_script,
    drop_window_origin, outside_dx, utf16_multi_sz, validate_drop_paths, watchdog_expired,
    DragOutcome, DragStep, DropStep, DRAG_FORCE_END_MARGIN, DRAG_TIMEOUT, DROP_WINDOW_SIZE,
};
use crate::win::{log, send, wide};

/// Un dépôt demandé par l'hôte.
struct DropJob {
    id: String,
    x: i32,
    y: i32,
    paths: Vec<String>,
}

/// Résultat d'un dépôt : `(ok, effet, message)` du `DropResult`.
type Done = (bool, u32, String);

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
    done: Receiver<Done>,
    /// Identifiant du fil STA (0 tant qu'il n'a pas démarré).
    tid: Arc<AtomicU32>,
    /// Levé quand le fil est abandonné : il ne répond plus et s'arrête s'il se débloque.
    abandoned: Arc<AtomicBool>,
}

fn spawn_worker() -> Option<Worker> {
    let (jobs, job_rx) = channel::<DropJob>();
    let (done_tx, done) = channel::<Done>();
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
        loop {
            match w.done.recv_timeout(Duration::from_millis(250)) {
                Ok((ok, effect, message)) => {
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
    done: Sender<Done>,
    tid: Arc<AtomicU32>,
    abandoned: Arc<AtomicBool>,
) {
    // SAFETY: initialisation OLE de ce fil (STA) ; jamais défaite : le fil vit autant que le
    // processus (ou est abandonné).
    if let Err(e) = unsafe { OleInitialize(None) } {
        log("ERROR", &format!("OleInitialize a échoué : {e}"));
    }
    // SAFETY: appel sans argument.
    tid.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
    loop {
        if abandoned.load(Ordering::SeqCst) {
            return;
        }
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(job) => {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    perform(&job, &abandoned)
                }))
                .unwrap_or_else(|_| {
                    (
                        false,
                        0,
                        "panique pendant le dépôt (voir le journal)".into(),
                    )
                });
                set_step(DropStep::Done);
                if abandoned.load(Ordering::SeqCst) {
                    return;
                }
                let _ = done.send(result);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        pump_messages();
    }
}

/// Distribue les messages en attente du fil (ceux de COM notamment).
fn pump_messages() {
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
fn perform(job: &DropJob, abandoned: &Arc<AtomicBool>) -> Done {
    set_step(DropStep::Validate);
    let Some(unc) = crate::share::transfer_unc() else {
        return (
            false,
            0,
            "partage de transfert non connecté (MountTransfer non reçu)".into(),
        );
    };
    if let Err(e) = validate_drop_paths(&unc, &job.id, &job.paths) {
        return (false, 0, e);
    }
    set_step(DropStep::Transfer);
    if let Err(e) = crate::share::ensure_transfer(&job.paths[0]) {
        return (false, 0, format!("transfert indisponible : {e}"));
    }
    let outcome = match drag_and_drop(job, abandoned) {
        Ok(o) => o,
        Err(e) => {
            log("WARN", &format!("glisser-déposer impossible : {e}"));
            return fallback_to_desktop(job, &format!("glisser-déposer impossible ({e})"));
        }
    };
    match outcome {
        DragOutcome::Accepted(effect) => (true, effect, "déposé".into()),
        DragOutcome::Refused => fallback_to_desktop(job, "la cible a refusé le dépôt"),
        DragOutcome::Cancelled => fallback_to_desktop(job, "glisser annulé"),
        DragOutcome::Failed(hr) => {
            fallback_to_desktop(job, &format!("DoDragDrop a échoué (0x{:08X})", hr as u32))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Entrées simulées.

fn mouse_input(flags: u32, dx: i32, dy: i32) -> INPUT {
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

fn send_inputs(inputs: &[INPUT]) -> bool {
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
fn virtual_screen() -> (i32, i32, i32, i32) {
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
fn move_pointer(x: i32, y: i32) {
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

fn button(down: bool) {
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

fn preferred_drop_effect_format() -> u16 {
    let name = wide("Preferred DropEffect");
    // SAFETY: chaîne terminée par NUL.
    unsafe { RegisterClipboardFormatW(name.as_ptr()) as u16 }
}

/// Alloue un `HGLOBAL` déplaçable contenant `bytes`.
fn hglobal_from(bytes: &[u8]) -> WinResult<HGLOBAL> {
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

/// Données du glisser : `CF_HDROP` (liste UNC) et `Preferred DropEffect` (copie).
#[implement(IDataObject)]
struct DropData {
    hdrop: Vec<u8>,
    effect_format: u16,
}

impl DropData {
    fn formats(&self) -> [FORMATETC; 2] {
        let f = |cf: u16| FORMATETC {
            cfFormat: cf,
            ptd: null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        [f(CF_HDROP.0), f(self.effect_format)]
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
        let data = if fe.cfFormat == CF_HDROP.0 {
            self.hdrop.clone()
        } else if fe.cfFormat == self.effect_format {
            u32::to_le_bytes(DROPEFFECT_COPY.0).to_vec()
        } else {
            return Err(Error::from(DV_E_FORMATETC));
        };
        if fe.tymed & (TYMED_HGLOBAL.0 as u32) == 0 {
            return Err(Error::from(DV_E_TYMED));
        }
        Ok(data)
    }
}

#[allow(non_snake_case)]
impl IDataObject_Impl for DropData_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> WinResult<STGMEDIUM> {
        let bytes = self.bytes_for(pformatetcin)?;
        let hglobal = hglobal_from(&bytes)?;
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: hglobal },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> WinResult<()> {
        Err(Error::from(E_NOTIMPL))
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        match self.bytes_for(pformatetc) {
            Ok(_) => S_OK,
            Err(e) => e.code(),
        }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        if !out.is_null() {
            // SAFETY: pointeur de sortie fourni par l'appelant COM.
            unsafe { (*out).ptd = null_mut() };
        }
        DATA_S_SAMEFORMATETC
    }

    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> WinResult<()> {
        // L'Explorateur y dépose « Performed DropEffect » : refusé sans conséquence.
        Err(Error::from(E_NOTIMPL))
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> WinResult<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(Error::from(E_NOTIMPL));
        }
        let formats = self.formats();
        // SAFETY: `formats` vit pendant l'appel ; l'énumérateur en fait sa propre copie.
        unsafe { SHCreateStdEnumFmtEtc(&formats) }
    }

    fn DAdvise(
        &self,
        _: *const FORMATETC,
        _: u32,
        _: windows::core::Ref<IAdviseSink>,
    ) -> WinResult<u32> {
        Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
    }

    fn DUnadvise(&self, _: u32) -> WinResult<()> {
        Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
    }

    fn EnumDAdvise(&self) -> WinResult<IEnumSTATDATA> {
        Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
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
}

#[allow(non_snake_case)]
impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool()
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
        }
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

// ---------------------------------------------------------------------------------------------
// Fenêtre de départ.

/// Contexte du glisser, propre au fil STA (accédé par la procédure de fenêtre).
struct DragCtx {
    paths: Vec<String>,
    shared: Arc<Shared>,
    began: Cell<bool>,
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
    let data: IDataObject = DropData {
        hdrop: build_dropfiles(&ctx.paths),
        effect_format: preferred_drop_effect_format(),
    }
    .into();
    let source: IDropSource = DropSource {
        started: Instant::now(),
        shared: ctx.shared.clone(),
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
fn drag_and_drop(job: &DropJob, abandoned: &Arc<AtomicBool>) -> Result<DragOutcome, String> {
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
    CTX.with(|c| {
        *c.borrow_mut() = Some(Rc::new(DragCtx {
            paths: job.paths.clone(),
            shared: shared.clone(),
            began: Cell::new(false),
        }));
    });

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
    outcome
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
fn fallback_to_desktop(job: &DropJob, reason: &str) -> Done {
    set_step(DropStep::Fallback);
    log("INFO", &format!("repli sur le Bureau : {reason}"));
    let Some(desktop) = desktop_dir() else {
        return (
            false,
            0,
            format!("{reason} ; Bureau introuvable pour le repli"),
        );
    };
    let from = utf16_multi_sz(&job.paths);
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
