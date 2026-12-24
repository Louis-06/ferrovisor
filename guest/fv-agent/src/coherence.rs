//! Mode Cohérence côté invité (phase 6a) : suivi des fenêtres de premier niveau, masquage de la
//! barre des tâches, zone de travail, commandes de fenêtre, et restauration garantie.
//!
//! Un fil dédié (`fv-coherence`) possède les crochets `SetWinEventHook` (qui exigent une boucle
//! de messages sur le fil qui les installe) et reçoit les ordres du tube par un canal. Il ne
//! fait rien tant que l'hôte n'a pas activé la Cohérence, sauf répondre à `ListWindows`.
//!
//! **Restauration** : l'état d'avant (barre des tâches, zone de travail, taille d'écran) est
//! écrit dans `%LOCALAPPDATA%\Ferrovisor\coherence.state` avant toute modification. Il est
//! restauré (a) à `Coherence { enabled: false }`, (b) si l'hôte ne renouvelle pas son bail
//! (battement) à temps, y compris la résolution d'avant s'il l'a donnée, (c) au démarrage de
//! l'assistant s'il reste un fichier d'état (assistant tué, Windows redémarré en Cohérence).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use fv_agent_proto::{base64_encode, GuestMessage, HostMessage, Rect, Size, WindowInfo};
use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows_sys::Win32::Graphics::Gdi::{
    DeleteObject, GetBitmapBits, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
};
use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    keybd_event, KEYEVENTF_KEYUP, VK_LWIN, VK_MENU,
};
use windows_sys::Win32::UI::Shell::{
    SHAppBarMessage, SHGetFileInfoW, ShellExecuteW, ABM_GETSTATE, ABM_GETTASKBARPOS, ABM_SETSTATE,
    APPBARDATA, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, CreateCursor, DestroyCursor, DestroyIcon,
    DispatchMessageW, EnumWindows, FindWindowW, GetAncestor, GetClassLongPtrW, GetClassNameW,
    GetForegroundWindow, GetIconInfo, GetLayeredWindowAttributes, GetMessageW, GetSystemMetrics,
    GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindow, IsWindowVisible, KillTimer, LoadCursorW, PeekMessageW, PostMessageW,
    PostThreadMessageW, PrivateExtractIconsW, SendMessageTimeoutW, SetForegroundWindow,
    SetSystemCursor, SetTimer, SetWindowPos, ShowWindow, ShowWindowAsync, SystemParametersInfoW,
    TranslateMessage, WindowFromPoint, GA_ROOT, GCLP_HICON, GWL_EXSTYLE, GWL_STYLE, GW_OWNER,
    HICON, ICONINFO, ICON_BIG, LWA_ALPHA, MSG, PM_NOREMOVE, SMTO_ABORTIFHUNG, SM_CXSCREEN,
    SM_CYSCREEN, SPI_GETWORKAREA, SPI_SETCURSORS, SPI_SETWORKAREA, SWP_ASYNCWINDOWPOS,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOWNA,
    SW_SHOWNORMAL, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_CLOSE, WM_GETICON,
    WM_TIMER,
};

use crate::logic::{
    app_icon_size, build_windows, coherence_taskbar_state, icon_to_png, icon_to_png_sized,
    maximized_target, restore_work_area, wants_app, Lease, SavedDesktop, TaskbarEdge, TaskbarPos,
    UpdateGate, WarnOnce, WindowFacts,
};
use crate::win::{log, send, send_log, wide, Role};

const TICK_MS: u32 = 33;
/// Revérification (barre des tâches, zone de travail) pendant la Cohérence.
const ENFORCE_EVERY: Duration = Duration::from_millis(1000);
/// Énumération de sécurité même sans événement (ordre Z, titres).
const POLL_EVERY: Duration = Duration::from_millis(500);
const ASFW_ANY: u32 = u32::MAX;
const WS_MAXIMIZE_STYLE: u32 = crate::logic::WS_MAXIMIZE_STYLE;
const OBJID_WINDOW: i32 = 0;
const CHILDID_SELF: i32 = 0;
const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;
const EVENT_SYSTEM_MINIMIZEEND: u32 = 0x0017;
const EVENT_SYSTEM_MOVESIZESTART: u32 = 0x000A;
const EVENT_SYSTEM_MOVESIZEEND: u32 = 0x000B;
const EVENT_OBJECT_DESTROY: u32 = 0x8001;
const EVENT_OBJECT_NAMECHANGE: u32 = 0x800C;
const EVENT_OBJECT_CLOAKED: u32 = 0x8017;
const EVENT_OBJECT_UNCLOAKED: u32 = 0x8018;

/// Début du déplacement ou du redimensionnement en cours par l'utilisateur (`MOVESIZESTART`,
/// levé à `MOVESIZEEND`) : on ne lutte pas contre lui. Sécurité : au-delà de 30 s sans fin,
/// l'événement de fin est considéré comme perdu.
static MOVING_SINCE: Mutex<Option<Instant>> = Mutex::new(None);
const MOVING_MAX: Duration = Duration::from_secs(30);

fn user_is_moving() -> bool {
    MOVING_SINCE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|t| t.elapsed() < MOVING_MAX)
}

/// Un événement de fenêtre est survenu depuis la dernière énumération.
static DIRTY: AtomicBool = AtomicBool::new(true);
/// Fenêtres citées par les événements (premier plan, affichage) : candidates aux « fenêtres hors
/// énumération » (menu Démarrer, Recherche).
static EVENT_WINDOWS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// Ordre donné au fil de la Cohérence.
enum Cmd {
    Coherence {
        enabled: bool,
        work_area: Option<Rect>,
        lease_ms: u32,
        restore_size: Option<Size>,
    },
    Activate(u64),
    Close(u64),
    Minimize(u64),
    Restore(u64),
    List,
    StartMenu,
}

static TX: OnceLock<Mutex<Sender<Cmd>>> = OnceLock::new();
/// Fil de la Cohérence, une fois sa file de messages créée : au repos, il n'a pas de minuterie et
/// attend qu'on le réveille.
static THREAD: AtomicU32 = AtomicU32::new(0);

fn push(cmd: Cmd) {
    if let Some(tx) = TX.get() {
        let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(cmd);
    }
    // Après l'envoi : un identifiant encore nul veut dire que le fil n'a pas vidé le canal une
    // première fois, il verra la demande.
    let thread = THREAD.load(Ordering::SeqCst);
    if thread != 0 {
        // SAFETY: simple envoi d'un message sans données à un fil.
        unsafe { PostThreadMessageW(thread, WM_APP, 0, 0) };
    }
}

fn hwnd(id: u64) -> HWND {
    id as usize as HWND
}

fn id_of(h: HWND) -> u64 {
    h as usize as u64
}

/// Démarre le fil de la Cohérence. À appeler au lancement de l'assistant, avant la connexion au
/// service : un état laissé par une session précédente est restauré d'abord.
pub fn start() {
    let (tx, rx) = channel();
    let _ = TX.set(Mutex::new(tx));
    restore_leftover();
    if let Err(e) = std::thread::Builder::new()
        .name("fv-coherence".into())
        .spawn(move || run(rx))
    {
        log("ERROR", &format!("fil de la Cohérence impossible : {e}"));
    }
}

