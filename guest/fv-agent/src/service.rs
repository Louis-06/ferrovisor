//! Service Windows `FerrovisorAgent` (compte LocalSystem, démarrage automatique) : possède le
//! port virtio-série, que le pilote vioserial réserve aux administrateurs et à SYSTEM, et relaie
//! les messages vers l'assistant de session par le tube nommé `\\.\pipe\FerrovisorAgent`.
//!
//! Le service traite lui-même `Ping`, `Hello` (sans assistant), `Shutdown` et la partie système
//! de `Diagnose` ; tout le reste part vers l'assistant, ou reçoit un échec explicite s'il est
//! absent (voir `logic::route_host_message`). Rien ne bloque le fil de lecture du port : les
//! tâches longues (diagnostic, arrêt) ont leur fil.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use fv_agent_proto::{
    decode, encode, truncate_to_fit, GuestMessage, HostMessage, LogLevel, PORT_NAME,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, FALSE, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, CreateRestrictedToken, DuplicateTokenEx, GetTokenInformation,
    LookupPrivilegeValueW, SecurityImpersonation, SetTokenInformation, TokenElevationType,
    TokenElevationTypeFull, TokenLinkedToken, TokenPrimary, TokenSessionId, DISABLE_MAX_PRIVILEGE,
    SECURITY_ATTRIBUTES, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_LINKED_TOKEN,
    TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    GetNamedPipeClientSessionId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_sys::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW, WTSQueryUserToken,
    WTSUserName,
};
use windows_sys::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
    SERVICE_ACCEPT_SESSIONCHANGE, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP,
    SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SESSIONCHANGE, SERVICE_CONTROL_SHUTDOWN,
    SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STOPPED,
    SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
};
use windows_sys::Win32::System::Shutdown::{
    ExitWindowsEx, EWX_POWEROFF, EWX_REBOOT, EWX_SHUTDOWN, SHTDN_REASON_FLAG_PLANNED,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcess,
    OpenProcessToken, QueryFullProcessImageNameW, SetEvent, TerminateProcess, WaitForSingleObject,
    CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    STARTUPINFOW,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::diag::report_service;
use crate::io::{read_lines, write_all, Event, Io, ReadEnd};
use crate::logic::{
    allowed_from_assistant, launch_due, login_size_verdict, merge_diagnostics, route_host_message,
    same_folder, session_event_wants_launch, Action, DIAG_ASSISTANT_TIMEOUT, LOGIN_SIZE_ARG,
    LOGIN_SIZE_NO_3D, LOGIN_SIZE_TRIES, PIPE_NAME, PIPE_SDDL, SERVICE_NAME,
};
use crate::win::{agent_build, hello_for, log, set_role, wide, Role};

const NO_ERROR: u32 = 0;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
const STILL_ACTIVE: u32 = 259;
const NO_SESSION: u32 = 0xFFFF_FFFF;
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const ASSISTANT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const ASSISTANT_QUEUE: usize = 256;

static STOP: AtomicBool = AtomicBool::new(false);
/// Fil de `service_main`, réveillé à la demande d'arrêt.
static MAIN_THREAD: OnceLock<std::thread::Thread> = OnceLock::new();
static STATUS_HANDLE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static STATE: AtomicU32 = AtomicU32::new(SERVICE_START_PENDING);
static LAUNCH_EVENT: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static LAUNCH_REQUESTED: AtomicBool = AtomicBool::new(false);
static THREADS: AtomicU32 = AtomicU32::new(0);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn stopping() -> bool {
    STOP.load(Ordering::SeqCst)
}

// ---------------------------------------------------------------------------------------------
// État partagé : port virtio-série, assistant connecté.

static OUTBOX: OnceLock<Mutex<Sender<String>>> = OnceLock::new();
static PORT: Mutex<Option<Arc<Io>>> = Mutex::new(None);
static DIAG_WAIT: Mutex<Option<Sender<String>>> = Mutex::new(None);

struct Assistant {
    id: u64,
    /// Session Windows de l'assistant : ce qui vient du Mac ne va qu'à celle de la console.
    session: u32,
    io: Arc<Io>,
    tx: SyncSender<String>,
    closing: Arc<AtomicBool>,
}

impl Assistant {
    fn drop_connection(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.io.cancel();
    }
}

static ASSISTANT: Mutex<Option<Assistant>> = Mutex::new(None);

fn assistant_connected() -> bool {
    lock(&ASSISTANT).is_some()
}

/// Message vers l'hôte (mis en file ; l'écriture se fait sur le fil du port).
fn send_port(msg: GuestMessage) {
    match encode(&msg) {
        Ok(line) => {
            if let Some(tx) = OUTBOX.get() {
                let _ = lock(tx).send(line);
            }
        }
        Err(e) => log("WARN", &format!("message non envoyé : {e}")),
    }
}

fn send_log(level: LogLevel, text: &str) {
    send_port(GuestMessage::Log {
        level,
        text: text.to_string(),
    });
}

/// Transmet une ligne à l'assistant. `false` s'il n'y en a pas (ou s'il est trop lent : il est
/// alors déconnecté).
fn forward_to_assistant(line: &str) -> bool {
    let mut guard = lock(&ASSISTANT);
    let Some(a) = guard.as_ref() else {
        return false;
    };
    // SAFETY: appel sans argument.
    if a.session != unsafe { WTSGetActiveConsoleSessionId() } {
        log(
            "INFO",
            "changement d'utilisateur : ancien assistant déconnecté",
        );
        a.drop_connection();
        *guard = None;
        return false;
    }
    match a.tx.try_send(format!("{line}\n")) {
        Ok(()) => true,
        Err(_) => {
            log("WARN", "assistant injoignable ou trop lent : déconnecté");
            a.drop_connection();
            *guard = None;
            false
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Port virtio-série.

fn open_port() -> Result<Io, u32> {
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
        Ok(Io(h))
    }
}

fn port_writer(rx: Receiver<String>) {
    let ev = Event::new();
    for line in rx {
        let port = lock(&PORT).clone();
        let Some(port) = port else { continue };
        if let Err(e) = write_all(&port, &ev, line.as_bytes(), WRITE_TIMEOUT) {
            log(
                "WARN",
                &format!("écriture sur le port impossible (code {e})"),
            );
        }
    }
}

fn port_thread() {
    let mut last_err = None;
    while !stopping() {
        match open_port() {
            Ok(port) => {
                log("INFO", "port virtio-série ouvert");
                last_err = None;
                let port = Arc::new(port);
                *lock(&PORT) = Some(port.clone());
                send_port(service_hello());
                // Un assistant déjà connecté complète le Hello (utilisateur de la session).
                if let Ok(line) = encode(&HostMessage::Hello {
                    host_version: "service".into(),
                }) {
                    forward_to_assistant(line.trim_end());
                }
                let end = read_lines(&port, &stopping, handle_host_line, |e| {
                    log("WARN", &format!("ligne ignorée : {e}"))
                });
                *lock(&PORT) = None;
                log("INFO", &format!("port virtio-série fermé ({end:?})"));
                if end == ReadEnd::Stopped {
                    break;
                }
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
        sleep_unless_stopping(Duration::from_secs(2));
    }
}

/// Donne le pilote 2D aux cartes des écrans supplémentaires. Windows peut leur remettre le pilote 3D à tout moment (première
/// détection, mise à jour du pilote) : vérifié tant que le service tourne, si la VM en a au démarrage.
fn screens_thread() {
    if !crate::screens::present() {
        return;
    }
    while !stopping() {
        crate::screens::assign_drivers();
        sleep_unless_stopping(Duration::from_secs(10));
    }
}

fn sleep_unless_stopping(total: Duration) {
    let start = Instant::now();
    while !stopping() && start.elapsed() < total {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Nom du message pour le journal (jamais son contenu : `MountShare` porte un mot de passe).
fn kind(msg: &HostMessage) -> &'static str {
    match msg {
        HostMessage::Hello { .. } => "hello",
        HostMessage::Ping { .. } => "ping",
        HostMessage::ClipboardSet { .. } => "clipboard_set",
        HostMessage::SetResolution { .. } => "set_resolution",
        HostMessage::SetDisplayScale { .. } => "set_display_scale",
        HostMessage::Shutdown { .. } => "shutdown",
        HostMessage::Diagnose => "diagnose",
        HostMessage::MountShare { .. } => "mount_share",
        HostMessage::UnmountShare { .. } => "unmount_share",
        HostMessage::MountTransfer { .. } => "mount_transfer",
        HostMessage::DropFiles { .. } => "drop_files",
        HostMessage::ExportFiles { .. } => "export_files",
        HostMessage::ExportCancel { .. } => "export_cancel",
        HostMessage::DragProbe { .. } => "drag_probe",
        HostMessage::DragFinish { .. } => "drag_finish",
        HostMessage::ClipboardPutFiles { .. } => "clipboard_put_files",
        HostMessage::TestStreamFile { .. } => "test_stream_file",
        HostMessage::UpdateAgentChunk { .. } => "update_agent_chunk",
        HostMessage::UpdateAgentCommit { .. } => "update_agent_commit",
        HostMessage::Coherence { .. } => "coherence",
        HostMessage::WindowActivate { .. } => "window_activate",
        HostMessage::WindowClose { .. } => "window_close",
        HostMessage::WindowMinimize { .. } => "window_minimize",
        HostMessage::WindowRestore { .. } => "window_restore",
        HostMessage::PointerAt { .. } => "pointer_at",
        HostMessage::ListWindows => "list_windows",
        HostMessage::StartMenu => "start_menu",
        HostMessage::LaunchApp { .. } => "launch_app",
        HostMessage::Exec { .. } => "exec",
        HostMessage::GpuDriverFile { .. } => "gpu_driver_file",
        HostMessage::GpuDriver { .. } => "gpu_driver",
        HostMessage::Info => "info",
        HostMessage::ClipboardSharing { .. } => "clipboard_sharing",
        HostMessage::MountFolder { .. } => "mount_folder",
        HostMessage::MountVirtiofs { .. } => "mount_virtiofs",
        HostMessage::MountTransferVirtiofs { .. } => "mount_transfer_virtiofs",
        HostMessage::UnmountFolder { .. } => "unmount_folder",
        HostMessage::FetchFiles { .. } => "fetch_files",
        HostMessage::SetIdentity { .. } => "set_identity",
        HostMessage::SyncClock { .. } => "sync_clock",
    }
}

/// Une ligne de l'hôte. Rien ici ne bloque : tout est mis en file ou confié à un fil.
fn handle_host_line(line: &str) {
    let msg = match decode::<HostMessage>(line) {
        Ok(m) => m,
        Err(e) => {
            log("WARN", &format!("message de l'hôte ignoré : {e}"));
            return;
        }
    };
    // Les morceaux de mise à jour (une quarantaine de lignes) ne sont pas journalisés un à un.
    if !matches!(
        msg,
        HostMessage::Ping { .. }
            | HostMessage::Hello { .. }
            | HostMessage::UpdateAgentChunk { .. }
            | HostMessage::GpuDriverFile { .. }
            | HostMessage::PointerAt { .. }
            | HostMessage::Coherence { enabled: true, .. }
    ) {
        log("INFO", &format!("hôte → {}", kind(&msg)));
    }
    let mut assistant = assistant_connected();
    loop {
        let mut retry = false;
        for action in route_host_message(&msg, assistant) {
            match action {
                Action::Reply(m) => send_port(m),
                Action::Forward => {
                    if !forward_to_assistant(line) {
                        // L'assistant vient de disparaître : échec explicite plutôt que silence.
                        assistant = false;
                        retry = true;
                        break;
                    }
                }
                Action::ServiceHello => send_port(service_hello()),
                Action::Shutdown { reboot } => spawn("fv-shutdown", move || do_shutdown(reboot)),
                Action::Diagnose => spawn("fv-diagnose", diagnose_job),
                Action::Update => crate::update::handle(&msg, send_port),
                Action::Exec => crate::exec::handle(&msg, send_port),
                Action::SyncClock { unix_ms } => sync_clock(unix_ms),
                Action::Identity => crate::identity::handle(&msg, send_port),
                Action::GpuDriver => crate::gpudriver::handle(&msg, send_port),
            }
        }
        if !retry {
            break;
        }
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        log("ERROR", &format!("fil « {name} » impossible : {e}"));
        send_log(LogLevel::Error, &format!("{name} : fil impossible ({e})"));
    }
}

/// Diagnostic : partie système ici (sections avec délai), partie session par l'assistant.
fn diagnose_job() {
    let (tx, rx) = channel();
    *lock(&DIAG_WAIT) = Some(tx);
    let asked = match encode(&HostMessage::Diagnose) {
        Ok(line) => forward_to_assistant(line.trim_end()),
        Err(_) => false,
    };
    let started = Instant::now();
    let service = report_service();
    let assistant: Result<String, &str> = if asked {
        match rx.recv_timeout(DIAG_ASSISTANT_TIMEOUT.saturating_sub(started.elapsed())) {
            Ok(t) => Ok(t),
            Err(RecvTimeoutError::Timeout) => Err("l'assistant n'a pas répondu à temps"),
            Err(RecvTimeoutError::Disconnected) => {
                Err("assistant déconnecté pendant le diagnostic")
            }
        }
    } else {
        Err("aucun assistant connecté dans la session de l'utilisateur")
    };
    *lock(&DIAG_WAIT) = None;
    let text = merge_diagnostics(&service, assistant.as_deref().map_err(|e| *e));
    let text = truncate_to_fit(&text).unwrap_or(text);
    send_port(GuestMessage::Diagnostics { text });
}

/// `Hello` du service : l'utilisateur est celui de la session console, s'il y en a une.
fn service_hello() -> GuestMessage {
    hello_for(console_user().unwrap_or_default())
}

fn console_user() -> Option<String> {
    // SAFETY: appels WTS standard ; le tampon renvoyé est libéré par WTSFreeMemory.
    unsafe {
        let sid = WTSGetActiveConsoleSessionId();
        if sid == NO_SESSION {
            return None;
        }
        let mut buf: *mut u16 = null_mut();
        let mut bytes = 0u32;
        if WTSQuerySessionInformationW(null_mut(), sid, WTSUserName, &mut buf, &mut bytes) == 0 {
            return None;
        }
        let mut n = 0;
        while *buf.add(n) != 0 {
            n += 1;
        }
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(buf, n));
        WTSFreeMemory(buf.cast());
        (!name.is_empty()).then_some(name)
    }
}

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

// ---------------------------------------------------------------------------------------------
// Tube nommé : un assistant à la fois, le plus récent remplace l'ancien.

/// Une ligne de l'assistant (messages `GuestMessage`) vers l'hôte.
fn handle_assistant_line(line: &str) {
    match decode::<GuestMessage>(line) {
        Ok(GuestMessage::Diagnostics { text }) => {
            if let Some(tx) = lock(&DIAG_WAIT).take() {
                let _ = tx.send(text);
            } else {
                send_port(GuestMessage::Diagnostics { text });
            }
        }
        Ok(m) if allowed_from_assistant(&m) => send_port(m),
        Ok(_) => log(
            "WARN",
            "message réservé au service, reçu de l'assistant : ignoré",
        ),
        Err(e) => log("WARN", &format!("message de l'assistant ignoré : {e}")),
    }
}

fn attach_assistant(io: Io, session: u32) {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let io = Arc::new(io);
    let closing = Arc::new(AtomicBool::new(false));
    let (tx, rx) = sync_channel::<String>(ASSISTANT_QUEUE);
    {
        let mut cur = lock(&ASSISTANT);
        if let Some(old) = cur.take() {
            log("INFO", "nouvel assistant : l'ancien est déconnecté");
            old.drop_connection();
        }
        *cur = Some(Assistant {
            id,
            session,
            io: io.clone(),
            tx,
            closing: closing.clone(),
        });
    }
    log("INFO", &format!("assistant connecté (session {session})"));
    send_log(
        LogLevel::Info,
        &format!("assistant de session connecté (session {session})"),
    );
    THREADS.fetch_add(2, Ordering::SeqCst);
    {
        let (io, closing) = (io.clone(), closing.clone());
        spawn("fv-assistant-w", move || {
            let ev = Event::new();
            for line in rx {
                if write_all(&io, &ev, line.as_bytes(), ASSISTANT_WRITE_TIMEOUT).is_err() {
                    closing.store(true, Ordering::SeqCst);
                    io.cancel();
                    break;
                }
            }
            THREADS.fetch_sub(1, Ordering::SeqCst);
        });
    }
    spawn("fv-assistant-r", move || {
        let end = read_lines(
            &io,
            &|| stopping() || closing.load(Ordering::SeqCst),
            handle_assistant_line,
            |e| log("WARN", &format!("ligne de l'assistant ignorée : {e}")),
        );
        {
            let mut cur = lock(&ASSISTANT);
            if cur.as_ref().is_some_and(|a| a.id == id) {
                *cur = None;
            }
        }
        // SAFETY: handle de tube valide (tenu par `io`).
        unsafe { DisconnectNamedPipe(io.0) };
        log("INFO", &format!("assistant déconnecté ({end:?})"));
        THREADS.fetch_sub(1, Ordering::SeqCst);
    });
}

struct SecurityDescriptor(*mut c_void);
impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        // SAFETY: descripteur alloué par ConvertStringSecurityDescriptor…, à libérer par LocalFree.
        unsafe { LocalFree(self.0) };
    }
}

fn pipe_security() -> Option<SecurityDescriptor> {
    let sddl = wide(PIPE_SDDL);
    let mut sd: *mut c_void = null_mut();
    // SAFETY: chaîne terminée par NUL ; `sd` reçoit un descripteur à libérer par LocalFree.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        )
    };
    (ok != 0).then_some(SecurityDescriptor(sd))
}

/// Attend une connexion sur l'instance `pipe` ; `Ok(false)` si le service s'arrête.
fn wait_for_client(pipe: HANDLE, ev: &Event) -> Result<bool, u32> {
    // SAFETY: `ov` reste valide jusqu'à la fin de l'opération (attendue ou annulée).
    unsafe {
        let mut ov: OVERLAPPED = zeroed();
        ov.hEvent = ev.0;
        if ConnectNamedPipe(pipe, &mut ov) != 0 {
            return Ok(true);
        }
        match GetLastError() {
            ERROR_PIPE_CONNECTED => Ok(true),
            ERROR_IO_PENDING => loop {
                if WaitForSingleObject(ev.0, 500) == WAIT_OBJECT_0 {
                    let mut n = 0;
                    return if GetOverlappedResult(pipe, &ov, &mut n, FALSE) != 0 {
                        Ok(true)
                    } else {
                        Err(GetLastError())
                    };
                }
                if stopping() {
                    CancelIoEx(pipe, &ov);
                    let mut n = 0;
                    GetOverlappedResult(pipe, &ov, &mut n, 1);
                    return Ok(false);
                }
            },
            e => Err(e),
        }
    }
}

/// Le programme client du tube est-il dans le dossier de l'agent ? Le dossier et non le fichier :
/// une mise à jour renomme l'ancien exécutable pendant qu'il tourne encore.
fn client_is_agent(pipe: HANDLE) -> bool {
    let mut pid = 0u32;
    let mut buf = [0u16; 1040];
    let mut n = buf.len() as u32;
    // SAFETY: tube connecté, tampons de la taille annoncée ; le processus est refermé par `Handle`.
    let ok = unsafe {
        if GetNamedPipeClientProcessId(pipe, &mut pid) == 0 {
            return false;
        }
        let p = Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid));
        !p.0.is_null() && QueryFullProcessImageNameW(p.0, 0, buf.as_mut_ptr(), &mut n) != 0
    };
    let Ok(own) = std::env::current_exe() else {
        return false;
    };
    ok && same_folder(
        &String::from_utf16_lossy(&buf[..n as usize]),
        &own.to_string_lossy(),
    )
}

