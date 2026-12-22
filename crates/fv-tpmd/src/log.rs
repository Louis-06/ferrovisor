//! Journal du démon (`--log file=…`) : une ligne par message, préfixe configurable. Sans option,
//! tout va sur la sortie d'erreur (que le moteur de Ferrovisor redirige déjà vers `logs/`).

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::Mutex;

enum Sink {
    Stderr,
    File(std::fs::File),
    Off,
}

struct Logger {
    sink: Sink,
    prefix: String,
}

static LOGGER: Mutex<Logger> = Mutex::new(Logger {
    sink: Sink::Stderr,
    prefix: String::new(),
});

/// Choix de la destination. `file` : `Some("-")` éteint le journal.
pub fn configure(file: Option<&str>, prefix: &str, truncate: bool) -> Result<(), String> {
    let sink = match file {
        None => Sink::Stderr,
        Some("-") => Sink::Off,
        Some(p) => {
            let mut o = OpenOptions::new();
            o.create(true)
                .write(true)
                .mode(0o640)
                .custom_flags(libc::O_NOFOLLOW);
            if truncate {
                o.truncate(true);
            } else {
                o.append(true);
            }
            Sink::File(o.open(p).map_err(|e| format!("journal {p} : {e}"))?)
        }
    };
    let mut g = LOGGER.lock().unwrap_or_else(|e| e.into_inner());
    g.sink = sink;
    g.prefix = prefix.to_string();
    Ok(())
}

/// Écrit une ligne dans le journal.
pub fn log(msg: &str) {
    let mut g = LOGGER.lock().unwrap_or_else(|e| e.into_inner());
    let line = format!("{}{}\n", g.prefix, msg.trim_end());
    match &mut g.sink {
        Sink::Stderr => {
            let _ = std::io::stderr().write_all(line.as_bytes());
        }
        Sink::File(f) => {
            let _ = f.write_all(line.as_bytes());
        }
        Sink::Off => {}
    }
}

#[macro_export]
macro_rules! tpm_log {
    ($($a:tt)*) => { $crate::log::log(&format!($($a)*)) };
}