/// Traite un message de l'hôte relatif à la Cohérence ; `false` s'il n'en relève pas.
pub fn handle(msg: &HostMessage) -> bool {
    match msg {
        HostMessage::Coherence {
            enabled,
            work_area,
            lease_ms,
            restore_size,
        } => push(Cmd::Coherence {
            enabled: *enabled,
            work_area: *work_area,
            lease_ms: *lease_ms,
            restore_size: *restore_size,
        }),
        HostMessage::WindowActivate { id } => push(Cmd::Activate(*id)),
        HostMessage::WindowClose { id } => push(Cmd::Close(*id)),
        HostMessage::WindowMinimize { id } => push(Cmd::Minimize(*id)),
        HostMessage::WindowRestore { id } => push(Cmd::Restore(*id)),
        HostMessage::ListWindows => push(Cmd::List),
        HostMessage::StartMenu => push(Cmd::StartMenu),
        HostMessage::LaunchApp { target } => spawn_launch(target.clone()),
        _ => return false,
    }
    true
}

// ---------------------------------------------------------------------------------------------
// Lancement de test.

fn spawn_launch(target: String) {
    log("INFO", &format!("lancement demandé : {target}"));
    let spawned = std::thread::Builder::new()
        .name("fv-launch".into())
        .spawn(move || {
            // SAFETY: initialisation COM du fil, avant tout ShellExecute.
            unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
            let verb = wide("open");
            let file = wide(&target);
            // SAFETY: chaînes terminées par NUL valides pendant l'appel.
            let r = unsafe {
                ShellExecuteW(
                    null_mut(),
                    verb.as_ptr(),
                    file.as_ptr(),
                    null(),
                    null(),
                    SW_SHOWNORMAL,
                )
            } as usize;
            let (ok, message) = if r > 32 {
                (true, format!("{target} lancé"))
            } else {
                (false, format!("ShellExecute a échoué (code {r})"))
            };
            log(
                if ok { "INFO" } else { "WARN" },
                &format!("lancement de {target} : {message}"),
            );
            send(GuestMessage::LaunchResult { ok, message });
        });
    if let Err(e) = spawned {
        send(GuestMessage::LaunchResult {
            ok: false,
            message: format!("fil de lancement impossible : {e}"),
        });
    }
}

// ---------------------------------------------------------------------------------------------
// Fichier d'état et mesures du bureau.

fn state_path() -> Option<PathBuf> {
    Some(
        crate::win::log_path_for(Role::Assistant)?
            .parent()?
            .join("coherence.state"),
    )
}

fn screen_size() -> Size {
    // SAFETY: lecture de métriques système.
    unsafe {
        Size {
            width: GetSystemMetrics(SM_CXSCREEN).max(0) as u32,
            height: GetSystemMetrics(SM_CYSCREEN).max(0) as u32,
        }
    }
}

fn rect_of(r: &RECT) -> Rect {
    Rect {
        x: r.left,
        y: r.top,
        width: (r.right - r.left).max(0) as u32,
        height: (r.bottom - r.top).max(0) as u32,
    }
}

fn work_area_now() -> Option<Rect> {
    // SAFETY: SPI_GETWORKAREA écrit un RECT.
    unsafe {
        let mut r: RECT = zeroed();
        (SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut r as *mut RECT).cast(), 0) != 0)
            .then(|| rect_of(&r))
    }
}

fn set_work_area(a: Rect) -> bool {
    let mut r = RECT {
        left: a.x,
        top: a.y,
        right: a.x + a.width as i32,
        bottom: a.y + a.height as i32,
    };
    // SAFETY: SPI_SETWORKAREA lit un RECT ; changement non persistant, diffusé aux fenêtres.
    unsafe {
        SystemParametersInfoW(
            SPI_SETWORKAREA,
            0,
            (&mut r as *mut RECT).cast::<c_void>(),
            0,
        ) != 0
    }
}

/// Fenêtres maximisées recadrées sur la zone de travail `work` : Windows ne les redimensionne
/// pas quand `SPI_SETWORKAREA` change (une fenêtre maximisée avant l'entrée en Cohérence garde la
/// taille de l'écran entier, ou de l'ancienne zone). `tried` mémorise (cible, essais) par fenêtre
/// pour ne pas lutter contre une application qui refuse (trois essais par cible).
fn fit_maximized(work: Rect, tried: Option<&mut BTreeMap<u64, (Rect, u8)>>) {
    let mut local = BTreeMap::new();
    let tried = tried.unwrap_or(&mut local);
    let mut seen = BTreeSet::new();
    for f in snapshot() {
        if f.style & WS_MAXIMIZE_STYLE == 0 || f.minimized || f.cloaked {
            continue;
        }
        if !matches!(
            crate::logic::classify_window(&f),
            Some(fv_agent_proto::WindowKind::Normal | fv_agent_proto::WindowKind::Dialog)
        ) {
            continue;
        }
        let h = hwnd(f.id);
        // SAFETY: GetWindowRect écrit un RECT.
        let window = unsafe {
            let mut r: RECT = zeroed();
            if GetWindowRect(h, &mut r) == 0 {
                continue;
            }
            rect_of(&r)
        };
        seen.insert(f.id);
        let Some(target) = maximized_target(work, f.rect, window) else {
            tried.remove(&f.id);
            continue;
        };
        let n = match tried.get(&f.id) {
            Some((t, n)) if *t == target => *n,
            _ => 0,
        };
        if n >= 3 {
            continue;
        }
        tried.insert(f.id, (target, n + 1));
        log(
            "INFO",
            &format!(
                "Cohérence : fenêtre maximisée « {} » {:?} recadrée sur {:?}",
                f.title, f.rect, work
            ),
        );
        // SAFETY: SetWindowPos asynchrone (ne bloque pas sur une application figée).
        unsafe {
            SetWindowPos(
                h,
                null_mut(),
                target.x,
                target.y,
                target.width as i32,
                target.height as i32,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        }
    }
    tried.retain(|id, _| seen.contains(id));
}

/// Identifiants des pointeurs système (`OCR_*`) remplacés, dont `IDC_PIN`/`IDC_PERSON` (les
/// deux derniers sont facultatifs : absents de certaines versions).
const CURSOR_IDS: [u32; 16] = [
    32512, 32513, 32514, 32515, 32516, 32642, 32643, 32644, 32645, 32646, 32648, 32649, 32650,
    32651, 32671, 32672,
];
/// Nombre d'identifiants obligatoires (les premiers de `CURSOR_IDS`).
const CURSOR_REQUIRED: usize = 14;

/// Pointeur de Windows invisible (tous les pointeurs système remplacés par un pointeur
/// transparent) : en Cohérence, l'image du pointeur de Windows serait dessinée dans le bureau
/// recopié, à côté de celui du Mac (il est composé par l'invité dans le framebuffer, vérifié par
/// capture de l'écran). Restauré par `show_system_cursors` (rechargement depuis le registre,
/// donc aussi après un plantage). Renvoie `true` si tous les pointeurs obligatoires sont posés.
fn hide_system_cursors() -> bool {
    let and = [0xFFu8; 128];
    let xor = [0u8; 128];
    let mut done = 0;
    let mut first_err = None;
    for (i, id) in CURSOR_IDS.into_iter().enumerate() {
        // SAFETY: masques de 32×32 bits (128 octets) ; SetSystemCursor prend possession du
        // pointeur créé (on détruit celui qu'il refuse).
        let err = unsafe {
            let c = CreateCursor(
                GetModuleHandleW(null()),
                0,
                0,
                32,
                32,
                and.as_ptr().cast(),
                xor.as_ptr().cast(),
            );
            if c.is_null() {
                Some((id, "CreateCursor", GetLastError()))
            } else if SetSystemCursor(c, id) == 0 {
                let e = GetLastError();
                DestroyCursor(c);
                Some((id, "SetSystemCursor", e))
            } else {
                None
            }
        };
        match err {
            None => done += 1,
            Some(e) if i < CURSOR_REQUIRED => {
                first_err.get_or_insert(e);
            }
            Some(_) => {}
        }
    }
    let ok = first_err.is_none();
    match first_err {
        None => log(
            "INFO",
            &format!("Cohérence : {done} pointeurs système remplacés par un pointeur transparent"),
        ),
        Some((id, api, code)) => log(
            "ERROR",
            &format!(
                "Cohérence : masquage des pointeurs incomplet ({done}/{} ; premier échec : {api} \
                 pointeur {id}, erreur {code})",
                CURSOR_IDS.len()
            ),
        ),
    }
    let missing = missing_hidden_cursors();
    if missing > 0 {
        log(
            "WARN",
            &format!(
                "Cohérence : {missing} pointeurs système ne sont pas ceux qu'on vient de poser"
            ),
        );
    }
    ok
}

/// Le pointeur `h` est-il notre pointeur transparent ? Monochrome (pas de bitmap couleur), masque
/// ET entièrement à 1 et masque XOR entièrement à 0.
fn cursor_is_transparent(h: HICON) -> bool {
    // SAFETY: GetIconInfo remplit deux bitmaps libérés ici ; GetBitmapBits écrit dans un tampon
    // de la taille annoncée.
    unsafe {
        let mut ii: ICONINFO = zeroed();
        if h.is_null() || GetIconInfo(h, &mut ii) == 0 {
            return false;
        }
        let transparent = (|| {
            if !ii.hbmColor.is_null() || ii.hbmMask.is_null() {
                return false;
            }
            let mut bits = [0u8; 256];
            let got = GetBitmapBits(ii.hbmMask, bits.len() as i32, bits.as_mut_ptr().cast());
            got == 256
                && bits[..128].iter().all(|&b| b == 0xFF)
                && bits[128..].iter().all(|&b| b == 0)
        })();
        DeleteObject(ii.hbmColor as HGDIOBJ);
        DeleteObject(ii.hbmMask as HGDIOBJ);
        transparent
    }
}

/// Nombre de pointeurs système obligatoires qui ne sont plus le pointeur transparent posé
/// (`LoadCursor(NULL, id)` rend le pointeur système courant). 0 : tout est en place.
fn missing_hidden_cursors() -> usize {
    CURSOR_IDS[..CURSOR_REQUIRED]
        .iter()
        .filter(|&&id| {
            // SAFETY: LoadCursorW(NULL, OCR_*) rend un pointeur partagé, sans effet de bord.
            let h = unsafe { LoadCursorW(null_mut(), id as usize as *const u16) };
            !cursor_is_transparent(h)
        })
        .count()
}

fn show_system_cursors() {
    // SAFETY: SPI_SETCURSORS recharge les pointeurs depuis le registre.
    unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, null_mut(), 0) };
}

