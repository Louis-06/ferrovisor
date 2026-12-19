//! Aiguillage par VM entre le backend natif et l'ancien backend (`vm.backend` de la
//! configuration). Depuis l'étape 17h, une VM historique n'est plus **démarrée** (refus avec la
//! commande de conversion) ; le reste (état, arrêt d'une séance d'avant la mise à jour,
//! instantanés internes pour la conversion) passe encore par l'ancien backend jusqu'en 17j.

use std::path::{Path, PathBuf};

use fv_config::{BackendKind, VmBundle};

use crate::{
    Backend, BackendError, DiskSnapshot, NativeBackend, ProgressFn, QemuBackend, RunState,
    RunningVm, StartOptions, VmState,
};

/// Choisit le backend d'après `config.json` du bundle (QEMU si la configuration est illisible :
/// les VM existantes ne changent jamais de moteur).
pub struct AutoBackend {
    qemu: Box<dyn Backend>,
    native: Box<dyn Backend>,
}

impl Default for AutoBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoBackend {
    pub fn new() -> Self {
        Self {
            qemu: Box::new(QemuBackend::new()),
            native: Box::new(NativeBackend::new()),
        }
    }

    /// Backends explicites (tests).
    pub fn with_backends(qemu: Box<dyn Backend>, native: Box<dyn Backend>) -> Self {
        Self { qemu, native }
    }

    fn pick(&self, bundle: &VmBundle) -> &dyn Backend {
        match bundle.load().map(|c| c.backend) {
            Ok(BackendKind::Native) => self.native.as_ref(),
            _ => self.qemu.as_ref(),
        }
    }
}

/// Refuse de démarrer une VM historique : pas de repli silencieux, la conversion est la seule voie.
fn refuse_legacy(bundle: &VmBundle) -> Result<(), BackendError> {
    match bundle.load() {
        Ok(c) if c.backend == BackendKind::Qemu => Err(BackendError::Unsupported(
            fv_config::legacy_start_refusal(&c.name),
        )),
        _ => Ok(()),
    }
}

