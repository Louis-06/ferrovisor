//! Partie Windows de l'agent : journal, transport virtio-série, presse-papiers, arrêt, résolution.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::io::Write;
use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use fv_agent_proto::{
    decode, encode, truncate_to_fit, GuestMessage, HostMessage, LineSplitter, LogLevel, PORT_NAME,
};
use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes,
    QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO,
    DISPLAYCONFIG_PATH_INFO, QDC_ONLY_ACTIVE_PATHS,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, GlobalFree, ERROR_ALREADY_EXISTS, ERROR_IO_PENDING, FALSE, HANDLE,
    HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT, LUID, WAIT_OBJECT_0, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplaySettingsW, CDS_TEST, CDS_UPDATEREGISTRY, DEVMODEW,
    DISP_CHANGE_SUCCESSFUL, DM_BITSPERPEL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
    ENUM_CURRENT_SETTINGS,
};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::System::Shutdown::{
    ExitWindowsEx, EWX_POWEROFF, EWX_REBOOT, EWX_SHUTDOWN, SHTDN_REASON_FLAG_PLANNED,
};
use windows_sys::Win32::System::SystemInformation::{GetLocalTime, OSVERSIONINFOW};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentProcess, OpenProcessToken, Sleep, WaitForSingleObject,
};
use windows_sys::Win32::System::WindowsProgramming::{GetComputerNameW, GetUserNameW};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostMessageW, PostQuitMessage,
    RegisterClassW, TranslateMessage, HWND_MESSAGE, MSG, WM_APP, WM_CLIPBOARDUPDATE, WM_DESTROY,
    WNDCLASSW,
};

use crate::logic::{
    dpi_index, dpi_percent, dpi_relative, needs_rotation, to_crlf, to_lf, EchoGuard,
};

const AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const LOG_LIMIT: u64 = 1024 * 1024;
const WM_CLIPBOARD_SET: u32 = WM_APP + 1;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const WRITE_CHUNK: usize = 64 * 1024;
const WRITE_TIMEOUT_MS: u32 = 10_000;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

// ---------------------------------------------------------------------------------------------
// Journal : %LOCALAPPDATA%\Ferrovisor\agent.log, rotation simple à 1 Mio (agent.log.1).

fn log_path() -> Option<&'static PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Ferrovisor");
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir.join("agent.log"))
    })
    .as_ref()
}

fn log(level: &str, msg: &str) {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(path) = log_path() else { return };
    // SAFETY: SYSTEMTIME est une structure de données brutes remplie par GetLocalTime.
    let t = unsafe {
        let mut t = zeroed();
        GetLocalTime(&mut t);
        t
    };
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {level:<5} {msg}\r\n",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    );
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    if needs_rotation(size, line.len(), LOG_LIMIT) {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

// ---------------------------------------------------------------------------------------------
// Transport : port virtio-série en E/S recouvrante.

struct Port(HANDLE);
// SAFETY: un HANDLE de fichier peut être utilisé depuis plusieurs threads (E/S recouvrante,
// chaque opération a son propre OVERLAPPED).
unsafe impl Send for Port {}
unsafe impl Sync for Port {}

impl Drop for Port {
    fn drop(&mut self) {
        // SAFETY: le handle nous appartient et n'est fermé qu'ici.
        unsafe { CloseHandle(self.0) };
    }
}

struct Event(HANDLE);
impl Event {
    fn new() -> Self {
        // SAFETY: événement anonyme à réinitialisation manuelle.
        Self(unsafe { CreateEventW(null(), 1, 0, null()) })
    }
}
impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: handle créé par CreateEventW.
        unsafe { CloseHandle(self.0) };
    }
}

fn current_port() -> &'static Mutex<Option<Arc<Port>>> {
    static P: Mutex<Option<Arc<Port>>> = Mutex::new(None);
    &P
}

static OUTBOX: OnceLock<Mutex<Sender<GuestMessage>>> = OnceLock::new();

fn send(msg: GuestMessage) {
    if let Some(tx) = OUTBOX.get() {
        let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(msg);
    }
}

