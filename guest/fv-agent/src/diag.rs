//! Rapport de diagnostic de l'affichage (réponse à `Diagnose`) : tout ce qu'il faut pour
//! comprendre pourquoi la résolution de Windows ne suit pas la fenêtre de l'hôte.

use std::fmt::Write as _;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_INSUFFICIENT_BUFFER, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayDevicesW, EnumDisplaySettingsW, DEVMODEW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ACTIVE,
    DISPLAY_DEVICE_PRIMARY_DEVICE,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceConfigW, QueryServiceStatusEx,
    QUERY_SERVICE_CONFIGW, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_QUERY_CONFIG,
    SERVICE_QUERY_STATUS, SERVICE_STATUS_PROCESS,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, OpenEventW, EVENT_MODIFY_STATE};
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;

use crate::logic::{
    dpi_triplet, format_modes, run_sections, service_state_name, start_type_name, tail_lines,
    unique_modes, DiagSection, DIAG_SECTION_TIMEOUT,
};
use crate::viogpu::{candidates, from_wide};
use crate::win::{current_mode, dpi_get, log_path, log_path_for, primary_source, wide, Role};

const AGENT_LOG_LINES: usize = 80;
const OTHER_LOG_LINES: usize = 40;
/// On ne relit que la fin des journaux (ils peuvent grossir).
const LOG_TAIL_BYTES: u64 = 64 * 1024;

fn sec(title: &'static str, f: fn(&mut String)) -> DiagSection {
    (
        title,
        Box::new(move || {
            let mut s = String::new();
            f(&mut s);
            s
        }),
    )
}

/// Rapport de l'assistant (session de l'utilisateur) : affichage, pilote viogpudo, DPI, journaux.
/// Chaque section tourne sur son fil avec un délai : un appel système bloquant est signalé
/// (« délai dépassé ») au lieu de bloquer tout le diagnostic.
pub fn report_assistant() -> String {
    let mut out = format!(
        "Assistant fv-agent {} : diagnostic de l'affichage\n",
        env!("CARGO_PKG_VERSION")
    );
    out.push_str(&run_sections(
        vec![
            sec("Mode d'affichage", section_display),
            sec(
                "Adaptateurs d'affichage (EnumDisplayDevicesW)",
                section_adapters,
            ),
            sec("Pilote viogpudo (D3DKMTEscape)", section_viogpu),
            sec("Échelle DPI", section_dpi),
            sec("Journaux de la session", section_logs_assistant),
        ],
        DIAG_SECTION_TIMEOUT,
    ));
    out
}

/// Rapport du service (session 0, LocalSystem) : service vgpusrv, processus, journaux système.
pub fn report_service() -> String {
    let mut out = format!(
        "Service fv-agent {} (session 0)\n",
        env!("CARGO_PKG_VERSION")
    );
    out.push_str(&run_sections(
        vec![
            sec("Service vgpusrv", section_service),
            sec(
                "Processus viogpuap.exe, vgpusrv.exe et fv-agent.exe",
                section_processes,
            ),
            sec("Journaux du service", section_logs_service),
        ],
        DIAG_SECTION_TIMEOUT,
    ));
    out
}

// ---------------------------------------------------------------------------------------------

fn new_devmode() -> DEVMODEW {
    // SAFETY: DEVMODEW est une structure de données brutes ; dmSize est renseigné ensuite.
    let mut dm: DEVMODEW = unsafe { zeroed() };
    dm.dmSize = size_of::<DEVMODEW>() as u16;
    dm
}

fn section_display(out: &mut String) {
    match current_mode() {
        Some(m) => {
            let _ = writeln!(
                out,
                "Mode courant (ENUM_CURRENT_SETTINGS) : {}×{}, {} bits, {} Hz",
                m.dmPelsWidth, m.dmPelsHeight, m.dmBitsPerPel, m.dmDisplayFrequency
            );
        }
        None => {
            let _ = writeln!(
                out,
                "Mode courant : illisible (EnumDisplaySettingsW a échoué)"
            );
        }
    }
    let mut modes = Vec::new();
    let mut i = 0;
    loop {
        let mut dm = new_devmode();
        // SAFETY: `dm` est initialisé avec sa taille.
        if unsafe { EnumDisplaySettingsW(null(), i, &mut dm) } == 0 {
            break;
        }
        i += 1;
        modes.push((dm.dmPelsWidth, dm.dmPelsHeight));
    }
    let uniq = unique_modes(&modes);
    let _ = writeln!(
        out,
        "Modes énumérés : {} entrées, {} tailles distinctes",
        modes.len(),
        uniq.len()
    );
    let _ = writeln!(out, "  {}", format_modes(&uniq));
    let max = uniq.iter().map(|&(w, h)| u64::from(w) * u64::from(h)).max();
    if let Some(px) = max {
        let _ = writeln!(
            out,
            "  (plus grand mode listé : {px} pixels = {:.1} Mio à 32 bits)",
            px as f64 * 4.0 / 1_048_576.0
        );
    }
}

