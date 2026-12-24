//! Glisser Windows → Mac (phase 4b), côté assistant : une cible de glisser-déposer OLE.
//!
//! L'hôte détecte que l'utilisateur sort de la vue en tenant le bouton gauche et envoie
//! `DragProbe { seq, x, y }`. On pose alors en `(x, y)` une petite fenêtre transparente, au
//! premier plan, enregistrée comme `IDropTarget` (`RegisterDragDrop`), puis on remue le pointeur de
//! 1 px pour que la boucle de glisser OLE de la source (Explorateur…) la rencontre :
//!
//! - `DragEnter` reçoit l'`IDataObject` : on lit `CF_HDROP`, on mémorise les chemins (`export`),
//!   on répond `DROPEFFECT_COPY` et on envoie `DragFiles { seq, items }` ;
//! - sans glisser de fichiers dans `DRAG_PROBE_WAIT`, `DragFiles` vide et la fenêtre disparaît ;
//! - quand la session Mac se termine, l'hôte envoie `DragFinish { seq, dropped }` **avant** de
//!   relâcher le bouton : `Drop` renvoie alors COPY (déposé) ou NONE (annulé). Jamais MOVE : la
//!   source Windows ne déplace ni ne supprime rien. Les fichiers sont copiés plus tard, à la
//!   demande du Finder (`ExportFiles { drag: seq }`), depuis les chemins mémorisés.
//!
//! Un seul glisser à la fois ; tout est borné dans le temps (voir `logic::target_tick`) et le
//! bouton éventuellement resté enfoncé est relâché.

use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use fv_agent_proto::GuestMessage;
use windows::core::{implement, Ref, Result as WinResult};
use windows::Win32::Foundation::{HWND as WinHwnd, POINTL};
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, ReleaseStgMedium,
    RevokeDragDrop, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SetLayeredWindowAttributes,
    SetWindowPos, ShowWindow, HWND_TOPMOST, LWA_ALPHA, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SW_SHOWNOACTIVATE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};

use crate::dragdrop::{
    button, bytes_of_hglobal, create_message_queue, move_pointer, pump_messages, virtual_screen,
    wait_for_message, wake, IDLE_WAIT_MS,
};
use crate::logic::{
    parse_dropfiles, target_effect, target_tick, target_window_origin, TargetPhase, TargetTick,
    DRAG_TARGET_SIZE, DRAG_VERDICT_WAIT,
};
use crate::win::{log, send, wide};

/// Délai maximal du calcul des tailles dans `DragEnter` (appel COM de la source : court).
const ENTER_SIZE_TIMEOUT: Duration = Duration::from_millis(300);
const WINDOW_CLASS: &str = "FerrovisorDragTarget";

// État partagé entre le fil de la cible (COM, fenêtre) et le fil qui lit les messages de l'hôte.
static SEQ: AtomicU64 = AtomicU64::new(0);
static PHASE: AtomicU8 = AtomicU8::new(TargetPhase::Done as u8);
static VERDICT: Mutex<Option<bool>> = Mutex::new(None);
static FINISH_AT: Mutex<Option<Instant>> = Mutex::new(None);
/// `Drop` livré par Windows (le glisser est fini côté invité).
static DROPPED: AtomicBool = AtomicBool::new(false);

fn phase() -> TargetPhase {
    match PHASE.load(Ordering::SeqCst) {
        0 => TargetPhase::Probing,
        1 => TargetPhase::Active,
        2 => TargetPhase::Finishing,
        _ => TargetPhase::Done,
    }
}