fn send_log(level: LogLevel, text: &str) {
    send(GuestMessage::Log {
        level,
        text: text.to_string(),
    });
}

fn open_port() -> Result<Port, u32> {
    let path = wide(&format!(r"\\.\Global\{PORT_NAME}"));
    // SAFETY: chemin terminé par NUL, pas d'attributs de sécurité ni de modèle.
    let h = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        // SAFETY: lecture du dernier code d'erreur du thread.
        Err(unsafe { GetLastError() })
    } else {
        Ok(Port(h))
    }
}

/// Écrit tout `data` (par tranches) ; échec si une tranche dépasse le délai.
fn write_all(port: &Port, ev: &Event, data: &[u8]) -> Result<(), u32> {
    for chunk in data.chunks(WRITE_CHUNK) {
        // SAFETY: `ov` et `chunk` restent valides jusqu'à la fin de l'opération (attendue ou annulée).
        unsafe {
            let mut ov: OVERLAPPED = zeroed();
            ov.hEvent = ev.0;
            let ok = WriteFile(
                port.0,
                chunk.as_ptr(),
                chunk.len() as u32,
                null_mut(),
                &mut ov,
            );
            if ok == 0 {
                let err = GetLastError();
                if err != ERROR_IO_PENDING {
                    return Err(err);
                }
                if WaitForSingleObject(ev.0, WRITE_TIMEOUT_MS) != WAIT_OBJECT_0 {
                    CancelIoEx(port.0, &ov);
                    let mut n = 0;
                    GetOverlappedResult(port.0, &ov, &mut n, 1);
                    return Err(258); // WAIT_TIMEOUT
                }
            }
            let mut n = 0;
            if GetOverlappedResult(port.0, &ov, &mut n, FALSE) == 0 {
                return Err(GetLastError());
            }
        }
    }
    Ok(())
}

fn writer_thread(rx: Receiver<GuestMessage>) {
    let ev = Event::new();
    for msg in rx {
        let port = current_port()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(port) = port else { continue };
        match encode(&msg) {
            Ok(line) => {
                if let Err(e) = write_all(&port, &ev, line.as_bytes()) {
                    log(
                        "WARN",
                        &format!("écriture sur le port impossible (code {e})"),
                    );
                }
            }
            Err(e) => log("WARN", &format!("message non envoyé : {e}")),
        }
    }
}

/// Lit le port jusqu'à une erreur ; chaque ligne décodée est passée à `on_line`.
fn read_loop(port: &Port, mut on_line: impl FnMut(&str)) {
    let ev = Event::new();
    let mut splitter = LineSplitter::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        // SAFETY: `ov` et `buf` restent valides jusqu'à la fin de la lecture (attendue ici).
        let n = unsafe {
            let mut ov: OVERLAPPED = zeroed();
            ov.hEvent = ev.0;
            let ok = ReadFile(
                port.0,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                null_mut(),
                &mut ov,
            );
            if ok == 0 {
                let err = GetLastError();
                if err != ERROR_IO_PENDING {
                    log("INFO", &format!("lecture terminée (code {err})"));
                    return;
                }
                WaitForSingleObject(ev.0, u32::MAX);
            }
            let mut n = 0;
            if GetOverlappedResult(port.0, &ov, &mut n, FALSE) == 0 {
                log(
                    "INFO",
                    &format!("lecture terminée (code {})", GetLastError()),
                );
                return;
            }
            n as usize
        };
        if n == 0 {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        for line in splitter.push(&buf[..n]) {
            match line {
                Ok(l) => on_line(&l),
                Err(e) => log("WARN", &format!("ligne ignorée : {e}")),
            }
        }
    }
}