fn appbar() -> APPBARDATA {
    // SAFETY: structure de données brutes, cbSize renseigné.
    let mut d: APPBARDATA = unsafe { zeroed() };
    d.cbSize = size_of::<APPBARDATA>() as u32;
    d
}

fn taskbar_state() -> u32 {
    let mut d = appbar();
    // SAFETY: `d` valide pour la durée de l'appel.
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut d) as u32 }
}

fn set_taskbar_state(state: u32) {
    let mut d = appbar();
    d.lParam = state as LPARAM;
    // SAFETY: `d` valide pour la durée de l'appel.
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut d) };
}

fn taskbar_pos(autohide: bool) -> Option<TaskbarPos> {
    let mut d = appbar();
    // SAFETY: `d` valide pour la durée de l'appel.
    let ok = unsafe { SHAppBarMessage(ABM_GETTASKBARPOS, &mut d) } != 0;
    ok.then(|| TaskbarPos {
        edge: match d.uEdge {
            0 => TaskbarEdge::Left,
            1 => TaskbarEdge::Top,
            2 => TaskbarEdge::Right,
            _ => TaskbarEdge::Bottom,
        },
        rect: rect_of(&d.rc),
        autohide,
    })
}

/// Fenêtres de la barre des tâches (principale et secondaires).
fn taskbar_windows() -> Vec<HWND> {
    let mut out = Vec::new();
    for class in ["Shell_TrayWnd", "Shell_SecondaryTrayWnd"] {
        let c = wide(class);
        // SAFETY: nom de classe terminé par NUL.
        let h = unsafe { FindWindowW(c.as_ptr(), null()) };
        if !h.is_null() {
            out.push(h);
        }
    }
    out
}

fn show_taskbar(show: bool) {
    for h in taskbar_windows() {
        // SAFETY: fenêtre du shell trouvée à l'instant ; ShowWindow tolère un handle périmé.
        unsafe { ShowWindow(h, if show { SW_SHOWNA } else { SW_HIDE }) };
    }
}

