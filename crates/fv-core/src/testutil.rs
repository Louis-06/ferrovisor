//! Backend factice riche pour les tests des instantanés et des clones : l'état de la VM est le
//! contenu des fichiers du bundle (disque, UEFI, TPM) ; les instantanés du disque en gardent
//! une copie.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use fv_backend::{
    Backend, BackendError, DiskSnapshot, Progress, ProgressFn, RunState, RunningVm, StartOptions,
    VmState,
};
use fv_config::VmBundle;

use crate::{CreateRequest, Manager};

#[derive(Default)]
struct State {
    running: bool,
    paused: bool,
    tools: bool,
    disk_usage: u64,
    fail: HashSet<String>,
    log: Vec<String>,
    last_start_paused: Option<bool>,
    usb_host: Vec<fv_backend::usb::UsbHostDevice>,
    usb_attached: Vec<fv_backend::usb::UsbAttached>,
    usb_capture: bool,
    usb_helper: bool,
    usb_specs: Vec<fv_backend::usb::UsbAttachSpec>,
    usb_mounted: Vec<String>,
}

#[derive(Clone, Default)]
pub(crate) struct FakeBackend(Arc<Mutex<State>>);

impl FakeBackend {
    fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
    fn push(&self, what: &str) {
        self.st().log.push(what.to_string());
    }
    fn failing(&self, what: &str) -> bool {
        self.st().fail.contains(what)
    }
    /// Met disque, UEFI et TPM dans l'état `s`.
    pub fn set_state(&self, b: &VmBundle, s: &str) {
        fs::write(b.disk_path(), s).unwrap();
        fs::write(b.efi_vars_path(), s).unwrap();
        fs::create_dir_all(b.tpm_dir()).unwrap();
        fs::write(b.tpm_dir().join("state"), s).unwrap();
    }
    /// Simule une VM qui s'éteint (ou démarre) d'elle-même, sans passer par `stop`.
    pub fn set_running(&self, running: bool) {
        self.st().running = running;
    }
    /// Espace que le disque dit occuper (pour `needs_autokey`, relance d'une installation).
    pub fn set_disk_usage(&self, bytes: u64) {
        self.st().disk_usage = bytes;
    }
    pub fn set_usb_host(&self, devices: Vec<fv_backend::usb::UsbHostDevice>) {
        self.st().usb_host = devices;
    }
    pub fn set_usb_capture(&self, on: bool) {
        self.st().usb_capture = on;
    }
    /// Assistant USB privilégié prêt (capture par usbredir).
    pub fn set_usb_helper(&self, on: bool) {
        self.st().usb_helper = on;
    }
    /// Branchements demandés au backend, dans l'ordre.
    pub fn usb_specs(&self) -> Vec<fv_backend::usb::UsbAttachSpec> {
        self.st().usb_specs.clone()
    }
    pub fn set_usb_mounted(&self, mounted: &[&str]) {
        self.st().usb_mounted = mounted.iter().map(|s| s.to_string()).collect();
    }
    pub fn usb_attached_ids(&self) -> Vec<String> {
        self.st()
            .usb_attached
            .iter()
            .map(|a| a.id.clone())
            .collect()
    }
    pub fn fail(&self, what: &str) {
        self.st().fail.insert(what.to_string());
    }
    pub fn clear_failures(&self) {
        self.st().fail.clear();
    }
    pub fn log(&self) -> Vec<String> {
        self.st().log.clone()
    }
    pub fn clear_log(&self) {
        self.st().log.clear();
    }
    pub fn is_paused(&self) -> bool {
        self.st().paused
    }
    pub fn set_paused(&self, p: bool) {
        self.st().paused = p;
    }
    pub fn set_tools_attached(&self, t: bool) {
        self.st().tools = t;
    }
    pub fn last_start_paused(&self) -> Option<bool> {
        self.st().last_start_paused
    }
    /// Les instantanés « internes » vivent dans le bundle (comme dans le qcow2) : ils suivent
    /// donc un clone du bundle.
    fn snap_dir(b: &VmBundle) -> PathBuf {
        b.root().join("fake-disk-snaps")
    }
    pub fn disk_tags(&self, b: &VmBundle) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(Self::snap_dir(b))
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| !n.ends_with(".vm"))
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }
    /// Ajoute un instantané interne « qcow2 » du disque.
    pub fn create_tag(&self, b: &VmBundle, tag: &str) {
        self.add_snap(b, tag, 0);
    }
    pub fn forget_disk_tags(&self, b: &VmBundle) {
        let _ = fs::remove_dir_all(Self::snap_dir(b));
    }
    fn add_snap(&self, b: &VmBundle, tag: &str, vm_size: u64) {
        let dir = Self::snap_dir(b);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(tag), fs::read(b.disk_path()).unwrap_or_default()).unwrap();
        fs::write(dir.join(format!("{tag}.vm")), vm_size.to_string()).unwrap();
    }
    fn restore_disk(&self, b: &VmBundle, tag: &str) -> Result<(), BackendError> {
        let data = fs::read(Self::snap_dir(b).join(tag))
            .map_err(|_| BackendError::Snapshot(format!("étiquette {tag} inconnue")))?;
        fs::write(b.disk_path(), data).map_err(|e| BackendError::Snapshot(e.to_string()))
    }
    fn remove_snap(&self, b: &VmBundle, tag: &str) {
        let dir = Self::snap_dir(b);
        let _ = fs::remove_file(dir.join(tag));
        let _ = fs::remove_file(dir.join(format!("{tag}.vm")));
    }
    fn require_stopped(&self) -> Result<(), BackendError> {
        if self.st().running {
            Err(BackendError::AlreadyRunning)
        } else {
            Ok(())
        }
    }
}

