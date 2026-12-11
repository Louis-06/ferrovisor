//! Mesure simple de la fluidité de l'affichage : déplace le pointeur en cercle (le curseur de
//! Windows est dessiné dans l'image : chaque déplacement produit une nouvelle image) et compte
//! les changements de génération du framebuffer vus par le client VNC, avec la latence entre
//! l'envoi du déplacement et la première génération suivante.
//!
//! Usage : `vnc_perf <vnc.sock> [secondes] [pas_ms]`

use std::time::{Duration, Instant};

use fv_display::{DisplaySource, VncSource};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 2 {
        eprintln!("usage : vnc_perf <vnc.sock> [secondes] [pas_ms]");
        std::process::exit(2);
    }
    let secs: u64 = a.get(2).and_then(|v| v.parse().ok()).unwrap_or(10);
    let step: u64 = a.get(3).and_then(|v| v.parse().ok()).unwrap_or(8);
    let src = VncSource::connect(&a[1]).expect("connexion");
    std::thread::sleep(Duration::from_millis(800));
    let f0 = src.snapshot();
    let (w, h) = (f0.width, f0.height);
    let mut last_gen = f0.generation;
    let (cx, cy, r) = (w / 2, h / 2, (h / 3) as f64);
    let start = Instant::now();
    let (mut frames, mut sent, mut lat_n) = (0u64, 0u64, 0u64);
    let mut lat_sum = Duration::ZERO;
    let mut lat_max = Duration::ZERO;
    while start.elapsed() < Duration::from_secs(secs) {
        let t = start.elapsed().as_secs_f64();
        let x = cx as f64 + r * (t * 3.0).cos();
        let y = cy as f64 + r * (t * 3.0).sin();
        let sent_at = Instant::now();
        src.send_pointer(x as u32, y as u32, 0).expect("pointeur");
        sent += 1;
        let mut got = false;
        while sent_at.elapsed() < Duration::from_millis(step) {
            let g = src.snapshot().generation;
            if g != last_gen {
                last_gen = g;
                frames += 1;
                if !got {
                    got = true;
                    let d = sent_at.elapsed();
                    lat_sum += d;
                    lat_max = lat_max.max(d);
                    lat_n += 1;
                }
            }
            std::thread::sleep(Duration::from_micros(500));
        }
    }
    let el = start.elapsed().as_secs_f64();
    println!(
        "{w}x{h} : {sent} déplacements en {el:.1} s ; {frames} changements d'image vus ({:.1} images/s) ; latence moyenne {:.0} ms, max {:.0} ms ({lat_n} mesures)",
        frames as f64 / el,
        if lat_n > 0 { lat_sum.as_secs_f64() * 1000.0 / lat_n as f64 } else { 0.0 },
        lat_max.as_secs_f64() * 1000.0
    );
    src.close();
}
