//! Exécution de commandes demandée par l'hôte (phase 7a, débogage : `fvctl agent … exec`).
//!
//! Traitée par le **service** (LocalSystem, session 0) : `cmd.exe /C <commande>`, sortie standard
//! et erreur réunies dans un tube, fin de la sortie conservée (256 Kio), délai maximal imposé.
//! Aucune interaction avec le bureau : pour un programme graphique, passer par `LaunchApp`.

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

use fv_agent_core::exec::{collect, failure, timeout_from_ms};
use fv_agent_proto::{GuestMessage, HostMessage};

use crate::win::log;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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
    let timeout = timeout_from_ms(*timeout_ms);
    log("INFO", &format!("exec {id} ({} caractères)", command.len()));
    let spawned = std::thread::Builder::new()
        .name("fv-exec".into())
        .spawn(move || send(run(id, &command, timeout)));
    if let Err(e) = spawned {
        send(failure(id, format!("fil d'exécution impossible : {e}")));
    }
}

fn run(id: u64, command: &str, timeout: Duration) -> GuestMessage {
    // Sortie d'erreur réunie à la sortie standard par cmd.exe (`2>&1`) : un seul tube.
    let child = match Command::new("cmd.exe")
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
    collect(child, id, timeout, &|c| {
        let _ = c.kill();
    })
}
