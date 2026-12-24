//! `Exec` : `sh -c <commande>` en root, sortie standard et erreur réunies, délai maximal et
//! limite de sortie (voir `fv-agent-core::exec`). Le processus est chef de son groupe : au
//! dépassement du délai, tout le groupe est tué (les petits-enfants ne gardent pas le tube).

use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::SyncSender;
use std::time::Duration;

use fv_agent_core::exec::{collect, failure, timeout_from_ms};
use fv_agent_proto::{GuestMessage, HostMessage};

use crate::log::log;

pub fn handle(msg: &HostMessage, out: &SyncSender<GuestMessage>) {
    let HostMessage::Exec {
        id,
        command,
        timeout_ms,
    } = msg
    else {
        return;
    };
    let (id, command, out) = (*id, command.clone(), out.clone());
    let timeout = timeout_from_ms(*timeout_ms);
    log("INFO", &format!("exec {id} ({} caractères)", command.len()));
    let spawned = std::thread::Builder::new().name("fv-exec".into()).spawn({
        let out = out.clone();
        move || {
            let _ = out.send(run(id, &command, timeout));
        }
    });
    if let Err(e) = spawned {
        let _ = out.send(failure(id, format!("fil d'exécution impossible : {e}")));
    }
}

pub fn run(id: u64, command: &str, timeout: Duration) -> GuestMessage {
    // Le saut de ligne avant `)` protège d'une commande qui finit par un commentaire.
    let script = format!("(\n{command}\n) 2>&1");
    let child = match Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return failure(id, format!("lancement impossible : {e}")),
    };
    collect(child, id, timeout, &|c| {
        // SAFETY: tue le groupe dont le processus est chef (`process_group(0)`).
        unsafe {
            libc::kill(-(c.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = c.kill();
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn sortie_erreur_standard_et_code() {
        let GuestMessage::ExecResult {
            ok,
            exit_code,
            output,
            ..
        } = run(
            1,
            "echo out; echo err >&2; exit 5 # commentaire",
            Duration::from_secs(10),
        )
        else {
            panic!()
        };
        assert!(!ok && exit_code == 5);
        assert!(output.contains("out") && output.contains("err"));
    }

    #[test]
    fn delai_depasse_tue_tout_le_groupe() {
        let t = Instant::now();
        let GuestMessage::ExecResult {
            timed_out,
            exit_code,
            ..
        } = run(2, "sleep 60 & sleep 60", Duration::from_millis(400))
        else {
            panic!()
        };
        assert!(timed_out && exit_code == -1);
        // Le petit-fils `sleep 60 &` tenait le tube : sans kill de groupe on attendrait 5 s.
        assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    }
}