fn pipe_thread() {
    let Some(sd) = pipe_security() else {
        // SAFETY: lecture du dernier code d'erreur du thread.
        let e = unsafe { GetLastError() };
        log(
            "ERROR",
            &format!("ACL du tube impossible (code {e}) : pas d'assistant"),
        );
        return;
    };
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: 0,
    };
    let name = wide(PIPE_NAME);
    let ev = Event::new();
    let mut first = true;
    let mut last_err = 0;
    // Instance refusée ou en erreur : réutilisée, pour que le nom du tube reste toujours à nous.
    let mut spare: Option<Io> = None;
    while !stopping() {
        let flags = PIPE_ACCESS_DUPLEX
            | FILE_FLAG_OVERLAPPED
            | if first {
                FILE_FLAG_FIRST_PIPE_INSTANCE
            } else {
                0
            };
        let io = match spare.take() {
            Some(io) => io,
            None => {
                // SAFETY: nom terminé par NUL ; attributs de sécurité valides pendant l'appel.
                let h = unsafe {
                    CreateNamedPipeW(
                        name.as_ptr(),
                        flags,
                        PIPE_TYPE_BYTE
                            | PIPE_READMODE_BYTE
                            | PIPE_WAIT
                            | PIPE_REJECT_REMOTE_CLIENTS,
                        PIPE_UNLIMITED_INSTANCES,
                        64 * 1024,
                        64 * 1024,
                        0,
                        &sa,
                    )
                };
                if h == INVALID_HANDLE_VALUE {
                    // SAFETY: lecture du dernier code d'erreur du thread.
                    let e = unsafe { GetLastError() };
                    if e != last_err {
                        log("ERROR", &format!("création du tube impossible (code {e})"));
                        last_err = e;
                    }
                    sleep_unless_stopping(Duration::from_secs(2));
                    continue;
                }
                first = false;
                Io(h)
            }
        };
        let h = io.0;
        match wait_for_client(h, &ev) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => {
                log("WARN", &format!("connexion au tube : code {e}"));
                // SAFETY: handle de tube valide.
                unsafe { DisconnectNamedPipe(h) };
                spare = Some(io);
                sleep_unless_stopping(Duration::from_millis(500));
                continue;
            }
        }
        let mut session = 0u32;
        // SAFETY: tube connecté ; `session` reçoit l'identifiant de session du client.
        let known = unsafe { GetNamedPipeClientSessionId(h, &mut session) } != 0;
        // SAFETY: appel sans argument.
        let console = unsafe { WTSGetActiveConsoleSessionId() };
        // Seule la session de la console peut être l'assistant : un autre utilisateur interactif
        // ne doit pas pouvoir se faire passer pour lui (le tube est ouvert aux « IU »).
        // Son programme doit venir du dossier de l'agent : ce qui passe ici (presse-papiers, accès au
        // partage de transfert) n'est pas pour un autre programme de la session.
        if !known || session != console || !client_is_agent(h) {
            log(
                "WARN",
                &format!("connexion refusée (session {session}, console {console})"),
            );
            // SAFETY: handle de tube valide.
            unsafe { DisconnectNamedPipe(h) };
            spare = Some(io);
            continue;
        }
        attach_assistant(io, session);
    }
    if let Some(a) = lock(&ASSISTANT).take() {
        a.drop_connection();
    }
}