impl Backend for FakeBackend {
    fn prepare(&self, b: &VmBundle) -> Result<(), BackendError> {
        // Comme le vrai backend : des variables UEFI déjà présentes ne sont pas remplacées.
        let vars = fs::read(b.efi_vars_path()).ok();
        self.set_state(b, "init");
        if let Some(v) = vars {
            fs::write(b.efi_vars_path(), v).unwrap();
        }
        Ok(())
    }
    fn start(&self, _: &VmBundle, o: &StartOptions) -> Result<RunningVm, BackendError> {
        if self.failing("start") {
            return Err(BackendError::Unsupported("échec simulé (start)".into()));
        }
        self.push("start");
        let mut st = self.st();
        st.running = true;
        st.paused = o.paused;
        st.last_start_paused = Some(o.paused);
        Ok(RunningVm {
            qemu_pid: 1,
            swtpm_pid: None,
        })
    }
    /// Média des outils factice : ni téléchargement de virtio-win (~880 Mo) ni construction d'ISO,
    /// pour que les tests ne dépendent ni du réseau ni du disque ; l'appel est consigné.
    fn prepare_tools_media(
        &self,
        data_root: &Path,
        _virtio_from: Option<&Path>,
    ) -> Result<PathBuf, BackendError> {
        self.push("prepare_tools_media");
        Ok(data_root.join("tools").join("fake-tools.iso"))
    }
    fn stop(&self, _: &VmBundle, _: bool) -> Result<(), BackendError> {
        self.push("stop");
        let mut st = self.st();
        st.running = false;
        st.paused = false;
        st.usb_attached.clear();
        Ok(())
    }
    fn status(&self, _: &VmBundle) -> VmState {
        if self.st().running {
            VmState::Running
        } else {
            VmState::Stopped
        }
    }
    fn disk_usage_bytes(&self, _: &VmBundle) -> Result<u64, BackendError> {
        Ok(self.st().disk_usage)
    }
    fn dry_run(&self, _: &VmBundle, _: &StartOptions) -> Result<Vec<String>, BackendError> {
        Ok(vec![])
    }
    fn list_disk_snapshots(&self, b: &VmBundle) -> Result<Vec<DiskSnapshot>, BackendError> {
        Ok(self
            .disk_tags(b)
            .into_iter()
            .map(|tag| DiskSnapshot {
                vm_state_size: fs::read_to_string(Self::snap_dir(b).join(format!("{tag}.vm")))
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0),
                tag,
            })
            .collect())
    }
    fn create_disk_snapshot(&self, b: &VmBundle, tag: &str) -> Result<(), BackendError> {
        self.require_stopped()?;
        if self.failing("create") {
            return Err(BackendError::Snapshot("échec simulé (create)".into()));
        }
        self.push("create_disk");
        self.add_snap(b, tag, 0);
        Ok(())
    }
    fn apply_disk_snapshot(&self, b: &VmBundle, tag: &str) -> Result<(), BackendError> {
        self.require_stopped()?;
        if self.failing("apply") {
            return Err(BackendError::Snapshot("échec simulé (apply)".into()));
        }
        self.push("apply_disk");
        self.restore_disk(b, tag)
    }
    fn delete_disk_snapshot(&self, b: &VmBundle, tag: &str) -> Result<(), BackendError> {
        self.require_stopped()?;
        if self.failing("delete_disk") {
            return Err(BackendError::Snapshot("échec simulé (delete)".into()));
        }
        self.push("delete_disk");
        self.remove_snap(b, tag);
        Ok(())
    }
    fn vm_run_state(&self, _: &VmBundle) -> Result<RunState, BackendError> {
        let st = self.st();
        if !st.running {
            return Err(BackendError::NotRunning);
        }
        Ok(RunState {
            running: !st.paused,
            status: if st.paused { "paused" } else { "running" }.into(),
        })
    }
    fn vm_pause(&self, _: &VmBundle) -> Result<(), BackendError> {
        self.push("pause");
        self.st().paused = true;
        Ok(())
    }
    fn vm_resume(&self, _: &VmBundle) -> Result<(), BackendError> {
        self.push("resume");
        self.st().paused = false;
        Ok(())
    }
    fn tools_media_attached(&self, _: &VmBundle) -> Result<bool, BackendError> {
        Ok(self.st().tools)
    }
    fn hotplug_tools_media(&self, _: &VmBundle, _: &Path) -> Result<(), BackendError> {
        self.push("plug");
        self.st().tools = true;
        Ok(())
    }
    fn hotunplug_tools_media(&self, _: &VmBundle) -> Result<(), BackendError> {
        self.push("unplug");
        self.st().tools = false;
        Ok(())
    }
    fn live_snapshot_save(
        &self,
        b: &VmBundle,
        tag: &str,
        progress: ProgressFn<'_>,
    ) -> Result<u64, BackendError> {
        self.push("live_save");
        progress(Progress::new("Enregistrement de la mémoire", Some(0.5)));
        if self.failing("live_save_blocked") {
            return Err(BackendError::LiveSnapshotBlocked(
                "State blocked by non-migratable device 'x'".into(),
            ));
        }
        if self.failing("live_save") {
            return Err(BackendError::Qmp("échec simulé (save)".into()));
        }
        self.add_snap(b, tag, 4096);
        Ok(4096)
    }
    fn live_snapshot_load(
        &self,
        b: &VmBundle,
        tag: &str,
        _: ProgressFn<'_>,
    ) -> Result<(), BackendError> {
        self.push("live_load");
        if self.failing("live_load") {
            return Err(BackendError::Qmp("échec simulé (load)".into()));
        }
        self.restore_disk(b, tag)?;
        self.st().paused = false;
        Ok(())
    }
    fn usb_host_devices(&self) -> Result<Vec<fv_backend::usb::UsbHostDevice>, BackendError> {
        Ok(self.st().usb_host.clone())
    }
    fn usb_mounted_volumes(&self, _: &[String]) -> Vec<String> {
        self.st().usb_mounted.clone()
    }
    fn usb_unmount(&self, _: &[String]) -> Result<(), BackendError> {
        self.push("usb_unmount");
        if self.failing("usb_unmount") {
            return Err(BackendError::Usb("démontage refusé (simulé)".into()));
        }
        self.st().usb_mounted.clear();
        Ok(())
    }
    fn usb_capture_support(&self, _: &VmBundle) -> fv_backend::usb::CaptureSupport {
        let (on, helper) = {
            let st = self.st();
            (st.usb_capture, st.usb_helper)
        };
        fv_backend::usb::CaptureSupport {
            available: on || helper,
            reason: "simulé".into(),
            via_helper: helper,
        }
    }
    fn usb_attach(
        &self,
        _: &VmBundle,
        spec: &fv_backend::usb::UsbAttachSpec,
    ) -> Result<String, BackendError> {
        use fv_backend::usb::{UsbAttachSpec, UsbAttached, UsbAttachedKind};
        self.push("usb_attach");
        self.st().usb_specs.push(spec.clone());
        let item = match spec {
            UsbAttachSpec::Redir {
                vendor_id,
                product_id,
                bus,
                ports,
                ..
            } => UsbAttached {
                id: fv_backend::usb::redir_id(*vendor_id, *product_id, *bus, ports),
                kind: UsbAttachedKind::Redir,
                vendor_id: Some(*vendor_id),
                product_id: Some(*product_id),
                connected: !self.failing("usb_open"),
            },
            UsbAttachSpec::Host {
                vendor_id,
                product_id,
                location,
                rule,
            } => UsbAttached {
                id: if *rule {
                    fv_backend::usb::rule_id(*vendor_id, *product_id)
                } else {
                    fv_backend::usb::manual_id(*vendor_id, *product_id, location)
                },
                kind: if *rule {
                    UsbAttachedKind::Rule
                } else {
                    UsbAttachedKind::Manual
                },
                vendor_id: Some(*vendor_id),
                product_id: Some(*product_id),
                connected: !self.failing("usb_open"),
            },
            UsbAttachSpec::TestImage { path } => UsbAttached {
                id: fv_backend::usb::test_image_id(path),
                kind: UsbAttachedKind::TestImage,
                vendor_id: None,
                product_id: None,
                connected: true,
            },
        };
        let mut st = self.st();
        if st.usb_attached.iter().any(|a| a.id == item.id) {
            return Err(BackendError::Usb("déjà connecté".into()));
        }
        let id = item.id.clone();
        st.usb_attached.push(item);
        Ok(id)
    }
    fn usb_detach(&self, _: &VmBundle, id: &str) -> Result<(), BackendError> {
        self.push("usb_detach");
        let mut st = self.st();
        let before = st.usb_attached.len();
        st.usb_attached.retain(|a| a.id != id);
        if st.usb_attached.len() == before {
            return Err(BackendError::Usb("non connecté".into()));
        }
        Ok(())
    }
    fn usb_list(&self, _: &VmBundle) -> Result<Vec<fv_backend::usb::UsbAttached>, BackendError> {
        Ok(self.st().usb_attached.clone())
    }
    fn live_snapshot_delete(&self, b: &VmBundle, tag: &str) -> Result<(), BackendError> {
        self.push("live_delete");
        self.remove_snap(b, tag);
        Ok(())
    }
}

pub(crate) fn manager(dir: &Path) -> (Manager, FakeBackend) {
    let fake = FakeBackend::default();
    (
        Manager::with_backend(dir.join("VMs"), Box::new(fake.clone())),
        fake,
    )
}

pub(crate) fn req(name: &str) -> CreateRequest {
    CreateRequest {
        name: name.into(),
        cpus: Some(2),
        memory_mib: Some(512),
        disk_gib: Some(1),
        // Les tests existants portent sur le moteur QEMU (disque qcow2) : le défaut des nouvelles
        // VM (natif) est testé à part dans `lib.rs` (`tests::moteur_*`).
        backend: Some(fv_config::BackendKind::Qemu),
        ..Default::default()
    }
}
