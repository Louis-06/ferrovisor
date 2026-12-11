//! Secure Boot de Ferrovisor (phase 8).
//!
//! - [`keys`] : PK, KEK et certificat de signature de pilotes, générés localement ;
//! - [`ms`] : certificats et révocations officiels de Microsoft, vérifiés par empreinte ;
//! - [`esl`], [`varstore`] : formats UEFI (listes de signatures, magasin de variables EDK2) ;
//! - [`enroll`] : fabrication du fichier de variables d'une VM, et lecture de son état ;
//! - [`firmware`] : recherche du firmware Ferrovisor construit par `scripts/build-firmware.sh`.
//!
//! Voir `docs/phase-8.md`.

pub mod enroll;
pub mod esl;
pub mod firmware;
pub mod guid;
pub mod keys;
pub mod ms;
pub mod varstore;

use std::io;

pub use enroll::{build_vars, status, Enrollment, SbStatus, SigInfo};
pub use firmware::{FerrovisorFirmware, FirmwareManifest};
pub use keys::{keys_dir, FerrovisorCerts};

#[derive(Debug, thiserror::Error)]
pub enum SbError {
    #[error("{0}")]
    Format(String),
    #[error("{0}")]
    Missing(String),
    #[error("intégrité : {0}")]
    Integrity(String),
    #[error("{0}")]
    Tool(String),
    #[error("{what} : {source}")]
    Io {
        what: String,
        #[source]
        source: io::Error,
    },
}

impl SbError {
    pub fn io(what: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            what: what.into(),
            source,
        }
    }
}