// ---------------------------------------------------------------------------------------------
// Lancement de l'assistant dans la session de l'utilisateur.

struct Child {
    process: HANDLE,
    session: u32,
}

impl Child {
    fn alive(&self) -> bool {
        let mut code = 0u32;
        // SAFETY: handle de processus valide tant que `self` vit.
        unsafe { GetExitCodeProcess(self.process, &mut code) != 0 && code == STILL_ACTIVE }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        // SAFETY: handle obtenu de CreateProcessAsUserW, fermé ici seulement.
        unsafe { CloseHandle(self.process) };
    }
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: handle possédé, fermé ici seulement.
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// Jeton primaire non élevé de l'utilisateur de la session : `WTSQueryUserToken` renvoie le
/// jeton élevé d'un administrateur, on prend alors son jeton lié (filtré par l'UAC).
fn unelevated_token(user: &Handle) -> Result<Handle, String> {
    // SAFETY: tampons de la taille annoncée ; handles refermés par `Handle`.
    unsafe {
        let mut elevation = 0i32;
        let mut ret = 0u32;
        let known = GetTokenInformation(
            user.0,
            TokenElevationType,
            (&mut elevation as *mut i32).cast(),
            size_of::<i32>() as u32,
            &mut ret,
        ) != 0;
        let linked;
        let source = if known && elevation == TokenElevationTypeFull {
            let mut lt = TOKEN_LINKED_TOKEN {
                LinkedToken: null_mut(),
            };
            if GetTokenInformation(
                user.0,
                TokenLinkedToken,
                (&mut lt as *mut TOKEN_LINKED_TOKEN).cast(),
                size_of::<TOKEN_LINKED_TOKEN>() as u32,
                &mut ret,
            ) == 0
            {
                return Err(format!(
                    "jeton lié illisible (code {}) : l'assistant ne sera pas lancé élevé",
                    GetLastError()
                ));
            }
            linked = Handle(lt.LinkedToken);
            linked.0
        } else {
            user.0
        };
        let mut primary: HANDLE = null_mut();
        if DuplicateTokenEx(
            source,
            MAXIMUM_ALLOWED,
            null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut primary,
        ) == 0
        {
            return Err(format!("DuplicateTokenEx : code {}", GetLastError()));
        }
        Ok(Handle(primary))
    }
}

fn launch_assistant() -> Result<Child, String> {
    // SAFETY: appels de lancement standard ; chaque ressource est libérée avant de sortir.
    unsafe {
        let session = WTSGetActiveConsoleSessionId();
        if session == NO_SESSION {
            return Err("aucune session console".into());
        }
        let mut raw: HANDLE = null_mut();
        if WTSQueryUserToken(session, &mut raw) == 0 {
            return Err(format!(
                "aucun utilisateur connecté dans la session {session} (code {})",
                GetLastError()
            ));
        }
        let user = Handle(raw);
        let token = unelevated_token(&user)?;
        let mut env: *mut c_void = null_mut();
        if CreateEnvironmentBlock(&mut env, token.0, FALSE) == 0 {
            return Err(format!("CreateEnvironmentBlock : code {}", GetLastError()));
        }
        let mut exe = vec![0u16; 1024];
        let n = GetModuleFileNameW(null_mut(), exe.as_mut_ptr(), exe.len() as u32) as usize;
        if n == 0 || n >= exe.len() {
            DestroyEnvironmentBlock(env);
            return Err("chemin de l'exécutable illisible".into());
        }
        let mut cmd: Vec<u16> = std::iter::once(b'"' as u16)
            .chain(exe[..n].iter().copied())
            .chain([b'"' as u16, 0])
            .collect();
        let mut desktop = wide(r"winsta0\default");
        let mut si: STARTUPINFOW = zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = desktop.as_mut_ptr();
        let mut pi: PROCESS_INFORMATION = zeroed();
        let ok = CreateProcessAsUserW(
            token.0,
            null(),
            cmd.as_mut_ptr(),
            null(),
            null(),
            FALSE,
            CREATE_UNICODE_ENVIRONMENT,
            env,
            null(),
            &si,
            &mut pi,
        );
        let err = GetLastError();
        DestroyEnvironmentBlock(env);
        if ok == 0 {
            return Err(format!("CreateProcessAsUserW : code {err}"));
        }
        CloseHandle(pi.hThread);
        Ok(Child {
            process: pi.hProcess,
            session,
        })
    }
}

/// Lance `fv-agent.exe --taille-connexion` sur le bureau Winlogon de la session `session`, attend sa fin (10 s au
/// plus) et rend son code de sortie. Le bureau de connexion n'est ouvert qu'à SYSTEM : le processus garde ce compte
/// mais TOUS ses privilèges sont retirés (`DISABLE_MAX_PRIVILEGE`), il ne reçoit aucune donnée et n'hérite de rien.
fn run_login_size(session: u32) -> Result<i32, String> {
    // SAFETY: appels de lancement standard ; chaque handle est fermé par `Handle` ou `Child`.
    unsafe {
        let code = |what: &str| format!("{what} : code {}", GetLastError());
        let mut raw: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), MAXIMUM_ALLOWED, &mut raw) == 0 {
            return Err(code("OpenProcessToken"));
        }
        let own = Handle(raw);
        let mut raw: HANDLE = null_mut();
        if DuplicateTokenEx(
            own.0,
            MAXIMUM_ALLOWED,
            null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut raw,
        ) == 0
        {
            return Err(code("DuplicateTokenEx"));
        }
        let copy = Handle(raw);
        if SetTokenInformation(
            copy.0,
            TokenSessionId,
            (&session as *const u32).cast(),
            size_of::<u32>() as u32,
        ) == 0
        {
            return Err(code("SetTokenInformation"));
        }
        let mut raw: HANDLE = null_mut();
        if CreateRestrictedToken(
            copy.0,
            DISABLE_MAX_PRIVILEGE,
            0,
            null(),
            0,
            null(),
            0,
            null(),
            &mut raw,
        ) == 0
        {
            return Err(code("CreateRestrictedToken"));
        }
        let token = Handle(raw);
        let mut exe = vec![0u16; 1024];
        let n = GetModuleFileNameW(null_mut(), exe.as_mut_ptr(), exe.len() as u32) as usize;
        if n == 0 || n >= exe.len() {
            return Err("chemin de l'exécutable illisible".into());
        }
        let mut cmd: Vec<u16> = std::iter::once(b'"' as u16)
            .chain(exe[..n].iter().copied())
            .chain("\" ".encode_utf16())
            .chain(wide(LOGIN_SIZE_ARG))
            .collect();
        let mut desktop = wide(r"winsta0\winlogon");
        let mut si: STARTUPINFOW = zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = desktop.as_mut_ptr();
        let mut pi: PROCESS_INFORMATION = zeroed();
        // Nom de programme explicite : aucune recherche de chemin.
        if CreateProcessAsUserW(
            token.0,
            exe.as_ptr(),
            cmd.as_mut_ptr(),
            null(),
            null(),
            FALSE,
            0,
            null(),
            null(),
            &si,
            &mut pi,
        ) == 0
        {
            return Err(code("CreateProcessAsUserW"));
        }
        CloseHandle(pi.hThread);
        let child = Child {
            process: pi.hProcess,
            session,
        };
        if WaitForSingleObject(child.process, 10_000) != WAIT_OBJECT_0 {
            TerminateProcess(child.process, 1);
            return Err("pas de réponse en 10 s".into());
        }
        let mut exit = 0u32;
        if GetExitCodeProcess(child.process, &mut exit) == 0 {
            return Err(code("GetExitCodeProcess"));
        }
        Ok(exit as i32)
    }
}

