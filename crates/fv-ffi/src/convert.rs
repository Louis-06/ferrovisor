//! Conversion des VM historiques vers le moteur natif et contrôles de création, exposés à Swift.

use std::sync::Arc;

use fv_config::BackendKind;
use fv_core::{ConversionOutcome, ConvertOptions, ConvertPlan, CreateRequest};

use crate::snapshot::{bridge, ProgressListener};
use crate::{CreateVmRequest, FvError, FvManager};

/// Ce que ferait une conversion de moteur.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ConvertPlanInfo {
    pub to_native: bool,
    pub possible: bool,
    pub blockers: Vec<String>,
    pub warnings: Vec<String>,
    pub unchanged: Vec<String>,
    pub changed: Vec<String>,
    pub source_bytes: u64,
    pub free_bytes: u64,
}

impl From<ConvertPlan> for ConvertPlanInfo {
    fn from(p: ConvertPlan) -> Self {
        Self {
            to_native: p.to == BackendKind::Native,
            possible: p.possible(),
            blockers: fv_i18n::tr_all(p.blockers),
            warnings: fv_i18n::tr_all(p.warnings),
            unchanged: fv_i18n::tr_all(p.unchanged),
            changed: fv_i18n::tr_all(p.changed),
            source_bytes: p.source_bytes,
            free_bytes: p.free_bytes,
        }
    }
}

/// Résultat d'une conversion.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ConversionInfo {
    pub to_native: bool,
    pub warnings: Vec<String>,
    /// Place occupée par l'ancien disque conservé.
    pub backup_bytes: u64,
    pub new_disk_bytes: u64,
    pub seconds: f64,
}

impl From<ConversionOutcome> for ConversionInfo {
    fn from(o: ConversionOutcome) -> Self {
        Self {
            to_native: o.to == BackendKind::Native,
            warnings: fv_i18n::tr_all(o.warnings),
            backup_bytes: o.backup_bytes,
            new_disk_bytes: o.new_disk_bytes,
            seconds: o.seconds,
        }
    }
}

/// Sauvegarde laissée par une conversion (ancien disque conservé).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ConversionBackupInfo {
    /// Moteur d'avant la conversion.
    pub from_native: bool,
    pub complete: bool,
    pub old_disk_bytes: u64,
}

#[uniffi::export]
impl FvManager {
    /// Ce que le moteur natif ne peut pas honorer pour cette demande sur cette machine (vide :
    /// rien ne s'oppose). À afficher dans l'assistant ; la création refuse de toute façon.
    pub fn new_vm_blockers(&self, req: CreateVmRequest) -> Vec<String> {
        fv_i18n::tr_all({
            let req: CreateRequest = req.into();
            fv_core::native_blockers(&req)
        })
    }

    /// Ce que ferait la conversion de la VM vers le moteur natif (rien n'est modifié). Si le disque
    /// a des instantanés internes, la conversion est refusée avec l'explication (les options
    /// `--drop-snapshots` et `--keep-snapshot` sont dans `fvctl`).
    pub fn plan_convert_engine(
        &self,
        name: String,
        to_native: bool,
    ) -> Result<ConvertPlanInfo, FvError> {
        Ok(self
            .manager
            .convert_plan(&name, kind(to_native), &ConvertOptions::default())?
            .into())
    }

    /// Convertit la VM arrêtée (long : relit et réécrit le disque ; hors du thread principal).
    pub fn convert_engine(
        &self,
        name: String,
        to_native: bool,
        verify: bool,
        listener: Option<Arc<dyn ProgressListener>>,
    ) -> Result<ConversionInfo, FvError> {
        Ok(self
            .manager
            .convert_backend(
                &name,
                kind(to_native),
                ConvertOptions {
                    verify,
                    ..ConvertOptions::default()
                },
                &bridge(listener),
            )?
            .into())
    }

    /// Sauvegarde de la dernière conversion, s'il y en a une.
    pub fn conversion_backup(&self, name: String) -> Result<Option<ConversionBackupInfo>, FvError> {
        Ok(self
            .manager
            .conversion_backup(&name)?
            .map(|b| ConversionBackupInfo {
                from_native: b.from == BackendKind::Native,
                complete: b.complete,
                old_disk_bytes: b.old_disk_bytes,
            }))
    }

    /// Annule la dernière conversion (perd ce qui a été fait dans Windows depuis).
    pub fn revert_engine_conversion(
        &self,
        name: String,
        listener: Option<Arc<dyn ProgressListener>>,
    ) -> Result<(), FvError> {
        self.manager.revert_conversion(&name, &bridge(listener))?;
        Ok(())
    }

    /// Valide la conversion : supprime l'ancien disque. Renvoie la place libérée.
    pub fn discard_conversion_backup(&self, name: String) -> Result<u64, FvError> {
        Ok(self.manager.discard_conversion_backup(&name)?)
    }
}

fn kind(to_native: bool) -> BackendKind {
    if to_native {
        BackendKind::Native
    } else {
        BackendKind::Qemu
    }
}
