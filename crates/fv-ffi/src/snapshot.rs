//! Instantanés et clones exposés à Swift.

use std::sync::Arc;

use fv_core::{
    CloneOptions, Progress, RestoreOptions, RestoreOutcome, SnapshotEntry, SnapshotKind,
};

use crate::{FvError, FvManager, VmInfo};

/// Progression d'une opération longue (appelée depuis un fil d'arrière-plan : revenir sur le
/// fil principal côté Swift).
#[uniffi::export(with_foreign)]
pub trait ProgressListener: Send + Sync {
    /// `fraction` entre 0 et 1, ou `None` si l'avancement est indéterminé.
    fn on_progress(&self, phase: String, fraction: Option<f64>);
}

/// Un instantané d'une VM.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SnapshotInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Date de création (secondes Unix).
    pub created_at: i64,
    /// Avec la mémoire (instantané à chaud) ; sinon à froid.
    pub is_live: bool,
    /// Disque copié sans arrêter la VM.
    pub while_running: bool,
    /// Pris sans demander.
    pub auto: bool,
    /// Taille de la mémoire enregistrée, en octets (0 à froid).
    pub vm_state_bytes: u64,
    /// L'instantané existe encore dans le disque (faux = à retirer de la liste).
    pub disk_present: bool,
    /// État courant de la VM : dernier instantané pris ou restauré.
    pub current: bool,
    pub memory_mib: u64,
}

impl From<SnapshotEntry> for SnapshotInfo {
    fn from(e: SnapshotEntry) -> Self {
        Self {
            memory_mib: e.meta.hardware.as_ref().map_or(0, |h| h.memory_mib),
            id: e.meta.id,
            name: e.meta.name,
            description: e.meta.description,
            created_at: e.meta.created_at.timestamp(),
            is_live: e.meta.kind == SnapshotKind::Live,
            while_running: e.meta.while_running,
            auto: e.meta.auto,
            vm_state_bytes: e.vm_state_bytes,
            disk_present: e.disk_present,
            current: e.current,
        }
    }
}

/// Résultat d'une restauration.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RestoreResult {
    /// La mémoire a été rechargée : Windows n'a pas redémarré.
    pub resumed_memory: bool,
    /// Réserve à afficher (restauration réussie mais mémoire non rechargée, par exemple).
    pub warning: Option<String>,
}

impl From<RestoreOutcome> for RestoreResult {
    fn from(o: RestoreOutcome) -> Self {
        Self {
            resumed_memory: o.resumed_memory,
            warning: fv_i18n::tr_opt(o.warning),
        }
    }
}

/// Adapte l'écouteur Swift (optionnel) au rappel de progression du cœur.
pub(crate) fn bridge(listener: Option<Arc<dyn ProgressListener>>) -> impl Fn(Progress) + Sync {
    move |p: Progress| {
        if let Some(l) = &listener {
            l.on_progress(p.phase, p.fraction);
        }
    }
}

/// Réglages d'un clonage (`fv_core::CloneOptions`).
#[derive(Debug, Clone, Default, uniffi::Record)]
pub struct CloneSettings {
    pub keep_snapshots: bool,
    pub fresh_tpm: bool,
    /// Instantané à cloner au lieu de l'état actuel.
    pub snapshot: Option<String>,
    pub template: bool,
}

