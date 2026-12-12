use std::path::PathBuf;

/// Erreurs du backend.
#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    #[error("outils manquants : {0} (voir `fvctl doctor`)")]
    MissingTools(String),
    #[error("{context} : {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
    #[error("la commande {program} a échoué ({status}) : {stderr}")]
    CommandFailed {
        program: String,
        status: String,
        stderr: String,
    },
    #[error("la VM est déjà en cours d'exécution")]
    AlreadyRunning,
    #[error("la VM n'est pas en cours d'exécution")]
    NotRunning,
    #[error("délai dépassé : {0}")]
    Timeout(String),
    #[error("opération non prise en charge par ce backend : {0}")]
    Unsupported(String),
    #[error("erreur QMP : {0}")]
    Qmp(String),
    #[error("empreinte SHA-256 inattendue pour {path} : obtenu {actual}, attendu {expected}")]
    ChecksumMismatch {
        path: PathBuf,
        expected: String,
        actual: String,
    },
    #[error("média des outils : {0}")]
    ToolsMedia(String),
    #[error("chemin de socket trop long ({len} octets, maximum {max}) : {path}")]
    SocketPathTooLong {
        path: PathBuf,
        len: usize,
        max: usize,
    },
    #[error("instantané à chaud impossible : {0}")]
    LiveSnapshotBlocked(String),
    #[error("instantané : {0}")]
    Snapshot(String),
    #[error("dossier partagé : {0}")]
    Share(String),
    #[error("USB : {0}")]
    Usb(String),
    #[error(transparent)]
    Config(#[from] fv_config::ConfigError),
}

impl BackendError {
    pub(crate) fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }
}