/// Rétablit l'état d'avant (masquage automatique) de la barre des tâches et le **vérifie**.
///
/// Après un arrêt de la VM pendant la Cohérence, la restauration de l'état laissé tourne au
/// lancement de l'assistant, parfois avant que l'Explorateur ait créé `Shell_TrayWnd` :
/// `ABM_SETSTATE` est alors sans effet, et le masquage automatique de la Cohérence, enregistré
/// par l'Explorateur (StuckRects3), subsistait à tous les démarrages suivants (barre des tâches
/// « absente » jusqu'au survol du bord de l'écran ou à l'ouverture du menu Démarrer). On attend
/// donc la barre (30 s au plus), puis on réessaie jusqu'à ce que `ABM_GETSTATE` confirme.
fn restore_taskbar_state(state: u32) {
    let want = state & crate::logic::ABS_AUTOHIDE;
    for attempt in 0..60 {
        if !taskbar_windows().is_empty() {
            set_taskbar_state(state);
            std::thread::sleep(Duration::from_millis(250));
            if taskbar_state() & crate::logic::ABS_AUTOHIDE == want {
                if attempt > 0 {
                    log(
                        "INFO",
                        &format!(
                            "Cohérence : état de la barre des tâches rétabli (essai {})",
                            attempt + 1
                        ),
                    );
                }
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    log(
        "WARN",
        "Cohérence : état de la barre des tâches non rétabli (barre absente ou refus d'Explorateur)",
    );
}

/// Barre des tâches réellement montrée : fenêtre visible **et** au moins 8 px à l'écran. En
/// masquage automatique elle reste « visible » (IsWindowVisible) mais hors de l'écran, à un
/// liseré près : la prendre pour visible la ferait masquer chaque seconde, et chaque masquage
/// fait recalculer la zone de travail par l'Explorateur (les fenêtres maximisées oscillaient
/// alors entre l'ancienne et la nouvelle zone).
fn taskbar_visible() -> bool {
    let screen = screen_size();
    taskbar_windows().into_iter().any(|h| {
        // SAFETY: lecture de l'état d'une fenêtre ; RECT écrit par GetWindowRect.
        unsafe {
            if IsWindowVisible(h) == 0 {
                return false;
            }
            let mut r: RECT = zeroed();
            if GetWindowRect(h, &mut r) == 0 {
                return true;
            }
            let w = r.right.min(screen.width as i32) - r.left.max(0);
            let hgt = r.bottom.min(screen.height as i32) - r.top.max(0);
            w >= 8 && hgt >= 8
        }
    })
}

// ---------------------------------------------------------------------------------------------
// Restauration.

/// Remet barre des tâches et zone de travail comme avant ; `with_resolution` : rétablit d'abord
/// la taille d'écran d'avant (hôte perdu).
fn restore(saved: &SavedDesktop, with_resolution: bool, why: &str) {
    log("INFO", &format!("Cohérence : restauration ({why})"));
    if with_resolution {
        if let Some(s) = saved.restore_size {
            let cur = screen_size();
            if cur != s {
                let (ok, w, h, m) = crate::win::apply_resolution(s.width, s.height);
                log(
                    if ok { "INFO" } else { "WARN" },
                    &format!(
                        "résolution d'avant {}×{} : ok={ok} ({w}×{h}) {m}",
                        s.width, s.height
                    ),
                );
            }
        }
    }
    show_system_cursors();
    log("INFO", "Cohérence : pointeurs système rechargés");
    restore_taskbar_state(saved.taskbar_state);
    show_taskbar(true);
    // Explorer recalcule la zone de travail après le changement d'état : on pose la nôtre après.
    std::thread::sleep(Duration::from_millis(300));
    let autohide = saved.taskbar_state & crate::logic::ABS_AUTOHIDE != 0;
    // L'hôte rétablit la résolution en même temps qu'il envoie `coherence off` : la zone d'avant
    // (à la taille de l'écran d'alors) peut dépasser l'écran pendant le changement et être
    // refusée par `SPI_SETWORKAREA`. On recalcule la cible à chaque essai, et on réessaie tant
    // que l'écran bouge.
    let mut applied = None;
    let mut last_err = 0;
    for attempt in 0..10 {
        let screen = screen_size();
        let target = restore_work_area(saved, screen, taskbar_pos(autohide));
        if work_area_now() == Some(target) {
            applied = Some(target);
            break;
        }
        if set_work_area(target) {
            applied = Some(target);
            break;
        }
        // SAFETY: lecture du dernier code d'erreur du fil.
        last_err = unsafe { GetLastError() };
        if attempt < 9 {
            std::thread::sleep(Duration::from_millis(400));
        }
    }
    match applied {
        Some(target) => fit_maximized(target, None),
        None => log(
            "WARN",
            &format!(
                "zone de travail non rétablie (erreur {last_err}, écran {:?})",
                screen_size()
            ),
        ),
    }
    if let Some(p) = state_path() {
        let _ = std::fs::remove_file(p);
    }
}

fn restore_leftover() {
    let Some(p) = state_path() else { return };
    let Ok(text) = std::fs::read_to_string(&p) else {
        return;
    };
    match SavedDesktop::from_text(&text) {
        Some(saved) => restore(&saved, true, "état laissé par une session précédente"),
        None => {
            log(
                "WARN",
                "fichier d'état de la Cohérence illisible : supprimé",
            );
            let _ = std::fs::remove_file(&p);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Énumération des fenêtres.

fn class_name(h: HWND) -> String {
    let mut b = [0u16; 256];
    // SAFETY: tampon et longueur valides.
    let n = unsafe { GetClassNameW(h, b.as_mut_ptr(), b.len() as i32) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

fn title(h: HWND) -> String {
    let mut b = [0u16; 256];
    // SAFETY: tampon et longueur valides.
    let n = unsafe { GetWindowTextW(h, b.as_mut_ptr(), b.len() as i32) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

/// Rectangle complet de la fenêtre (`GetWindowRect`, bordures invisibles comprises).
fn outer_rect(h: HWND) -> Rect {
    // SAFETY: l'API écrit un RECT.
    unsafe {
        let mut r: RECT = zeroed();
        if GetWindowRect(h, &mut r) != 0 {
            rect_of(&r)
        } else {
            Rect::default()
        }
    }
}

/// Rectangle visible (sans ombres) : bornes DWM, sinon `GetWindowRect`.
fn visible_rect(h: HWND) -> Rect {
    // SAFETY: les deux API écrivent un RECT.
    unsafe {
        let mut r: RECT = zeroed();
        if DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&mut r as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        ) == 0
        {
            return rect_of(&r);
        }
        if GetWindowRect(h, &mut r) != 0 {
            rect_of(&r)
        } else {
            Rect::default()
        }
    }
}

fn facts_of(h: HWND) -> Option<WindowFacts> {
    // SAFETY: lectures d'attributs de fenêtre sur un handle issu d'EnumWindows (une fenêtre
    // détruite entre-temps fait simplement échouer l'appel).
    unsafe {
        if IsWindowVisible(h) == 0 {
            return None;
        }
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED as u32,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        );
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, &mut pid);
        let mut ex_style = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        // Fenêtre à calque d'opacité 0 (surcouches d'Edge, de Chromium) : invisible, mais
        // elle intercepterait la souris côté Mac. Traitée comme « transparente aux clics »,
        // ce que le filtre écarte déjà.
        if ex_style & crate::logic::WS_EX_LAYERED != 0 {
            let (mut key, mut alpha, mut flags) = (0u32, 0u8, 0u32);
            if GetLayeredWindowAttributes(h, &mut key, &mut alpha, &mut flags) != 0
                && flags & LWA_ALPHA != 0
                && alpha == 0
            {
                ex_style |= crate::logic::WS_EX_TRANSPARENT;
            }
        }
        Some(WindowFacts {
            id: id_of(h),
            pid,
            class: class_name(h),
            title: title(h),
            style: GetWindowLongPtrW(h, GWL_STYLE) as u32,
            ex_style,
            visible: true,
            cloaked: cloaked != 0,
            minimized: IsIconic(h) != 0,
            rect: visible_rect(h),
            outer: outer_rect(h),
            owner: id_of(GetWindow(h, GW_OWNER)),
            exe_path: String::new(),
            app_name: String::new(),
            app_id: String::new(),
            app_localized: String::new(),
        })
    }
}

unsafe extern "system" fn enum_proc(h: HWND, lp: LPARAM) -> i32 {
    // SAFETY: `lp` est le pointeur du Vec passé par `snapshot`, vivant pendant EnumWindows.
    let out = unsafe { &mut *(lp as *mut Vec<WindowFacts>) };
    if let Some(f) = facts_of(h) {
        out.push(f);
    }
    1
}

/// Fenêtres de premier niveau visibles, du dessus au dessous.
fn snapshot() -> Vec<WindowFacts> {
    let mut out: Vec<WindowFacts> = Vec::new();
    // SAFETY: le rappel ne conserve pas le pointeur ; EnumWindows est synchrone.
    unsafe {
        EnumWindows(
            Some(enum_proc),
            (&mut out as *mut Vec<WindowFacts>) as LPARAM,
        )
    };
    out
}

/// Fenêtre de premier niveau sous le point `(x, y)` de l'écran (0 : aucune).
fn hit_root(x: i32, y: i32) -> u64 {
    // SAFETY: appels de position sans pointeur autre que la structure passée par valeur.
    unsafe {
        let h = WindowFromPoint(POINT { x, y });
        if h.is_null() {
            0
        } else {
            id_of(GetAncestor(h, GA_ROOT))
        }
    }
}

fn is_toplevel(h: HWND) -> bool {
    // SAFETY: lecture de la hiérarchie d'une fenêtre éventuellement périmée.
    unsafe { !h.is_null() && IsWindow(h) != 0 && GetAncestor(h, GA_ROOT) == h }
}

fn foreground_root() -> u64 {
    // SAFETY: appels sans pointeur.
    unsafe {
        let f = GetForegroundWindow();
        if f.is_null() {
            0
        } else {
            id_of(GetAncestor(f, GA_ROOT))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Icônes.

fn window_icon(h: HWND) -> Option<HICON> {
    // SAFETY: messages et lectures de classe avec délai (une fenêtre bloquée ne nous bloque pas).
    unsafe {
        let mut r: usize = 0;
        if SendMessageTimeoutW(
            h,
            WM_GETICON,
            ICON_BIG as usize,
            0,
            SMTO_ABORTIFHUNG,
            50,
            &mut r,
        ) != 0
            && r != 0
        {
            return Some(r as HICON);
        }
        let c = GetClassLongPtrW(h, GCLP_HICON);
        (c != 0).then_some(c as HICON)
    }
}

/// Icône de l'exécutable du processus de `pid` (propriétaire à détruire).
fn exe_icon(pid: u32) -> Option<HICON> {
    // SAFETY: OpenProcess/QueryFullProcessImageNameW/SHGetFileInfoW avec tampons valides.
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if p.is_null() {
            return None;
        }
        let mut buf = [0u16; 520];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(p, 0, buf.as_mut_ptr(), &mut n) != 0;
        windows_sys::Win32::Foundation::CloseHandle(p);
        if !ok {
            return None;
        }
        let mut info: SHFILEINFOW = zeroed();
        let r = SHGetFileInfoW(
            buf.as_ptr(),
            0,
            &mut info,
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        (r != 0 && !info.hIcon.is_null()).then_some(info.hIcon)
    }
}

/// PNG d'une icône (pixels BGRA lus par `GetDIBits`, masque 1 bit pour les icônes sans alpha) :
/// 64 px pour une fenêtre, la taille de la source (16 à 256 px) pour une application.
fn icon_png(icon: HICON, app: bool) -> Option<Vec<u8>> {
    // SAFETY: GetIconInfo remplit deux bitmaps que l'on libère ; GetDIBits écrit dans des
    // tampons dimensionnés d'après la taille réelle du bitmap.
    unsafe {
        let mut ii: ICONINFO = zeroed();
        if GetIconInfo(icon, &mut ii) == 0 {
            return None;
        }
        let result = (|| {
            if ii.hbmColor.is_null() {
                return None;
            }
            let mut bm: BITMAP = zeroed();
            if GetObjectW(
                ii.hbmColor as HGDIOBJ,
                size_of::<BITMAP>() as i32,
                (&mut bm as *mut BITMAP).cast(),
            ) == 0
                || bm.bmWidth <= 0
                || bm.bmHeight <= 0
                || bm.bmWidth > 512
                || bm.bmHeight > 512
            {
                return None;
            }
            let (w, h) = (bm.bmWidth as u32, bm.bmHeight as u32);
            let dc = GetDC(null_mut());
            let mut info: BITMAPINFO = zeroed();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w as i32;
            info.bmiHeader.biHeight = -(h as i32); // de haut en bas
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            let got = GetDIBits(
                dc,
                ii.hbmColor,
                0,
                h,
                bgra.as_mut_ptr().cast(),
                &mut info,
                DIB_RGB_COLORS,
            );
            let mut mask: Option<Vec<u8>> = None;
            if got != 0 && !ii.hbmMask.is_null() {
                // 1 bit par pixel : GetDIBits écrit aussi une palette de deux entrées, qui
                // doit avoir sa place derrière l'en-tête.
                #[repr(C)]
                struct Info1 {
                    header: BITMAPINFOHEADER,
                    palette: [u32; 2],
                }
                let mut mi: Info1 = zeroed();
                mi.header.biSize = size_of::<BITMAPINFOHEADER>() as u32;
                mi.header.biWidth = w as i32;
                mi.header.biHeight = -(h as i32);
                mi.header.biPlanes = 1;
                mi.header.biBitCount = 1;
                mi.header.biCompression = BI_RGB;
                let mut m = vec![0u8; (w as usize).div_ceil(32) * 4 * h as usize];
                if GetDIBits(
                    dc,
                    ii.hbmMask,
                    0,
                    h,
                    m.as_mut_ptr().cast(),
                    (&mut mi as *mut Info1).cast::<BITMAPINFO>(),
                    DIB_RGB_COLORS,
                ) != 0
                {
                    mask = Some(m);
                }
            }
            ReleaseDC(null_mut(), dc);
            if got == 0 {
                return None;
            }
            if app {
                icon_to_png_sized(&bgra, w, h, mask.as_deref(), app_icon_size(w, h))
            } else {
                icon_to_png(&bgra, w, h, mask.as_deref())
            }
        })();
        DeleteObject(ii.hbmColor as HGDIOBJ);
        DeleteObject(ii.hbmMask as HGDIOBJ);
        result
    }
}

fn send_icon_for(h: HWND, pid: u32) {
    let (icon, owned) = match window_icon(h) {
        Some(i) => (i, false),
        None => match exe_icon(pid) {
            Some(i) => (i, true),
            None => return,
        },
    };
    let png = icon_png(icon, false);
    if owned {
        // SAFETY: icône créée par SHGetFileInfoW pour nous.
        unsafe { DestroyIcon(icon) };
    }
    if let Some(png) = png {
        send(GuestMessage::WindowIcon {
            id: id_of(h),
            png_b64: base64_encode(&png),
        });
    }
}

/// Icône de l'exécutable à la taille `size` (`PrivateExtractIconsW` : ressource la plus proche,
/// jusqu'à 256 px). Propriétaire à détruire.
fn exe_icon_sized(path: &str, size: i32) -> Option<HICON> {
    let w = wide(path);
    let mut icon: HICON = null_mut();
    let mut id = 0u32;
    // SAFETY: un seul HICON demandé, `w` terminé par un zéro.
    let n = unsafe { PrivateExtractIconsW(w.as_ptr(), 0, size, size, &mut icon, &mut id, 1, 0) };
    (n >= 1 && n != u32::MAX && !icon.is_null()).then_some(icon)
}

/// PNG de l'icône d'une application : l'exécutable à 256 px d'abord (la fenêtre n'offre
/// d'ordinaire que 32 px), puis l'icône de la fenêtre, puis celle du shell. Les applications web
/// d'un navigateur et les fenêtres de `ApplicationFrameHost` (`prefers_window_icon`) montrent leur
/// icône dans la fenêtre : fenêtre d'abord.
fn app_icon_png(h: HWND, pid: u32, exe_path: &str, app_id: &str) -> Option<Vec<u8>> {
    let from_window = || {
        window_icon(h).and_then(|i| icon_png(i, true)) // icône de la fenêtre : pas à nous
    };
    let from_exe = || {
        let icon = exe_icon_sized(exe_path, 256)?;
        let png = icon_png(icon, true);
        // SAFETY: icône créée pour nous par PrivateExtractIconsW.
        unsafe { DestroyIcon(icon) };
        png
    };
    let from_shell = || {
        let icon = exe_icon(pid)?;
        let png = icon_png(icon, true);
        // SAFETY: icône créée pour nous par SHGetFileInfoW.
        unsafe { DestroyIcon(icon) };
        png
    };
    if crate::logic::prefers_window_icon(exe_path, app_id) {
        from_window().or_else(from_exe).or_else(from_shell)
    } else {
        from_exe().or_else(from_window).or_else(from_shell)
    }
}

// ---------------------------------------------------------------------------------------------
// Fil de la Cohérence.

unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd_event: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    match event {
        EVENT_SYSTEM_MOVESIZESTART => {
            *MOVING_SINCE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now())
        }
        EVENT_SYSTEM_MOVESIZEEND => *MOVING_SINCE.lock().unwrap_or_else(|e| e.into_inner()) = None,
        _ => {}
    }
    let system = matches!(
        event,
        EVENT_SYSTEM_FOREGROUND
            | EVENT_SYSTEM_MINIMIZESTART
            | EVENT_SYSTEM_MINIMIZEEND
            | EVENT_SYSTEM_MOVESIZESTART
            | EVENT_SYSTEM_MOVESIZEEND
    );
    if system || (id_object == OBJID_WINDOW && id_child == CHILDID_SELF) {
        DIRTY.store(true, Ordering::Release);
        if !hwnd_event.is_null() {
            let mut g = EVENT_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
            if g.len() < 64 {
                g.push(id_of(hwnd_event));
            }
        }
    }
}

struct Co {
    start: Instant,
    enabled: bool,
    saved: Option<SavedDesktop>,
    wanted_work: Option<Rect>,
    lease: Lease,
    gate: UpdateGate,
    hooks: Vec<HWINEVENTHOOK>,
    seq: u64,
    icons: BTreeSet<u64>,
    /// Applications dont l'icône a été envoyée (clé `app_key`), par session de Cohérence.
    app_icons: BTreeSet<String>,
    /// Fenêtres de premier niveau absentes de `EnumWindows` mais bien affichées (menu Démarrer…).
    extras: BTreeSet<u64>,
    last_enforce: Instant,
    last_poll: Instant,
    /// Fenêtres maximisées déjà recadrées : (cible, essais).
    fitted: BTreeMap<u64, (Rect, u8)>,
    /// Fenêtres ordinaires ramenées dans la zone de travail : (cible, essais).
    constrained: BTreeMap<u64, (Rect, u8)>,
    /// Dernier (rectangle, rang Z) journalisé par fenêtre, et lignes écrites (plafonnées).
    seen_rects: BTreeMap<u64, (Rect, u32)>,
    rect_log_lines: u32,
    /// Zone de travail refusée : un seul WARN par taille d'écran.
    work_warn: WarnOnce<(u32, u32)>,
}

impl Co {
    fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    fn install_hooks(&mut self) {
        let ranges = [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_OBJECT_DESTROY, EVENT_OBJECT_NAMECHANGE),
            (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
        ];
        for (lo, hi) in ranges {
            // SAFETY: rappel `extern "system"` de durée de vie statique ; hors processus, sur ce
            // fil (qui a une boucle de messages).
            let h = unsafe {
                SetWinEventHook(
                    lo,
                    hi,
                    null_mut(),
                    Some(on_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
            if h.is_null() {
                log("WARN", &format!("SetWinEventHook {lo:#x}-{hi:#x} a échoué"));
            } else {
                self.hooks.push(h);
            }
        }
    }

    fn remove_hooks(&mut self) {
        for h in self.hooks.drain(..) {
            // SAFETY: crochet installé par ce fil.
            unsafe { UnhookWinEvent(h) };
        }
    }

    fn coherence_result(ok: bool, enabled: bool, message: &str) {
        send(GuestMessage::CoherenceResult {
            ok,
            enabled,
            message: message.to_string(),
        });
    }

    fn enable(&mut self, work: Option<Rect>, lease_ms: u32, restore_size: Option<Size>) {
        let now = self.now_ms();
        if !self.enabled {
            let screen = screen_size();
            let work = work.unwrap_or(Rect {
                x: 0,
                y: 0,
                width: screen.width,
                height: screen.height,
            });
            let saved = SavedDesktop {
                taskbar_state: taskbar_state(),
                work_area: work_area_now().unwrap_or(work),
                screen: screen_size(),
                restore_size,
            };
            if let Some(p) = state_path() {
                if let Err(e) = std::fs::write(&p, saved.to_text()) {
                    // Sans état persistant, la restauration après plantage n'est pas garantie :
                    // on refuse plutôt que de risquer de laisser Windows sans barre des tâches.
                    let m = format!("état de restauration non écrit ({e})");
                    log("ERROR", &m);
                    Self::coherence_result(false, false, &m);
                    return;
                }
            }
            log(
                "INFO",
                &format!(
                    "Cohérence activée : barre des tâches {:#x}, zone {:?}, écran {}×{}",
                    saved.taskbar_state, saved.work_area, saved.screen.width, saved.screen.height
                ),
            );
            self.saved = Some(saved);
            set_taskbar_state(coherence_taskbar_state(saved.taskbar_state));
            if !hide_system_cursors() {
                send_log(
                    fv_agent_proto::LogLevel::Warn,
                    "Cohérence : le pointeur de Windows n'a pas pu être masqué (voir agent.log)",
                );
            }
            self.install_hooks();
            self.gate.reset();
            self.icons.clear();
            self.app_icons.clear();
            self.enabled = true;
            log(
                "INFO",
                &format!("Cohérence : zone de travail demandée {work:?}"),
            );
            self.wanted_work = Some(work);
            self.fitted.clear();
            self.constrained.clear();
            self.seen_rects.clear();
            self.rect_log_lines = 0;
            self.lease.renew(now, lease_ms);
            self.enforce(true);
            DIRTY.store(true, Ordering::Release);
            Self::coherence_result(true, true, "");
            return;
        }
        self.lease.renew(now, lease_ms);
        if let (Some(s), Some(r)) = (self.saved.as_mut(), restore_size) {
            s.restore_size = Some(r);
        }
        if work.is_some() && work != self.wanted_work {
            log(
                "INFO",
                &format!("Cohérence : zone de travail mise à jour {work:?}"),
            );
            self.wanted_work = work;
            self.fitted.clear();
            self.constrained.clear();
            self.enforce(true);
            Self::coherence_result(true, true, "zone de travail mise à jour");
        }
    }

    /// Barre des tâches masquée et zone de travail voulue ; `force` : sans attendre l'intervalle.
    fn enforce(&mut self, force: bool) {
        if !force && self.last_enforce.elapsed() < ENFORCE_EVERY {
            return;
        }
        self.last_enforce = Instant::now();
        if taskbar_visible() {
            show_taskbar(false);
        }
        // Windows recharge les pointeurs depuis le registre à certains changements (échelle,
        // thème, résolution) : on les masque de nouveau.
        let missing = missing_hidden_cursors();
        if missing > 0 {
            log(
                "INFO",
                &format!("Cohérence : {missing} pointeurs système rechargés par Windows, masqués de nouveau"),
            );
            hide_system_cursors();
        }
        if let Some(w) = self.wanted_work {
            if work_area_now() != Some(w) {
                if set_work_area(w) {
                    if self.work_warn.succeeded() {
                        log("INFO", &format!("zone de travail appliquée ({w:?})"));
                    }
                } else {
                    // Réessayé à chaque passage (et donc dès que l'écran change), mais un seul
                    // avertissement par taille d'écran : une zone plus grande que l'écran est
                    // refusée tant que Windows n'a pas pris la résolution voulue.
                    let s = screen_size();
                    if self.work_warn.failed((s.width, s.height)) {
                        log(
                            "WARN",
                            &format!(
                                "zone de travail non appliquée ({w:?}, écran {}×{}) ; nouvel essai au prochain changement d'écran",
                                s.width, s.height
                            ),
                        );
                    }
                }
            }
            // Fenêtres déjà maximisées (ou apparues maximisées) : à la taille de la zone.
            if let Some(now) = work_area_now() {
                fit_maximized(now, Some(&mut self.fitted));
            }
        }
    }

    fn disable(&mut self, with_resolution: bool, why: &str, notify: bool) {
        if !self.enabled {
            return;
        }
        self.remove_hooks();
        self.enabled = false;
        self.lease.clear();
        if let Some(saved) = self.saved.take() {
            restore(&saved, with_resolution, why);
        }
        if notify {
            Self::coherence_result(true, false, why);
        }
    }

    /// Liste complète : énumération, plus les fenêtres que `EnumWindows` cache aux processus sans
    /// UIAccess (bandes supérieures du shell). Elles sont retrouvées par les événements et par
    /// des sondes de position sur l'écran, et ramenées à leur partie réellement cliquable.
    fn all_facts(&mut self, foreground: u64) -> Vec<WindowFacts> {
        let enumerated = snapshot();
        let known: BTreeSet<u64> = enumerated.iter().map(|f| f.id).collect();
        let mut candidates: Vec<u64> =
            std::mem::take(&mut *EVENT_WINDOWS.lock().unwrap_or_else(|e| e.into_inner()));
        candidates.push(foreground);
        let screen = screen_size();
        for fx in [1, 2, 3] {
            for fy in [1, 2, 3] {
                let (x, y) = (
                    (screen.width * fx / 4) as i32,
                    (screen.height * fy / 4) as i32,
                );
                candidates.push(hit_root(x, y));
            }
        }
        for c in candidates {
            if c != 0 && !known.contains(&c) && is_toplevel(hwnd(c)) {
                self.extras.insert(c);
            }
        }
        // SAFETY: IsWindow tolère n'importe quel handle.
        self.extras
            .retain(|&c| !known.contains(&c) && unsafe { IsWindow(hwnd(c)) } != 0);
        let mut extra_facts = Vec::new();
        for &c in &self.extras {
            let Some(mut f) = facts_of(hwnd(c)) else {
                continue;
            };
            if crate::logic::classify_window(&f).is_none() {
                continue;
            }
            if f.class == "Windows.UI.Core.CoreWindow" {
                let r = f.rect;
                let center = (r.x + (r.width / 2) as i32, r.y + (r.height / 2) as i32);
                // Fenêtre dont le centre n'est pas à elle : fond transparent d'une autre fenêtre
                // du shell (Recherche derrière Démarrer), rien à montrer.
                if hit_root(center.0, center.1) != c {
                    continue;
                }
                f.rect = crate::logic::refine_extent(r, |x, y| hit_root(x, y) == c);
            }
            extra_facts.push(f);
        }
        crate::logic::merge_extras(enumerated, extra_facts, foreground)
    }

    /// Journalise les changements de rectangle ou d'ordre Z de chaque fenêtre (détection des
    /// oscillations : une même fenêtre qui alterne entre deux rectangles). Plafonné.
    fn log_changes(&mut self, list: &[WindowInfo]) {
        let live: BTreeSet<u64> = list.iter().map(|w| w.id).collect();
        let gone: Vec<u64> = self
            .seen_rects
            .keys()
            .filter(|id| !live.contains(id))
            .copied()
            .collect();
        for id in gone {
            self.seen_rects.remove(&id);
            if self.rect_log_lines < 400 {
                self.rect_log_lines += 1;
                log("INFO", &format!("Cohérence : fenêtre {id:#x} disparue"));
            }
        }
        for w in list {
            let cur = (w.rect, w.z);
            let old = self.seen_rects.insert(w.id, cur);
            if old == Some(cur) || self.rect_log_lines >= 400 {
                continue;
            }
            self.rect_log_lines += 1;
            let what = match old {
                None => "nouvelle".to_string(),
                Some((r, z)) if r == w.rect => format!("z {z} -> {}", w.z),
                Some((r, z)) => format!("{r:?} z {z} -> {:?} z {}", w.rect, w.z),
            };
            log(
                "INFO",
                &format!(
                    "Cohérence : fenêtre {:#x} « {} » {:?} {what}",
                    w.id, w.title, w.kind
                ),
            );
        }
    }

    /// Ramène dans la zone de travail les fenêtres ordinaires dont le haut passerait sous la
    /// barre des menus du Mac (ou dont la barre de titre sortirait par le bas), sauf pendant un
    /// déplacement de l'utilisateur (appliqué à `MOVESIZEEND`, qui marque la liste « à jour »).
    fn constrain_windows(&mut self, facts: &[WindowFacts]) {
        if !self.enabled || self.wanted_work.is_none() || user_is_moving() {
            return;
        }
        let Some(work) = work_area_now() else { return };
        let screen = screen_size();
        let mut seen = BTreeSet::new();
        for f in facts {
            if f.style & WS_MAXIMIZE_STYLE != 0
                || !matches!(
                    crate::logic::classify_window(f),
                    Some(fv_agent_proto::WindowKind::Normal | fv_agent_proto::WindowKind::Dialog)
                )
            {
                continue;
            }
            // Plein écran (bordure absente, taille de l'écran) : laissé tel quel.
            if f.rect.width >= screen.width && f.rect.height >= screen.height {
                continue;
            }
            let h = hwnd(f.id);
            seen.insert(f.id);
            // SAFETY: GetWindowRect écrit un RECT.
            let window = unsafe {
                let mut r: RECT = zeroed();
                if GetWindowRect(h, &mut r) == 0 {
                    continue;
                }
                rect_of(&r)
            };
            let resizable = f.style & crate::logic::WS_THICKFRAME != 0;
            let Some(target) = crate::logic::constrain_target(work, f.rect, window, resizable)
            else {
                self.constrained.remove(&f.id);
                continue;
            };
            let n = match self.constrained.get(&f.id) {
                Some((t, n)) if *t == target => *n,
                _ => 0,
            };
            if n >= 3 {
                continue;
            }
            self.constrained.insert(f.id, (target, n + 1));
            log(
                "INFO",
                &format!(
                    "Cohérence : fenêtre {:#x} « {} » {:?} ramenée dans la zone {:?} (cadre {:?})",
                    f.id, f.title, f.rect, work, target
                ),
            );
            let flags = if target.width == window.width && target.height == window.height {
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS
            } else {
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS
            };
            // SAFETY: SetWindowPos asynchrone (ne bloque pas sur une application figée).
            unsafe {
                SetWindowPos(
                    h,
                    null_mut(),
                    target.x,
                    target.y,
                    target.width as i32,
                    target.height as i32,
                    flags,
                );
            }
        }
        self.constrained.retain(|id, _| seen.contains(id));
    }

    /// Renseigne l'application (exécutable, nom, AppUserModelID) des fenêtres qui peuvent avoir
    /// une icône du Dock ; oublie les processus et fenêtres disparus.
    fn fill_apps(&mut self, facts: &mut [WindowFacts]) {
        let pids: BTreeSet<u32> = facts.iter().map(|f| f.pid).collect();
        let ids: BTreeSet<u64> = facts.iter().map(|f| f.id).collect();
        crate::apps::prune(&pids, &ids);
        for f in facts.iter_mut().filter(|f| wants_app(f)) {
            let p = crate::apps::proc_info(f.pid);
            f.exe_path = p.exe_path;
            f.app_name = p.description;
            f.app_id = crate::apps::window_aumid(f.id);
            if f.app_id.is_empty() {
                f.app_id = p.package_aumid;
            }
            f.app_localized = crate::apps::shell_name(&f.app_id);
        }
    }

    /// Envoie l'icône d'une application dont l'hôte n'a pas encore reçu l'icône (une par passage :
    /// l'extraction peut durer ; le passage suivant est demandé tant qu'il en reste).
    fn send_app_icons(&mut self, list: &[WindowInfo]) -> bool {
        let mut pending: Vec<(String, &WindowInfo)> = Vec::new();
        for w in list {
            let Some(key) = fv_agent_proto::app_key(&w.app_id, &w.exe_path) else {
                continue;
            };
            if self.app_icons.contains(&key) {
                continue;
            }
            match pending.iter_mut().find(|(k, _)| *k == key) {
                // Une fenêtre visible rend mieux l'icône qu'une fenêtre réduite.
                Some(slot) => {
                    if slot.1.minimized && !w.minimized {
                        slot.1 = w;
                    }
                }
                None => pending.push((key, w)),
            }
        }
        let Some((key, w)) = pending.first() else {
            return false;
        };
        self.app_icons.insert(key.clone());
        match app_icon_png(hwnd(w.id), w.pid, &w.exe_path, &w.app_id) {
            Some(png) => {
                log(
                    "INFO",
                    &format!(
                        "Cohérence : icône de l'application « {} » ({} octets)",
                        w.app_name,
                        png.len()
                    ),
                );
                send(GuestMessage::AppIcon {
                    app_id: w.app_id.clone(),
                    exe_path: w.exe_path.clone(),
                    png_b64: base64_encode(&png),
                });
            }
            None => log(
                "WARN",
                &format!(
                    "Cohérence : pas d'icône pour l'application « {} » ({})",
                    w.app_name, w.exe_path
                ),
            ),
        }
        if pending.len() > 1 {
            DIRTY.store(true, Ordering::Release);
        }
        pending.len() > 1
    }

    fn publish(&mut self, force: bool) {
        let fg = foreground_root();
        let mut facts = self.all_facts(fg);
        self.fill_apps(&mut facts);
        self.constrain_windows(&facts);
        let list = build_windows(&facts, fg);
        if self.gate.should_send(self.now_ms(), &list, force) {
            self.log_changes(&list);
            self.seq += 1;
            send(GuestMessage::WindowsUpdate {
                seq: self.seq,
                windows: list.clone(),
            });
        }
        // Icônes : une par fenêtre, une nouvelle fenêtre par passage au plus (la recherche d'une
        // icône peut durer) ; le passage suivant est demandé tant qu'il en reste.
        let live: BTreeSet<u64> = list.iter().map(|w| w.id).collect();
        self.icons.retain(|id| live.contains(id));
        let missing: Vec<&WindowInfo> = list
            .iter()
            .filter(|w| !self.icons.contains(&w.id))
            .collect();
        if let Some(w) = missing.first() {
            self.icons.insert(w.id);
            send_icon_for(hwnd(w.id), w.pid);
            if missing.len() > 1 {
                DIRTY.store(true, Ordering::Release);
            }
        }
        // Hors Cohérence (`ListWindows` d'un essai) : on renvoie les icônes à chaque demande.
        if self.enabled {
            self.send_app_icons(&list);
        } else if force {
            self.app_icons.clear();
            for _ in 0..16 {
                if !self.send_app_icons(&list) {
                    break;
                }
            }
        }
    }

    fn tick(&mut self) {
        if self.enabled {
            if self.lease.expired(self.now_ms()) {
                send_log(
                    fv_agent_proto::LogLevel::Warn,
                    "Cohérence : l'hôte ne renouvelle plus son bail, restauration",
                );
                self.disable(true, "hôte perdu (bail expiré)", true);
                return;
            }
            self.enforce(false);
            let dirty = DIRTY.swap(false, Ordering::AcqRel);
            if dirty || self.last_poll.elapsed() >= POLL_EVERY {
                self.last_poll = Instant::now();
                self.publish(false);
            }
        }
    }

    fn command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Coherence {
                enabled: true,
                work_area,
                lease_ms,
                restore_size,
            } => self.enable(work_area, lease_ms, restore_size),
            Cmd::Coherence { enabled: false, .. } => {
                if self.enabled {
                    self.disable(false, "désactivée par l'hôte", true);
                } else {
                    Self::coherence_result(true, false, "");
                }
            }
            Cmd::Activate(id) => activate(hwnd(id)),
            Cmd::Close(id) => {
                // SAFETY: PostMessageW tolère un handle périmé.
                unsafe { PostMessageW(hwnd(id), WM_CLOSE, 0, 0) };
            }
            Cmd::Minimize(id) => {
                // SAFETY: idem.
                unsafe { ShowWindowAsync(hwnd(id), SW_MINIMIZE) };
            }
            Cmd::Restore(id) => {
                // SAFETY: idem.
                unsafe { ShowWindowAsync(hwnd(id), SW_RESTORE) };
            }
            Cmd::List => self.publish(true),
            Cmd::StartMenu => tap_key(VK_LWIN),
        }
        DIRTY.store(true, Ordering::Release);
    }
}

fn tap_key(vk: u16) {
    // SAFETY: événements clavier synthétiques.
    unsafe {
        keybd_event(vk as u8, 0, 0, 0);
        keybd_event(vk as u8, 0, KEYEVENTF_KEYUP, 0);
    }
}

/// `fg` est `h` ou une fenêtre possédée par `h` (boîte de dialogue modale qui a pris le focus) :
/// l'application de `h` est bien au premier plan.
fn is_foreground_of(fg: HWND, h: HWND) -> bool {
    let mut cur = fg;
    // SAFETY: GetWindow sur un handle qui peut être périmé : renvoie NULL.
    for _ in 0..8 {
        if cur.is_null() {
            return false;
        }
        if cur == h {
            return true;
        }
        cur = unsafe { GetWindow(cur, GW_OWNER) };
    }
    false
}

/// Met `h` au premier plan malgré le verrou de premier plan de Windows : restauration d'une
/// fenêtre réduite (et attente de la fin de l'animation, sinon la fenêtre reste derrière celle qui
/// avait le focus), autorisation, rattachement du fil de saisie du premier plan, puis, en dernier
/// recours, un appui sur Alt ; jusqu'à trois essais, vérifiés par `GetForegroundWindow`.
fn activate(h: HWND) {
    // SAFETY: appels de gestion de fenêtres sur un handle qui peut être périmé (ils échouent
    // alors sans effet) ; le rattachement des fils est défait avant de sortir.
    unsafe {
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
            // La restauration est animée : on attend (au plus 300 ms) qu'elle soit faite.
            for _ in 0..30 {
                if IsIconic(h) == 0 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let mut ok = false;
        for attempt in 0..3 {
            AllowSetForegroundWindow(ASFW_ANY);
            let fg = GetForegroundWindow();
            let fg_thread = if fg.is_null() {
                0
            } else {
                GetWindowThreadProcessId(fg, null_mut())
            };
            let me = GetCurrentThreadId();
            let attached =
                fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, 1) != 0;
            BringWindowToTop(h);
            let mut accepted = SetForegroundWindow(h) != 0;
            if attached {
                AttachThreadInput(me, fg_thread, 0);
            }
            if !accepted {
                tap_key(VK_MENU);
                accepted = SetForegroundWindow(h) != 0;
            }
            ok = accepted && is_foreground_of(GetForegroundWindow(), h);
            if ok {
                break;
            }
            if attempt < 2 {
                std::thread::sleep(Duration::from_millis(40));
            }
        }
        if !ok {
            log(
                "WARN",
                &format!("premier plan refusé pour la fenêtre {:#x}", id_of(h)),
            );
        }
    }
}

fn run(rx: Receiver<Cmd>) {
    let mut co = Co {
        start: Instant::now(),
        enabled: false,
        saved: None,
        wanted_work: None,
        lease: Lease::default(),
        gate: UpdateGate::default(),
        hooks: Vec::new(),
        seq: 0,
        icons: BTreeSet::new(),
        app_icons: BTreeSet::new(),
        extras: BTreeSet::new(),
        last_enforce: Instant::now(),
        last_poll: Instant::now(),
        fitted: BTreeMap::new(),
        constrained: BTreeMap::new(),
        seen_rects: BTreeMap::new(),
        rect_log_lines: 0,
        work_warn: WarnOnce::default(),
    };
    // SAFETY: boucle de messages classique, qui sert aussi aux rappels des crochets
    // d'événements ; minuterie de fil (sans fenêtre), armée seulement en Cohérence.
    unsafe {
        let mut msg: MSG = zeroed();
        // Crée la file de messages avant d'annoncer le fil.
        PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
        THREAD.store(GetCurrentThreadId(), Ordering::SeqCst);
        let mut timer = 0usize;
        loop {
            // Le canal est vidé à chaque message : un réveil perdu est rattrapé par le suivant.
            loop {
                match rx.try_recv() {
                    Ok(cmd) => co.command(cmd),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            co.tick();
            if co.enabled && timer == 0 {
                timer = SetTimer(null_mut(), 0, TICK_MS, None);
            } else if !co.enabled && timer != 0 {
                KillTimer(null_mut(), timer);
                timer = 0;
            }
            // Jusqu'à la prochaine échéance ou demande ; les autres messages sont distribués.
            loop {
                if GetMessageW(&mut msg, null_mut(), 0, 0) <= 0 {
                    return;
                }
                if msg.hwnd.is_null() && matches!(msg.message, WM_TIMER | WM_APP) {
                    break;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}
