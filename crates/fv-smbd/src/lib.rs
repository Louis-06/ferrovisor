//! `fv-smbd` : serveur SMB 3 en Rust pour les dossiers partagés des VM Windows (étape 19k).
//!
//! Lancé une fois par connexion par la redirection `guestfwd` du réseau virtuel (entrée et sortie
//! standard = la connexion de l'invité), à la place de `smbd` de Samba. Voir `docs/phase-19k.md`.

pub mod client;
pub mod config;
pub mod crypto;
mod fsevents;
pub mod fsops;
mod locks;
pub mod log;
pub mod names;
mod notify;
pub mod ntlm;
mod ops;
pub mod proto;
pub mod rpc;
pub mod server;
pub mod spnego;
pub mod status;
pub mod wire;

pub use config::{Config, ShareCfg};
pub use server::Server;
