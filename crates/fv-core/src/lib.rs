//! Façade haut niveau : créer, lister, démarrer, arrêter, supprimer des VM.

pub mod agent;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fv_backend::{Backend, BackendError, QemuBackend, RunningVm, VmState};
use fv_config::{ConfigError, HostInfo, VmBundle, VmConfig, BUNDLE_EXTENSION};
use serde::Serialize;
use tracing::{info, warn};

use fv_backend::remove_unattend;
use fv_backend::tools_media;
pub use fv_backend::tools_media::ToolsMediaStatus;
pub use fv_backend::{doctor, DoctorCheck};

/// Seuil d'occupation du disque en dessous duquel il est considéré vierge.
const AUTOKEY_DISK_THRESHOLD: u64 = 1024 * 1024 * 1024;
pub use fv_backend::StartOptions;
pub use fv_config::{vms_root, DisplayFrontend, GuestLayout, GuestOs, KeyboardMode, ResizeMode};

/// Erreurs de la façade.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("VM « {0} » introuvable")]
    NotFound(String),
    #[error("une VM nommée « {0} » existe déjà")]
    AlreadyExists(String),
    #[error("la VM « {0} » est en cours d'exécution ; arrêtez-la d'abord")]
    Running(String),
    #[error("image ISO invalide ({path}) : {reason}")]
    InvalidIso { path: PathBuf, reason: String },
    #[error("{context} : {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Backend(#[from] BackendError),
}

/// Paramètres de création d'une VM (les `None` prennent les valeurs par défaut).
#[derive(Debug, Clone, Default)]
pub struct CreateRequest {
    pub name: String,
    pub iso: Option<PathBuf>,
    pub cpus: Option<u32>,
    pub memory_mib: Option<u64>,
    pub disk_gib: Option<u64>,
}

/// Une VM, sa configuration, son emplacement et son état.
#[derive(Debug, Clone, Serialize)]
pub struct VmInfo {
    pub config: VmConfig,
    pub path: PathBuf,
    pub state: VmState,
}

/// Gestionnaire de VM.
pub struct Manager {
    root: PathBuf,
    backend: Box<dyn Backend>,
    host: HostInfo,
}

impl Manager {
    /// Gestionnaire par défaut : dossier `vms_root()` et backend QEMU.
    pub fn new() -> Self {
        Self::with_backend(vms_root(), Box::new(QemuBackend::new()))
    }

    /// Gestionnaire avec racine et backend explicites.
    pub fn with_backend(root: PathBuf, backend: Box<dyn Backend>) -> Self {
        Self {
            root,
            backend,
            host: HostInfo::detect(),
        }
    }

    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    fn bundle(&self, name: &str) -> Result<VmBundle, CoreError> {
        Ok(VmBundle::named(&self.root, name)?)
    }

    fn existing_bundle(&self, name: &str) -> Result<VmBundle, CoreError> {
        let b = self.bundle(name)?;
        if b.exists() {
            Ok(b)
        } else {
            Err(CoreError::NotFound(name.to_string()))
        }
    }

    fn info(&self, bundle: VmBundle) -> Result<VmInfo, CoreError> {
        let config = bundle.load()?;
        let state = self.backend.status(&bundle);
        Ok(VmInfo {
            config,
            path: bundle.root().to_path_buf(),
            state,
        })
    }