/// Écran de connexion (personne n'est connecté à la console) : met Windows à la taille demandée par l'hôte, ce que
/// l'assistant de session ne peut faire qu'après l'ouverture. Quelques essais par passage sur cet écran, puis plus
/// rien jusqu'à la prochaine fermeture de session.
fn login_size_thread() {
    let mut tries = 0u32;
    while !stopping() {
        // SAFETY: appel sans argument.
        let console = unsafe { WTSGetActiveConsoleSessionId() };
        if console_user().is_some() {
            tries = 0;
        } else if console != NO_SESSION && console != 0 && tries < LOGIN_SIZE_TRIES {
            tries += 1;
            match run_login_size(console) {
                Ok(c) => {
                    log(
                        "INFO",
                        &format!("taille de l'écran de connexion : code {c} (essai {tries})"),
                    );
                    if c == LOGIN_SIZE_NO_3D {
                        return;
                    }
                    if login_size_verdict(c) {
                        tries = LOGIN_SIZE_TRIES;
                    }
                }
                Err(e) => log(
                    "WARN",
                    &format!("taille de l'écran de connexion : {e} (essai {tries})"),
                ),
            }
        }
        sleep_unless_stopping(Duration::from_secs(2));
    }
}

fn request_launch() {
    LAUNCH_REQUESTED.store(true, Ordering::SeqCst);
    let ev = LAUNCH_EVENT.load(Ordering::SeqCst);
    if !ev.is_null() {
        // SAFETY: événement créé par le service, jamais fermé avant la fin du processus.
        unsafe { SetEvent(ev) };
    }
}

