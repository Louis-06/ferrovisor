//! `fv-smbd` : une connexion SMB sur l'entrée et la sortie standard (mode inetd, comme `smbd`).
//!
//! Usage : `fv-smbd --config <fichier JSON>`. Voir `docs/phase-19k.md`.

use std::fs::File;
use std::mem::ManuallyDrop;
use std::os::fd::FromRawFd;
use std::process::ExitCode;

use fv_smbd::{Config, Server};

/// Délai de lecture avant l'authentification (secondes).
const PREAUTH_TIMEOUT: i64 = 60;

fn set_recv_timeout(secs: i64) {
    let tv = libc::timeval {
        tv_sec: secs,
        tv_usec: 0,
    };
    // SAFETY: option de socket sur le descripteur 0 ; sans effet si ce n'est pas une socket.
    unsafe {
        libc::setsockopt(
            0,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&tv as *const libc::timeval).cast(),
            std::mem::size_of::<libc::timeval>() as u32,
        );
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let mut config: Option<String> = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--config" => config = args.next(),
            "--help" | "-h" => {
                eprintln!("usage : fv-smbd --config <fichier JSON>   (une connexion SMB sur stdin/stdout)");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("argument inconnu : {other}");
                return ExitCode::from(2);
            }
        }
    }
    let Some(path) = config else {
        eprintln!("usage : fv-smbd --config <fichier JSON>");
        return ExitCode::from(2);
    };
    let cfg = match Config::load(std::path::Path::new(&path)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("fv-smbd : {e}");
            return ExitCode::from(1);
        }
    };
    fv_fspass::protect(&cfg.protected);
    let password = match cfg.read_password() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("fv-smbd : {e}");
            return ExitCode::from(1);
        }
    };
    // SAFETY: SIGPIPE ignoré : une écriture sur une connexion fermée rend EPIPE au lieu de tuer le processus.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    set_recv_timeout(PREAUTH_TIMEOUT);
    let mut server = Server::new(cfg, password);
    server.set_config_path(path.into());
    // SAFETY: descripteurs 0 et 1 hérités ; `ManuallyDrop` : jamais fermés ici.
    let mut input = ManuallyDrop::new(unsafe { File::from_raw_fd(0) });
    let mut output = ManuallyDrop::new(unsafe { File::from_raw_fd(1) });
    let mut buffered = std::io::BufReader::with_capacity(256 * 1024, &mut *input);
    let on_auth = |auth| set_recv_timeout(if auth { 0 } else { PREAUTH_TIMEOUT });
    let r = server.serve_watching(&mut buffered, &mut *output, on_auth, |b| {
        b.buffer().is_empty().then_some(0)
    });
    match r {
        Ok(()) => {
            server.note("connexion terminée");
            ExitCode::SUCCESS
        }
        Err(e) => {
            // Connexion rompue : fin normale côté invité (redémarrage, arrêt).
            server.note(&format!("connexion rompue : {e}"));
            ExitCode::SUCCESS
        }
    }
}
