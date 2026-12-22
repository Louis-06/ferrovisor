//! `fv-netd` : démon réseau de Ferrovisor (sans privilège, un par utilisateur).
use std::path::PathBuf;

fn main() {
    // Un descripteur par connexion NAT : 256 (défaut d'une app lancée par le Finder) ne suffit pas.
    fv_fspass::raise_nofile_limit();
    let mut home: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--home" => home = args.next().map(PathBuf::from),
            "--help" | "-h" => {
                println!("fv-netd [--home DOSSIER]  (défaut : $FV_HOME ou ~/Library/Application Support/Ferrovisor)");
                return;
            }
            o => {
                eprintln!("option inconnue : {o}");
                std::process::exit(2);
            }
        }
    }
    let home = home.unwrap_or_else(fv_net::default_home);
    match fv_net::daemon::run(&home) {
        Ok(_) => {}
        Err(e) => {
            eprintln!("fv-netd : {e}");
            std::process::exit(1);
        }
    }
}
