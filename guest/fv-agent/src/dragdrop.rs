//! Glisser-déposer Mac → Windows (phase 4a), dans l'assistant de la session de l'utilisateur.
//!
//! L'hôte clone les éléments déposés dans le partage de transfert (`\\10.0.2.4\FerrovisorTransfer\
//! <id>\…`) puis envoie `DropFiles { id, x, y, paths }`. On rejoue alors un vrai glisser-déposer
//! Windows : un `IDataObject` (`CF_HDROP` + `Preferred DropEffect` = copie) et un `IDropSource`
//! passés à `DoDragDrop`, pendant que le bouton gauche est enfoncé par `SendInput` au point voulu
//! puis relâché par un fil auxiliaire. La cible sous le curseur (Bureau, Explorateur, pièce jointe
//! d'une application…) reçoit un dépôt tout à fait ordinaire. Si elle refuse (fenêtre élevée :
//! UIPI), les éléments sont copiés sur le Bureau de l'utilisateur.
//!
//! Tout se passe sur un fil dédié (STA, `OleInitialize`) : le fil de lecture du canal ne fait que
//! mettre le travail en file. Ce fil continue de pomper les messages entre deux dépôts, car une
//! cible peut encore appeler notre `IDataObject` (via COM) après le retour de `DoDragDrop`.

use std::ffi::c_void;
use std::mem::{size_of, zeroed, ManuallyDrop};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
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
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, VK_ESCAPE,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, SHFileOperationW, SHGetKnownFolderPath, FOF_NOCONFIRMMKDIR,
    FOF_RENAMEONCOLLISION, FO_COPY, SHFILEOPSTRUCTW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetSystemMetrics, PeekMessageW, SetCursorPos, TranslateMessage, MSG,
    PM_REMOVE, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::logic::{
    absolute_mouse_coords, build_dropfiles, classify_drag, drag_script, utf16_multi_sz,
    validate_drop_paths, DragOutcome, DragStep, DRAG_TIMEOUT,
};
use crate::win::{log, send, wide};

/// Un dépôt demandé par l'hôte.
struct DropJob {
    id: String,
    x: i32,
    y: i32,
    paths: Vec<String>,
}

static QUEUE: OnceLock<Mutex<Sender<DropJob>>> = OnceLock::new();

/// Met le dépôt en file pour le fil STA dédié (créé au premier dépôt). Ne bloque jamais.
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
            .name("fv-dragdrop".into())
            .spawn(move || worker(rx));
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

/// Fil STA : un dépôt à la fois, messages pompés entre deux.
fn worker(rx: std::sync::mpsc::Receiver<DropJob>) {
    // SAFETY: initialisation OLE de ce fil (STA) ; jamais défaite : le fil vit autant que le
    // processus.
    if let Err(e) = unsafe { OleInitialize(None) } {
        log("ERROR", &format!("OleInitialize a échoué : {e}"));
    }
    loop {
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(job) => {
                let (ok, effect, message) = perform(&job);
                reply(&job.id, ok, effect, message);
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
/// Renvoie `(ok, effet, message)` du `DropResult`.
fn perform(job: &DropJob) -> (bool, u32, String) {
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
    if let Err(e) = crate::share::ensure_transfer(&job.paths[0]) {
        return (false, 0, format!("transfert indisponible : {e}"));
    }
    let outcome = match drag_and_drop(job) {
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

fn move_pointer(x: i32, y: i32) {
    // SAFETY: simples lectures de métriques système.
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let (nx, ny) = absolute_mouse_coords(x, y, vx, vy, vw, vh);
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

/// Attend `ms` millisecondes par tranches ; `false` si `stop` est levé entre-temps.
fn wait_or_stop(ms: u64, stop: &AtomicBool) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if stop.load(Ordering::Acquire) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    !stop.load(Ordering::Acquire)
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

/// Source du glisser : le glisser se termine au relâchement du bouton gauche (ou sur Échap,
/// annulation explicite ou délai dépassé).
#[implement(IDropSource)]
struct DropSource {
    started: Instant,
    cancel: Arc<AtomicBool>,
}

#[allow(non_snake_case)]
impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool()
            || self.cancel.load(Ordering::Acquire)
            || self.started.elapsed() > DRAG_TIMEOUT
        {
            DRAGDROP_S_CANCEL
        } else if grfkeystate.0 & MK_LBUTTON.0 == 0 {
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
// Le glisser-déposer lui-même.

/// Place le pointeur, appuie sur le bouton gauche, lance `DoDragDrop` et laisse un fil auxiliaire
/// bouger puis relâcher. Le bouton est toujours relâché à la sortie.
fn drag_and_drop(job: &DropJob) -> Result<DragOutcome, String> {
    let data: IDataObject = DropData {
        hdrop: build_dropfiles(&job.paths),
        effect_format: preferred_drop_effect_format(),
    }
    .into();
    let cancel = Arc::new(AtomicBool::new(false));
    let source: IDropSource = DropSource {
        started: Instant::now(),
        cancel: cancel.clone(),
    }
    .into();

    // Pointeur au point de dépôt, puis bouton enfoncé : DoDragDrop exige le bouton déjà appuyé.
    // SAFETY: simple appel système.
    unsafe { SetCursorPos(job.x, job.y) };
    move_pointer(job.x, job.y);
    std::thread::sleep(Duration::from_millis(40));
    button(true);
    std::thread::sleep(Duration::from_millis(20));

    let stop = Arc::new(AtomicBool::new(false));
    let released = Arc::new(AtomicBool::new(false));
    let helper = {
        let (stop, released) = (stop.clone(), released.clone());
        let (x, y) = (job.x, job.y);
        std::thread::Builder::new()
            .name("fv-dragdrop-input".into())
            .spawn(move || {
                for (delay, step) in drag_script(x, y) {
                    if !wait_or_stop(delay, &stop) {
                        return;
                    }
                    match step {
                        DragStep::MoveTo(px, py) => {
                            // SAFETY: simple appel système.
                            unsafe { SetCursorPos(px, py) };
                            move_pointer(px, py);
                        }
                        DragStep::ButtonUp => {
                            button(false);
                            released.store(true, Ordering::Release);
                        }
                    }
                }
                // Filet : si le glisser ne se termine pas, Échap l'annule.
                if wait_or_stop(DRAG_TIMEOUT.as_millis() as u64 - 1500, &stop) {
                    press_escape();
                }
            })
            .map_err(|e| e.to_string())
    };
    let helper = match helper {
        Ok(h) => h,
        Err(e) => {
            button(false);
            return Err(format!("fil d'entrées impossible : {e}"));
        }
    };

    let mut effect = DROPEFFECT(0);
    // SAFETY: objets COM valides ; `effect` est un pointeur de sortie valide.
    let hr = unsafe { DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect) };
    cancel.store(true, Ordering::Release);
    stop.store(true, Ordering::Release);
    let _ = helper.join();
    if !released.load(Ordering::Acquire) {
        button(false);
    }
    Ok(classify_drag(hr.0, effect.0))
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
fn fallback_to_desktop(job: &DropJob, reason: &str) -> (bool, u32, String) {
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
        op.fFlags = (FOF_NOCONFIRMMKDIR | FOF_RENAMEONCOLLISION) as _;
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
