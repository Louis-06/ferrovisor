//! Clic de souris par VNC (test d'entrées) : `vnc_click <vnc.sock> <x> <y> [double]`.
//! Déplace le pointeur en (x, y) (coordonnées du framebuffer), appuie puis relâche le bouton gauche.

use std::time::Duration;

use fv_display::{DisplaySource, VncSource};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        eprintln!("usage : vnc_click <vnc.sock> <x> <y> [double]");
        std::process::exit(2);
    }
    let (x, y): (u32, u32) = (a[2].parse().expect("x"), a[3].parse().expect("y"));
    let src = VncSource::connect(&a[1]).unwrap_or_else(|e| {
        eprintln!("connexion impossible : {e}");
        std::process::exit(1);
    });
    std::thread::sleep(Duration::from_millis(500));
    let n = if a.get(4).is_some_and(|v| v == "double") {
        2
    } else {
        1
    };
    src.send_pointer(x, y, 0).expect("déplacement");
    std::thread::sleep(Duration::from_millis(200));
    for _ in 0..n {
        src.send_pointer(x, y, 1).expect("appui");
        std::thread::sleep(Duration::from_millis(60));
        src.send_pointer(x, y, 0).expect("relâchement");
        std::thread::sleep(Duration::from_millis(80));
    }
    std::thread::sleep(Duration::from_millis(300));
    src.close();
    println!("clic en ({x}, {y})");
}
