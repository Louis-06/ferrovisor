//! Observe la taille du framebuffer d'un serveur VNC (compteur de redimensionnements) sans rien envoyer.
//!
//! Usage : `cargo run -p fv-display --example vnc_watch -- <vnc.sock> [durée_s]`

use std::time::{Duration, Instant};

use fv_display::VncSource;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 2 {
        eprintln!("usage : vnc_watch <vnc.sock> [durée_s]");
        std::process::exit(2);
    }
    let secs: u64 = a.get(2).and_then(|v| v.parse().ok()).unwrap_or(120);
    let src = VncSource::connect(&a[1]).unwrap_or_else(|e| {
        eprintln!("connexion impossible : {e}");
        std::process::exit(1);
    });
    let t = Instant::now();
    let mut last = (0, 0, u64::MAX);
    while t.elapsed() < Duration::from_secs(secs) {
        let s = src.size_state();
        if s != last {
            println!(
                "{:>7} ms : {}x{} (compteur {})",
                t.elapsed().as_millis(),
                s.0,
                s.1,
                s.2
            );
            last = s;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
