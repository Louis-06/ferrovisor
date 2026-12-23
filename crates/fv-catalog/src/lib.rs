//! Catalogue d'images cloud Linux (étape 16b) : liste épinglée des images officielles, cache
//! partagé (`<données>/images/`), téléchargement HTTPS avec reprise et vérification de la somme,
//! extraction des archives `tar.xz` (Kali). Tout en Rust : aucun `curl`, `tar` ni `xz` externes.

pub mod cache;
pub mod catalog;
pub mod fetch;
pub mod release;
pub mod tarxz;
#[doc(hidden)]
pub mod testserver;

pub use cache::{Cache, CacheState};
pub use catalog::{entries, find, find_distro, Checksum, Entry, Format, Signature, Target};
pub use fetch::{fetch, fetch_file, FetchOptions, Phase, Progress, TEST_BASE_ENV};

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("image « {0} » inconnue du catalogue")]
    Unknown(String),
    #[error("téléchargement annulé")]
    Cancelled,
    #[error("réseau : {0}")]
    Network(String),
    #[error(
        "{file} : somme {algo} incorrecte (attendue {expected}, obtenue {actual}) : fichier refusé{hint}"
    )]
    Checksum {
        file: String,
        algo: &'static str,
        expected: String,
        actual: String,
        hint: String,
    },
    #[error("{file} : taille inattendue ({actual} octets au lieu de {expected})")]
    Size {
        file: String,
        expected: u64,
        actual: u64,
    },
    #[error("archive : {0}")]
    Archive(String),
    #[error("{context} : {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{0}")]
    Invalid(String),
}

impl CatalogError {
    pub(crate) fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    pub(crate) fn path_io(what: &str, path: &std::path::Path, source: std::io::Error) -> Self {
        Self::io(format!("{what} {}", path.display()), source)
    }
}

/// Dossier du cache par défaut : `<données>/images` (`$FV_HOME/images` ou
/// `~/Library/Application Support/Ferrovisor/images`).
pub fn default_cache_dir() -> PathBuf {
    fv_config::data_root().join("images")
}