#[uniffi::export]
impl FvManager {
    /// Instantanés d'une VM, du plus ancien au plus récent.
    pub fn list_snapshots(&self, name: String) -> Result<Vec<SnapshotInfo>, FvError> {
        Ok(self
            .manager
            .snapshots(&name)?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    /// Prend un instantané : à froid (VM arrêtée) ou à chaud avec la mémoire (VM en marche).
    /// Bloquant : à appeler hors du thread principal. `FvError::LiveSnapshotUnsupported` si le
    /// chaud est impossible.
    pub fn take_snapshot(
        &self,
        name: String,
        snapshot_name: String,
        description: String,
        listener: Option<Arc<dyn ProgressListener>>,
    ) -> Result<SnapshotInfo, FvError> {
        let snap =
            self.manager
                .take_snapshot(&name, &snapshot_name, &description, &bridge(listener))?;
        self.snapshot_info(&name, &snap.id)
    }

    /// Instantané du disque seul, sans arrêter la VM (figée quelques secondes).
    pub fn take_snapshot_disk_only(
        &self,
        name: String,
        snapshot_name: String,
        description: String,
        listener: Option<Arc<dyn ProgressListener>>,
    ) -> Result<SnapshotInfo, FvError> {
        let snap = self.manager.take_snapshot_disk_only(
            &name,
            &snapshot_name,
            &description,
            &bridge(listener),
        )?;
        self.snapshot_info(&name, &snap.id)
    }

    /// Arrête Windows proprement, prend un instantané à froid, puis redémarre si `restart`.
    pub fn take_snapshot_after_shutdown(
        &self,
        name: String,
        snapshot_name: String,
        description: String,
        restart: bool,
        listener: Option<Arc<dyn ProgressListener>>,
    ) -> Result<SnapshotInfo, FvError> {
        let snap = self.manager.take_snapshot_after_shutdown(
            &name,
            &snapshot_name,
            &description,
            restart,
            &bridge(listener),
        )?;
        self.snapshot_info(&name, &snap.id)
    }

    /// Revient à un instantané (id ou nom). L'état actuel non sauvegardé est perdu.
    pub fn restore_snapshot(
        &self,
        name: String,
        snapshot: String,
        restore_config: bool,
        resume_memory: bool,
        listener: Option<Arc<dyn ProgressListener>>,
    ) -> Result<RestoreResult, FvError> {
        Ok(self
            .manager
            .restore_snapshot(
                &name,
                &snapshot,
                RestoreOptions {
                    restore_config,
                    resume_memory,
                },
                &bridge(listener),
            )?
            .into())
    }

    /// `every_hours` = 0 : désactivés.
    pub fn set_auto_snapshots(
        &self,
        name: String,
        every_hours: u32,
        keep: u32,
    ) -> Result<(), FvError> {
        self.manager.set_auto_snapshots(&name, every_hours, keep)?;
        Ok(())
    }

    /// Prend l'instantané automatique de la VM s'il est temps ; vrai s'il a été pris.
    pub fn auto_snapshot(&self, name: String) -> Result<bool, FvError> {
        Ok(self
            .manager
            .auto_snapshot(&name, chrono::Utc::now())?
            .is_some())
    }

    pub fn delete_snapshot(&self, name: String, snapshot: String) -> Result<(), FvError> {
        Ok(self.manager.delete_snapshot(&name, &snapshot)?)
    }

    /// Clone une VM arrêtée (copie instantanée APFS). Bloquant : hors du thread principal.
    pub fn clone_vm(
        &self,
        name: String,
        new_name: String,
        settings: CloneSettings,
        listener: Option<Arc<dyn ProgressListener>>,
    ) -> Result<VmInfo, FvError> {
        Ok(self
            .manager
            .clone_vm(
                &name,
                &new_name,
                CloneOptions {
                    keep_snapshots: settings.keep_snapshots,
                    fresh_tpm: settings.fresh_tpm,
                    snapshot: settings.snapshot,
                    template: settings.template,
                },
                &bridge(listener),
            )?
            .into())
    }
}

/// Ce qu'annonce un fichier exporté.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ExportSummary {
    /// Nom d'origine, ou un nom proche encore libre.
    pub free_name: String,
    pub disk_bytes: u64,
}

#[uniffi::export]
impl FvManager {
    /// Écrit la VM arrêtée dans `path`, remplacé s'il existe.
    pub fn export_vm(
        &self,
        name: String,
        path: String,
        listener: Option<Arc<dyn ProgressListener>>,
    ) -> Result<(), FvError> {
        self.manager
            .export_vm(&name, path.as_ref(), &bridge(listener))?;
        Ok(())
    }

    pub fn disk_usage(&self, name: String) -> Result<u64, FvError> {
        Ok(self.manager.disk_usage(&name)?)
    }

    pub fn inspect_export(&self, path: String) -> Result<ExportSummary, FvError> {
        let s = fv_core::inspect_export(path.as_ref())?;
        Ok(ExportSummary {
            free_name: self.manager.free_name(&s.name),
            disk_bytes: s.disk_bytes,
        })
    }

    pub fn import_vm(
        &self,
        path: String,
        name: String,
        listener: Option<Arc<dyn ProgressListener>>,
    ) -> Result<VmInfo, FvError> {
        Ok(self
            .manager
            .import_vm(path.as_ref(), &name, &bridge(listener))?
            .into())
    }
}

impl FvManager {
    fn snapshot_info(&self, vm: &str, id: &str) -> Result<SnapshotInfo, FvError> {
        self.manager
            .snapshots(vm)?
            .into_iter()
            .find(|e| e.meta.id == id)
            .map(Into::into)
            .ok_or_else(|| FvError::Backend {
                message: fv_i18n::tr(format!("instantané {id} introuvable après sa création")),
            })
    }
}
