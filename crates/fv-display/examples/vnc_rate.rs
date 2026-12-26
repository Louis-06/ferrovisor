//! Compte les images reçues par un client d'affichage : `vnc_rate <vnc.sock> [secondes]`.

use std::time::{Duration, Instant};

use fv_display::{DisplaySource, VncSource};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let secs: u64 = a.get(2).and_then(|v| v.parse().ok()).unwrap_or(10);
    let src = VncSource::connect(&a[1]).expect("connexion");
    std::thread::sleep(Duration::from_millis(800));
    let fb = src.framebuffer();
    let mut last = fb.size_state().2;
    let (start, mut n, mut red, mut gaps) = (Instant::now(), 0u32, 0u32, Vec::new());
    let mut at = Instant::now();
    while start.elapsed() < Duration::from_secs(secs) {
        let f = fb.lock();
        let g = f.generation;
        // Pixel central rouge : image inachevée de la sonde `d3d11_order`.
        let c = (f.height as usize / 2 * f.width as usize + f.width as usize / 2) * 4;
        let r = f
            .pixels
            .get(c..c + 3)
            .is_some_and(|p| p[2] > 128 && p[1] < 128);
        drop(f);
        if g != last {
            red += u32::from(r);
            last = g;
            n += 1;
            gaps.push(at.elapsed().as_secs_f64() * 1000.0);
            at = Instant::now();
        }
        std::thread::sleep(Duration::from_micros(300));
    }
    gaps.sort_by(f64::total_cmp);
    let p = |q: f64| {
        gaps.get((gaps.len() as f64 * q) as usize)
            .copied()
            .unwrap_or(0.0)
    };
    let (w, h) = fb.size();
    println!(
        "{w}x{h} : {:.1} images/s, écart médian {:.1} ms, 95 % sous {:.1} ms, {red} rouges",
        f64::from(n) / start.elapsed().as_secs_f64(),
        p(0.5),
        p(0.95)
    );
}
