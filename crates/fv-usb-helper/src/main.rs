//! `fv-usb-helper` : démon root lancé par launchd. Voir `docs/phase-9b.md`.
//!
//! Options (écrites par l'installateur dans le plist, lisible seulement par root en écriture) :
//!   --uid N          utilisateur autorisé (obligatoire)
//!   --socket-dir D   dossier du socket (défaut /var/run/ferrovisor-usb)
//!   --log F          fichier de journal (défaut /Library/Logs/Ferrovisor/usb-helper.log)
//!   --no-sandbox     pas de bac à sable (diagnostic)
//!   --any-client     n'exige pas que l'exécutable client s'appelle fvctl/Ferrovisor (essais)
//!   --version

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use fv_usb_helper::logger::Logger;
use fv_usb_helper::server::{Server, ServerConfig};
use fv_usb_proto::{policy, HELPER_VERSION, LOG_PATH, MAX_SESSIONS, SOCKET_DIR, SOCKET_NAME};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn usage() -> ! {
    eprintln!(
        "usage : fv-usb-helper --uid N [--socket-dir D] [--log F] [--any-client] [--no-sandbox] | --version"
    );
    std::process::exit(2)
}

fn main() {
    let mut uid: Option<u32> = None;
    let mut socket_dir = PathBuf::from(SOCKET_DIR);
    let mut log_path = PathBuf::from(LOG_PATH);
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
        log.warn(
            "l'assistant ne tourne pas en root : la capture des appareils avec pilote échouera",
        );
    }

    #[cfg(fv_usbdeps)]
    let backend: Arc<dyn fv_usb_helper::server::DeviceBackend> =
        Arc::new(fv_usb_helper::sys::LibusbBackend {
            log: log.clone(),
            uid,
        });
    #[cfg(not(fv_usbdeps))]
    let backend: Arc<dyn fv_usb_helper::server::DeviceBackend> = {
        log.error("construit sans libusb/usbredir : aucune capture possible");
        Arc::new(NoBackend)
    };

    let names = if any_client {
        Vec::new()
    } else {
        policy::CLIENT_NAMES.iter().map(|s| s.to_string()).collect()
    };
    let mut server = match Server::bind(
        ServerConfig {
            socket_dir,
            socket_name: SOCKET_NAME.into(),
            allowed_uid: uid,
            allowed_names: names,
            max_sessions: MAX_SESSIONS,
        },
        backend,
        log.clone(),
    ) {
        Ok(s) => s,
        Err(e) => {
            log.error(&format!("impossible de créer le socket : {e}"));
            eprintln!("fv-usb-helper : {e}");
            std::process::exit(1);
        }
    };
    // Bac à sable une fois le socket créé et le journal ouvert (voir `sandbox.rs`).
    let sock_dir = server
        .socket_path()
        .parent()
        .map(std::path::Path::to_path_buf);
    match (log_path.parent(), sock_dir) {
        (Some(ld), Some(sd)) if !no_sandbox => match fv_usb_helper::sandbox::enter(ld, &sd) {
            Ok(()) => log.info("bac à sable actif (ni exec, ni fork, écritures limitées)"),
            Err(e) => log.error(&format!("bac à sable NON appliqué : {e}")),
        },
        _ => log.warn("bac à sable désactivé (--no-sandbox)"),
    }
    server.run(&STOP);
    log.info("arrêt");
}

#[cfg(not(fv_usbdeps))]
struct NoBackend;
#[cfg(not(fv_usbdeps))]
impl fv_usb_helper::server::DeviceBackend for NoBackend {
    fn enumerate(&self) -> Result<Vec<fv_usb_helper::server::DeviceEntry>, String> {
        Err("assistant construit sans libusb".into())
    }
    fn start_session(
        &self,
        _d: &fv_usb_helper::server::DeviceEntry,
        _g: std::os::fd::OwnedFd,
    ) -> Result<Box<dyn fv_usb_helper::server::Session>, String> {
        Err("assistant construit sans libusb".into())
    }
}
