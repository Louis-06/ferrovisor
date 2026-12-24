//! Disque du Mac plein pendant une écriture de l'invité.
//!
//! Rendre une erreur à l'invité abîmerait son système de fichiers. La commande reste dans la file, la machine est
//! mise en pause et l'état (`query-status`) en donne la raison : l'utilisateur libère de la place, puis reprend.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Attente avant de rejouer une écriture refusée.
pub const RETRY: Duration = Duration::from_millis(300);

/// Une écriture vient d'être refusée ; la machine n'est pas encore en pause.
static PENDING: AtomicBool = AtomicBool::new(false);
/// La pause en cours vient d'un disque plein.
static PAUSED: AtomicBool = AtomicBool::new(false);

/// Un vidage refusé attend d'être rejoué : il n'est pas dans l'état des files, un instantané le perdrait.
static WAITING: AtomicBool = AtomicBool::new(false);

pub fn set_waiting(on: bool) {
    WAITING.store(on, Ordering::SeqCst);
}

pub fn waiting() -> bool {
    WAITING.load(Ordering::SeqCst)
}

pub fn is_full(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT))
}

pub fn report() {
    PENDING.store(true, Ordering::SeqCst);
}

/// À appeler régulièrement : met la machine en pause si une écriture a été refusée.
pub fn check(run_dir: Option<&std::path::Path>, pause: impl FnOnce() -> Result<(), String>) {
    if !PENDING.swap(false, Ordering::SeqCst) {
        return;
    }
    match pause() {
        Ok(()) => {
            if !PAUSED.swap(true, Ordering::SeqCst) {
                // Même marqueur que la pause demandée par l'utilisateur : l'app affiche « En pause » et
                // propose de reprendre ; le contenu en dit la raison.
                if let Some(d) = run_dir {
                    let _ = std::fs::write(d.join("paused"), "disk-full");
                }
                eprintln!("fv-vmm : plus de place sur le disque du Mac : VM mise en pause");
            }
        }
        Err(e) => eprintln!("fv-vmm : disque du Mac plein, pause impossible : {e}"),
    }
}

/// La machine reprend.
pub fn resumed() {
    PAUSED.store(false, Ordering::SeqCst);
}

pub fn paused() -> bool {
    PAUSED.load(Ordering::SeqCst)
}
