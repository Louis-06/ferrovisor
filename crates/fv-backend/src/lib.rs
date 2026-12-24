//! Trait `Backend` et backend natif `fv-vmm` (phase 10), seul moteur de production.

mod common;
pub mod crash;
mod error;
pub mod host3d;
pub mod native;
mod native_snapshot;
pub mod netcards;
mod process;
mod qmp;
pub mod regional;
pub mod relay;
pub mod sharing;
mod tools;
pub mod tools_media;
pub mod transfer;
mod unattend;
pub mod usb;
mod winlocale;

pub use common::{
    build_relay_args, build_swtpm_args, relay_binary, shell_quote, shell_quote_always,
};
pub use error::BackendError;
pub use native::NativeBackend;
pub use qmp::{qmp_execute, qmp_execute_with, QmpClient};
pub use tools::{doctor, doctor_with, missing_tools_command, DoctorCheck, DoctorContext, Tools};
pub use unattend::{applies_to as unattend_applies, autounattend_xml, remove_unattend};

use std::path::Path;

use fv_config::VmBundle;
use serde::{Deserialize, Serialize};

/// État d'exécution d'une VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum VmState {
    Stopped,
    Starting,
    Running,
    Stopping,
    Error(String),
}

impl std::fmt::Display for VmState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stopped => f.write_str("arrêtée"),
            Self::Starting => f.write_str("démarrage"),
            Self::Running => f.write_str("en cours"),
            Self::Stopping => f.write_str("arrêt en cours"),
            Self::Error(e) => write!(f, "erreur : {e}"),
        }
    }
}

/// Informations sur une VM démarrée.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningVm {
    pub engine_pid: u32,
    pub swtpm_pid: Option<u32>,
}

/// Options propres à un lancement (ne modifient pas la configuration).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StartOptions {
    /// Démarre avec le processeur à l'arrêt (`-S`) : l'invité ne s'exécute pas avant `vm_resume`
    /// (restauration d'un instantané à chaud sur une VM fraîchement lancée).
    pub paused: bool,
}

/// Progression d'une opération longue (instantané, clone).
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    /// Étape en cours, en français.
    pub phase: String,
    /// Avancement de 0 à 1 ; `None` si indéterminé.
    pub fraction: Option<f64>,
}

impl Progress {
    pub fn new(phase: impl Into<String>, fraction: Option<f64>) -> Self {
        Self {
            phase: phase.into(),
            fraction,
        }
    }
}

/// Rappel de progression (appelé depuis plusieurs threads possibles).
pub type ProgressFn<'a> = &'a (dyn Fn(Progress) + Sync);

/// Instantané interne qcow2 d'un disque.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskSnapshot {
    pub tag: String,
    /// Taille de l'état de la machine (mémoire) stocké avec l'instantané ; 0 si disque seul.
    pub vm_state_size: u64,
}

/// État d'exécution du processeur virtuel d'une VM en marche.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunState {
    pub running: bool,
    /// Statut QMP brut (`running`, `paused`, `restore-vm`, `prelaunch`…).
    pub status: String,
}