    /// Liste les VM, triées par nom.
    pub fn list(&self) -> Result<Vec<VmInfo>, CoreError> {
        let entries = match fs::read_dir(&self.root) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(CoreError::Io {
                    context: format!("lecture de {}", self.root.display()),
                    source: e,
                })
            }
        };
        let mut vms = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let is_bundle =
                path.is_dir() && path.extension().is_some_and(|e| e == BUNDLE_EXTENSION);
            if !is_bundle {
                continue;
            }
            match self.info(VmBundle::at(&path)) {
                Ok(info) => vms.push(info),
                Err(e) => warn!(path = %path.display(), %e, "bundle ignoré"),
            }
        }
        vms.sort_by(|a, b| a.config.name.cmp(&b.config.name));
        Ok(vms)
    }

    /// Crée une VM (bundle, configuration, disque, variables UEFI).
    pub fn create(&self, req: CreateRequest) -> Result<VmInfo, CoreError> {
        let mut config = VmConfig::new(&req.name);
        if let Some(c) = req.cpus {
            config.cpus = c;
        }
        if let Some(m) = req.memory_mib {
            config.memory_mib = m;
        }
        if let Some(d) = req.disk_gib {
            config.disk_gib = d;
        }
        if let Some(iso) = &req.iso {
            let abs = fs::canonicalize(iso).map_err(|e| CoreError::InvalidIso {
                path: iso.clone(),
                reason: e.to_string(),
            })?;
            if !abs.is_file() {
                return Err(CoreError::InvalidIso {
                    path: iso.clone(),
                    reason: "n'est pas un fichier".into(),
                });
            }
            config.install_iso = Some(abs);
        }
        config.validate_with(&self.host)?;

        let bundle = self.bundle(&config.name)?;
        if bundle.root().exists() {
            return Err(CoreError::AlreadyExists(config.name));
        }
        fs::create_dir_all(&self.root).map_err(|e| CoreError::Io {
            context: format!("création de {}", self.root.display()),
            source: e,
        })?;
        bundle.create(&config)?;
        if let Err(e) = self.backend.prepare(&bundle) {
            // Ne pas laisser un bundle à moitié créé.
            let _ = fs::remove_dir_all(bundle.root());
            return Err(e.into());
        }
        info!(name = %config.name, "VM créée");
        self.info(bundle)
    }

    /// Récupère une VM par son nom.
    pub fn get(&self, name: &str) -> Result<VmInfo, CoreError> {
        self.info(self.existing_bundle(name)?)
    }

    /// État d'une VM.
    pub fn status(&self, name: &str) -> Result<VmState, CoreError> {
        Ok(self.backend.status(&self.existing_bundle(name)?))
    }

    /// Démarre une VM.
    pub fn start(&self, name: &str) -> Result<RunningVm, CoreError> {
        self.start_with(name, &StartOptions::default())
    }

    /// Démarre une VM avec des options propres à ce lancement.
    pub fn start_with(&self, name: &str, opts: &StartOptions) -> Result<RunningVm, CoreError> {
        Ok(self.backend.start(&self.existing_bundle(name)?, opts)?)
    }

    /// Chemin du socket VNC de l'écran d'une VM (le bundle doit exister).
    pub fn vnc_socket(&self, name: &str) -> Result<PathBuf, CoreError> {
        Ok(self.existing_bundle(name)?.vnc_socket())
    }

    /// Commandes qui seraient lancées par `start`, sans rien exécuter.
    pub fn start_dry_run(&self, name: &str, opts: &StartOptions) -> Result<Vec<String>, CoreError> {
        Ok(self.backend.dry_run(&self.existing_bundle(name)?, opts)?)
    }

    /// Arrête une VM (`graceful` : extinction ACPI ; sinon arrêt immédiat).
    pub fn stop(&self, name: &str, graceful: bool) -> Result<(), CoreError> {
        Ok(self.backend.stop(&self.existing_bundle(name)?, graceful)?)
    }

    /// Faut-il appuyer automatiquement sur une touche au démarrage de l'installateur ?
    /// Vrai si un ISO d'installation est attaché et que le disque est quasi vierge (< 1 Gio).
    pub fn needs_autokey(&self, name: &str) -> Result<bool, CoreError> {
        let bundle = self.existing_bundle(name)?;
        if bundle.load()?.install_iso.is_none() {
            return Ok(false);
        }
        Ok(self.backend.disk_usage_bytes(&bundle)? < AUTOKEY_DISK_THRESHOLD)
    }

    /// Envoie la touche espace toutes les `interval` pendant `duration` (« Press any key to
    /// boot from CD »). S'arrête si la VM disparaît.
    pub fn autokey(
        &self,
        name: &str,
        duration: Duration,
        interval: Duration,
    ) -> Result<(), CoreError> {
        let bundle = self.existing_bundle(name)?;
        let keys = ["spc".to_string()];
        let start = Instant::now();
        while start.elapsed() < duration {
            match self.backend.send_keys(&bundle, &keys) {
                Err(BackendError::NotRunning) => break,
                Err(e) => warn!(%e, "envoi de touche impossible"),
                Ok(()) => {}
            }
            std::thread::sleep(interval);
        }
        Ok(())
    }

    /// Envoie une combinaison de touches (qcodes QEMU) à une VM en cours.
    pub fn send_keys(&self, name: &str, keys: &[String]) -> Result<(), CoreError> {
        Ok(self.backend.send_keys(&self.existing_bundle(name)?, keys)?)
    }

    /// Capture l'écran d'une VM en cours dans un PNG.
    pub fn screenshot(&self, name: &str, path: &std::path::Path) -> Result<(), CoreError> {
        Ok(self
            .backend
            .screendump(&self.existing_bundle(name)?, path)?)
    }

    /// Retire l'ISO d'installation et le média unattend (refusé si la VM tourne).
    pub fn eject(&self, name: &str) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        if self.backend.status(&bundle) != VmState::Stopped {
            return Err(CoreError::Running(name.to_string()));
        }
        let mut config = bundle.load()?;
        config.install_iso = None;
        bundle.save(&config)?;
        remove_unattend(&bundle)?;
        self.info(bundle)
    }

    /// Dossier de données (parent de `VMs/`) : `cache/` et `tools/` y résident.
    fn data_root(&self) -> PathBuf {
        self.root
            .parent()
            .map_or_else(|| PathBuf::from("."), PathBuf::from)
    }

    /// État du cache virtio-win et du média des outils.
    pub fn tools_status(&self) -> ToolsMediaStatus {
        let root = self.data_root();
        tools_media::status(&root.join("cache"), &root.join("tools"))
    }

    /// Met l'ISO virtio-win en cache (copie depuis `from` ou téléchargement) ; renvoie son chemin.
    pub fn fetch_tools(&self, from: Option<&Path>) -> Result<PathBuf, CoreError> {
        Ok(tools_media::fetch_virtio_win(
            &self.data_root().join("cache"),
            from,
        )?)
    }

    /// Attache le média « Outils Ferrovisor » : récupère virtio-win si besoin, construit l'ISO,
    /// puis la branche à chaud si la VM tourne (sinon, simple configuration pour le prochain
    /// démarrage). Bloquant (le premier téléchargement pèse ~880 Mo).
    pub fn attach_tools(
        &self,
        name: &str,
        virtio_from: Option<PathBuf>,
    ) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let mut config = bundle.load()?;
        if config.os != GuestOs::Windows11Arm {
            return Err(BackendError::Unsupported(
                "le média des outils ne concerne que Windows 11 ARM".into(),
            )
            .into());
        }
        let iso = self
            .backend
            .prepare_tools_media(&self.data_root(), virtio_from.as_deref())?;
        if self.backend.status(&bundle) == VmState::Running {
            self.backend.hotplug_tools_media(&bundle, &iso)?;
        }
        if !config.tools_media {
            config.tools_media = true;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Retire le média des outils (à chaud si la VM tourne) et l'oublie dans la configuration.
    pub fn detach_tools(&self, name: &str) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let mut config = bundle.load()?;
        if self.backend.status(&bundle) == VmState::Running {
            self.backend.hotunplug_tools_media(&bundle)?;
        }
        if config.tools_media {
            config.tools_media = false;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Change le mode clavier (pris en compte immédiatement par l'écran, VM en cours ou non).
    pub fn set_keyboard_mode(&self, name: &str, mode: KeyboardMode) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let mut config = bundle.load()?;
        if config.keyboard.mode != mode {
            config.keyboard.mode = mode;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Ouvre le lien avec l'agent invité d'une VM (voir [`agent::AgentLink`]). Un seul lien
    /// par VM : QEMU n'accepte qu'un client sur le socket.
    pub fn open_agent(
        &self,
        name: &str,
        on_event: impl Fn(agent::AgentEvent) + Send + Sync + 'static,
    ) -> Result<agent::AgentLink, CoreError> {
        let bundle = self.existing_bundle(name)?;
        Ok(agent::AgentLink::connect(&bundle, on_event))
    }

    /// Active ou coupe le partage du presse-papiers (persisté).
    pub fn set_clipboard_sharing(&self, name: &str, enabled: bool) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let mut config = bundle.load()?;
        if config.sharing.clipboard != enabled {
            config.sharing.clipboard = enabled;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Règle le suivi de la taille de la fenêtre (persisté, VM en marche ou non).
    pub fn set_display_resize(&self, name: &str, mode: ResizeMode) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let mut config = bundle.load()?;
        if config.display.resize != mode {
            config.display.resize = mode;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Active ou coupe la haute résolution Retina (persisté).
    pub fn set_display_retina(&self, name: &str, retina: bool) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let mut config = bundle.load()?;
        if config.display.retina != retina {
            config.display.retina = retina;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Supprime une VM et son bundle (refusé si elle tourne).
    pub fn delete(&self, name: &str) -> Result<(), CoreError> {
        let bundle = self.existing_bundle(name)?;
        if self.backend.status(&bundle) != VmState::Stopped {
            return Err(CoreError::Running(name.to_string()));
        }
        fs::remove_dir_all(bundle.root()).map_err(|e| CoreError::Io {
            context: format!("suppression de {}", bundle.root().display()),
            source: e,
        })?;
        info!(name, "VM supprimée");
        Ok(())
    }
}

impl Default for Manager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Backend factice : crée un disque vide et mémorise l'état.
    #[derive(Clone, Default)]
    struct Fake {
        running: Arc<Mutex<bool>>,
        /// Journal des appels de branchement à chaud.
        hot: Arc<Mutex<Vec<String>>>,
    }

    impl Backend for Fake {
        fn prepare(&self, b: &VmBundle) -> Result<(), BackendError> {
            fs::write(b.disk_path(), b"").map_err(|e| BackendError::MissingTools(e.to_string()))
        }
        fn start(&self, _: &VmBundle, _: &StartOptions) -> Result<RunningVm, BackendError> {
            *self.running.lock().unwrap() = true;
            Ok(RunningVm {
                qemu_pid: 1,
                swtpm_pid: None,
            })
        }
        fn stop(&self, _: &VmBundle, _: bool) -> Result<(), BackendError> {
            *self.running.lock().unwrap() = false;
            Ok(())
        }
        fn status(&self, _: &VmBundle) -> VmState {
            if *self.running.lock().unwrap() {
                VmState::Running
            } else {
                VmState::Stopped
            }
        }
        fn dry_run(&self, _: &VmBundle, _: &StartOptions) -> Result<Vec<String>, BackendError> {
            Ok(vec!["fake".into()])
        }
        fn prepare_tools_media(
            &self,
            data_root: &Path,
            from: Option<&Path>,
        ) -> Result<PathBuf, BackendError> {
            Ok(data_root.join(format!("fake-tools-{}.iso", from.is_some())))
        }
        fn hotplug_tools_media(&self, _: &VmBundle, iso: &Path) -> Result<(), BackendError> {
            self.hot
                .lock()
                .unwrap()
                .push(format!("plug {}", iso.display()));
            Ok(())
        }
        fn hotunplug_tools_media(&self, _: &VmBundle) -> Result<(), BackendError> {
            self.hot.lock().unwrap().push("unplug".into());
            Ok(())
        }
    }

    fn manager(dir: &std::path::Path) -> Manager {
        Manager::with_backend(dir.join("VMs"), Box::new(Fake::default()))
    }

    fn req(name: &str) -> CreateRequest {
        CreateRequest {
            name: name.into(),
            cpus: Some(1),
            memory_mib: Some(512),
            disk_gib: Some(1),
            ..Default::default()
        }
    }

    #[test]
    fn cycle_complet() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        assert!(m.list().unwrap().is_empty());
        m.create(req("b")).unwrap();
        let info = m.create(req("a")).unwrap();
        assert_eq!(info.state, VmState::Stopped);
        let names: Vec<_> = m
            .list()
            .unwrap()
            .into_iter()
            .map(|v| v.config.name)
            .collect();
        assert_eq!(names, ["a", "b"]);
        assert!(matches!(
            m.create(req("a")),
            Err(CoreError::AlreadyExists(_))
        ));

        m.start("a").unwrap();
        assert_eq!(m.status("a").unwrap(), VmState::Running);
        assert!(matches!(m.delete("a"), Err(CoreError::Running(_))));
        m.stop("a", true).unwrap();
        m.delete("a").unwrap();
        assert!(matches!(m.get("a"), Err(CoreError::NotFound(_))));
    }

    #[test]
    fn validation_et_iso() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        assert!(matches!(
            m.create(req("../evil")),
            Err(CoreError::Config(ConfigError::InvalidName(_)))
        ));
        let mut r = req("x");
        r.iso = Some(d.path().join("absent.iso"));
        assert!(matches!(m.create(r), Err(CoreError::InvalidIso { .. })));
        let iso = d.path().join("w.iso");
        fs::write(&iso, b"iso").unwrap();
        let mut r = req("x");
        r.iso = Some(iso);
        let info = m.create(r).unwrap();
        assert!(info.config.install_iso.unwrap().is_absolute());
        // Aucun bundle laissé par les échecs.
        assert_eq!(m.list().unwrap().len(), 1);
    }

    #[test]
    fn eject_retire_iso_et_unattend() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        let iso = d.path().join("w.iso");
        fs::write(&iso, b"iso").unwrap();
        let mut r = req("w");
        r.iso = Some(iso);
        let info = m.create(r).unwrap();
        let b = VmBundle::at(&info.path);
        fs::create_dir_all(b.unattend_dir()).unwrap();
        fs::write(b.unattend_xml(), "x").unwrap();
        fs::write(b.unattend_iso(), "x").unwrap();

        m.start("w").unwrap();
        assert!(matches!(m.eject("w"), Err(CoreError::Running(_))));
        m.stop("w", true).unwrap();

        let info = m.eject("w").unwrap();
        assert!(info.config.install_iso.is_none());
        assert!(!b.unattend_dir().exists());
        assert!(!b.unattend_iso().exists());
        assert!(m.get("w").unwrap().config.install_iso.is_none());
        assert!(!m.needs_autokey("w").unwrap());
    }

    #[test]
    fn outils_a_froid_puis_a_chaud() {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let m = Manager::with_backend(d.path().join("VMs"), Box::new(fake.clone()));
        m.create(req("w")).unwrap();
        assert!(!m.get("w").unwrap().config.tools_media);

        // VM arrêtée : configuration seulement.
        let i = m.attach_tools("w", Some(PathBuf::from("/x.iso"))).unwrap();
        assert!(i.config.tools_media);
        assert!(fake.hot.lock().unwrap().is_empty());
        m.detach_tools("w").unwrap();
        assert!(!m.get("w").unwrap().config.tools_media);

        // VM en cours : branchement et débranchement à chaud.
        m.start("w").unwrap();
        m.attach_tools("w", None).unwrap();
        assert!(m.get("w").unwrap().config.tools_media);
        m.detach_tools("w").unwrap();
        assert!(!m.get("w").unwrap().config.tools_media);
        let hot = fake.hot.lock().unwrap().clone();
        assert_eq!(hot.len(), 2);
        assert!(hot[0].starts_with("plug ") && hot[0].contains("fake-tools-false.iso"));
        assert_eq!(hot[1], "unplug");

        assert!(matches!(
            m.attach_tools("zz", None),
            Err(CoreError::NotFound(_))
        ));
    }

    #[test]
    fn mode_clavier_persiste() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        m.create(req("k")).unwrap();
        assert_eq!(
            m.get("k").unwrap().config.keyboard.mode,
            KeyboardMode::Translate
        );
        let i = m.set_keyboard_mode("k", KeyboardMode::Physical).unwrap();
        assert_eq!(i.config.keyboard.mode, KeyboardMode::Physical);
        assert_eq!(
            m.get("k").unwrap().config.keyboard.mode,
            KeyboardMode::Physical
        );
        assert!(matches!(
            m.set_keyboard_mode("zz", KeyboardMode::Translate),
            Err(CoreError::NotFound(_))
        ));
    }

    #[test]
    fn affichage_persiste() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        m.create(req("d")).unwrap();
        let c = m.get("d").unwrap().config.display;
        assert_eq!((c.resize, c.retina), (ResizeMode::Auto, true));
        m.set_display_resize("d", ResizeMode::Fixed).unwrap();
        m.set_display_retina("d", false).unwrap();
        let c = m.get("d").unwrap().config.display;
        assert_eq!((c.resize, c.retina), (ResizeMode::Fixed, false));
        assert!(matches!(
            m.set_display_retina("zz", true),
            Err(CoreError::NotFound(_))
        ));
    }

    #[test]
    fn outils_refuses_hors_windows() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        let info = m.create(req("l")).unwrap();
        let b = VmBundle::at(&info.path);
        let mut c = b.load().unwrap();
        c.os = GuestOs::Linux;
        b.save(&c).unwrap();
        assert!(matches!(
            m.attach_tools("l", None),
            Err(CoreError::Backend(BackendError::Unsupported(_)))
        ));
    }

    #[test]
    fn dry_run_passe_par_le_backend() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        m.create(req("v")).unwrap();
        assert_eq!(
            m.start_dry_run("v", &StartOptions::default()).unwrap(),
            ["fake"]
        );
        assert!(matches!(
            m.start_dry_run("zz", &StartOptions::default()),
            Err(CoreError::NotFound(_))
        ));
    }
}