fn connection_thread() {
    let mut last_err = None;
    loop {
        match open_port() {
            Ok(port) => {
                log("INFO", "port virtio-série ouvert");
                last_err = None;
                let port = Arc::new(port);
                *current_port().lock().unwrap_or_else(|e| e.into_inner()) = Some(port.clone());
                send(hello());
                read_loop(&port, handle_line);
                *current_port().lock().unwrap_or_else(|e| e.into_inner()) = None;
                log("INFO", "port virtio-série fermé");
            }
            Err(e) => {
                if last_err != Some(e) {
                    log(
                        "INFO",
                        &format!("port indisponible (code {e}), nouvelle tentative toutes les 2 s"),
                    );
                    last_err = Some(e);
                }
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

// ---------------------------------------------------------------------------------------------
// Informations système.

fn hello() -> GuestMessage {
    // SAFETY: structures remplies par les API système avec leurs tailles déclarées.
    unsafe {
        let mut vi: OSVERSIONINFOW = zeroed();
        vi.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
        RtlGetVersion(&mut vi);
        let mut name = [0u16; 64];
        let mut len = name.len() as u32;
        let hostname = if GetComputerNameW(name.as_mut_ptr(), &mut len) != 0 {
            String::from_utf16_lossy(&name[..len as usize])
        } else {
            String::new()
        };
        let mut user = [0u16; 257];
        let mut ulen = user.len() as u32;
        let user = if GetUserNameW(user.as_mut_ptr(), &mut ulen) != 0 {
            String::from_utf16_lossy(&user[..(ulen as usize).saturating_sub(1)])
        } else {
            String::new()
        };
        GuestMessage::Hello {
            agent_version: AGENT_VERSION.to_string(),
            os_version: format!(
                "{}.{}.{}",
                vi.dwMajorVersion, vi.dwMinorVersion, vi.dwBuildNumber
            ),
            hostname,
            user,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Arrêt et résolution.

fn do_shutdown(reboot: bool) {
    // SAFETY: appels de jeton et d'arrêt standard ; structures initialisées à zéro puis remplies.
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        ) != 0
        {
            let mut tp: TOKEN_PRIVILEGES = zeroed();
            tp.PrivilegeCount = 1;
            let name = wide("SeShutdownPrivilege");
            if LookupPrivilegeValueW(null(), name.as_ptr(), &mut tp.Privileges[0].Luid) != 0 {
                tp.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
                AdjustTokenPrivileges(token, FALSE, &tp, 0, null_mut(), null_mut());
            }
            CloseHandle(token);
        }
        let flags = if reboot {
            EWX_REBOOT
        } else {
            EWX_SHUTDOWN | EWX_POWEROFF
        };
        log(
            "INFO",
            if reboot {
                "redémarrage demandé"
            } else {
                "arrêt demandé"
            },
        );
        if ExitWindowsEx(flags, SHTDN_REASON_FLAG_PLANNED) == 0 {
            let msg = format!("ExitWindowsEx a échoué (code {})", GetLastError());
            log("ERROR", &msg);
            send_log(LogLevel::Error, &msg);
        }
    }
}

fn new_devmode() -> DEVMODEW {
    // SAFETY: DEVMODEW est une structure de données brutes ; dmSize est renseigné ensuite.
    let mut dm: DEVMODEW = unsafe { zeroed() };
    dm.dmSize = size_of::<DEVMODEW>() as u16;
    dm
}

/// Mode d'affichage courant, s'il est lisible.
fn current_mode() -> Option<DEVMODEW> {
    let mut dm = new_devmode();
    // SAFETY: `dm` est initialisé avec sa taille.
    (unsafe { EnumDisplaySettingsW(null(), ENUM_CURRENT_SETTINGS, &mut dm) } != 0).then_some(dm)
}

/// Teste puis applique `dm` (`CDS_TEST`, puis `CDS_UPDATEREGISTRY`). Renvoie le code d'erreur
/// de `ChangeDisplaySettingsExW` en cas d'échec.
fn test_then_apply(dm: &DEVMODEW) -> Result<(), i32> {
    // SAFETY: `dm` est un DEVMODEW valide ; pas de fenêtre ni de paramètre supplémentaire.
    unsafe {
        let t = ChangeDisplaySettingsExW(null(), dm, null_mut(), CDS_TEST, null());
        if t != DISP_CHANGE_SUCCESSFUL {
            return Err(t);
        }
        let r = ChangeDisplaySettingsExW(null(), dm, null_mut(), CDS_UPDATEREGISTRY, null());
        if r == DISP_CHANGE_SUCCESSFUL {
            Ok(())
        } else {
            Err(r)
        }
    }
}

/// Applique `width`×`height` : d'abord une taille arbitraire (mode courant dont on change
/// seulement largeur et hauteur), puis, à défaut, un mode listé par le pilote. Renvoie
/// `(ok, largeur effective, hauteur effective, message)`.
fn apply_resolution(width: u32, height: u32) -> (bool, u32, u32, String) {
    let Some(cur) = current_mode() else {
        return (false, 0, 0, "mode d'affichage courant illisible".into());
    };
    let (cw, ch) = (cur.dmPelsWidth, cur.dmPelsHeight);
    if (cw, ch) == (width, height) {
        return (true, cw, ch, String::new());
    }
    let mut error: Option<i32> = None;

    let mut custom = cur;
    custom.dmPelsWidth = width;
    custom.dmPelsHeight = height;
    custom.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
    let mut applied = match test_then_apply(&custom) {
        Ok(()) => true,
        Err(code) => {
            error = Some(code);
            false
        }
    };

    if !applied {
        // Mode listé par le pilote (même profondeur, fréquence la plus proche).
        let mut best: Option<DEVMODEW> = None;
        let mut i = 0;
        loop {
            let mut dm = new_devmode();
            // SAFETY: `dm` est initialisé avec sa taille.
            if unsafe { EnumDisplaySettingsW(null(), i, &mut dm) } == 0 {
                break;
            }
            i += 1;
            if dm.dmPelsWidth == width
                && dm.dmPelsHeight == height
                && dm.dmBitsPerPel == cur.dmBitsPerPel
                && best.as_ref().map_or(true, |b| {
                    dm.dmDisplayFrequency.abs_diff(cur.dmDisplayFrequency)
                        < b.dmDisplayFrequency.abs_diff(cur.dmDisplayFrequency)
                })
            {
                best = Some(dm);
            }
        }
        if let Some(mut dm) = best {
            dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY;
            match test_then_apply(&dm) {
                Ok(()) => applied = true,
                Err(code) => error = Some(code),
            }
        }
    }

    // Vérification : le mode réellement en vigueur fait foi.
    let (aw, ah) = current_mode().map_or((cw, ch), |m| (m.dmPelsWidth, m.dmPelsHeight));
    if (aw, ah) == (width, height) {
        (true, aw, ah, String::new())
    } else {
        let why = match error {
            Some(code) if !applied => format!("ChangeDisplaySettingsEx a échoué (code {code})"),
            _ => "la taille appliquée diffère de la demande".to_string(),
        };
        (false, aw, ah, why)
    }
}

fn do_set_resolution(width: u32, height: u32) {
    let (ok, w, h, message) = apply_resolution(width, height);
    log(
        "INFO",
        &format!("résolution {width}x{height} : ok={ok} (effective {w}x{h}) {message}"),
    );
    send(GuestMessage::ResolutionResult {
        ok,
        width: w,
        height: h,
        message,
    });
}

// Types non documentés de DisplayConfigGet/SetDeviceInfo (méthode des outils « SetDpi »).
const DEVICE_INFO_GET_DPI_SCALE: i32 = -3;
const DEVICE_INFO_SET_DPI_SCALE: i32 = -4;

#[repr(C)]
struct DpiScaleGet {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    min_rel: i32,
    cur_rel: i32,
    max_rel: i32,
}

#[repr(C)]
struct DpiScaleSet {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    scale_rel: i32,
}

/// Adaptateur et identifiant de source du premier chemin actif.
fn primary_source() -> Option<(LUID, u32)> {
    // SAFETY: tailles obtenues par GetDisplayConfigBufferSizes, tampons initialisés à zéro.
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != 0 || np == 0 {
            return None;
        }
        let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![zeroed(); np as usize];
        let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![zeroed(); nm as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut np,
            paths.as_mut_ptr(),
            &mut nm,
            modes.as_mut_ptr(),
            null_mut(),
        ) != 0
            || np == 0
        {
            return None;
        }
        Some((paths[0].sourceInfo.adapterId, paths[0].sourceInfo.id))
    }
}

/// Applique la mise à l'échelle `percent` (arrondie au cran le plus proche). Renvoie
/// `Ok(pourcentage en vigueur)` ou un message d'erreur.
fn apply_display_scale(percent: u32) -> Result<u32, String> {
    let (adapter, id) = primary_source().ok_or("aucun écran actif (QueryDisplayConfig)")?;
    // SAFETY: paquets repr(C) initialisés, `size` correspond à la structure passée.
    unsafe {
        let mut get: DpiScaleGet = zeroed();
        get.header.r#type = DEVICE_INFO_GET_DPI_SCALE;
        get.header.size = size_of::<DpiScaleGet>() as u32;
        get.header.adapterId = adapter;
        get.header.id = id;
        let r = DisplayConfigGetDeviceInfo(&mut get.header);
        if r != 0 {
            return Err(format!(
                "DisplayConfigGetDeviceInfo(DPI) a échoué (code {r})"
            ));
        }
        // minScaleRel = -(indice de l'échelle recommandée).
        let recommended = -get.min_rel;
        let rel = dpi_relative(dpi_index(percent), recommended, get.min_rel, get.max_rel);
        let mut set: DpiScaleSet = zeroed();
        set.header.r#type = DEVICE_INFO_SET_DPI_SCALE;
        set.header.size = size_of::<DpiScaleSet>() as u32;
        set.header.adapterId = adapter;
        set.header.id = id;
        set.scale_rel = rel;
        let r = DisplayConfigSetDeviceInfo(&set.header);
        if r != 0 {
            return Err(format!(
                "DisplayConfigSetDeviceInfo(DPI) a échoué (code {r})"
            ));
        }
        Ok(dpi_percent(recommended, rel))
    }
}

fn do_set_display_scale(percent: u32) {
    let (ok, p) = match apply_display_scale(percent) {
        Ok(p) => (true, p),
        Err(e) => {
            log("WARN", &format!("échelle {percent} % : {e}"));
            send_log(LogLevel::Warn, &format!("échelle {percent} % : {e}"));
            (false, 0)
        }
    };
    log(
        "INFO",
        &format!("échelle {percent} % : ok={ok} (effective {p} %)"),
    );
    send(GuestMessage::ScaleResult { ok, percent: p });
}

// ---------------------------------------------------------------------------------------------
// Presse-papiers (thread de la fenêtre).

static WINDOW: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static INBOX: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static GUARD: Mutex<EchoGuard> = Mutex::new(EchoGuard::new());

fn handle_line(line: &str) {
    match decode::<HostMessage>(line) {
        Ok(HostMessage::Hello { host_version }) => {
            log("INFO", &format!("hôte Ferrovisor {host_version}"));
            send(hello());
        }
        Ok(HostMessage::Ping { id }) => send(GuestMessage::Pong { id }),
        Ok(HostMessage::ClipboardSet { text }) => {
            INBOX
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(text);
            let hwnd = WINDOW.load(Ordering::Acquire);
            if !hwnd.is_null() {
                // SAFETY: PostMessageW est utilisable depuis n'importe quel thread.
                unsafe { PostMessageW(hwnd, WM_CLIPBOARD_SET, 0, 0) };
            }
        }
        Ok(HostMessage::SetResolution { width, height }) => do_set_resolution(width, height),
        Ok(HostMessage::SetDisplayScale { percent }) => do_set_display_scale(percent),
        Ok(HostMessage::Shutdown { reboot }) => do_shutdown(reboot),
        Err(e) => log("WARN", &format!("message de l'hôte ignoré : {e}")),
    }
}

unsafe fn open_clipboard(hwnd: HWND) -> bool {
    for _ in 0..10 {
        if OpenClipboard(hwnd) != 0 {
            return true;
        }
        Sleep(20);
    }
    false
}

unsafe fn read_clipboard_text(hwnd: HWND) -> Option<String> {
    if !open_clipboard(hwnd) {
        log("WARN", "presse-papiers occupé (lecture)");
        return None;
    }
    let mut result = None;
    if IsClipboardFormatAvailable(CF_UNICODETEXT as u32) != 0 {
        let h = GetClipboardData(CF_UNICODETEXT as u32);
        if !h.is_null() {
            let p = GlobalLock(h) as *const u16;
            if !p.is_null() {
                let max = GlobalSize(h) / 2;
                let mut len = 0;
                while len < max && *p.add(len) != 0 {
                    len += 1;
                }
                result = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, len)));
                GlobalUnlock(h);
            }
        }
    }
    CloseClipboard();
    result
}

unsafe fn write_clipboard_text(hwnd: HWND, text: &str) {
    let units: Vec<u16> = to_crlf(text).encode_utf16().chain(Some(0)).collect();
    let bytes = units.len() * 2;
    let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
    if hmem.is_null() {
        log("ERROR", "GlobalAlloc a échoué");
        return;
    }
    let p = GlobalLock(hmem) as *mut u16;
    if p.is_null() {
        GlobalFree(hmem);
        return;
    }
    std::ptr::copy_nonoverlapping(units.as_ptr(), p, units.len());
    GlobalUnlock(hmem);
    if !open_clipboard(hwnd) {
        log("WARN", "presse-papiers occupé (écriture)");
        GlobalFree(hmem);
        return;
    }
    EmptyClipboard();
    if SetClipboardData(CF_UNICODETEXT as u32, hmem).is_null() {
        log("ERROR", "SetClipboardData a échoué");
        GlobalFree(hmem);
    }
    CloseClipboard();
    GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_own_write(GetClipboardSequenceNumber());
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            let seq = GetClipboardSequenceNumber();
            let forward = GUARD
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .should_forward(seq);
            if forward {
                if let Some(text) = read_clipboard_text(hwnd) {
                    let text = to_lf(&text);
                    if !text.is_empty() {
                        let text = match truncate_to_fit(&text) {
                            Some(t) => {
                                log("WARN", "texte du presse-papiers tronqué (8 Mio)");
                                send_log(LogLevel::Warn, "texte du presse-papiers tronqué");
                                t
                            }
                            None => text,
                        };
                        send(GuestMessage::ClipboardChanged { text });
                    }
                }
            }
            0
        }
        WM_CLIPBOARD_SET => {
            loop {
                let next = INBOX.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                let Some(text) = next else { break };
                write_clipboard_text(hwnd, &text);
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub fn run() {
    // Instance unique par session.
    let mutex_name = wide(r"Local\FerrovisorAgent");
    // SAFETY: création d'un mutex nommé ; le handle reste ouvert pour la vie du processus.
    let already = unsafe {
        let m = CreateMutexW(null(), 0, mutex_name.as_ptr());
        m.is_null() || GetLastError() == ERROR_ALREADY_EXISTS
    };
    if already {
        return;
    }
    log("INFO", &format!("fv-agent {AGENT_VERSION} démarré"));
    std::panic::set_hook(Box::new(|info| log("ERROR", &format!("panique : {info}"))));

    let (tx, rx) = channel();
    let _ = OUTBOX.set(Mutex::new(tx));
    std::thread::spawn(move || writer_thread(rx));
    std::thread::spawn(connection_thread);

    // SAFETY: classe de fenêtre et fenêtre « message-only » ; boucle de messages classique.
    unsafe {
        let hinst = GetModuleHandleW(null());
        let class = wide("FerrovisorAgentWindow");
        let mut wc: WNDCLASSW = zeroed();
        wc.lpfnWndProc = Some(wnd_proc);
        wc.hInstance = hinst;
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            log("ERROR", "création de la fenêtre impossible");
            return;
        }
        WINDOW.store(hwnd, Ordering::Release);
        if AddClipboardFormatListener(hwnd) == 0 {
            log("ERROR", "AddClipboardFormatListener a échoué");
        }
        // Des textes ont pu arriver avant la création de la fenêtre.
        PostMessageW(hwnd, WM_CLIPBOARD_SET, 0, 0);
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    log("INFO", "fv-agent terminé");
}