impl Backend for AutoBackend {
    fn prepare(&self, bundle: &VmBundle) -> Result<(), BackendError> {
        self.pick(bundle).prepare(bundle)
    }
    fn start(&self, bundle: &VmBundle, opts: &StartOptions) -> Result<RunningVm, BackendError> {
        refuse_legacy(bundle)?;
        self.pick(bundle).start(bundle, opts)
    }
    fn stop(&self, bundle: &VmBundle, graceful: bool) -> Result<(), BackendError> {
        self.pick(bundle).stop(bundle, graceful)
    }
    fn status(&self, bundle: &VmBundle) -> VmState {
        self.pick(bundle).status(bundle)
    }
    fn dry_run(&self, bundle: &VmBundle, opts: &StartOptions) -> Result<Vec<String>, BackendError> {
        refuse_legacy(bundle)?;
        self.pick(bundle).dry_run(bundle, opts)
    }
    fn send_keys(&self, bundle: &VmBundle, keys: &[String]) -> Result<(), BackendError> {
        self.pick(bundle).send_keys(bundle, keys)
    }
    fn screendump(&self, bundle: &VmBundle, path: &Path) -> Result<(), BackendError> {
        self.pick(bundle).screendump(bundle, path)
    }
    fn prepare_tools_media(
        &self,
        data_root: &Path,
        virtio_from: Option<&Path>,
    ) -> Result<PathBuf, BackendError> {
        self.qemu.prepare_tools_media(data_root, virtio_from)
    }
    fn hotplug_tools_media(&self, bundle: &VmBundle, iso: &Path) -> Result<(), BackendError> {
        self.pick(bundle).hotplug_tools_media(bundle, iso)
    }
    fn hotunplug_tools_media(&self, bundle: &VmBundle) -> Result<(), BackendError> {
        self.pick(bundle).hotunplug_tools_media(bundle)
    }
    fn list_disk_snapshots(&self, bundle: &VmBundle) -> Result<Vec<DiskSnapshot>, BackendError> {
        self.pick(bundle).list_disk_snapshots(bundle)
    }
    fn create_disk_snapshot(&self, bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
        self.pick(bundle).create_disk_snapshot(bundle, tag)
    }
    fn apply_disk_snapshot(&self, bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
        self.pick(bundle).apply_disk_snapshot(bundle, tag)
    }
    fn delete_disk_snapshot(&self, bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
        self.pick(bundle).delete_disk_snapshot(bundle, tag)
    }
    fn vm_run_state(&self, bundle: &VmBundle) -> Result<RunState, BackendError> {
        self.pick(bundle).vm_run_state(bundle)
    }
    fn vm_pause(&self, bundle: &VmBundle) -> Result<(), BackendError> {
        self.pick(bundle).vm_pause(bundle)
    }
    fn vm_resume(&self, bundle: &VmBundle) -> Result<(), BackendError> {
        self.pick(bundle).vm_resume(bundle)
    }
    fn tools_media_attached(&self, bundle: &VmBundle) -> Result<bool, BackendError> {
        self.pick(bundle).tools_media_attached(bundle)
    }
    fn live_snapshot_save(
        &self,
        bundle: &VmBundle,
        tag: &str,
        progress: ProgressFn<'_>,
    ) -> Result<u64, BackendError> {
        self.pick(bundle).live_snapshot_save(bundle, tag, progress)
    }
    fn live_snapshot_load(
        &self,
        bundle: &VmBundle,
        tag: &str,
        progress: ProgressFn<'_>,
    ) -> Result<(), BackendError> {
        self.pick(bundle).live_snapshot_load(bundle, tag, progress)
    }
    fn live_snapshot_support(&self, bundle: &VmBundle) -> Result<(), String> {
        self.pick(bundle).live_snapshot_support(bundle)
    }
    fn live_snapshot_delete(&self, bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
        self.pick(bundle).live_snapshot_delete(bundle, tag)
    }
    fn disk_usage_bytes(&self, bundle: &VmBundle) -> Result<u64, BackendError> {
        self.pick(bundle).disk_usage_bytes(bundle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fv_config::VmConfig;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    /// Backend qui compte les appels à `status`.
    struct Counter(Arc<AtomicU32>);
    impl Backend for Counter {
        fn prepare(&self, _: &VmBundle) -> Result<(), BackendError> {
            Ok(())
        }
        fn start(&self, _: &VmBundle, _: &StartOptions) -> Result<RunningVm, BackendError> {
            Err(BackendError::Unsupported("test".into()))
        }
        fn stop(&self, _: &VmBundle, _: bool) -> Result<(), BackendError> {
            Ok(())
        }
        fn status(&self, _: &VmBundle) -> VmState {
            self.0.fetch_add(1, Ordering::SeqCst);
            VmState::Stopped
        }
        fn dry_run(&self, _: &VmBundle, _: &StartOptions) -> Result<Vec<String>, BackendError> {
            Ok(vec![])
        }
    }

    #[test]
    fn aiguillage_selon_la_configuration() {
        let d = tempfile::tempdir().unwrap();
        let (q, n) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let auto =
            AutoBackend::with_backends(Box::new(Counter(q.clone())), Box::new(Counter(n.clone())));

        let mut cfg = VmConfig::new("a");
        let a = VmBundle::at(d.path().join("a.fvm"));
        a.create(&cfg).unwrap();
        auto.status(&a);
        assert_eq!((q.load(Ordering::SeqCst), n.load(Ordering::SeqCst)), (1, 0));

        cfg.name = "b".into();
        cfg.backend = BackendKind::Native;
        let b = VmBundle::at(d.path().join("b.fvm"));
        b.create(&cfg).unwrap();
        auto.status(&b);
        assert_eq!((q.load(Ordering::SeqCst), n.load(Ordering::SeqCst)), (1, 1));

        // Démarrer ou simuler une VM historique : refusé avec la commande de conversion, sans
        // rien lancer (ni l'ancien backend, ni le natif).
        let e = auto.start(&a, &StartOptions::default()).unwrap_err();
        assert!(
            e.to_string().contains("convert-backend a --to native"),
            "{e}"
        );
        assert!(auto.dry_run(&a, &StartOptions::default()).is_err());
        assert_eq!((q.load(Ordering::SeqCst), n.load(Ordering::SeqCst)), (1, 1));

        // Bundle sans configuration lisible : QEMU (jamais le moteur natif par erreur).
        auto.status(&VmBundle::at(d.path().join("absent.fvm")));
        assert_eq!((q.load(Ordering::SeqCst), n.load(Ordering::SeqCst)), (2, 1));
    }

    /// Non-régression phase 11 : une VM créée par une version d'avant la phase 10 (aucun champ
    /// `backend` dans `config.json`) reste sur QEMU après la mise à jour, même si le défaut des
    /// nouvelles VM est le moteur natif.
    #[test]
    fn ancienne_config_sans_backend_reste_sur_qemu() {
        let d = tempfile::tempdir().unwrap();
        let (q, n) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let auto =
            AutoBackend::with_backends(Box::new(Counter(q.clone())), Box::new(Counter(n.clone())));
        let b = VmBundle::at(d.path().join("win11.fvm"));
        std::fs::create_dir_all(b.root()).unwrap();
        std::fs::write(
            b.config_path(),
            r#"{"id":"67e55044-10b1-426f-9247-bb680e5fe0c8","name":"win11","os":"windows11_arm",
                "cpus":4,"memory_mib":6144,"disk_gib":64,"install_iso":null,
                "firmware":{"ferrovisor":true,"secure_boot":true},
                "usb":{"ports":4,"rules":[],"redir":false},
                "created_at":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(BackendKind::NEW_VM_DEFAULT, BackendKind::Native);
        for _ in 0..3 {
            auto.status(&b);
        }
        assert_eq!((q.load(Ordering::SeqCst), n.load(Ordering::SeqCst)), (3, 0));
        // Config illisible : QEMU aussi (jamais le natif par erreur).
        std::fs::write(b.config_path(), "{ pas du json").unwrap();
        auto.status(&b);
        assert_eq!((q.load(Ordering::SeqCst), n.load(Ordering::SeqCst)), (4, 0));
    }
}
