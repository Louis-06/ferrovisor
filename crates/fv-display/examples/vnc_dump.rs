//! Se connecte à un socket VNC de VM et écrit le framebuffer dans un fichier PPM (P6).
//!
//! Variable optionnelle `VNC_KEYS` (codes macOS hexadécimaux) pour taper avant la capture.
//!
//! Usage : `cargo run -p fv-display --example vnc_dump -- <vnc.sock> <sortie.ppm> [attente_ms]`

use std::io::Write;
use std::time::{Duration, Instant};

use fv_display::{DisplaySource, VncSource};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage : vnc_dump <vnc.sock> <sortie.ppm> [attente_ms]");
        std::process::exit(2);
    }
    let wait = Duration::from_millis(args.get(3).and_then(|v| v.parse().ok()).unwrap_or(3000));
    let src = VncSource::connect(&args[1]).unwrap_or_else(|e| {
        eprintln!("connexion impossible : {e}");
        std::process::exit(1);
    });
    println!("serveur : {}", src.server_name());
    // VNC_KEYS="09,0e,0f,24" : codes macOS (hex) pressés puis relâchés avant la capture.
    if let Ok(keys) = std::env::var("VNC_KEYS") {
        std::thread::sleep(Duration::from_millis(500)); // laisse arriver l'extension clavier
        for k in keys
            .split(',')
            .filter_map(|k| u16::from_str_radix(k.trim(), 16).ok())
        {
            src.send_key(k, true, false).expect("touche");
            src.send_key(k, false, false).expect("touche");
            std::thread::sleep(Duration::from_millis(80));
        }
        std::thread::sleep(Duration::from_millis(1000));
    }
    // Attend une image non vide (au moins un octet non nul) ou le délai.
    let start = Instant::now();
    let frame = loop {
        let f = src.snapshot();
        let non_empty = f.pixels.iter().any(|b| *b != 0);
        if non_empty && start.elapsed() > Duration::from_millis(500) || start.elapsed() > wait {
            break f;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let non_zero = frame.pixels.iter().filter(|b| **b != 0).count();
    println!(
        "{}x{} génération {} octets non nuls : {non_zero} extension clavier : {}",
        frame.width,
        frame.height,
        frame.generation,
        src.ext_keys_active()
    );
    let mut out = Vec::with_capacity(frame.pixels.len() / 4 * 3 + 32);
    write!(out, "P6\n{} {}\n255\n", frame.width, frame.height).unwrap();
    for row in frame.pixels.chunks(frame.stride as usize) {
        for px in row[..frame.width as usize * 4].chunks(4) {
            out.extend_from_slice(&[px[2], px[1], px[0]]); // BGRX -> RGB
        }
    }
    std::fs::write(&args[2], out).expect("écriture");
    println!("écrit : {}", args[2]);
    src.close();
    if non_zero == 0 {
        std::process::exit(3);
    }
}
