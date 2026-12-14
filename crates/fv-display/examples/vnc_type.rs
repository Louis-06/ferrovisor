//! Frappe de texte par VNC (test d'entrées) : `vnc_type <vnc.sock> <texte>`.
//! Chaque caractère passe par `send_char` (disposition Windows français), comme le fait l'app.

use std::time::Duration;

use fv_display::{DisplaySource, GuestLayout, VncSource};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 3 {
        eprintln!("usage : vnc_type <vnc.sock> <texte>");
        std::process::exit(2);
    }
    let src = VncSource::connect(&a[1]).unwrap_or_else(|e| {
        eprintln!("connexion impossible : {e}");
        std::process::exit(1);
    });
    std::thread::sleep(Duration::from_millis(500));
    for ch in a[2].chars() {
        match src.send_char(GuestLayout::WindowsFrench, ch) {
            Ok(true) => {}
            Ok(false) => eprintln!("caractère non géré : {ch:?}"),
            Err(e) => {
                eprintln!("envoi impossible : {e}");
                std::process::exit(1);
            }
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    std::thread::sleep(Duration::from_millis(300));
    src.close();
    println!("texte envoyé : {}", a[2]);
}
