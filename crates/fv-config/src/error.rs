use std::path::PathBuf;

/// Erreurs liées à la configuration et au bundle.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("nom de VM invalide « {0} » : pas d'espace au début ni à la fin")]
    NameSpaces(String),
    #[error("nom de VM invalide « {0} » : 1 à 64 caractères parmi A-Z a-z 0-9 espace _ -")]
    InvalidName(String),
    #[error("nombre de vCPU invalide : {cpus} (attendu entre 1 et {max})")]
    InvalidCpus { cpus: u32, max: u32 },
    #[error("mémoire invalide : {memory_mib} Mio (attendu entre 1 et {max_mib} Mio, soit 75 % de la RAM de l'hôte)")]
    InvalidMemory { memory_mib: u64, max_mib: u64 },
    #[error("taille de disque invalide : {0} Gio (doit être > 0)")]
    InvalidDisk(u64),
    #[error("le bundle existe déjà : {0}")]
    BundleExists(PathBuf),
    #[error("bundle introuvable : {0}")]
    BundleNotFound(PathBuf),
    #[error("les réglages sont en cours de modification ailleurs (l'app ou fvctl) : réessayez dans un instant")]
    Locked,
    #[error("{context} : {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
    #[error("configuration illisible ({path}) : {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

impl ConfigError {
    pub(crate) fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }
}