fn launcher_thread() {
    let mut child: Option<Child> = None;
    let mut last: Option<Instant> = None;
    let mut last_err = String::new();
    while !stopping() {
        let forced = LAUNCH_REQUESTED.swap(false, Ordering::SeqCst);
        // SAFETY: appel sans argument.
        let console = unsafe { WTSGetActiveConsoleSessionId() };
        if child
            .as_ref()
            .is_some_and(|c| !c.alive() || c.session != console)
        {
            child = None;
        }
        if launch_due(
            assistant_connected(),
            child.is_some(),
            last.map(|t| t.elapsed()),
            forced,
        ) {
            last = Some(Instant::now());
            match launch_assistant() {
                Ok(c) => {
                    log(
                        "INFO",
                        &format!("assistant lancé dans la session {}", c.session),
                    );
                    last_err.clear();
                    child = Some(c);
                }
                Err(e) => {
                    if e != last_err {
                        log("INFO", &format!("assistant non lancé : {e}"));
                        last_err = e;
                    }
                }
            }
        }
        let ev = LAUNCH_EVENT.load(Ordering::SeqCst);
        // SAFETY: événement valide (voir `request_launch`).
        unsafe { WaitForSingleObject(ev, 3000) };
    }
}

// ---------------------------------------------------------------------------------------------
// Gestionnaire de services.