fn set_phase(p: TargetPhase) {
    PHASE.store(
        match p {
            TargetPhase::Probing => 0,
            TargetPhase::Active => 1,
            TargetPhase::Finishing => 2,
            TargetPhase::Done => 3,
        },
        Ordering::SeqCst,
    );
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

enum Cmd {
    Probe { seq: u64, x: i32, y: i32 },
}

static QUEUE: OnceLock<Mutex<Sender<Cmd>>> = OnceLock::new();
/// Fil de la cible, une fois sa file de messages créée.
static THREAD: AtomicU32 = AtomicU32::new(0);

/// `DragProbe` de l'hôte : pose la cible en `(x, y)`. Ne bloque jamais.
pub fn probe(seq: u64, x: i32, y: i32) {
    log(
        "INFO",
        &format!("glisser Windows → Mac {seq} : sonde en ({x}, {y})"),
    );
    let tx = QUEUE.get_or_init(|| {
        let (tx, rx) = channel::<Cmd>();
        let spawned = std::thread::Builder::new()
            .name("fv-dragtarget".into())
            .spawn(move || worker(rx));
        if let Err(e) = spawned {
            log(
                "ERROR",
                &format!("fil de la cible de glisser impossible : {e}"),
            );
        }
        Mutex::new(tx)
    });
    // Nouvelle sonde : l'état précédent est caduc.
    SEQ.store(seq, Ordering::SeqCst);
    *lock(&VERDICT) = None;
    *lock(&FINISH_AT) = None;
    DROPPED.store(false, Ordering::SeqCst);
    set_phase(TargetPhase::Probing);
    if lock(tx).send(Cmd::Probe { seq, x, y }).is_err() {
        send_empty(seq);
        set_phase(TargetPhase::Done);
    }
    // Après l'envoi : voir `wake`.
    wake(THREAD.load(Ordering::SeqCst));
}

/// `DragFinish` de l'hôte : verdict (déposé ou non). Pris en compte par `Drop` ; sans glisser
/// reconnu pour ce `seq`, la sonde est simplement abandonnée.
pub fn finish(seq: u64, dropped: bool) {
    if SEQ.load(Ordering::SeqCst) != seq {
        log(
            "INFO",
            &format!("glisser {seq} : fin ignorée (séquence périmée)"),
        );
        return;
    }
    log(
        "INFO",
        &format!("glisser {seq} : fin de la session Mac (déposé : {dropped})"),
    );
    *lock(&VERDICT) = Some(dropped);
    *lock(&FINISH_AT) = Some(Instant::now());
    match phase() {
        TargetPhase::Active => set_phase(TargetPhase::Finishing),
        TargetPhase::Probing => set_phase(TargetPhase::Done),
        _ => {}
    }
}

fn send_empty(seq: u64) {
    send(GuestMessage::DragFiles {
        seq,
        items: Vec::new(),
        total_size: 0,
    });
}

// ---------------------------------------------------------------------------------------------
// COM : IDropTarget.

/// Lit `CF_HDROP` de l'objet de données de la source.
fn read_hdrop(obj: &IDataObject) -> Result<Vec<String>, String> {
    let fe = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    // SAFETY: FORMATETC valide ; le STGMEDIUM rendu est libéré par ReleaseStgMedium.
    unsafe {
        let mut medium = obj
            .GetData(&fe)
            .map_err(|e| format!("pas de CF_HDROP ({e})"))?;
        let bytes = bytes_of_hglobal(medium.u.hGlobal);
        ReleaseStgMedium(&mut medium);
        parse_dropfiles(&bytes.map_err(|e| format!("CF_HDROP illisible ({e})"))?)
    }
}

#[implement(IDropTarget)]
struct DropTarget {
    seq: u64,
    /// Un `DragEnter` avec des fichiers a déjà été traité.
    entered: RefCell<bool>,
}

fn allowed_copy(effect: *mut DROPEFFECT, wanted: bool) {
    // SAFETY: `effect` est fourni par OLE, valide pour l'écriture pendant l'appel.
    unsafe {
        let allowed = (*effect).0;
        *effect = if wanted && allowed & DROPEFFECT_COPY.0 != 0 {
            DROPEFFECT_COPY
        } else {
            DROPEFFECT_NONE
        };
    }
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> WinResult<()> {
        if self.seq != SEQ.load(Ordering::SeqCst) || phase() == TargetPhase::Done {
            allowed_copy(pdweffect, false);
            return Ok(());
        }
        if *self.entered.borrow() {
            allowed_copy(pdweffect, true);
            return Ok(());
        }
        let found = match pdataobj.as_ref() {
            Some(obj) => read_hdrop(obj),
            None => Err("objet de données absent".into()),
        };
        match found {
            Ok(paths) if !paths.is_empty() => {
                log(
                    "INFO",
                    &format!(
                        "glisser {} : DragEnter avec {} élément(s)",
                        self.seq,
                        paths.len()
                    ),
                );
                let (items, total_size) = crate::export::describe(&paths, ENTER_SIZE_TIMEOUT);
                crate::export::remember_drag(self.seq, paths);
                *self.entered.borrow_mut() = true;
                if phase() == TargetPhase::Probing {
                    set_phase(TargetPhase::Active);
                }
                send(GuestMessage::DragFiles {
                    seq: self.seq,
                    items,
                    total_size,
                });
                allowed_copy(pdweffect, true);
            }
            other => {
                let why = other.err().unwrap_or_else(|| "liste vide".into());
                log(
                    "INFO",
                    &format!("glisser {} : pas de fichiers ({why})", self.seq),
                );
                send_empty(self.seq);
                set_phase(TargetPhase::Done);
                allowed_copy(pdweffect, false);
            }
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> WinResult<()> {
        let live = *self.entered.borrow() && phase() != TargetPhase::Done;
        allowed_copy(pdweffect, live);
        Ok(())
    }

    fn DragLeave(&self) -> WinResult<()> {
        log("INFO", &format!("glisser {} : DragLeave", self.seq));
        // La fenêtre est restée sous le pointeur ; l'hôte garde la main (DragFinish).
        *self.entered.borrow_mut() = false;
        Ok(())
    }

    fn Drop(
        &self,
        _pdataobj: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> WinResult<()> {
        // L'hôte envoie DragFinish avant de relâcher le bouton : le verdict est là, ou arrive
        // dans un instant.
        let start = Instant::now();
        let verdict = loop {
            if let Some(v) = *lock(&VERDICT) {
                break Some(v);
            }
            if start.elapsed() >= DRAG_VERDICT_WAIT {
                break None;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let effect = target_effect(verdict);
        log(
            "INFO",
            &format!(
                "glisser {} : Drop (verdict {verdict:?}, effet {effect})",
                self.seq
            ),
        );
        DROPPED.store(true, Ordering::SeqCst);
        allowed_copy(pdweffect, effect != 0);
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Fenêtre et fil.

fn register_window_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: classe minimale, enregistrée pour la vie du processus.
        unsafe {
            let class: &'static [u16] = Box::leak(wide(WINDOW_CLASS).into_boxed_slice());
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(DefWindowProcW);
            wc.hInstance = GetModuleHandleW(null());
            wc.lpszClassName = class.as_ptr();
            if RegisterClassW(&wc) == 0 {
                log("WARN", "RegisterClassW (cible de glisser) a échoué");
            }
        }
    });
}

fn create_window(left: i32, top: i32) -> Result<HWND, String> {
    register_window_class();
    let class = wide(WINDOW_CLASS);
    // SAFETY: classe enregistrée ci-dessus ; fenêtre créée et détruite par ce fil.
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            left,
            top,
            DRAG_TARGET_SIZE,
            DRAG_TARGET_SIZE,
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
        // Quasi transparente mais bien trouvée par WindowFromPoint (comme la fenêtre de départ
        // du glisser Mac → Windows).
        SetLayeredWindowAttributes(hwnd, 0, 2, LWA_ALPHA);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            left,
            top,
            DRAG_TARGET_SIZE,
            DRAG_TARGET_SIZE,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        Ok(hwnd)
    }
}

/// Session en cours (propre au fil de la cible).
struct Session {
    seq: u64,
    hwnd: HWND,
    /// Garde la cible COM vivante tant que la fenêtre est enregistrée.
    _target: IDropTarget,
    started: Instant,
    /// Point (dans l'écran) où remuer le pointeur, et déplacement à utiliser.
    at: (i32, i32),
    dx: i32,
    wiggles: u32,
    last_wiggle: Instant,
    drop_seen: Option<Instant>,
}

impl Session {
    /// Remue le pointeur d'un pixel puis le remet : un `WM_MOUSEMOVE` réel fait rechercher la
    /// cible sous le pointeur par la boucle de glisser OLE de la source.
    fn wiggle(&mut self) {
        let (x, y) = self.at;
        move_pointer(x + self.dx, y);
        std::thread::sleep(Duration::from_millis(25));
        move_pointer(x, y);
        self.wiggles += 1;
        self.last_wiggle = Instant::now();
    }
}

fn start(seq: u64, x: i32, y: i32) -> Option<Session> {
    let (vx, vy, vw, vh) = virtual_screen();
    let (left, top) = target_window_origin(x, y, vx, vy, vw, vh);
    let at = (left + DRAG_TARGET_SIZE / 2, top + DRAG_TARGET_SIZE / 2);
    let hwnd = match create_window(left, top) {
        Ok(h) => h,
        Err(e) => {
            log("WARN", &format!("glisser {seq} : {e}"));
            send_empty(seq);
            set_phase(TargetPhase::Done);
            return None;
        }
    };
    let target: IDropTarget = DropTarget {
        seq,
        entered: RefCell::new(false),
    }
    .into();
    // SAFETY: fenêtre créée par ce fil ; la cible COM reste vivante dans `Session`.
    let registered = unsafe { RegisterDragDrop(WinHwnd(hwnd), &target) };
    if let Err(e) = registered {
        log(
            "WARN",
            &format!("glisser {seq} : RegisterDragDrop a échoué : {e}"),
        );
        // SAFETY: fenêtre créée ici.
        unsafe { DestroyWindow(hwnd) };
        send_empty(seq);
        set_phase(TargetPhase::Done);
        return None;
    }
    log(
        "INFO",
        &format!("glisser {seq} : cible posée en ({}, {})", at.0, at.1),
    );
    let dx = if at.0 + 1 < vx + vw { 1 } else { -1 };
    let mut s = Session {
        seq,
        hwnd,
        _target: target,
        started: Instant::now(),
        at,
        dx,
        wiggles: 0,
        last_wiggle: Instant::now(),
        drop_seen: None,
    };
    s.wiggle();
    Some(s)
}

fn teardown(s: Session, why: &str) {
    log(
        "INFO",
        &format!("glisser {} : fin de la cible ({why})", s.seq),
    );
    // SAFETY: fenêtre créée et enregistrée par ce fil.
    unsafe {
        let _ = RevokeDragDrop(WinHwnd(s.hwnd));
        DestroyWindow(s.hwnd);
    }
    set_phase(TargetPhase::Done);
}

fn left_button_down() -> bool {
    // SAFETY: simple lecture de l'état du bouton.
    unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON)) as u16 & 0x8000 != 0 }
}

fn worker(rx: Receiver<Cmd>) {
    // SAFETY: initialisation OLE de ce fil (STA), pour la vie du processus.
    if let Err(e) = unsafe { OleInitialize(None) } {
        log(
            "ERROR",
            &format!("OleInitialize (cible de glisser) a échoué : {e}"),
        );
    }
    create_message_queue();
    // SAFETY: appel sans argument.
    THREAD.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
    let mut session: Option<Session> = None;
    loop {
        // Cible en place : suivi rapproché. Sinon le fil dort jusqu'à une sonde.
        let cmd = if session.is_some() {
            rx.recv_timeout(Duration::from_millis(15))
        } else {
            match rx.try_recv() {
                Ok(cmd) => Ok(cmd),
                Err(TryRecvError::Disconnected) => Err(RecvTimeoutError::Disconnected),
                Err(TryRecvError::Empty) => {
                    wait_for_message(IDLE_WAIT_MS);
                    Err(RecvTimeoutError::Timeout)
                }
            }
        };
        match cmd {
            Ok(Cmd::Probe { seq, x, y }) => {
                if let Some(old) = session.take() {
                    teardown(old, "remplacée par une nouvelle sonde");
                }
                // Une sonde plus récente peut déjà avoir remplacé celle-ci.
                if SEQ.load(Ordering::SeqCst) == seq && phase() == TargetPhase::Probing {
                    session = start(seq, x, y);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        pump_messages();
        let Some(s) = session.as_mut() else { continue };
        if s.seq != SEQ.load(Ordering::SeqCst) {
            teardown(session.take().expect("session"), "sonde périmée");
            continue;
        }
        if DROPPED.load(Ordering::SeqCst) {
            let t = *s.drop_seen.get_or_insert_with(Instant::now);
            if t.elapsed() >= Duration::from_millis(300) {
                teardown(session.take().expect("session"), "Drop livré");
            }
            continue;
        }
        let since_finish = lock(&FINISH_AT).map(|t| t.elapsed());
        match phase() {
            TargetPhase::Done => {
                teardown(session.take().expect("session"), "terminé");
                continue;
            }
            // Pas encore de glisser vu : réessayer de remuer le pointeur (3 fois au plus).
            TargetPhase::Probing
                if s.wiggles < 3 && s.last_wiggle.elapsed() >= Duration::from_millis(300) =>
            {
                s.wiggle();
            }
            _ => {}
        }
        match target_tick(phase(), s.started.elapsed(), since_finish) {
            TargetTick::Wait => {}
            TargetTick::GiveUpEmpty => {
                let seq = s.seq;
                log(
                    "INFO",
                    &format!("glisser {seq} : aucun glisser de fichiers sous le pointeur"),
                );
                send_empty(seq);
                teardown(session.take().expect("session"), "aucun glisser");
            }
            TargetTick::ForceEnd => {
                if left_button_down() {
                    log(
                        "WARN",
                        "glisser : bouton resté enfoncé, relâché par l'agent",
                    );
                    button(false);
                }
                teardown(session.take().expect("session"), "délai dépassé");
            }
        }
    }
}
