//! Catalogue d'images cloud Linux exposé à Swift (étape 16b) : liste avec l'état du cache,
//! téléchargement vérifié avec progression et annulation, vérification, suppression.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use fv_catalog::{CacheState, Entry, FetchOptions, Phase};

use crate::{FvError, FvManager};

/// État d'une image dans le cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ImageCacheState {
    Absent,
    /// Téléchargement interrompu : `cached_bytes` octets déjà reçus (reprise possible).
    Partial,
    /// Fichier complet (sa somme est vérifiée à l'usage).
    Cached,
    /// Fichier de taille inattendue : à supprimer.
    WrongSize,
}

/// Une image du catalogue.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CatalogImage {
    /// `ubuntu-26.04`
    pub id: String,
    /// `ubuntu`, `debian`, `fedora`, `kali` (comme `LinuxCreateRequest.distro`)
    pub distro: String,
    pub name: String,
    pub version: String,
    pub size_bytes: u64,
    pub state: ImageCacheState,
    /// Octets présents dans le cache (fichier complet ou partiel).
    pub cached_bytes: u64,
    /// Taille minimale du disque de la VM, en Gio.
    pub min_disk_gib: u64,
    /// Compte créé d'office par l'image : à ne pas réutiliser.
    pub default_user: String,
    /// `sudo`, `wheel`…
    pub admin_group: String,
    pub secure_boot: bool,
    /// Adresse « latest » : le catalogue peut devoir être mis à jour.
    pub rolling: bool,
    /// Archive à extraire à la création (Kali).
    pub archive: bool,
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ImagePhase {
    Connecting,
    Downloading,
    Verifying,
    Extracting,
}

/// Progression d'un téléchargement (appelée depuis un fil d'arrière-plan).
#[uniffi::export(with_foreign)]
pub trait ImageListener: Send + Sync {
    fn on_image_progress(
        &self,
        phase: ImagePhase,
        done_bytes: u64,
        total_bytes: u64,
        bytes_per_second: f64,
        source: String,
    );
}

/// Jeton d'annulation partagé avec l'opération longue (`cancel()` depuis le fil principal).
#[derive(uniffi::Object)]
pub struct CancelToken {
    flag: AtomicBool,
}

#[uniffi::export]
impl CancelToken {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            flag: AtomicBool::new(false),
        })
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }
}

fn info(e: &Entry, s: CacheState) -> CatalogImage {
    let (state, cached_bytes) = match s {
        CacheState::Absent => (ImageCacheState::Absent, 0),
        CacheState::Partial { bytes } => (ImageCacheState::Partial, bytes),
        CacheState::Present { bytes } => (ImageCacheState::Cached, bytes),
        CacheState::WrongSize { bytes } => (ImageCacheState::WrongSize, bytes),
    };
    CatalogImage {
        id: e.id.into(),
        distro: format!("{:?}", e.distro).to_lowercase(),
        name: e.name.into(),
        version: e.version.into(),
        size_bytes: e.size,
        state,
        cached_bytes,
        min_disk_gib: e.min_disk_gib,
        default_user: e.default_user.into(),
        admin_group: e.admin_groups.first().copied().unwrap_or("sudo").into(),
        secure_boot: e.secure_boot,
        rolling: e.rolling,
        archive: e.is_archive(),
        note: fv_i18n::tr(e.note),
    }
}

fn phase(p: Phase) -> ImagePhase {
    match p {
        Phase::Connecting => ImagePhase::Connecting,
        Phase::Downloading => ImagePhase::Downloading,
        Phase::Verifying => ImagePhase::Verifying,
        Phase::Extracting => ImagePhase::Extracting,
    }
}

#[uniffi::export]
impl FvManager {
    /// Le catalogue des images cloud avec l'état du cache.
    pub fn image_catalog(&self) -> Vec<CatalogImage> {
        self.manager
            .images()
            .into_iter()
            .map(|(e, s)| info(e, s))
            .collect()
    }

