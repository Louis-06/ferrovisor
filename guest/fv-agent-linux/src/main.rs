//! Agent Ferrovisor pour Linux (étape 16c), un seul binaire statique (`aarch64-unknown-linux-musl`) :
//!
//! - `fv-agent run` : le service. Possède le port virtio-série `io.github.ferrovisor.agent.0`
//!   (`/dev/virtio-ports/…`, réservé à root), parle le protocole de `fv-agent-proto` (même protocole
//!   que l'agent Windows) : `Ping`, `Hello`, informations, exécution de commandes, arrêt et
//!   redémarrage, diagnostic, mise à jour par l'hôte ;
//! - `fv-agent install | uninstall | status | version | secure-console` : installation hors ligne,
//!   sans script (le binaire se copie lui-même, écrit l'unité systemd et la démarre).
//!
//! - `fv-agent session` : l'assistant de session (étape 16d), lancé dans la session graphique de
//!   l'utilisateur (démarrage XDG) : presse-papiers texte et échelle d'affichage (voir `assistant`) ;
//! - `fv-agent desktop setup|run|status` : installation d'un bureau graphique par cloud-init (voir `desktop`).

mod assistant;
mod console;
mod desktop;
mod exec;
mod identity;
mod install;
mod log;
mod netcfg;
mod port;
mod provision;
mod regional;
mod seat;
mod service;
mod session;
mod share;
mod sysinfo;
mod target;
mod update;

/// Version de l'agent annoncée à l'hôte.
pub const AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("run") | Some("--service") => service::run(),
        Some("install") => install::cmd_install(&args[1..]),
        Some("uninstall") => install::cmd_uninstall(&args[1..]),
        Some("status") => install::cmd_status(&args[1..]),
        Some("secure-console") => console::cmd_secure_console(&args[1..]),
        Some("session") => assistant::run(&args[1..]),
        Some("desktop") => desktop::cmd(&args[1..]),
        Some("regional") => regional::cmd(&args[1..]),
        Some("target-setup") => target::cmd_target_setup(&args[1..]),
        Some("firstboot") => target::cmd_firstboot(&args[1..]),
        Some("version") | Some("--version") => {
            println!("{}", install::version_line());
            0
        }
        _ => {
            eprintln!(
                "usage : fv-agent <run | install [--force] [--no-start] | uninstall | status | \
                 secure-console | session | desktop | regional | target-setup | firstboot | version>\n\
                 Agent Ferrovisor (protocole v{}).",
                fv_agent_proto::PROTOCOL_VERSION
            );
            2
        }
    };
    std::process::exit(code);
}
