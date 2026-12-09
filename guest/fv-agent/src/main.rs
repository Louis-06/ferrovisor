//! Agent Ferrovisor : tourne dans la session Windows de l'utilisateur et dialogue avec le Mac
//! par le port virtio-série `io.github.ferrovisor.agent.0` (presse-papiers, arrêt, résolution).

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg_attr(not(windows), allow(dead_code))]
mod logic;

#[cfg(windows)]
mod diag;
#[cfg(windows)]
mod share;
#[cfg(windows)]
mod viogpu;
#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() {
    win::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "fv-agent ne fonctionne que sous Windows (protocole v{})",
        fv_agent_proto::PROTOCOL_VERSION
    );
    std::process::exit(1);
}