    /// Télécharge (ou reprend) l'image du catalogue dans le cache et en vérifie la somme ;
    /// renvoie le chemin du fichier. Long : hors du fil principal. Annulable par `cancel`
    /// (`FvError.Cancelled`) ; le téléchargement partiel est gardé pour une reprise.
    pub fn fetch_image(
        &self,
        id: String,
        listener: Option<Arc<dyn ImageListener>>,
        cancel: Arc<CancelToken>,
    ) -> Result<String, FvError> {
        let progress = |p: &fv_catalog::Progress| {
            if let Some(l) = &listener {
                l.on_image_progress(
                    phase(p.phase),
                    p.done,
                    p.total,
                    p.bytes_per_sec,
                    p.source.clone(),
                );
            }
        };
        let path = self.manager.fetch_image(
            &id,
            &FetchOptions {
                progress: &progress,
                cancel: &cancel.flag,
                test_base: None,
            },
        )?;
        Ok(path.to_string_lossy().into_owned())
    }

    /// Télécharge l'image disque d'une nouvelle version de l'app et vérifie sa somme ; renvoie son
    /// chemin. Annulable et repris comme [`Self::fetch_image`].
    pub fn fetch_update(
        &self,
        release: crate::NewRelease,
        listener: Option<Arc<dyn ImageListener>>,
        cancel: Arc<CancelToken>,
    ) -> Result<String, FvError> {
        let progress = |p: &fv_catalog::Progress| {
            if let Some(l) = &listener {
                l.on_image_progress(
                    phase(p.phase),
                    p.done,
                    p.total,
                    p.bytes_per_sec,
                    p.source.clone(),
                );
            }
        };
        let path = self.manager.fetch_update(
            &fv_catalog::release::NewRelease {
                version: release.version,
                url: release.url,
                notes: release.notes,
                dmg_size: release.dmg_size,
            },
            &FetchOptions {
                progress: &progress,
                cancel: &cancel.flag,
                test_base: None,
            },
        )?;
        Ok(path.to_string_lossy().into_owned())
    }

    /// Relit l'image du cache et en compare la somme à celle du catalogue.
    pub fn verify_image(&self, id: String, cancel: Arc<CancelToken>) -> Result<(), FvError> {
        Ok(self.manager.verify_image(&id, &cancel.flag, &|_| {})?)
    }

    /// Retire l'image du cache ; renvoie la place libérée en octets.
    pub fn remove_image(&self, id: String) -> Result<u64, FvError> {
        Ok(self.manager.remove_image(&id)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_expose_aux_quatre_distributions() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FV_HOME", dir.path());
        let m = FvManager::new();
        let list = m.image_catalog();
        let ids: Vec<_> = list.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(
            ids,
            ["ubuntu-26.04", "debian-13", "fedora-45", "kali-2026.3"]
        );
        let distros: Vec<_> = list.iter().map(|i| i.distro.as_str()).collect();
        assert_eq!(distros, ["ubuntu", "debian", "fedora", "kali"]);
        assert!(list.iter().all(|i| i.state == ImageCacheState::Absent));
        let fedora = &list[2];
        assert_eq!(fedora.admin_group, "wheel");
        assert!(list[3].archive && list[3].min_disk_gib == 25);
        // Sans réseau ni cache : l'identifiant inconnu est refusé, et la suppression d'une image
        // absente libère 0 octet.
        assert!(m
            .fetch_image("nope".into(), None, CancelToken::new())
            .is_err());
        assert_eq!(m.remove_image("debian-13".into()).unwrap(), 0);
        // Un fichier partiel est signalé comme tel.
        let images = dir.path().join("images");
        std::fs::create_dir_all(&images).unwrap();
        std::fs::write(
            images.join("debian-13-genericcloud-arm64.qcow2.part"),
            vec![0u8; 1234],
        )
        .unwrap();
        let d = &m.image_catalog()[1];
        assert_eq!((d.state, d.cached_bytes), (ImageCacheState::Partial, 1234));
        std::env::remove_var("FV_HOME");
    }

    #[test]
    fn jeton_d_annulation() {
        let t = CancelToken::new();
        assert!(!t.is_cancelled());
        t.cancel();
        assert!(t.is_cancelled());
    }
}
