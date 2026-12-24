//! `fv-net-helper` : démon root lancé par launchd. Voir `docs/phase-15e.md`.
//!
//! Options (écrites par l'installateur dans le plist, modifiable par root seul) :
//!   --uid N          utilisateur autorisé (obligatoire)
//!   --socket-dir D   dossier du socket (défaut /var/run/ferrovisor-net)
//!   --log F          fichier de journal (défaut /Library/Logs/Ferrovisor/net-helper.log)
//!   --no-sandbox     pas de bac à sable (diagnostic)
//!   --any-client     n'exige pas que l'exécutable client s'appelle fv-netd/fvctl (essais)
//!   --selftest       (utilisateur) interroge le démon installé : `hello`, code de sortie 0 si prêt
//!   --version

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use fv_net_helper::logger::Logger;
use fv_net_helper::server::{Server, ServerConfig};
use fv_net_helper::sys::SystemBackend;
use fv_net_proto::{HELPER_VERSION, LOG_PATH, MAX_LINKS, SOCKET_DIR, SOCKET_NAME};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn usage() -> ! {
    eprintln!(
        "usage : fv-net-helper --uid N --client EMPREINTE [--socket-dir D] [--log F] [--any-client] [--no-sandbox] | --selftest | --version"
    );
    std::process::exit(2)
}

/// Vérification de l'installation, lancée par `install-net-helper.sh` sous l'utilisateur (pas root :
/// root est refusé comme client).
fn selftest() -> i32 {
    match fv_net_proto::client::HelperClient::system().hello() {
        Ok(h) if h.version == HELPER_VERSION && h.proto == fv_net_proto::PROTOCOL_VERSION => {
            println!(
                "assistant réseau prêt : version {}, {}",
                h.version,
                if h.sandboxed {
                    "bac à sable actif"
                } else {
                    "SANS bac à sable"
                }
            );
            0
        }
        Ok(h) => {
            eprintln!("version inattendue : {} (protocole {})", h.version, h.proto);
            1
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn main() {
    let mut uid: Option<u32> = None;
    let mut socket_dir = PathBuf::from(SOCKET_DIR);
    let mut log_path = PathBuf::from(LOG_PATH);
    let mut client = None;
    let mut any_client = false;
    let mut no_sandbox = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--version" => {
                println!("{HELPER_VERSION}");
                return;
            }
            "--uid" => uid = args.next().and_then(|v| v.parse().ok()),
            "--socket-dir" => {
                socket_dir = args.next().map(PathBuf::from).unwrap_or_else(|| usage())
            }
            "--log" => log_path = args.next().map(PathBuf::from).unwrap_or_else(|| usage()),
            "--selftest" => std::process::exit(selftest()),
            "--client" => match args.next().and_then(|v| v.parse().ok()) {
                Some(c) => client = Some(c),
                None => usage(),
            },
            "--any-client" => any_client = true,
            "--no-sandbox" => no_sandbox = true,
            _ => usage(),
        }
    }
    let Some(uid) = uid else { usage() };
    // root (uid 0) n'est jamais un client légitime : refusé dès le départ.
    if uid == 0 {
        eprintln!("--uid 0 refusé : l'utilisateur autorisé doit être l'installateur, pas root");
        std::process::exit(2);
    }

    // SAFETY: gestionnaires minimaux (un drapeau atomique) ; SIGPIPE ignoré (écritures sur socket).
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        libc::signal(libc::SIGTERM, on_signal as *const () as usize);
        libc::signal(libc::SIGINT, on_signal as *const () as usize);
        libc::umask(0o077);
    }
    let _ = std::env::set_current_dir("/");

    let log = Arc::new(Logger::open(Some(&log_path)));
    // SAFETY: geteuid sans effet de bord.
    let euid = unsafe { libc::geteuid() };
    log.info(&format!(
        "démarrage v{HELPER_VERSION} (euid {euid}, uid autorisé {uid}, socket {})",
        socket_dir.display()
    ));
    if euid != 0 {
        log.warn("l'assistant ne tourne pas en root : vmnet et BPF échoueront");
    }

    let mut server = match Server::bind(
        ServerConfig {
            socket_dir,
            socket_name: SOCKET_NAME.into(),
            allowed_uid: uid,
            client,
            any_client,
            max_links: MAX_LINKS,
        },
        Arc::new(SystemBackend),
        log.clone(),
    ) {
        Ok(s) => s,
        Err(e) => {
            log.error(&format!("impossible de créer le socket : {e}"));
            eprintln!("fv-net-helper : {e}");
            std::process::exit(1);
        }
    };
    // Bac à sable une fois le socket créé et le journal ouvert : ni exec, ni fork, écritures
    // limitées au journal, au dossier du socket et à /dev/bpf* (repli BPF).
    let sock_dir = server
        .socket_path()
        .parent()
        .map(std::path::Path::to_path_buf);
    match (log_path.parent(), sock_dir) {
        (Some(ld), Some(sd)) if !no_sandbox => {
            match fv_net_helper::sandbox::enter_with(ld, &sd, &["^/dev/bpf[0-9]+$"]) {
                Ok(()) => log.info("bac à sable actif (ni exec, ni fork, écritures limitées)"),
                Err(e) => {
                    // Un démon root dont le bac à sable n'a pas pu être posé ne démarre pas
                    // (réessayer avec --no-sandbox est un choix explicite de l'utilisateur).
                    log.error(&format!("bac à sable NON appliqué : {e}"));
                    eprintln!("fv-net-helper : bac à sable : {e}");
                    server.shutdown();
                    std::process::exit(1);
                }
            }
        }
        _ => log.warn("bac à sable désactivé (--no-sandbox)"),
    }
    server.run(&STOP);
    log.info("arrêt");
}
