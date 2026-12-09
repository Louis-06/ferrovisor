//! Demande un redimensionnement (VNC SetDesktopSize) à un serveur et observe la réponse.
//!
//! Usage : `cargo run -p fv-display --example vnc_resize -- <vnc.sock> <largeur> <hauteur> [attente_ms]`

use std::time::{Duration, Instant};

use fv_display::{clamp_desktop_size, VncSource};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        eprintln!("usage : vnc_resize <vnc.sock> <largeur> <hauteur> [attente_ms]");
        std::process::exit(2);
    }
    let (w, h): (u32, u32) = (
        a[2].parse().expect("largeur"),
        a[3].parse().expect("hauteur"),
    );
    let wait = Duration::from_millis(a.get(4).and_then(|v| v.parse().ok()).unwrap_or(4000));
    let src = VncSource::connect(&a[1]).unwrap_or_else(|e| {
        eprintln!("connexion impossible : {e}");
        std::process::exit(1);
    });
    println!("serveur : {}", src.server_name());
    let t = Instant::now();
    while !src.supports_resize() && t.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("ExtendedDesktopSize annoncé : {}", src.supports_resize());
    let before = src.size_state();
    println!("avant : {}x{} (compteur {})", before.0, before.1, before.2);
    println!("demande : {w}x{h} -> envoyé {:?}", clamp_desktop_size(w, h));
    if let Err(e) = src.request_desktop_size(w, h) {
        eprintln!("échec de la demande : {e}");
        std::process::exit(1);
    }
    let t = Instant::now();
    while t.elapsed() < wait && src.size_state().2 == before.2 {
        std::thread::sleep(Duration::from_millis(20));
    }
    let after = src.size_state();
    println!(
        "après {} ms : {}x{} (compteur {}), refus : {}",
        t.elapsed().as_millis(),
        after.0,
        after.1,
        after.2,
        src.resize_refusals()
    );
}