fn set_status(state: u32, accepted: u32, checkpoint: u32, wait_hint: u32) {
    STATE.store(state, Ordering::SeqCst);
    let h = STATUS_HANDLE.load(Ordering::SeqCst);
    if h.is_null() {
        return;
    }
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: accepted,
        dwWin32ExitCode: NO_ERROR,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: checkpoint,
        dwWaitHint: wait_hint,
    };
    // SAFETY: handle de statut obtenu de RegisterServiceCtrlHandlerExW ; structure initialisée.
    unsafe { SetServiceStatus(h, &st) };
}

const ACCEPTED: u32 = SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE;

unsafe extern "system" fn ctrl_handler(
    control: u32,
    event_type: u32,
    _data: *mut c_void,
    _ctx: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            set_status(SERVICE_STOP_PENDING, 0, 1, 8000);
            STOP.store(true, Ordering::SeqCst);
            if let Some(main) = MAIN_THREAD.get() {
                main.unpark();
            }
            request_launch();
            NO_ERROR
        }
        SERVICE_CONTROL_SESSIONCHANGE => {
            if session_event_wants_launch(event_type) {
                request_launch();
            }
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => {
            let st = STATE.load(Ordering::SeqCst);
            set_status(st, if st == SERVICE_RUNNING { ACCEPTED } else { 0 }, 0, 0);
            NO_ERROR
        }
        _ => 120, // ERROR_CALL_NOT_IMPLEMENTED
    }
}

