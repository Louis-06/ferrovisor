//! Partie Windows commune et assistant de session : journal, tube vers le service, presse-papiers,
//! résolution, échelle, montage SMB. (Le port virtio-série et l'arrêt sont au service.)

use std::collections::VecDeque;
use std::ffi::c_void;
use std::io::Write;
use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use fv_agent_proto::{decode, encode, truncate_to_fit, GuestMessage, HostMessage, LogLevel};
use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes,
    QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO,
    DISPLAYCONFIG_PATH_INFO, QDC_ONLY_ACTIVE_PATHS,
};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Foundation::{
    GetLastError, GlobalFree, ERROR_ALREADY_EXISTS, HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT,
    LUID, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW, CDS_TEST,
    CDS_UPDATEREGISTRY, DEVMODEW, DISPLAY_DEVICEW, DISPLAY_DEVICE_PRIMARY_DEVICE,
    DISP_CHANGE_SUCCESSFUL, DM_BITSPERPEL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
    ENUM_CURRENT_SETTINGS,
};
use windows_sys::Win32::Security::Authorization::SE_KERNEL_OBJECT;
use windows_sys::Win32::Security::OWNER_SECURITY_INFORMATION;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows_sys::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT};
use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
use windows_sys::Win32::System::SystemInformation::{GetLocalTime, OSVERSIONINFOW};
use windows_sys::Win32::System::Threading::{CreateMutexW, Sleep};
use windows_sys::Win32::System::WindowsProgramming::{GetComputerNameW, GetUserNameW};
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostMessageW, PostQuitMessage,
    RegisterClassW, SetTimer, TranslateMessage, HWND_MESSAGE, MSG, WM_APP, WM_CLIPBOARDUPDATE,
    WM_DESTROY, WM_TIMER, WNDCLASSW,
};

use crate::io::{read_lines, write_all, Event, Io};
use crate::logic::{
    dpi_index, dpi_percent, dpi_relative, dpi_triplet, needs_rotation, proprietaire_sur, to_crlf,
    to_lf, EchoGuard, PIPE_CLIENT_ACCESS, PIPE_NAME,
};

const AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const LOG_LIMIT: u64 = 1024 * 1024;
const WM_CLIPBOARD_SET: u32 = WM_APP + 1;
const WM_CLIPBOARD_PUT_FILES: u32 = WM_APP + 2;
const WM_CLIPBOARD_INITIAL: u32 = WM_APP + 3;
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Empreinte SHA-256 de l'exécutable **tel qu'au lancement du processus** (calculée une fois, au
/// plus tôt : après une mise à jour le fichier change mais le code en cours reste l'ancien).
/// Chaîne vide si le fichier est illisible.
pub(crate) fn agent_build() -> &'static str {
    static BUILD: OnceLock<String> = OnceLock::new();
    BUILD.get_or_init(|| {
        use sha2::{Digest, Sha256};
        let Ok(exe) = std::env::current_exe() else {
            return String::new();
        };
        let Ok(mut f) = std::fs::File::open(&exe) else {
            return String::new();
        };
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            match std::io::Read::read(&mut f, &mut buf) {
                Ok(0) => break,
                Ok(n) => hasher.update(&buf[..n]),
                Err(_) => return String::new(),
            }
        }
        crate::logic::hex(&hasher.finalize())
    })
}

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

// ---------------------------------------------------------------------------------------------
// Journal : assistant → %LOCALAPPDATA%\Ferrovisor\agent.log, service →
// %ProgramData%\Ferrovisor\service.log ; rotation simple à 1 Mio (.log.1).

/// Rôle du processus (détermine le fichier journal).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Assistant = 0,
    Service = 1,
}

static ROLE: AtomicU8 = AtomicU8::new(Role::Assistant as u8);

pub(crate) fn set_role(role: Role) {
    ROLE.store(role as u8, Ordering::SeqCst);
}

/// Journal d'un rôle. Le dossier de l'assistant est créé ici ; celui du service est créé et
/// vérifié par le service seul (`prive`), jamais par l'assistant.
pub(crate) fn log_path_for(role: Role) -> Option<PathBuf> {
    match role {
        Role::Assistant => {
            let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Ferrovisor");
            std::fs::create_dir_all(&dir).ok()?;
            Some(dir.join("agent.log"))
        }
        Role::Service => Some(crate::prive::racine().join("service.log")),
    }
}

/// Journal du processus courant.
pub(crate) fn log_path() -> Option<&'static PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        if ROLE.load(Ordering::SeqCst) != Role::Service as u8 {
            return log_path_for(Role::Assistant);
        }
        // Jamais de journal dans un dossier non sûr.
        crate::prive::preparer_racine().ok()?;
        log_path_for(Role::Service)
    })
    .as_ref()
}