fn section_adapters(out: &mut String) {
    let mut i = 0;
    loop {
        // SAFETY: structure initialisée à zéro avec sa taille.
        let dd = unsafe {
            let mut dd: DISPLAY_DEVICEW = zeroed();
            dd.cb = size_of::<DISPLAY_DEVICEW>() as u32;
            if EnumDisplayDevicesW(null(), i, &mut dd, 0) == 0 {
                break;
            }
            dd
        };
        i += 1;
        let mut flags = Vec::new();
        if dd.StateFlags & DISPLAY_DEVICE_ACTIVE != 0 {
            flags.push("actif");
        }
        if dd.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0 {
            flags.push("principal");
        }
        let _ = writeln!(
            out,
            "{} : « {} » ({}) [{}]",
            from_wide(&dd.DeviceName),
            from_wide(&dd.DeviceString),
            from_wide(&dd.DeviceID),
            flags.join(", ")
        );
        // Moniteur rattaché.
        // SAFETY: idem ; le nom de l'adaptateur est terminé par NUL.
        let mon = unsafe {
            let mut mon: DISPLAY_DEVICEW = zeroed();
            mon.cb = size_of::<DISPLAY_DEVICEW>() as u32;
            (EnumDisplayDevicesW(dd.DeviceName.as_ptr(), 0, &mut mon, 0) != 0).then_some(mon)
        };
        if let Some(m) = mon {
            let _ = writeln!(
                out,
                "    moniteur : « {} » ({})",
                from_wide(&m.DeviceString),
                from_wide(&m.DeviceID)
            );
        }
    }
    if i == 0 {
        let _ = writeln!(out, "aucun adaptateur");
    }
}

fn section_viogpu(out: &mut String) {
    let cands = candidates();
    if cands.is_empty() {
        let _ = writeln!(
            out,
            "Aucun adaptateur PCI\\VEN_1AF4&DEV_1050 (virtio-gpu) : le pilote viogpudo n'est pas \
             installé ou pas actif. viogpuap/vgpusrv ne peuvent rien faire sans lui."
        );
    }
    for c in &cands {
        let _ = writeln!(
            out,
            "{} : « {} » ({}), {}",
            c.gdi_name,
            c.device_string,
            c.device_id,
            if c.active { "actif" } else { "inactif" }
        );
        match &c.adapter {
            Err(e) => {
                let _ = writeln!(out, "    ouverture : {e}");
            }
            Ok(a) => {
                match a.custom_resolution() {
                    Ok((x, y)) => {
                        let _ = writeln!(
                            out,
                            "    taille personnalisée du pilote (VIOGPU_GET_CUSTOM_RESOLUTION) : \
                             {x}×{y}  <- la taille demandée par l'hôte arrive ici"
                        );
                    }
                    Err(st) => {
                        let _ = writeln!(
                            out,
                            "    VIOGPU_GET_CUSTOM_RESOLUTION refusé (NTSTATUS 0x{:08X}) : pilote \
                             sans l'escape de redimensionnement (trop ancien ?)",
                            st as u32
                        );
                    }
                }
                match a.device_id() {
                    Ok(id) => {
                        let _ = writeln!(out, "    identifiant d'adaptateur du pilote : {id}");
                        event_line(out, id);
                    }
                    Err(st) => {
                        let _ = writeln!(
                            out,
                            "    VIOGPU_GET_DEVICE_ID refusé (NTSTATUS 0x{:08X})",
                            st as u32
                        );
                    }
                }
            }
        }
    }
}

/// Ouvre l'événement `Global\VioGpuResolutionEvent<id>` que viogpuap attend.
fn event_line(out: &mut String, id: u32) {
    let name = wide(&format!(r"Global\VioGpuResolutionEvent{id}"));
    // SAFETY: nom terminé par NUL ; le handle éventuel est fermé aussitôt.
    let (h, err) = unsafe {
        let h = OpenEventW(SYNCHRONIZE | EVENT_MODIFY_STATE, 0, name.as_ptr());
        (h, GetLastError())
    };
    if h.is_null() {
        let _ = writeln!(
            out,
            "    événement Global\\VioGpuResolutionEvent{id} : inaccessible pour l'agent (code {err}\
             ; 5 = accès refusé : normal pour un processus non administrateur, viogpuap est lancé \
             élevé)"
        );
    } else {
        // SAFETY: handle valide renvoyé par OpenEventW.
        unsafe { CloseHandle(h) };
        let _ = writeln!(
            out,
            "    événement Global\\VioGpuResolutionEvent{id} : présent et ouvert par l'agent"
        );
    }
}

