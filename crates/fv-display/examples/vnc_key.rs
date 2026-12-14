//! Touches par VNC (test d'entrées), comme le fait l'app : `vnc_key <vnc.sock> <geste>...`.
//!
//! Gestes : `d<code>` appui, `u<code>` relâchement, `t<code>` appui bref (codes de touche macOS,
//! décimaux : Ctrl gauche 59, Maj gauche 56, ⌘ gauche 55, C 8, V 9, A 0 en QWERTY), `c<caractère>`
//! caractère tapé selon la disposition Windows français (`send_char`), `w<ms>` pause.

use std::time::Duration;

use fv_display::{DisplaySource, GuestLayout, VncSource};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 3 {
        eprintln!("usage : vnc_key <vnc.sock> <geste>...  (d59 t8 u59 cc w200)");
        std::process::exit(2);
    }
    let src = VncSource::connect(&a[1]).unwrap_or_else(|e| {
        eprintln!("connexion impossible : {e}");
        std::process::exit(1);
    });
    std::thread::sleep(Duration::from_millis(500));
    let code = |s: &str| s.parse::<u16>().expect("code de touche");
    for g in &a[2..] {
        let (kind, rest) = g.split_at(1);
        let r = match kind {
            "d" => src.send_key(code(rest), true, false),
            "u" => src.send_key(code(rest), false, false),
            "t" => src
                .send_key(code(rest), true, false)
                .and_then(|_| src.send_key(code(rest), false, false)),
            "c" => src
                .send_char(
                    GuestLayout::WindowsFrench,
                    rest.chars().next().expect("caractère"),
                )
                .map(|_| ()),
            "w" => {
                std::thread::sleep(Duration::from_millis(rest.parse().expect("ms")));
                Ok(())
            }
            _ => panic!("geste inconnu : {g}"),
        };
        if let Err(e) = r {
            eprintln!("envoi impossible : {e}");
            std::process::exit(1);
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    std::thread::sleep(Duration::from_millis(300));
    src.close();
}
