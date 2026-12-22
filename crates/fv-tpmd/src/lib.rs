//! `fv-tpmd` : le TPM 2.0 virtuel de Ferrovisor (étape 19l). Un démon Rust qui lie `libtpms` en
//! statique et remplace `swtpm socket` : même ligne de commande (pour les options utilisées),
//! même protocole de contrôle, même format des fichiers d'état, donc plus de glib, de json-glib
//! ni de gettext de Homebrew. Voir `docs/phase-19l.md`.

pub mod consts;
pub mod daemon;
pub mod engine;
#[cfg(fv_libtpms)]
pub mod libtpms;
pub mod log;
pub mod nvstore;
pub mod options;

mod cli;
pub use cli::main_entry;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Vrai si le démon a été construit avec libtpms (sinon il refuse de démarrer un TPM).
pub const HAS_LIBTPMS: bool = cfg!(fv_libtpms);