// ---------------------------------------------------------------------------------------------

struct ScHandle(*mut core::ffi::c_void);
impl Drop for ScHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: handle de service ou du gestionnaire, fermé uniquement ici.
            unsafe { CloseServiceHandle(self.0) };
        }
    }
}

fn section_service(out: &mut String) {
    // SAFETY: appels SCM classiques ; les handles sont refermés par ScHandle.
    unsafe {
        let scm = ScHandle(OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT));
        if scm.0.is_null() {
            let _ = writeln!(out, "OpenSCManager a échoué (code {})", GetLastError());
            return;
        }
        let name = wide("vgpusrv");
        let svc = ScHandle(OpenServiceW(
            scm.0,
            name.as_ptr(),
            SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG,
        ));
        if svc.0.is_null() {
            let e = GetLastError();
            let _ = writeln!(
                out,
                "Service vgpusrv absent ou inaccessible (OpenService : code {e}{})",
                if e == 1060 {
                    ", ERROR_SERVICE_DOES_NOT_EXIST : non installé"
                } else {
                    ""
                }
            );
            return;
        }
        let mut st: SERVICE_STATUS_PROCESS = zeroed();
        let mut needed = 0u32;
        if QueryServiceStatusEx(
            svc.0,
            SC_STATUS_PROCESS_INFO,
            (&mut st as *mut SERVICE_STATUS_PROCESS).cast(),
            size_of::<SERVICE_STATUS_PROCESS>() as u32,
            &mut needed,
        ) != 0
        {
            let _ = writeln!(
                out,
                "État : {} (code {}), PID {}, code de sortie Win32 {}",
                service_state_name(st.dwCurrentState),
                st.dwCurrentState,
                st.dwProcessId,
                st.dwWin32ExitCode
            );
        } else {
            let _ = writeln!(
                out,
                "QueryServiceStatusEx a échoué (code {})",
                GetLastError()
            );
        }
        // Configuration : tampon aligné sur 8 octets (la structure contient des pointeurs).
        let mut size = 0u32;
        QueryServiceConfigW(svc.0, null_mut(), 0, &mut size);
        if GetLastError() == ERROR_INSUFFICIENT_BUFFER && size > 0 {
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            let cfg = buf.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
            if QueryServiceConfigW(svc.0, cfg, size, &mut size) != 0 {
                let c = &*cfg;
                let path = if c.lpBinaryPathName.is_null() {
                    String::new()
                } else {
                    let mut n = 0;
                    while *c.lpBinaryPathName.add(n) != 0 {
                        n += 1;
                    }
                    String::from_utf16_lossy(std::slice::from_raw_parts(c.lpBinaryPathName, n))
                };
                let _ = writeln!(
                    out,
                    "Démarrage : {} (code {}) ; chemin : {path}",
                    start_type_name(c.dwStartType),
                    c.dwStartType
                );
            } else {
                let _ = writeln!(
                    out,
                    "QueryServiceConfigW a échoué (code {})",
                    GetLastError()
                );
            }
        } else {
            let _ = writeln!(
                out,
                "QueryServiceConfigW : taille indisponible (code {})",
                GetLastError()
            );
        }
    }
}

fn section_processes(out: &mut String) {
    let mut found: Vec<(String, u32, Option<u32>)> = Vec::new();
    // SAFETY: instantané de processus ; structure initialisée avec sa taille ; handle refermé.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            let _ = writeln!(
                out,
                "CreateToolhelp32Snapshot a échoué (code {})",
                GetLastError()
            );
            return;
        }
        let mut pe: PROCESSENTRY32W = zeroed();
        pe.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut pe) != 0;
        while ok {
            let exe = from_wide(&pe.szExeFile);
            let lower = exe.to_ascii_lowercase();
            if lower == "viogpuap.exe" || lower == "vgpusrv.exe" || lower == "fv-agent.exe" {
                let mut sid = 0u32;
                let session =
                    (ProcessIdToSessionId(pe.th32ProcessID, &mut sid) != 0).then_some(sid);
                found.push((exe, pe.th32ProcessID, session));
            }
            ok = Process32NextW(snap, &mut pe) != 0;
        }
        CloseHandle(snap);
    }
    for want in ["vgpusrv.exe", "viogpuap.exe", "fv-agent.exe"] {
        let hits: Vec<_> = found
            .iter()
            .filter(|(n, _, _)| n.eq_ignore_ascii_case(want))
            .collect();
        if hits.is_empty() {
            let _ = writeln!(out, "{want} : ABSENT");
        }
        for (n, pid, session) in hits {
            let _ = writeln!(
                out,
                "{n} : PID {pid}, session {}",
                session.map_or("?".to_string(), |s| s.to_string())
            );
        }
    }
    // SAFETY: appel sans pointeur sauf la sortie locale.
    let mine = unsafe {
        let mut sid = 0u32;
        (ProcessIdToSessionId(GetCurrentProcessId(), &mut sid) != 0).then_some(sid)
    };
    let _ = writeln!(
        out,
        "(ce processus est dans la session {} ; viogpuap doit être dans la session de la console)",
        mine.map_or("?".to_string(), |s| s.to_string())
    );
}

