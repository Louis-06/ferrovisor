//! E/S recouvrantes sur un HANDLE de fichier (port virtio-série ou tube nommé) : écriture avec
//! délai, lecture par lignes interruptible. Aucune lecture ne bloque sans pouvoir être annulée.

use std::mem::zeroed;
use std::ptr::{null, null_mut};
use std::time::Duration;

use fv_agent_proto::LineSplitter;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_IO_PENDING, FALSE, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

const WRITE_CHUNK: usize = 64 * 1024;
/// Pas d'attente de la lecture : à chaque pas on regarde si l'arrêt a été demandé.
const READ_POLL_MS: u32 = 250;
const WAIT_TIMEOUT: u32 = 258;

/// HANDLE de fichier ouvert en `FILE_FLAG_OVERLAPPED`, fermé à la destruction.
pub struct Io(pub HANDLE);
// SAFETY: un HANDLE de fichier peut être utilisé depuis plusieurs threads (E/S recouvrante,
// chaque opération a son propre OVERLAPPED).
unsafe impl Send for Io {}
unsafe impl Sync for Io {}

impl Io {
    /// Annule les E/S en attente sur le handle (depuis n'importe quel thread).
    pub fn cancel(&self) {
        // SAFETY: handle valide tant que `self` vit ; annule toutes les opérations en attente.
        unsafe { CancelIoEx(self.0, null()) };
    }
}

impl Drop for Io {
    fn drop(&mut self) {
        // SAFETY: le handle nous appartient et n'est fermé qu'ici.
        unsafe { CloseHandle(self.0) };
    }
}

/// Événement à réinitialisation manuelle, un par fil d'E/S.
pub struct Event(pub HANDLE);
impl Event {
    pub fn new() -> Self {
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

/// Écrit tout `data` (par tranches) ; échec (code Windows) si une tranche dépasse `timeout`.
pub fn write_all(io: &Io, ev: &Event, data: &[u8], timeout: Duration) -> Result<(), u32> {
    let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
    for chunk in data.chunks(WRITE_CHUNK) {
        // SAFETY: `ov` et `chunk` restent valides jusqu'à la fin de l'opération (attendue ou annulée).
        unsafe {
            let mut ov: OVERLAPPED = zeroed();
            ov.hEvent = ev.0;
            let ok = WriteFile(
                io.0,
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
                if WaitForSingleObject(ev.0, ms) != WAIT_OBJECT_0 {
                    CancelIoEx(io.0, &ov);
                    let mut n = 0;
                    GetOverlappedResult(io.0, &ov, &mut n, 1);
                    return Err(WAIT_TIMEOUT);
                }
            }
            let mut n = 0;
            if GetOverlappedResult(io.0, &ov, &mut n, FALSE) == 0 {
                return Err(GetLastError());
            }
        }
    }
    Ok(())
}

/// Fin d'une lecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadEnd {
    /// Erreur ou fermeture côté pair (code Windows).
    Closed(u32),
    /// `stop()` est devenu vrai.
    Stopped,
}

/// Lit jusqu'à une erreur ou jusqu'à `stop()` ; chaque ligne valide est passée à `on_line`
/// (`on_bad` reçoit le texte des lignes refusées).
pub fn read_lines(
    io: &Io,
    stop: &dyn Fn() -> bool,
    mut on_line: impl FnMut(&str),
    mut on_bad: impl FnMut(String),
) -> ReadEnd {
    let ev = Event::new();
    let mut splitter = LineSplitter::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if stop() {
            return ReadEnd::Stopped;
        }
        // SAFETY: `ov` et `buf` restent valides jusqu'à la fin de la lecture (attendue, ou
        // annulée puis attendue avant de sortir).
        let n = unsafe {
            let mut ov: OVERLAPPED = zeroed();
            ov.hEvent = ev.0;
            let ok = ReadFile(
                io.0,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                null_mut(),
                &mut ov,
            );
            if ok == 0 {
                let err = GetLastError();
                if err != ERROR_IO_PENDING {
                    return ReadEnd::Closed(err);
                }
                loop {
                    match WaitForSingleObject(ev.0, READ_POLL_MS) {
                        WAIT_OBJECT_0 => break,
                        WAIT_TIMEOUT if !stop() => {}
                        _ => {
                            CancelIoEx(io.0, &ov);
                            let mut n = 0;
                            GetOverlappedResult(io.0, &ov, &mut n, 1);
                            return ReadEnd::Stopped;
                        }
                    }
                }
            }
            let mut n = 0;
            if GetOverlappedResult(io.0, &ov, &mut n, FALSE) == 0 {
                return ReadEnd::Closed(GetLastError());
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
                Err(e) => on_bad(e.to_string()),
            }
        }
    }
}
