//! Régularité des images de la carte 3D vues par l'app : `direct_rate <dossier run> [secondes]`.
//!
//! Note l'arrivée de chaque image, puis rejoue ce qu'un écran à 120 Hz montrerait pour plusieurs décalages d'horloge :
//! images sautées (remplacées avant d'être montrées) et répétées.

use std::path::Path;
use std::time::{Duration, Instant};

use fv_display::cadence::Cadence;
use fv_display::direct::DirectView;

struct Image {
    /// Instant où elle devient l'image affichée, et où son rendu est fini (millisecondes).
    arrivee: f64,
    prete: f64,
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let duree: f64 = a.get(2).and_then(|v| v.parse().ok()).unwrap_or(10.0);
    let vue = DirectView::connect(Path::new(&a[1])).expect("connexion");
    std::thread::sleep(Duration::from_millis(300));
    let (debut, mut vues, mut dernier) = (Instant::now(), Vec::<Image>::new(), 0);
    loop {
        let t = debut.elapsed().as_secs_f64() * 1e3;
        if t > duree * 1e3 {
            break;
        }
        if let Some(i) = vue.current() {
            if i.id != dernier {
                dernier = i.id;
                vues.push(Image {
                    arrivee: t,
                    prete: f64::NAN,
                });
            }
            if let Some(v) = vues.last_mut().filter(|v| v.prete.is_nan() && i.settled()) {
                v.prete = t;
            }
        }
        std::thread::sleep(Duration::from_micros(80));
    }
    let n = vues.len();
    let mut ecarts: Vec<f64> = vues
        .windows(2)
        .map(|w| w[1].arrivee - w[0].arrivee)
        .collect();
    let mut rendu: Vec<f64> = vues.iter().map(|v| v.prete - v.arrivee).collect();
    let jamais = rendu.iter().filter(|x| x.is_nan()).count();
    rendu.retain(|x| !x.is_nan());
    ecarts.sort_by(f64::total_cmp);
    rendu.sort_by(f64::total_cmp);
    let p = |v: &[f64], q: f64| {
        v.get((v.len() as f64 * q) as usize)
            .copied()
            .unwrap_or(f64::NAN)
    };
    println!(
        "{:.1} images/s ; écart médian {:.2}, p95 {:.2}, p99 {:.2} ms ; rendu fini après {:.2} (p95 {:.2}) ms, {jamais} remplacées avant",
        n as f64 / duree,
        p(&ecarts, 0.5),
        p(&ecarts, 0.95),
        p(&ecarts, 0.99),
        p(&rendu, 0.5),
        p(&rendu, 0.95)
    );
    let periode = 1000.0 / 120.0;
    for (k, corrige) in (0..16).map(|k| (k % 8, k >= 8)) {
        let mut c = Cadence::default();
        let mut t = k as f64 * periode / 8.0;
        let (mut montrees, mut repetees, mut attentes) = (0, 0, 0);
        let (mut courante, mut i) = (usize::MAX, 0);
        while t < duree * 1e3 {
            while i + 1 < n && vues[i + 1].arrivee <= t {
                i += 1;
            }
            let ns = |ms: f64| (ms * 1e6) as u64 + 1;
            let lu = match vues.get(i).filter(|v| corrige && v.arrivee <= t) {
                Some(v) => t + c.attente(ns(t), ns(v.arrivee), ns(periode)) as f64 / 1e6,
                None => t,
            };
            while i + 1 < n && vues[i + 1].arrivee <= lu {
                i += 1;
            }
            let prete = n > 0 && vues[i].prete <= lu;
            if n > 0 && i != courante && (prete || attentes >= 3) {
                courante = i;
                montrees += 1;
                attentes = 0;
            } else {
                attentes += usize::from(n > 0 && i != courante);
                repetees += 1;
            }
            t += periode;
        }
        println!(
            "  {} décalage {:.1} ms : {montrees} montrées, {} sautées, {repetees} rafraîchissements sans image nouvelle",
            if corrige { "corrigé," } else { "avant,  " },
            k as f64 * periode / 8.0,
            n.saturating_sub(montrees)
        );
    }
}