fn section_dpi(out: &mut String) {
    match primary_source() {
        None => {
            let _ = writeln!(out, "Aucun écran actif (QueryDisplayConfig)");
        }
        Some((adapter, id)) => match dpi_get(adapter, id) {
            Err(e) => {
                let _ = writeln!(out, "{e}");
            }
            Ok((mn, cur, mx)) => match dpi_triplet(mn, cur, mx) {
                Some((rec, c, m)) => {
                    let _ = writeln!(
                            out,
                            "DisplayConfigGetDeviceInfo(-3) : recommandée {rec} %, courante {c} %, \
                             maximale permise {m} % (relatifs : min {mn}, courante {cur}, max {mx})"
                        );
                }
                None => {
                    let _ = writeln!(
                        out,
                        "DisplayConfigGetDeviceInfo(-3) : valeurs hors table (min {mn}, \
                             courante {cur}, max {mx})"
                    );
                }
            },
        },
    }
    // SAFETY: appel sans argument.
    let dpi = unsafe { GetDpiForSystem() };
    let _ = writeln!(
        out,
        "GetDpiForSystem : {dpi} ({} %) — fixé à l'ouverture de session de l'utilisateur",
        u64::from(dpi) * 100 / 96
    );
}

// ---------------------------------------------------------------------------------------------

/// Les dernières lignes d'un fichier texte, ou la raison pour laquelle il est illisible.
fn tail_file(path: &std::path::Path, n: usize) -> Result<Vec<String>, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let start = len.saturating_sub(LOG_TAIL_BYTES);
    f.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    f.take(LOG_TAIL_BYTES)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    // Les journaux de virtio-win sont en « ANSI » ou en UTF-16 selon l'appel : retirer les NUL.
    buf.retain(|&b| b != 0);
    let text = String::from_utf8_lossy(&buf);
    Ok(tail_lines(&text, n).into_iter().map(String::from).collect())
}

fn log_block(out: &mut String, title: &str, path: Option<std::path::PathBuf>, n: usize) {
    let _ = writeln!(out, "[{title}]");
    let Some(path) = path else {
        let _ = writeln!(out, "(chemin indéterminé)");
        return;
    };
    let _ = writeln!(out, "{}", path.display());
    match tail_file(&path, n) {
        Ok(lines) if lines.is_empty() => {
            let _ = writeln!(out, "(vide)");
        }
        Ok(lines) => {
            for l in lines {
                let _ = writeln!(out, "{l}");
            }
        }
        Err(e) => {
            let _ = writeln!(out, "(illisible : {e})");
        }
    }
}

fn section_logs_assistant(out: &mut String) {
    log_block(
        out,
        &format!("agent.log de l'assistant, {AGENT_LOG_LINES} dernières lignes"),
        log_path().cloned(),
        AGENT_LOG_LINES,
    );
    log_block(
        out,
        &format!("service.log, {OTHER_LOG_LINES} dernières lignes"),
        log_path_for(Role::Service),
        OTHER_LOG_LINES,
    );
    // viogpuap écrit viogpuap.log dans son dossier courant : le profil de l'utilisateur
    // (vgpusrv le lance avec ce dossier).
    let profile =
        std::env::var_os("USERPROFILE").map(|p| std::path::PathBuf::from(p).join("viogpuap.log"));
    log_block(
        out,
        &format!("viogpuap.log, {OTHER_LOG_LINES} dernières lignes"),
        profile,
        OTHER_LOG_LINES,
    );
}

fn section_logs_service(out: &mut String) {
    log_block(
        out,
        &format!("service.log, {AGENT_LOG_LINES} dernières lignes"),
        log_path().cloned(),
        AGENT_LOG_LINES,
    );
    // vgpusrv écrit viogpusc.log dans System32.
    let sysroot = std::env::var_os("SystemRoot").map(|p| {
        std::path::PathBuf::from(p)
            .join("System32")
            .join("viogpusc.log")
    });
    log_block(
        out,
        &format!("viogpusc.log (service vgpusrv), {OTHER_LOG_LINES} dernières lignes"),
        sysroot,
        OTHER_LOG_LINES,
    );
}