pub(crate) fn log(level: &str, msg: &str) {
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
// Transport : tube nommé vers le service (une ligne JSON par message, même protocole que le
// port virtio-série).

fn current_link() -> &'static Mutex<Option<Arc<Io>>> {
    static P: Mutex<Option<Arc<Io>>> = Mutex::new(None);
    &P
}

static OUTBOX: OnceLock<Mutex<Sender<GuestMessage>>> = OnceLock::new();

pub(crate) fn send(msg: GuestMessage) {
    if let Some(tx) = OUTBOX.get() {
        let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(msg);
    }
}

pub(crate) fn send_log(level: LogLevel, text: &str) {
    send(GuestMessage::Log {
        level,
        text: text.to_string(),
    });
}

/// Le tube ouvert a-t-il été créé par le service ? Son propriétaire est SYSTEM (ou les
/// Administrateurs pour un agent antérieur), ce qu'un programme de l'utilisateur ne peut imiter.
fn pipe_from_service(h: HANDLE) -> bool {
    crate::prive::sddl_de(h, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION)
        .is_ok_and(|s| proprietaire_sur(&s))
}

/// Ouvre le tube du service. Erreur : code Windows (2 = service absent ou pas prêt, 1307 = tube
/// d'un autre programme).
fn open_pipe() -> Result<Io, u32> {
    let path = wide(PIPE_NAME);
    for _ in 0..2 {
        // SAFETY: chemin terminé par NUL, pas d'attributs de sécurité ni de modèle.
        let h = unsafe {
            CreateFileW(
                path.as_ptr(),
                PIPE_CLIENT_ACCESS,
                0,
                null(),
                OPEN_EXISTING,
                // Le serveur peut nous identifier, jamais agir à notre place.
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        };
        if h != INVALID_HANDLE_VALUE {
            let io = Io(h);
            return if pipe_from_service(h) {
                Ok(io)
            } else {
                Err(1307)
            };
        }
        // SAFETY: lecture du dernier code d'erreur du thread.
        let err = unsafe { GetLastError() };
        if err != 231 {
            return Err(err);
        }
        // ERROR_PIPE_BUSY : le service prépare l'instance suivante.
        // SAFETY: chemin terminé par NUL.
        unsafe { WaitNamedPipeW(path.as_ptr(), 2000) };
    }
    Err(231)
}

fn writer_thread(rx: Receiver<GuestMessage>) {
    let ev = Event::new();
    for msg in rx {
        let link = current_link()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(link) = link else { continue };
        match encode(&msg) {
            Ok(line) => {
                if let Err(e) = write_all(&link, &ev, line.as_bytes(), WRITE_TIMEOUT) {
                    log(
                        "WARN",
                        &format!("écriture vers le service impossible (code {e})"),
                    );
                }
            }
            Err(e) => log("WARN", &format!("message non envoyé : {e}")),
        }
    }
}

fn connection_thread() {
    let mut last_err = None;
    loop {
        match open_pipe() {
            Ok(io) => {
                log("INFO", "connecté au service");
                last_err = None;
                let io = Arc::new(io);
                *current_link().lock().unwrap_or_else(|e| e.into_inner()) = Some(io.clone());
                send(hello());
                crate::export::reannounce();
                let end = read_lines(&io, &|| false, handle_line, |e| {
                    log("WARN", &format!("ligne ignorée : {e}"))
                });
                *current_link().lock().unwrap_or_else(|e| e.into_inner()) = None;
                log("INFO", &format!("liaison avec le service fermée ({end:?})"));
            }
            Err(e) => {
                if last_err != Some(e) {
                    log(
                        "INFO",
                        &format!(
                            "service injoignable (code {e}), nouvelle tentative toutes les 2 s"
                        ),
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

/// `Hello` de l'assistant : l'utilisateur est celui de la session.
fn hello() -> GuestMessage {
    // SAFETY: tampon et longueur valides pour GetUserNameW.
    let user = unsafe {
        let mut user = [0u16; 257];
        let mut ulen = user.len() as u32;
        if GetUserNameW(user.as_mut_ptr(), &mut ulen) != 0 {
            String::from_utf16_lossy(&user[..(ulen as usize).saturating_sub(1)])
        } else {
            String::new()
        }
    };
    hello_for(user)
}

/// `Hello` pour l'utilisateur `user` (le service y met l'utilisateur de la console).
pub(crate) fn hello_for(user: String) -> GuestMessage {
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
        GuestMessage::Hello {
            agent_version: AGENT_VERSION.to_string(),
            os_version: format!(
                "{}.{}.{}",
                vi.dwMajorVersion, vi.dwMinorVersion, vi.dwBuildNumber
            ),
            hostname,
            user,
            agent_build: agent_build().to_string(),
            os: "windows".to_string(),
            features: vec![fv_agent_proto::FEATURE_SCREENS.into()],
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Résolution.

fn new_devmode() -> DEVMODEW {
    // SAFETY: DEVMODEW est une structure de données brutes ; dmSize est renseigné ensuite.
    let mut dm: DEVMODEW = unsafe { zeroed() };
    dm.dmSize = size_of::<DEVMODEW>() as u16;
    dm
}

/// Mode d'affichage courant, s'il est lisible.
pub(crate) fn current_mode() -> Option<DEVMODEW> {
    current_mode_of(null())
}

/// Mode courant d'un écran donné par son nom GDI (`\\\\.\\DISPLAY1`), terminé par NUL.
pub(crate) fn mode_of(gdi_name: &str) -> Option<DEVMODEW> {
    current_mode_of(wide(gdi_name).as_ptr())
}

fn current_mode_of(name: *const u16) -> Option<DEVMODEW> {
    let mut dm = new_devmode();
    // SAFETY: `dm` est initialisé avec sa taille.
    (unsafe { EnumDisplaySettingsW(name, ENUM_CURRENT_SETTINGS, &mut dm) } != 0).then_some(dm)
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

/// Applique `width`×`height`, dans cet ordre :
/// 1. le mode personnalisé du pilote viogpudo (escape, puis `SetDisplayConfig`), seule voie qui
///    accepte une taille libre avec ce pilote d'affichage seul ;
/// 2. `ChangeDisplaySettingsExW` avec une taille arbitraire (mode courant dont on change
///    largeur et hauteur) ;
/// 3. un mode listé par le pilote.
///
/// Renvoie `(ok, largeur effective, hauteur effective, message)` ; le message détaille la voie
/// qui a fonctionné, ou les échecs de chacune.
pub(crate) fn apply_resolution(width: u32, height: u32) -> (bool, u32, u32, String) {
    let Some(cur) = current_mode() else {
        return (false, 0, 0, "mode d'affichage courant illisible".into());
    };
    let (cw, ch) = (cur.dmPelsWidth, cur.dmPelsHeight);
    if (cw, ch) == (width, height) {
        return (true, cw, ch, String::new());
    }
    let effective = || current_mode().map_or((cw, ch), |m| (m.dmPelsWidth, m.dmPelsHeight));
    let mut notes: Vec<String> = Vec::new();

    // 1. Pilote viogpudo.
    match crate::viogpu::set_resolution(width, height) {
        Ok(()) => {
            let (aw, ah) = effective();
            if (aw, ah) == (width, height) {
                return (true, aw, ah, "via viogpudo".into());
            }
            notes.push(format!(
                "viogpudo : appliqué sans effet (en vigueur {aw}×{ah})"
            ));
        }
        Err(e) => notes.push(format!("viogpudo : {e}")),
    }

    // 2. Taille arbitraire par les API GDI.
    let mut custom = cur;
    custom.dmPelsWidth = width;
    custom.dmPelsHeight = height;
    custom.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
    match test_then_apply(&custom) {
        Ok(()) => {
            let (aw, ah) = effective();
            if (aw, ah) == (width, height) {
                return (true, aw, ah, "via ChangeDisplaySettingsEx".into());
            }
            notes.push(format!(
                "ChangeDisplaySettingsEx : accepté sans effet (en vigueur {aw}×{ah})"
            ));
        }
        Err(code) => notes.push(format!(
            "ChangeDisplaySettingsEx (taille libre) : code {code} ({})",
            disp_change_name(code)
        )),
    }

    // 3. Mode listé par le pilote (même profondeur, fréquence la plus proche).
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
    match best {
        Some(mut dm) => {
            dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY;
            if let Err(code) = test_then_apply(&dm) {
                notes.push(format!(
                    "mode listé : code {code} ({})",
                    disp_change_name(code)
                ));
            }
        }
        None => notes.push("mode listé : la taille n'est pas dans la liste du pilote".into()),
    }

    let (aw, ah) = effective();
    if (aw, ah) == (width, height) {
        (true, aw, ah, "via un mode listé".into())
    } else {
        (false, aw, ah, notes.join(" ; "))
    }
}

/// Nom d'un code de retour de `ChangeDisplaySettingsExW`.
fn disp_change_name(code: i32) -> &'static str {
    match code {
        0 => "DISP_CHANGE_SUCCESSFUL",
        1 => "DISP_CHANGE_RESTART",
        -1 => "DISP_CHANGE_FAILED",
        -2 => "DISP_CHANGE_BADMODE",
        -3 => "DISP_CHANGE_NOTUPDATED",
        -4 => "DISP_CHANGE_BADFLAGS",
        -5 => "DISP_CHANGE_BADPARAM",
        -6 => "DISP_CHANGE_BADDUALVIEW",
        _ => "code inconnu",
    }
}

fn do_set_resolution(width: u32, height: u32) {
    let (ok, w, h, message) = match current_mode() {
        // Changer la taille maintenant reprendrait l'écran au jeu ; l'hôte redemandera.
        Some(m) if game_running() => (
            false,
            m.dmPelsWidth,
            m.dmPelsHeight,
            "un programme occupe tout l'écran".into(),
        ),
        _ => apply_resolution(width, height),
    };
    log(
        "INFO",
        &format!("résolution {width}x{height} : ok={ok} (effective {w}x{h}) {message}"),
    );
    if !ok {
        send_log(
            LogLevel::Warn,
            &format!("résolution {width}x{height} refusée : {message}"),
        );
    }
    send(GuestMessage::ResolutionResult {
        ok,
        width: w,
        height: h,
        message,
    });
}

// Types non documentés de DisplayConfigGet/SetDeviceInfo (méthode des outils « SetDpi »).
// Toutes les valeurs sont relatives à l'échelle *recommandée* par Windows pour l'écran, qui
// est l'indice 0 : `min_rel` = -(indice de la recommandée dans DPI_STEPS), `cur_rel` = échelle
// choisie par l'utilisateur, `max_rel` = plus grand cran permis (limité par la résolution).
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

/// Adaptateur et identifiant de source de l'écran principal (à défaut, du premier chemin actif).
pub(crate) fn primary_source() -> Option<(LUID, u32)> {
    sources().map(|(main, _)| main)
}

/// Source de l'écran principal, puis celles des autres écrans allumés.
#[allow(clippy::type_complexity)]
fn sources() -> Option<((LUID, u32), Vec<(LUID, u32)>)> {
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
        paths.truncate(np as usize);
        // Nom GDI de l'écran principal.
        let mut primary = None;
        let mut i = 0;
        loop {
            let mut dd: DISPLAY_DEVICEW = zeroed();
            dd.cb = size_of::<DISPLAY_DEVICEW>() as u32;
            if EnumDisplayDevicesW(null(), i, &mut dd, 0) == 0 {
                break;
            }
            i += 1;
            if dd.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0 {
                primary = Some(crate::viogpu::from_wide(&dd.DeviceName));
                break;
            }
        }
        let chosen = primary
            .and_then(|name| {
                paths.iter().find(|p| {
                    crate::viogpu::source_gdi_name(p.sourceInfo.adapterId, p.sourceInfo.id)
                        .as_deref()
                        == Some(name.as_str())
                })
            })
            .unwrap_or(&paths[0]);
        let id = |p: &DISPLAYCONFIG_PATH_INFO| (p.sourceInfo.adapterId, p.sourceInfo.id);
        let others = paths.iter().filter(|p| !std::ptr::eq(*p, chosen));
        Some((id(chosen), others.map(id).collect()))
    }
}

/// Lit `(min_rel, cur_rel, max_rel)` (type -3) pour la source donnée.
pub(crate) fn dpi_get(adapter: LUID, id: u32) -> Result<(i32, i32, i32), String> {
    // SAFETY: paquet repr(C) initialisé, `size` correspond à la structure passée.
    unsafe {
        let mut get: DpiScaleGet = zeroed();
        get.header.r#type = DEVICE_INFO_GET_DPI_SCALE;
        get.header.size = size_of::<DpiScaleGet>() as u32;
        get.header.adapterId = adapter;
        get.header.id = id;
        let r = DisplayConfigGetDeviceInfo(&mut get.header);
        if r != 0 {
            return Err(format!(
                "DisplayConfigGetDeviceInfo(DPI, type -3) a échoué (code {r})"
            ));
        }
        Ok((get.min_rel, get.cur_rel, get.max_rel))
    }
}

/// Applique l'échelle relative `rel` (type -4).
fn dpi_set(adapter: LUID, id: u32, rel: i32) -> Result<(), String> {
    // SAFETY: paquet repr(C) initialisé, `size` correspond à la structure passée.
    unsafe {
        let mut set: DpiScaleSet = zeroed();
        set.header.r#type = DEVICE_INFO_SET_DPI_SCALE;
        set.header.size = size_of::<DpiScaleSet>() as u32;
        set.header.adapterId = adapter;
        set.header.id = id;
        set.scale_rel = rel;
        let r = DisplayConfigSetDeviceInfo(&set.header);
        if r != 0 {
            return Err(format!(
                "DisplayConfigSetDeviceInfo(DPI, type -4) a échoué (code {r})"
            ));
        }
        Ok(())
    }
}

/// Applique la mise à l'échelle `percent` (arrondie au cran le plus proche) puis relit
/// l'échelle réellement en vigueur (Windows borne selon la résolution). Renvoie
/// `(pourcentage demandé arrondi, pourcentage en vigueur)` ou un message d'erreur.
fn apply_display_scale(percent: u32) -> Result<(u32, u32), String> {
    let (main, others) = sources().ok_or("aucun écran actif (QueryDisplayConfig)")?;
    for (adapter, id) in others {
        if let Err(e) = scale_source(adapter, id, percent) {
            log("WARN", &format!("échelle d'un écran supplémentaire : {e}"));
        }
    }
    scale_source(main.0, main.1, percent)
}

/// Redonne aux écrans l'échelle voulue par l'hôte, après un changement de taille de l'un d'eux.
pub(crate) fn rescale_screens() {
    let desired = DESIRED_SCALE.load(Ordering::Relaxed);
    if desired != 0 {
        let _ = apply_display_scale(desired);
    }
}

fn scale_source(adapter: LUID, id: u32, percent: u32) -> Result<(u32, u32), String> {
    let (min_rel, cur_rel, max_rel) = dpi_get(adapter, id)?;
    // minScaleRel = -(indice de l'échelle recommandée) : il doit rester dans la table.
    let recommended = -min_rel;
    if !(0..crate::logic::DPI_STEPS.len() as i32).contains(&recommended) {
        return Err(format!(
            "valeurs d'échelle incohérentes (min {min_rel}, courante {cur_rel}, max {max_rel})"
        ));
    }
    let target = dpi_index(percent);
    let wanted = crate::logic::DPI_STEPS[target];
    let rel = dpi_relative(target, recommended, min_rel, max_rel);
    if rel != cur_rel {
        dpi_set(adapter, id, rel)?;
    }
    // Relecture : c'est la valeur en vigueur qui fait foi.
    let effective = match dpi_get(adapter, id) {
        Ok((mn, cur, mx)) => dpi_triplet(mn, cur, mx).map(|t| t.1),
        Err(_) => None,
    }
    .unwrap_or_else(|| dpi_percent(recommended, rel));
    Ok((wanted, effective))
}

/// Échelle voulue par l'hôte (0 : aucune) et dernière résolution vue, pour la réappliquer quand
/// la résolution change (l'échelle est stockée relativement à la recommandée, qui dépend de la
/// résolution).
static DESIRED_SCALE: AtomicU32 = AtomicU32::new(0);
static LAST_MODE: Mutex<(u32, u32)> = Mutex::new((0, 0));
const SCALE_TIMER_ID: usize = 1;
const SCALE_TIMER_MS: u32 = 1000;
/// Taille vue au passage précédent et pas encore traitée (largeur << 32 | hauteur ; 0 : aucune).
static PENDING_MODE: AtomicU64 = AtomicU64::new(0);

fn do_set_display_scale(percent: u32) {
    DESIRED_SCALE.store(percent, Ordering::Relaxed);
    if let Some(m) = current_mode() {
        *LAST_MODE.lock().unwrap_or_else(|e| e.into_inner()) = (m.dmPelsWidth, m.dmPelsHeight);
    }
    let (ok, p) = match apply_display_scale(percent) {
        Ok((wanted, effective)) => {
            if effective != wanted {
                let msg = format!(
                    "échelle {percent} % : Windows n'accepte que {effective} % à cette résolution"
                );
                log("WARN", &msg);
                send_log(LogLevel::Warn, &msg);
            }
            (effective == wanted, effective)
        }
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

/// Un programme occupe-t-il tout l'écran (jeu en plein écran exclusif, diaporama…) ? Changer l'échelle
/// à ce moment lui reprendrait l'écran : le jeu perdrait sa carte graphique et s'arrêterait.
pub(crate) fn screen_busy() -> bool {
    matches!(
        notification_state(),
        QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE
    )
}

/// Un jeu a-t-il pris l'écran pour lui seul (plein écran exclusif) ?
fn game_running() -> bool {
    notification_state() == QUNS_RUNNING_D3D_FULL_SCREEN
}

/// État annoncé par Windows ; 0 s'il est illisible.
fn notification_state() -> i32 {
    let mut state = 0;
    // SAFETY : `state` est une variable locale valide pendant l'appel.
    if unsafe { SHQueryUserNotificationState(&mut state) } < 0 {
        return 0;
    }
    state
}

/// Appelé périodiquement : si la résolution a changé depuis la dernière demande d'échelle,
/// réapplique l'échelle voulue (sans réponse à l'hôte). La nouvelle taille doit être la même deux fois
/// de suite, et aucun programme en plein écran : un jeu change souvent de taille juste avant.
fn rescale_if_mode_changed() {
    let desired = DESIRED_SCALE.load(Ordering::Relaxed);
    if desired == 0 {
        return;
    }
    let Some(m) = current_mode() else { return };
    let now = (m.dmPelsWidth, m.dmPelsHeight);
    {
        let mut last = LAST_MODE.lock().unwrap_or_else(|e| e.into_inner());
        if *last == now {
            PENDING_MODE.store(0, Ordering::Relaxed);
            return;
        }
        let key = u64::from(now.0) << 32 | u64::from(now.1);
        if PENDING_MODE.swap(key, Ordering::Relaxed) != key || screen_busy() {
            return;
        }
        *last = now;
    }
    match apply_display_scale(desired) {
        Ok((_, eff)) => log(
            "INFO",
            &format!(
                "résolution passée à {}x{} : échelle {desired} % réappliquée (effective {eff} %)",
                now.0, now.1
            ),
        ),
        Err(e) => log(
            "WARN",
            &format!("réapplication de l'échelle {desired} % : {e}"),
        ),
    }
}

// ---------------------------------------------------------------------------------------------
// Presse-papiers (thread de la fenêtre).

static WINDOW: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static INBOX: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static GUARD: Mutex<EchoGuard> = Mutex::new(EchoGuard::new());
/// Fichiers de l'hôte à placer dans le presse-papiers (déjà validés) : `(id, chemins UNC)`.
static FILES_INBOX: Mutex<VecDeque<(String, Vec<String>)>> = Mutex::new(VecDeque::new());

/// Travail d'affichage : sérialisé sur un fil dédié (les appels graphiques peuvent durer, et ne
/// doivent jamais bloquer la lecture du tube).
enum DisplayJob {
    Resolution(u32, u32),
    Scale(u32),
}

static DISPLAY_TX: OnceLock<Mutex<Sender<DisplayJob>>> = OnceLock::new();

fn display_worker(rx: Receiver<DisplayJob>) {
    for job in rx {
        match job {
            DisplayJob::Resolution(w, h) => do_set_resolution(w, h),
            DisplayJob::Scale(p) => do_set_display_scale(p),
        }
    }
}

fn queue_display(job: DisplayJob) {
    if let Some(tx) = DISPLAY_TX.get() {
        let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(job);
    }
}

/// Diagnostic de la session, sur son propre fil (sections avec délai).
fn spawn_diagnose() {
    let spawned = std::thread::Builder::new()
        .name("fv-diagnose".into())
        .spawn(|| {
            let text = crate::diag::report_assistant();
            let text = truncate_to_fit(&text).unwrap_or(text);
            send(GuestMessage::Diagnostics { text });
        });
    if let Err(e) = spawned {
        log("ERROR", &format!("fil de diagnostic impossible : {e}"));
        send_log(LogLevel::Error, &format!("diagnostic impossible : {e}"));
    }
}

/// Traite une ligne du service. Rien ici ne bloque : tout ce qui peut durer part sur un fil.
fn handle_line(line: &str) {
    match decode::<HostMessage>(line) {
        Ok(HostMessage::Hello { host_version }) => {
            log("INFO", &format!("hôte Ferrovisor {host_version}"));
            send(hello());
            crate::export::reannounce();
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
        Ok(HostMessage::SetResolution { width, height }) => {
            queue_display(DisplayJob::Resolution(width, height))
        }
        Ok(HostMessage::PointerAt {
            screen,
            x,
            y,
            width,
            height,
        }) => crate::viogpu::pointer_at(screen, (x, y), (width, height)),
        Ok(HostMessage::SetDisplayScale { percent }) => queue_display(DisplayJob::Scale(percent)),
        Ok(HostMessage::Shutdown { .. }) => log("WARN", "arrêt reçu : traité par le service"),
        Ok(HostMessage::MountShare {
            unc,
            user,
            password,
            letter,
            label,
        }) => crate::share::spawn_mount(unc, user, password, letter, label),
        Ok(HostMessage::UnmountShare { letter }) => crate::share::spawn_unmount(letter),
        Ok(HostMessage::MountTransfer {
            unc,
            user,
            password,
        }) => crate::share::spawn_mount_transfer(unc, user, password),
        Ok(HostMessage::DropFiles { id, x, y, paths }) => {
            crate::dragdrop::queue_drop(id, x, y, paths)
        }
        Ok(HostMessage::ExportFiles { id, source }) => crate::export::queue_export(id, source),
        Ok(HostMessage::ExportCancel { id }) => crate::export::cancel_export(&id),
        Ok(HostMessage::DragProbe { seq, x, y }) => crate::dragtarget::probe(seq, x, y),
        Ok(HostMessage::DragFinish { seq, dropped }) => crate::dragtarget::finish(seq, dropped),
        Ok(HostMessage::ClipboardPutFiles { id, paths }) => spawn_put_files(id, paths),
        Ok(HostMessage::Diagnose) => spawn_diagnose(),
        Ok(
            m @ (HostMessage::Coherence { .. }
            | HostMessage::WindowActivate { .. }
            | HostMessage::WindowClose { .. }
            | HostMessage::WindowMinimize { .. }
            | HostMessage::WindowRestore { .. }
            | HostMessage::ListWindows
            | HostMessage::StartMenu
            | HostMessage::LaunchApp { .. }),
        ) => {
            crate::coherence::handle(&m);
        }
        Ok(HostMessage::TestStreamFile { name, size }) => {
            crate::export::make_test_stream_file(name, size)
        }
        Ok(HostMessage::Exec { .. }) => {
            log("WARN", "exec reçu par l'assistant : traité par le service")
        }
        // `Info` : demande de l'agent Linux ; ignorée ici (l'hôte se rabat sur le `Hello`).
        Ok(HostMessage::Info) => {}
        // Réglage de l'assistant Linux : sans objet sous Windows (l'hôte applique le sien).
        Ok(HostMessage::ClipboardSharing { .. }) => {}
        // Messages propres à l'agent Linux (16e) : sans objet sous Windows.
        Ok(
            HostMessage::MountFolder { .. }
            | HostMessage::MountVirtiofs { .. }
            | HostMessage::MountTransferVirtiofs { .. }
            | HostMessage::UnmountFolder { .. }
            | HostMessage::FetchFiles { .. }
            | HostMessage::SetIdentity { .. }
            | HostMessage::SyncClock { .. },
        ) => {}
        Ok(HostMessage::GpuDriverFile { .. } | HostMessage::GpuDriver { .. }) => log(
            "WARN",
            "pilote 3D reçu par l'assistant : traité par le service",
        ),
        Ok(HostMessage::UpdateAgentChunk { .. } | HostMessage::UpdateAgentCommit { .. }) => log(
            "WARN",
            "mise à jour reçue par l'assistant : traitée par le service",
        ),
        Err(e) => log("WARN", &format!("message du service ignoré : {e}")),
    }
}

/// Copier-coller Mac → Windows : valide les chemins (uniquement le dépôt `id` du partage de
/// transfert), vérifie la connexion au partage (hors du fil de la fenêtre : peut durer), puis
/// confie l'écriture du presse-papiers au fil de la fenêtre.
fn spawn_put_files(id: String, paths: Vec<String>) {
    log(
        "INFO",
        &format!(
            "presse-papiers de fichiers {id} : {} élément(s)",
            paths.len()
        ),
    );
    let spawned = std::thread::Builder::new()
        .name("fv-clip-put".into())
        .spawn(move || {
            let checked = crate::share::transfer_unc()
                .ok_or_else(|| "partage de transfert non connecté".to_string())
                .and_then(|unc| crate::logic::validate_drop_paths(&unc, &id, &paths))
                .and_then(|()| crate::share::ensure_transfer(&paths[0]));
            match checked {
                Ok(()) => {
                    FILES_INBOX
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_back((id.clone(), paths));
                    let hwnd = WINDOW.load(Ordering::Acquire);
                    if hwnd.is_null() {
                        send(GuestMessage::ClipboardPutResult {
                            id,
                            ok: false,
                            message: "fenêtre du presse-papiers absente".into(),
                        });
                    } else {
                        // SAFETY: PostMessageW est utilisable depuis n'importe quel thread.
                        unsafe { PostMessageW(hwnd, WM_CLIPBOARD_PUT_FILES, 0, 0) };
                    }
                }
                Err(message) => {
                    log(
                        "WARN",
                        &format!("presse-papiers de fichiers {id} : {message}"),
                    );
                    send(GuestMessage::ClipboardPutResult {
                        id,
                        ok: false,
                        message,
                    });
                }
            }
        });
    if let Err(e) = spawned {
        log(
            "ERROR",
            &format!("fil du presse-papiers de fichiers impossible : {e}"),
        );
    }
}

/// Chemins de `CF_HDROP` dans le presse-papiers (déjà ouvert par l'appelant).
unsafe fn read_clipboard_files() -> Option<Vec<String>> {
    if IsClipboardFormatAvailable(CF_HDROP as u32) == 0 {
        return None;
    }
    let h = GetClipboardData(CF_HDROP as u32);
    if h.is_null() {
        return None;
    }
    let size = GlobalSize(h);
    let p = GlobalLock(h) as *const u8;
    if p.is_null() || size == 0 {
        return None;
    }
    let bytes = std::slice::from_raw_parts(p, size).to_vec();
    GlobalUnlock(h);
    match crate::logic::parse_dropfiles(&bytes) {
        Ok(paths) if !paths.is_empty() => Some(paths),
        Ok(_) => None,
        Err(e) => {
            log("WARN", &format!("CF_HDROP illisible : {e}"));
            None
        }
    }
}

/// Place des fichiers dans le presse-papiers (`CF_HDROP` + « Preferred DropEffect » = copie).
unsafe fn write_clipboard_files(hwnd: HWND, id: &str, paths: &[String]) {
    let result = (|| -> Result<(), String> {
        let alloc = |bytes: &[u8]| -> Result<*mut c_void, String> {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
            if h.is_null() {
                return Err("GlobalAlloc a échoué".into());
            }
            let p = GlobalLock(h) as *mut u8;
            if p.is_null() {
                GlobalFree(h);
                return Err("GlobalLock a échoué".into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            GlobalUnlock(h);
            Ok(h)
        };
        let hdrop = alloc(&crate::logic::build_dropfiles(paths))?;
        let effect_name = wide("Preferred DropEffect");
        let effect_fmt = RegisterClipboardFormatW(effect_name.as_ptr());
        let heffect = alloc(&1u32.to_le_bytes())?;
        if !open_clipboard(hwnd) {
            GlobalFree(hdrop);
            GlobalFree(heffect);
            return Err("presse-papiers occupé".into());
        }
        EmptyClipboard();
        let mut err = None;
        if SetClipboardData(CF_HDROP as u32, hdrop).is_null() {
            GlobalFree(hdrop);
            err = Some("SetClipboardData(CF_HDROP) a échoué");
        }
        if SetClipboardData(effect_fmt, heffect).is_null() {
            GlobalFree(heffect);
        }
        CloseClipboard();
        GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_own_write(GetClipboardSequenceNumber());
        err.map_or(Ok(()), |e| Err(e.to_string()))
    })();
    let (ok, message) = match result {
        Ok(()) => (true, String::new()),
        Err(m) => (false, m),
    };
    log(
        if ok { "INFO" } else { "WARN" },
        &format!("presse-papiers de fichiers {id} : ok={ok} {message}"),
    );
    send(GuestMessage::ClipboardPutResult {
        id: id.to_string(),
        ok,
        message,
    });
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
            if forward && open_clipboard(hwnd) {
                // Des fichiers copiés (CF_HDROP) : annoncés à l'hôte, qui ne les demande qu'au
                // collage dans le Finder. Pas de texte dans ce cas (l'Explorateur n'en met pas).
                let files = read_clipboard_files();
                CloseClipboard();
                match files {
                    Some(paths) => {
                        crate::export::clipboard_has_files(seq, paths, false);
                        return 0;
                    }
                    None => crate::export::clipboard_without_files(seq),
                }
            }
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
        WM_CLIPBOARD_INITIAL => {
            // Fichiers déjà copiés avant le démarrage de l'assistant (ou de l'agent mis à jour).
            if open_clipboard(hwnd) {
                let files = read_clipboard_files();
                CloseClipboard();
                if let Some(paths) = files {
                    crate::export::adopt_clipboard_files(GetClipboardSequenceNumber(), paths);
                }
            }
            0
        }
        WM_CLIPBOARD_PUT_FILES => {
            loop {
                let next = FILES_INBOX
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pop_front();
                let Some((id, paths)) = next else { break };
                write_clipboard_files(hwnd, &id, &paths);
            }
            0
        }
        WM_TIMER if wp == SCALE_TIMER_ID => {
            rescale_if_mode_changed();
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
    set_role(Role::Assistant);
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
    // Processus sans fenêtre visible : être « per-monitor v2 » rend GetDpiForSystem fiable
    // (le diagnostic le rapporte) sans effet sur le reste.
    // SAFETY: appel sans pointeur ; l'échec (déjà défini) est sans conséquence.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    log(
        "INFO",
        &format!(
            "fv-agent {AGENT_VERSION} démarré (assistant de session), empreinte {}",
            agent_build()
        ),
    );
    std::panic::set_hook(Box::new(|info| log("ERROR", &format!("panique : {info}"))));

    let (tx, rx) = channel();
    let _ = OUTBOX.set(Mutex::new(tx));
    std::thread::spawn(move || writer_thread(rx));
    // Avant toute connexion à l'hôte : restaure d'abord un état de Cohérence laissé par un
    // assistant précédent (tué, ou Windows redémarré en Cohérence).
    crate::coherence::start();
    let (dtx, drx) = channel();
    let _ = DISPLAY_TX.set(Mutex::new(dtx));
    std::thread::spawn(move || display_worker(drx));
    std::thread::spawn(connection_thread);
    std::thread::spawn(crate::viogpu::follow_driver_size);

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
        SetTimer(hwnd, SCALE_TIMER_ID, SCALE_TIMER_MS, None);
        if AddClipboardFormatListener(hwnd) == 0 {
            log("ERROR", "AddClipboardFormatListener a échoué");
        }
        // Des textes ont pu arriver avant la création de la fenêtre.
        PostMessageW(hwnd, WM_CLIPBOARD_SET, 0, 0);
        PostMessageW(hwnd, WM_CLIPBOARD_INITIAL, 0, 0);
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    log("INFO", "fv-agent terminé");
}