fn spawn_counted(name: &str, f: fn()) {
    THREADS.fetch_add(1, Ordering::SeqCst);
    spawn(name, move || {
        f();
        THREADS.fetch_sub(1, Ordering::SeqCst);
    });
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    // Avant l'enregistrement du gestionnaire : un arrêt demandé trouve le fil à réveiller.
    let _ = MAIN_THREAD.set(std::thread::current());
    let name = wide(SERVICE_NAME);
    let h = RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(ctrl_handler), null());
    if h.is_null() {
        log(
            "ERROR",
            &format!("RegisterServiceCtrlHandlerExW : code {}", GetLastError()),
        );
        return;
    }
    STATUS_HANDLE.store(h, Ordering::SeqCst);
    set_status(SERVICE_START_PENDING, 0, 1, 5000);
    log(
        "INFO",
        &format!(
            "service fv-agent {} démarré, empreinte {}",
            env!("CARGO_PKG_VERSION"),
            agent_build()
        ),
    );
    crate::update::cleanup_after_update();
    crate::power::keep_display_on();

    LAUNCH_EVENT.store(CreateEventW(null(), 0, 0, null()), Ordering::SeqCst);
    let (tx, rx) = channel::<String>();
    let _ = OUTBOX.set(Mutex::new(tx));
    spawn("fv-port-w", move || port_writer(rx));
    spawn_counted("fv-port", port_thread);
    spawn_counted("fv-pipe", pipe_thread);
    spawn_counted("fv-launcher", launcher_thread);
    spawn_counted("fv-connexion", login_size_thread);
    spawn_counted("fv-ecrans", screens_thread);
    request_launch();
    set_status(SERVICE_RUNNING, ACCEPTED, 0, 0);

    // Un réveil intempestif repasse par le test ; une demande d'arrêt antérieure à l'attente
    // la fait revenir aussitôt.
    while !stopping() {
        std::thread::park();
    }
    // Les fils s'arrêtent seuls (lectures par pas de 250 ms) : attente bornée.
    let t = Instant::now();
    while THREADS.load(Ordering::SeqCst) > 0 && t.elapsed() < Duration::from_secs(4) {
        set_status(SERVICE_STOP_PENDING, 0, 2, 4000);
        std::thread::sleep(Duration::from_millis(100));
    }
    log("INFO", "service arrêté");
    set_status(SERVICE_STOPPED, 0, 0, 0);
}