/// Moteur d'exécution d'une VM (VMM natif `fv-vmm` ; doublures dans les tests).
pub trait Backend: Send + Sync {
    /// Prépare les fichiers du bundle (disque, variables UEFI, dossiers).
    fn prepare(&self, bundle: &VmBundle) -> Result<(), BackendError>;
    /// Démarre la VM (processus détachés).
    fn start(&self, bundle: &VmBundle, opts: &StartOptions) -> Result<RunningVm, BackendError>;
    /// Arrête la VM : extinction ACPI si `graceful`, sinon arrêt immédiat.
    fn stop(&self, bundle: &VmBundle, graceful: bool) -> Result<(), BackendError>;
    /// État courant de la VM.
    fn status(&self, bundle: &VmBundle) -> VmState;
    /// Lignes de commande qui seraient exécutées par `start` (sans rien lancer).
    fn dry_run(&self, bundle: &VmBundle, opts: &StartOptions) -> Result<Vec<String>, BackendError>;
    /// Envoie une combinaison de touches (noms de touches du protocole de contrôle, pressées ensemble).
    fn send_keys(&self, _bundle: &VmBundle, _keys: &[String]) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("send-key".into()))
    }
    /// Capture l'écran de la VM dans un fichier PNG (chemin absolu).
    fn screendump(&self, _bundle: &VmBundle, _path: &Path) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("screenshot".into()))
    }
    /// Demande à l'invité, à chaud, de passer à `width` x `height` : le GPU virtio annonce la
    /// nouvelle taille (`GET_DISPLAY_INFO`, EDID) et signale le changement de configuration.
    fn set_display_size(
        &self,
        _bundle: &VmBundle,
        _width: u32,
        _height: u32,
    ) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("résolution à chaud".into()))
    }
    /// Prépare l'ISO « Outils Ferrovisor » (téléchargement ou copie de virtio-win, puis
    /// construction) dans `data_root` et renvoie son chemin.
    fn prepare_tools_media(
        &self,
        data_root: &Path,
        virtio_from: Option<&Path>,
    ) -> Result<std::path::PathBuf, BackendError> {
        let virtio = tools_media::fetch_virtio_win(&data_root.join("cache"), virtio_from)?;
        tools_media::build_tools_iso(&data_root.join("tools"), &virtio)
    }
    /// Branche à chaud l'ISO des outils sur une VM en cours (sans modifier la configuration).
    fn hotplug_tools_media(&self, _bundle: &VmBundle, _iso: &Path) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("branchement à chaud".into()))
    }
    /// Débranche à chaud le média des outils d'une VM en cours.
    fn hotunplug_tools_media(&self, _bundle: &VmBundle) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("débranchement à chaud".into()))
    }
    /// Instantanés internes du disque (lecture seule : possible VM en marche).
    fn list_disk_snapshots(&self, _bundle: &VmBundle) -> Result<Vec<DiskSnapshot>, BackendError> {
        Err(BackendError::Unsupported("instantanés".into()))
    }
    /// Instantané interne du disque (VM arrêtée uniquement).
    fn create_disk_snapshot(&self, _bundle: &VmBundle, _tag: &str) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("instantanés".into()))
    }
    /// Instantané du disque d'une VM en marche mais **en pause** (rien ne s'écrit pendant la copie).
    fn create_disk_snapshot_paused(
        &self,
        _bundle: &VmBundle,
        _tag: &str,
    ) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("instantanés".into()))
    }
    /// Revient à un instantané interne du disque (VM arrêtée uniquement).
    fn apply_disk_snapshot(&self, _bundle: &VmBundle, _tag: &str) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("instantanés".into()))
    }
    /// Supprime un instantané interne du disque (VM arrêtée uniquement).
    fn delete_disk_snapshot(&self, _bundle: &VmBundle, _tag: &str) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("instantanés".into()))
    }
    /// État du processeur virtuel d'une VM en marche.
    fn vm_run_state(&self, _bundle: &VmBundle) -> Result<RunState, BackendError> {
        Err(BackendError::Unsupported("état d'exécution".into()))
    }
    /// Suspend l'exécution de l'invité (VM en marche).
    fn vm_pause(&self, _bundle: &VmBundle) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("pause".into()))
    }
    /// Reprend l'exécution de l'invité.
    fn vm_resume(&self, _bundle: &VmBundle) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("reprise".into()))
    }
    /// Le média des outils est-il branché (périphérique présent) sur la VM en marche ?
    fn tools_media_attached(&self, _bundle: &VmBundle) -> Result<bool, BackendError> {
        Err(BackendError::Unsupported("média des outils".into()))
    }
    /// Instantané à chaud (disque + mémoire + appareils) d'une VM en marche. Renvoie la taille
    /// de l'état de la machine. [`BackendError::LiveSnapshotBlocked`] si un appareil n'est pas
    /// migrable.
    fn live_snapshot_save(
        &self,
        _bundle: &VmBundle,
        _tag: &str,
        _progress: ProgressFn<'_>,
    ) -> Result<u64, BackendError> {
        Err(BackendError::Unsupported("instantané à chaud".into()))
    }
    /// Restaure un instantané à chaud sur une VM en marche (mêmes appareils qu'à la sauvegarde).
    /// En cas d'échec, la VM reste dans un état incohérent : l'appelant doit le signaler.
    fn live_snapshot_load(
        &self,
        _bundle: &VmBundle,
        _tag: &str,
        _progress: ProgressFn<'_>,
    ) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("instantané à chaud".into()))
    }
    /// Le moteur sait-il prendre un instantané avec la mémoire ? `Err(raison)` sinon (l'appelant
    /// propose alors l'arrêt de Windows puis l'instantané à froid).
    fn live_snapshot_support(&self, _bundle: &VmBundle) -> Result<(), String> {
        Ok(())
    }
    /// Supprime un instantané (à froid ou à chaud) d'une VM en marche.
    fn live_snapshot_delete(&self, _bundle: &VmBundle, _tag: &str) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("instantané à chaud".into()))
    }
    /// Espace réellement occupé par le disque, en octets.
    fn disk_usage_bytes(&self, _bundle: &VmBundle) -> Result<u64, BackendError> {
        Err(BackendError::Unsupported("disk usage".into()))
    }
}
