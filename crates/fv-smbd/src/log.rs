//! Journal minimal : une ligne par évènement, jamais de mot de passe ni de contenu de fichier.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

const MAX_SIZE: u64 = 1 << 20;
const MAX_LINES: u32 = 10_000;

pub struct Log {
    file: Option<File>,
    /// Lignes que cette connexion peut encore écrire : le fichier n'est tourné qu'à l'ouverture.
    left: u32,
    pub trace: bool,
}

impl Log {
    pub fn none() -> Self {
        Self {
            file: None,
            left: 0,
            trace: false,
        }
    }

    pub fn open(dir: Option<&PathBuf>) -> Self {
        let trace = std::env::var_os("FV_SMBD_TRACE").is_some_and(|v| !v.is_empty());
        let file = dir.and_then(|d| {
            let _ = fs::create_dir_all(d);
            let p = d.join("fv-smbd.log");
            if fs::metadata(&p).is_ok_and(|m| m.len() > MAX_SIZE) {
                let _ = fs::rename(&p, d.join("fv-smbd.log.1"));
            }
            OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(p)
                .ok()
        });
        Self {
            file,
            left: MAX_LINES,
            trace,
        }
    }

    pub fn line(&mut self, msg: &str) {
        if self.left == 0 && !self.trace {
            return;
        }
        self.left = self.left.saturating_sub(1);
        if let Some(f) = self.file.as_mut() {
            let t = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(f, "{t} [{}] {msg}", std::process::id());
        }
    }

    pub fn trace(&mut self, msg: impl FnOnce() -> String) {
        if self.trace {
            let m = msg();
            if !m.is_empty() {
                self.line(&m);
            }
        }
    }
}