/// Point d'entrée de `fv-agent.exe --service`.
pub fn run() {
    set_role(Role::Service);
    // Dossier de données sûr avant la première ligne de journal.
    // En cas d'échec, pas de journal (il est dans ce dossier) ; les opérations du pilote 3D
    // rediront l'erreur.
    if let Ok(notes) = crate::prive::preparer_racine() {
        notes.iter().for_each(|n| log("WARN", n));
    }
    // Empreinte de l'exécutable au lancement, avant toute mise à jour éventuelle.
    let _ = agent_build();
    std::panic::set_hook(Box::new(|info| log("ERROR", &format!("panique : {info}"))));
    let mut name = wide(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: null_mut(),
            lpServiceProc: None,
        },
    ];
    // SAFETY: table terminée par une entrée nulle, valide pendant tout l'appel (qui ne rend la
    // main qu'à l'arrêt du service).
    let ok = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
    if ok == 0 {
        // SAFETY: lecture du dernier code d'erreur du thread.
        let e = unsafe { GetLastError() };
        log(
            "ERROR",
            &format!(
                "StartServiceCtrlDispatcherW : code {e}{}",
                if e == 1063 {
                    " (lancé hors du gestionnaire de services : utilisez « sc start FerrovisorAgent »)"
                } else {
                    ""
                }
            ),
        );
        std::process::exit(1);
    }
}

/// Remet l'horloge de Windows à l'heure du Mac après une pause ou une reprise (elle n'a pas avancé
/// pendant l'absence). Écart de moins d'une seconde : rien à faire.
fn sync_clock(unix_ms: u64) {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::SystemInformation::SetSystemTime;
    use windows_sys::Win32::System::Time::FileTimeToSystemTime;
    let local_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i128);
    let diff = i128::from(unix_ms) - local_ms;
    if diff.abs() < 1000 {
        return;
    }
    // FILETIME : centaines de nanosecondes depuis 1601.
    let ticks = unix_ms
        .saturating_add(11_644_473_600_000)
        .saturating_mul(10_000);
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: structure de sortie simple, remplie par l'appel suivant.
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    // SAFETY: deux pointeurs valides ; Windows ne les conserve pas.
    let ok = unsafe { FileTimeToSystemTime(&ft, &mut st) != 0 && SetSystemTime(&st) != 0 };
    if ok {
        log(
            "INFO",
            &format!("horloge remise à l'heure du Mac (écart {} s)", diff / 1000),
        );
    } else {
        log("WARN", "horloge : réglage refusé par Windows");
    }
}
