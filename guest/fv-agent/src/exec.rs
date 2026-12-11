//! Exécution de commandes demandée par l'hôte (phase 7a, débogage : `fvctl agent … exec`).
//!
//! Traitée par le **service** (LocalSystem, session 0) : `cmd.exe /C <commande>`, sortie standard
//! et erreur réunies dans un tube, fin de la sortie conservée (256 Kio), délai maximal imposé.
//! Aucune interaction avec le bureau : pour un programme graphique, passer par `LaunchApp`.

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use fv_agent_proto::{GuestMessage, HostMessage};

use crate::win::log;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Taille maximale conservée de la sortie (la fin, la plus utile pour une erreur).
const MAX_OUTPUT: usize = 256 * 1024;
/// Délai maximal accepté (30 minutes : installation d'outils de compilation).
const MAX_TIMEOUT_MS: u64 = 30 * 60 * 1000;

pub fn handle(msg: &HostMessage, send: fn(GuestMessage)) {
    let HostMessage::Exec {
        id,
        command,
        timeout_ms,
    } = msg
    else {
        return;
    };
    let (id, command) = (*id, command.clone());
    let timeout = Duration::from_millis((*timeout_ms).clamp(1000, MAX_TIMEOUT_MS));
    log("INFO", &format!("exec {id} : {command}"));
    let spawned = std::thread::Builder::new()
        .name("fv-exec".into())
        .spawn(move || send(run(id, &command, timeout)));
    if let Err(e) = spawned {
        send(failure(id, format!("fil d'exécution impossible : {e}")));
    }
}

fn failure(id: u64, why: String) -> GuestMessage {
    GuestMessage::ExecResult {
        id,
        ok: false,
        exit_code: -1,
        timed_out: false,
        output: why,
    }
}

/// Garde la fin de `buf` si elle dépasse [`MAX_OUTPUT`].
fn tail(mut buf: Vec<u8>) -> Vec<u8> {
    if buf.len() > MAX_OUTPUT {
        buf.drain(..buf.len() - MAX_OUTPUT);
    }
    buf
}

fn run(id: u64, command: &str, timeout: Duration) -> GuestMessage {
    // Sortie d'erreur réunie à la sortie standard par cmd.exe (`2>&1`) : un seul tube.
    let mut child = match Command::new("cmd.exe")
        .raw_arg(format!("/D /C \"({command}) 2>&1\""))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return failure(id, format!("lancement impossible : {e}")),
    };
    let Some(mut reader) = child.stdout.take() else {
        return failure(id, "tube de sortie absent".to_string());
    };
    // La lecture se termine à la mort du dernier processus qui a hérité du tube.
    let (tx, rx) = channel();
    let reader_thread = std::thread::spawn(move || {
        let mut all = Vec::new();
        let mut chunk = [0u8; 16 * 1024];
        while let Ok(n) = reader.read(&mut chunk) {
            if n == 0 {
                break;
            }
            all.extend_from_slice(&chunk[..n]);
            if all.len() > 2 * MAX_OUTPUT {
                all = tail(all);
            }
        }
        let _ = tx.send(tail(all));
    });
    let started = Instant::now();
    let (code, timed_out) = loop {
        match child.try_wait() {
            Ok(Some(st)) => break (i64::from(st.code().unwrap_or(-1)), false),
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break (-1, true);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return failure(id, format!("attente impossible : {e}")),
        }
    };
    // Après la fin de cmd.exe, un petit-fils peut garder le tube : on n'attend pas indéfiniment.
    let raw = rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default();
    drop(reader_thread);
    GuestMessage::ExecResult {
        id,
        ok: !timed_out && code == 0,
        exit_code: code,
        timed_out,
        output: decode_console(&raw),
    }
}

/// UTF-8 si valide ; sinon chaque octet est lu comme Latin-1 (page de code OEM des outils console :
/// les accents s'affichent de travers mais rien n'est perdu).
fn decode_console(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        Err(_) => raw.iter().map(|&b| char::from(b)).collect(),
    }
}
