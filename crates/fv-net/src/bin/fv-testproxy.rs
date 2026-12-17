//! Proxy de test (SOCKS5 et HTTP CONNECT sur le même port), pour les essais réels de l'étape 15d.
//! Écoute sur 127.0.0.1 seulement. Chaque connexion est journalisée sur la sortie standard.
//!
//! `fv-testproxy [--port N] [--user U --password P] [--no-udp]`

use fv_net::testproxy::{ProxyOpts, TestProxy};

fn main() {
    let mut o = ProxyOpts {
        echo: true,
        ..Default::default()
    };
    let (mut user, mut pass) = (None, None);
    let mut a = std::env::args().skip(1);
    while let Some(k) = a.next() {
        match k.as_str() {
            "--port" => o.port = a.next().and_then(|v| v.parse().ok()),
            "--user" => user = a.next(),
            "--password" => pass = a.next(),
            "--no-udp" => o.no_udp = true,
            _ => {
                eprintln!("usage : fv-testproxy [--port N] [--user U --password P] [--no-udp]");
                std::process::exit(2);
            }
        }
    }
    if let (Some(u), Some(p)) = (user, pass) {
        o.auth = Some((u, p));
    }
    let p = match TestProxy::start(o) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("fv-testproxy : {e}");
            std::process::exit(1);
        }
    };
    println!("fv-testproxy écoute sur 127.0.0.1:{}", p.port());
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
