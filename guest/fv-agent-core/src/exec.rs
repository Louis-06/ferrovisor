//! Exécution de commandes demandée par l'hôte (`HostMessage::Exec`) : collecte de la sortie
//! d'un processus déjà lancé, avec délai maximal et limite de taille. Le lancement (interpréteur,
//! groupe de processus, fenêtre cachée) reste propre à chaque système.

use std::io::Read;
use std::process::Child;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use fv_agent_proto::GuestMessage;

/// Taille maximale conservée de la sortie (la fin, la plus utile pour une erreur).
pub const MAX_OUTPUT: usize = 256 * 1024;
/// Délai maximal accepté (30 minutes : installation d'outils de compilation).
pub const MAX_TIMEOUT_MS: u64 = 30 * 60 * 1000;

/// Délai effectif pour `timeout_ms` demandé : entre 1 s et 30 min.
pub fn timeout_from_ms(timeout_ms: u64) -> Duration {
    Duration::from_millis(timeout_ms.clamp(1000, MAX_TIMEOUT_MS))
}

/// Réponse d'échec (le processus n'a pas pu être lancé ou suivi).
pub fn failure(id: u64, why: String) -> GuestMessage {
    GuestMessage::ExecResult {
        id,
        ok: false,
        exit_code: -1,
        timed_out: false,
        output: why,
    }
}

/// Garde la fin de `buf` si elle dépasse [`MAX_OUTPUT`].
pub fn tail(mut buf: Vec<u8>) -> Vec<u8> {
    if buf.len() > MAX_OUTPUT {
        buf.drain(..buf.len() - MAX_OUTPUT);
    }
    buf
}

/// UTF-8 si valide ; sinon chaque octet est lu comme Latin-1 (page de code OEM des outils console :
/// les accents s'affichent de travers mais rien n'est perdu).
pub fn decode_console(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        Err(_) => raw.iter().map(|&b| char::from(b)).collect(),
    }
}

/// Attend la fin de `child` (dont la sortie standard est un tube et l'erreur standard déjà
/// réunie à celle-ci par la commande) et construit l'`ExecResult`. Au bout de `timeout`, `kill`
/// est appelé (il doit aussi tuer les petits-enfants qui gardent le tube) puis le processus est
/// attendu : `exit_code` vaut -1 et `timed_out` est vrai.
pub fn collect(
    mut child: Child,
    id: u64,
    timeout: Duration,
    kill: &dyn Fn(&mut Child),
) -> GuestMessage {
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
                kill(&mut child);
                let _ = child.wait();
                break (-1, true);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return failure(id, format!("attente impossible : {e}")),
        }
    };
    // Après la fin du processus, un petit-fils peut garder le tube : on n'attend pas indéfiniment.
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    fn run(script: &str, timeout: Duration) -> GuestMessage {
        let child = Command::new("/bin/sh")
            .args(["-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        collect(child, 7, timeout, &|c| {
            let _ = c.kill();
        })
    }

    #[test]
    fn sortie_et_code_de_retour() {
        let GuestMessage::ExecResult {
            id,
            ok,
            exit_code,
            timed_out,
            output,
        } = run("echo bonjour; exit 3", Duration::from_secs(10))
        else {
            panic!()
        };
        assert_eq!((id, ok, exit_code, timed_out), (7, false, 3, false));
        assert_eq!(output, "bonjour\n");
    }

    #[test]
    fn delai_depasse() {
        let t = Instant::now();
        let GuestMessage::ExecResult {
            ok,
            exit_code,
            timed_out,
            ..
        } = run("exec sleep 30", Duration::from_millis(300))
        else {
            panic!()
        };
        assert!(!ok && timed_out && exit_code == -1);
        assert!(t.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn sortie_limitee_a_la_fin() {
        let GuestMessage::ExecResult { output, .. } = run(
            "head -c 600000 /dev/zero | tr '\\0' a; echo FIN",
            Duration::from_secs(20),
        ) else {
            panic!()
        };
        assert!(output.len() <= MAX_OUTPUT);
        assert!(output.ends_with("aFIN\n"));
    }

    #[test]
    fn delais_bornes_et_decodage() {
        assert_eq!(timeout_from_ms(5), Duration::from_secs(1));
        assert_eq!(
            timeout_from_ms(u64::MAX),
            Duration::from_millis(MAX_TIMEOUT_MS)
        );
        assert_eq!(decode_console(b"ok"), "ok");
        assert_eq!(decode_console(&[0x63, 0x61, 0x66, 0x82]), "caf\u{82}");
        assert_eq!(tail(vec![1; MAX_OUTPUT + 5]).len(), MAX_OUTPUT);
    }
}
