//! Agent Ferrovisor pour Windows, un binaire à trois rôles :
//!
//! - `fv-agent.exe --service` : service `FerrovisorAgent` (LocalSystem) qui possède le port
//!   virtio-série `io.github.ferrovisor.agent.0` (réservé aux administrateurs et à SYSTEM par le
//!   pilote vioserial), traite l'arrêt et le diagnostic système, et relaie le reste ;
//! - `fv-agent.exe --taille-connexion` : lancé par le service, sans privilège, sur l'écran de connexion
//!   (pilote 3D seulement) ; applique la taille voulue par l'hôte et se termine aussitôt ;
//! - `fv-agent.exe` (sans argument) : assistant de la session de l'utilisateur (presse-papiers,
//!   résolution, échelle, montage SMB, glisser-déposer, fichiers copiés ou glissés vers le Mac), relié au service par le tube `\\.\pipe\FerrovisorAgent`.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg_attr(not(windows), allow(dead_code))]
mod logic;

#[cfg(windows)]
mod apps;
#[cfg(windows)]
mod coherence;
#[cfg(windows)]
mod diag;
#[cfg(windows)]
mod dragdrop;
#[cfg(windows)]
mod dragtarget;
#[cfg(windows)]
mod exec;
#[cfg(windows)]
mod export;
#[cfg(windows)]
mod gpudriver;
#[cfg(windows)]
mod identity;
#[cfg(windows)]
mod io;
#[cfg(windows)]
mod power;
#[cfg(windows)]
mod prive;
#[cfg(windows)]
mod screens;
#[cfg(windows)]
mod service;
#[cfg(windows)]
mod share;
#[cfg(windows)]
mod update;
#[cfg(windows)]
mod viogpu;
#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("--service") => service::run(),
        Some(logic::LOGIN_SIZE_ARG) => std::process::exit(viogpu::login_size_once()),
        None => win::run(),
        Some(_) => std::process::exit(2),
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "fv-agent ne fonctionne que sous Windows (protocole v{})",
        fv_agent_proto::PROTOCOL_VERSION
    );
    std::process::exit(1);
}
