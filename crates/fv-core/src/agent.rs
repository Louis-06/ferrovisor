//! Lien hôte avec l'agent invité : client du socket Unix `run/agent.sock`, servi par le relais
//! de la VM (`fv-agent-relay`, voir `fv_backend::relay`).
//!
//! Plusieurs liens peuvent coexister (app et fvctl) : le relais diffuse à chacun les messages de
//! l'invité et lui rejoue le dernier `Hello`. Le lien se reconnecte tout seul (redémarrage de la
//! VM) et envoie `Hello` à chaque connexion, car l'agent ne sait pas que l'hôte vient de
//! (re)venir.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use fv_agent_proto::{decode, encode, GuestMessage, HostMessage, LineSplitter, LogLevel, Secret};
use fv_config::VmBundle;
use tracing::{debug, info, warn};

use crate::agent_update_lock::{Acquired, UpdateLock};

pub use fv_agent_proto::{
    ExportSource, FileItem, HostMessage as ToGuest, LogLevel as GuestLogLevel, Rect, Size,
    WindowInfo, WindowKind,
};
pub use fv_backend::transfer::DropTicket;

/// Intervalle minimal entre deux demandes de montage identiques envoyées par un même lien.
const MOUNT_MIN_INTERVAL: Duration = Duration::from_secs(10);

/// `true` (et mémorise `now`) si une demande peut partir : aucune n'est partie depuis `min`.
fn mount_due(last: &mut Option<Instant>, now: Instant, min: Duration) -> bool {
    if last.is_some_and(|t| now.saturating_duration_since(t) < min) {
        return false;
    }
    *last = Some(now);
    true
}

/// Délai entre deux tentatives de connexion au socket.
const RECONNECT_DELAY: Duration = Duration::from_millis(500);
/// Granularité de la surveillance de l'arrêt du lien.
const POLL: Duration = Duration::from_millis(200);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Erreurs du lien.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("pas de connexion au canal de l'agent (la VM est-elle en marche ?)")]
    NotConnected,
    #[error("échec d'envoi à l'agent : {0}")]
    Io(#[from] std::io::Error),
    #[error("message invalide : {0}")]
    Proto(#[from] fv_agent_proto::ProtoError),
    /// Glisser-déposer impossible (transfert indisponible, clonage échoué…) : texte lisible.
    #[error("{0}")]
    Transfer(String),
    /// Mise à jour de l'agent impossible ou refusée : texte lisible.
    #[error("{0}")]
    Update(String),
}

/// Identité de l'agent, transmise dans son `Hello`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentInfo {
    pub agent_version: String,
    pub os_version: String,
    pub hostname: String,
    pub user: String,
    /// Empreinte SHA-256 de l'exécutable de l'agent (vide : agent antérieur à la mise à jour
    /// par l'hôte).
    pub agent_build: String,
    /// Famille du système de l'invité : `windows` ou `linux` (un agent antérieur à 16c ne
    /// l'annonce pas : Windows).
    pub os: String,
    /// Fonctions annoncées par l'agent (`virtiofs`…), vide chez un agent plus ancien.
    pub features: Vec<String>,
}

impl AgentInfo {
    pub fn is_linux(&self) -> bool {
        self.os == "linux"
    }

    /// L'agent annonce-t-il cette fonction ?
    pub fn has_feature(&self, name: &str) -> bool {
        self.features.iter().any(|f| f == name)
    }
}

/// Résultat de [`AgentLink::update_agent_if_needed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheck {
    /// L'agent exécute déjà l'exécutable embarqué.
    UpToDate,
    /// Pas d'exécutable embarqué à proposer.
    NoExe,
    /// L'agent est trop ancien pour se mettre à jour seul (installation par `Installer.cmd`).
    Unsupported,
    /// Une mise à jour a déjà été tentée avec cet exécutable pendant cette connexion.
    AlreadyTried,
    /// Mise à jour installée ; l'agent redémarre (message de l'agent).
    Updated(String),
}

/// Événement remonté par le lien.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentEvent {
    /// L'agent invité s'est annoncé (`Hello`).
    Connected(AgentInfo),
    /// Le texte du presse-papiers de Windows a changé (fins de ligne LF).
    Clipboard(String),
    /// La liaison avec la VM est perdue (VM arrêtée) ; le lien se reconnecte seul.
    Disconnected,
    Pong(u64),
    ResolutionResult {
        ok: bool,
        width: u32,
        height: u32,
        message: String,
    },
    /// Résultat d'une demande de mise à l'échelle de Windows.
    ScaleResult {
        ok: bool,
        percent: u32,
    },
    Log {
        level: LogLevel,
        text: String,
    },
    /// Rapport de diagnostic de l'agent (réponse à `AgentLink::diagnose`).
    Diagnostics(String),
    /// Résultat d'un montage ou démontage du dossier partagé.
    MountResult {
        ok: bool,
        letter: String,
        message: String,
    },
    /// Résultat de la connexion de l'agent au partage de transfert.
    TransferResult {
        ok: bool,
        message: String,
    },
    /// Fin d'un glisser-déposer : `ok && effect == 0` signale un repli sur le Bureau.
    DropResult {
        id: String,
        ok: bool,
        effect: u32,
        message: String,
    },
    /// Réponse de l'agent à une mise à jour (`ok` : en place, redémarrage en cours).
    UpdateResult {
        ok: bool,
        message: String,
    },
    /// Le presse-papiers de Windows contient des fichiers (`items` vide : plus aucun).
    ClipboardFiles {
        seq: u64,
        items: Vec<FileItem>,
        total_size: u64,
        /// Ré-annonce de l'état existant (et non une copie de l'utilisateur à l'instant).
        replay: bool,
    },
    /// Progression d'un export de fichiers de Windows.
    ExportProgress {
        id: String,
        done_bytes: u64,
        total_bytes: u64,
    },
    /// Fin d'un export : `items` = noms dans `outbox/<id>/` (à livrer avec
    /// [`AgentLink::deliver_export`]). Si `!ok`, l'export est déjà supprimé de la boîte d'envoi.
    ExportResult {
        id: String,
        ok: bool,
        message: String,
        items: Vec<String>,
    },
    /// Fichiers du glisser Windows → Mac en cours (`items` vide : aucun glisser de fichiers).
    DragFiles {
        seq: u64,
        items: Vec<FileItem>,
        total_size: u64,
    },
    /// Résultat d'un copier-coller de fichiers Mac → Windows.
    ClipboardPutResult {
        id: String,
        ok: bool,
        message: String,
    },
    /// Liste complète des fenêtres de premier niveau de Windows (mode Cohérence).
    WindowsUpdate {
        seq: u64,
        windows: Vec<WindowInfo>,
    },
    /// Icône PNG d'une fenêtre (déjà décodée du base64).
    WindowIcon {
        id: u64,
        png: Vec<u8>,
    },
    /// Icône PNG d'une application (phase 6b, déjà décodée du base64).
    AppIcon {
        app_id: String,
        exe_path: String,
        png: Vec<u8>,
    },
    /// Réponse de l'agent au mode Cohérence (`enabled` : état en vigueur).
    CoherenceResult {
        ok: bool,
        enabled: bool,
        message: String,
    },
    /// Résultat d'un lancement de test (`LaunchApp`).
    LaunchResult {
        ok: bool,
        message: String,
    },
    /// Réponse de l'agent à une opération sur le pilote 3D (ou échec d'un envoi de fichier).
    GpuDriverResult(GpuDriverReport),
    /// Informations de l'invité (réponse à `AgentLink::request_info`, agent Linux).
    GuestInfo(fv_agent_proto::GuestInfo),
    /// État de la session graphique de l'invité Linux (assistant de session, bureau installé).
    Session(fv_agent_proto::SessionInfo),
    /// Résultat d'une exécution de test (`Exec`, phase 7a).
    ExecResult {
        id: u64,
        ok: bool,
        exit_code: i64,
        timed_out: bool,
        output: String,
    },
}

/// Compte rendu d'une opération sur le pilote 3D dans Windows (`GuestMessage::GpuDriverResult`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuDriverReport {
    pub ok: bool,
    /// Étape en cause en cas d'échec (`fichiers`, `certificat`, `testsigning`, `secureboot`, `pnputil`…).
    pub step: String,
    pub message: String,
    /// Windows doit redémarrer pour que le changement prenne effet.
    pub reboot_required: bool,
    pub status: fv_agent_proto::GpuDriverStatus,
}

/// Délai d'attente de la réponse de l'agent à une opération sur le pilote 3D (certificats,
/// `pnputil`, `bcdedit` : de quelques secondes à quelques minutes).
const GPU_DRIVER_TIMEOUT: Duration = Duration::from_secs(300);

/// Délai d'attente de la lecture d'état du pilote 3D.
const GPU_STATUS_TIMEOUT: Duration = Duration::from_secs(45);

/// Taille d'un morceau de mise à jour (octets avant base64) : ~43 Kio par ligne, très en deçà
/// de la file du relais (512 lignes) pour un exécutable de ~1,2 Mio.
const UPDATE_CHUNK: usize = 32 * 1024;
/// Délai d'attente de la réponse de l'agent après le dernier morceau.
const UPDATE_REPLY_TIMEOUT: Duration = Duration::from_secs(60);

/// Dernier résultat de montage signalé par l'agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountState {
    pub ok: bool,
    pub letter: String,
    pub message: String,
}

/// Dernier résultat de connexion au partage de transfert signalé par l'agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferState {
    pub ok: bool,
    pub message: String,
}

/// Exécutable d'agent embarqué dans l'application pour la famille de l'invité.
pub fn embedded_agent(linux: bool) -> Option<PathBuf> {
    if linux {
        fv_backend::tools_media::find_linux_agent()
    } else {
        fv_backend::tools_media::find_agent_exe()
    }
}

type Callback = dyn Fn(AgentEvent) + Send + Sync;

struct Inner {
    path: PathBuf,
    /// Bundle de la VM : sert à monter le dossier partagé à chaque `Hello` de l'agent.
    bundle: Option<VmBundle>,
    /// Dernier résultat par dossier, le plus récent à la fin.
    mounts: Mutex<Vec<MountState>>,
    last_transfer: Mutex<Option<TransferState>>,
    /// Dernières demandes de montage envoyées par ce lien (anti-rafale, voir [`mount_due`]).
    mount_sent: Mutex<Option<Instant>>,
    transfer_sent: Mutex<Option<Instant>>,
    /// Demandes retenues par l'anti-rafale : elles partent à la fin du délai (le Hello pouvait
    /// venir d'un agent relancé, qui a tout oublié).
    mount_held: AtomicBool,
    transfer_held: AtomicBool,
    mount_interval_ms: AtomicU64,
    /// Dépôts préparés : identifiant → instant de l'accusé de l'agent (`DropResult`). Un dépôt
    /// accusé est supprimé après `drop_margin` (l'Explorateur peut copier longtemps).
    drops: Mutex<HashMap<String, Option<Instant>>>,
    drop_margin_ms: AtomicU64,
    /// Attend la réponse de l'agent à la mise à jour en cours.
    update_wait: Mutex<Option<std::sync::mpsc::Sender<(bool, String)>>>,
    /// Une mise à jour à la fois.
    updating: Mutex<()>,
    /// Attend la réponse de l'agent à une commande `exec_sync` : identifiant → canal.
    exec_wait: Mutex<HashMap<u64, std::sync::mpsc::Sender<String>>>,
    /// Attend la réponse de l'agent à une demande d'informations de l'invité.
    info_wait: Mutex<Vec<std::sync::mpsc::Sender<fv_agent_proto::GuestInfo>>>,
    /// Attend la réponse de l'agent à l'opération sur le pilote 3D en cours.
    /// Demande en cours sur le pilote 3D : son numéro et où rendre la réponse.
    gpu_wait: Mutex<Option<(u64, std::sync::mpsc::Sender<GpuDriverReport>)>>,
    /// Une opération sur le pilote 3D à la fois.
    gpu_busy: Mutex<()>,
    /// Empreintes d'exécutable déjà proposées pendant cette connexion au relais.
    update_tried: Mutex<Vec<String>>,
    /// Extension de la partition du système en cours dans l'invité.
    growing: AtomicBool,
    closed: AtomicBool,
    /// Dernière place des écrans donnée au moteur.
    placed: Mutex<Vec<Rect>>,
    writer: Mutex<Option<UnixStream>>,
    info: Mutex<Option<AgentInfo>>,
    next_id: AtomicU64,
    callback: Box<Callback>,
}

/// Lien avec l'agent d'une VM.
pub struct AgentLink {
    inner: Arc<Inner>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl AgentLink {
    /// Ouvre le lien vers l'agent de la VM (`run/agent.sock`). Ne bloque pas : la connexion et
    /// les reconnexions se font en arrière-plan ; les événements arrivent sur le fil du lien.
    pub fn connect(
        bundle: &VmBundle,
        on_event: impl Fn(AgentEvent) + Send + Sync + 'static,
    ) -> Self {
        Self::open(bundle.agent_socket(), Some(bundle.clone()), on_event)
    }

    /// Comme [`AgentLink::connect`], avec un chemin de socket explicite.
    pub fn connect_path(
        path: impl Into<PathBuf>,
        on_event: impl Fn(AgentEvent) + Send + Sync + 'static,
    ) -> Self {
        Self::open(path.into(), None, on_event)
    }

    fn open(
        path: PathBuf,
        bundle: Option<VmBundle>,
        on_event: impl Fn(AgentEvent) + Send + Sync + 'static,
    ) -> Self {
        let inner = Arc::new(Inner {
            path,
            bundle,
            mounts: Mutex::default(),
            last_transfer: Mutex::new(None),
            mount_sent: Mutex::new(None),
            transfer_sent: Mutex::new(None),
            mount_held: AtomicBool::new(false),
            transfer_held: AtomicBool::new(false),
            mount_interval_ms: AtomicU64::new(MOUNT_MIN_INTERVAL.as_millis() as u64),
            drops: Mutex::new(HashMap::new()),
            drop_margin_ms: AtomicU64::new(fv_backend::transfer::DROP_MARGIN.as_millis() as u64),
            update_wait: Mutex::new(None),
            exec_wait: Mutex::new(HashMap::new()),
            info_wait: Mutex::new(Vec::new()),
            gpu_wait: Mutex::new(None),
            gpu_busy: Mutex::new(()),
            updating: Mutex::new(()),
            update_tried: Mutex::new(Vec::new()),
            growing: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            placed: Mutex::default(),
            writer: Mutex::new(None),
            info: Mutex::new(None),
            next_id: AtomicU64::new(1),
            callback: Box::new(on_event),
        });
        let worker = inner.clone();
        let thread = std::thread::Builder::new()
            .name("fv-agent-link".into())
            .spawn(move || worker.run())
            .expect("création du fil du lien agent");
        Self {
            inner,
            thread: Mutex::new(Some(thread)),
        }
    }

    /// Chemin du socket.
    pub fn socket_path(&self) -> &Path {
        &self.inner.path
    }

    /// Le socket du chardev est-il connecté (indépendamment de la présence de l'agent) ?
    pub fn is_socket_connected(&self) -> bool {
        lock(&self.inner.writer).is_some()
    }

    /// Identité de l'agent s'il s'est annoncé depuis la dernière connexion.
    pub fn agent_info(&self) -> Option<AgentInfo> {
        lock(&self.inner.info).clone()
    }

    /// Envoie un message à l'agent.
    pub fn send(&self, msg: &HostMessage) -> Result<(), AgentError> {
        self.inner.send(msg)
    }

    pub fn set_clipboard(&self, text: &str) -> Result<(), AgentError> {
        let text = fv_agent_proto::truncate_to_fit(text).unwrap_or_else(|| text.to_string());
        self.send(&HostMessage::ClipboardSet { text })
    }

    /// Réglage « presse-papiers partagé » de la VM, transmis à l'assistant de session Linux
    /// (désactivé : il ne lit ni ne transmet plus rien). Sans effet pour Windows.
    pub fn set_clipboard_sharing(&self, enabled: bool) -> Result<(), AgentError> {
        self.send(&HostMessage::ClipboardSharing { enabled })
    }

    pub fn shutdown(&self, reboot: bool) -> Result<(), AgentError> {
        self.send(&HostMessage::Shutdown { reboot })
    }

    /// Linux : remet l'horloge murale de l'invité à `unix_ms` (après une restauration à chaud).
    pub fn sync_clock(&self, unix_ms: u64) -> Result<(), AgentError> {
        self.send(&HostMessage::SyncClock { unix_ms })
    }

    pub fn request_resolution(&self, width: u32, height: u32) -> Result<(), AgentError> {
        self.send(&HostMessage::SetResolution { width, height })
    }

    /// Demande à l'agent d'appliquer une mise à l'échelle de l'affichage (100, 125, … 200 %).
    pub fn set_display_scale(&self, percent: u32) -> Result<(), AgentError> {
        self.send(&HostMessage::SetDisplayScale { percent })
    }

    /// Mode Cohérence : active (ou désactive) le masquage de la barre des tâches et la zone de
    /// travail. À renvoyer à intervalle régulier tant que le mode dure (bail `lease_ms`, voir
    /// [`HostMessage::Coherence`]).
    pub fn set_coherence(
        &self,
        enabled: bool,
        work_area: Option<Rect>,
        lease_ms: u32,
        restore_size: Option<Size>,
    ) -> Result<(), AgentError> {
        self.send(&HostMessage::Coherence {
            enabled,
            work_area,
            lease_ms,
            restore_size,
        })
    }

    /// L'agent place-t-il lui-même le curseur hors de l'écran principal (Windows) ?
    pub fn points_screens(&self) -> bool {
        self.inner.agent_has(fv_agent_proto::FEATURE_SCREENS)
    }

    /// Met le curseur de Windows en `at` sur l'écran supplémentaire `screen` (1 pour le premier), vu à la taille `view`.
    pub fn pointer_at(
        &self,
        screen: u32,
        at: (u32, u32),
        view: (u32, u32),
    ) -> Result<(), AgentError> {
        self.send(&HostMessage::PointerAt {
            screen,
            x: at.0,
            y: at.1,
            width: view.0,
            height: view.1,
        })
    }

    pub fn window_activate(&self, id: u64) -> Result<(), AgentError> {
        self.send(&HostMessage::WindowActivate { id })
    }

    pub fn window_close(&self, id: u64) -> Result<(), AgentError> {
        self.send(&HostMessage::WindowClose { id })
    }

    pub fn window_minimize(&self, id: u64) -> Result<(), AgentError> {
        self.send(&HostMessage::WindowMinimize { id })
    }

    pub fn window_restore(&self, id: u64) -> Result<(), AgentError> {
        self.send(&HostMessage::WindowRestore { id })
    }

    /// Demande la liste des fenêtres (réponse : `AgentEvent::WindowsUpdate`).
    pub fn list_windows(&self) -> Result<(), AgentError> {
        self.send(&HostMessage::ListWindows)
    }

    /// Ouvre le menu Démarrer de Windows.
    pub fn start_menu(&self) -> Result<(), AgentError> {
        self.send(&HostMessage::StartMenu)
    }

    /// Test : lance `target` dans la session de l'utilisateur (réponse : `LaunchResult`).
    pub fn launch_app(&self, target: &str) -> Result<(), AgentError> {
        self.send(&HostMessage::LaunchApp {
            target: target.to_string(),
        })
    }

    /// Test (phase 7a) : exécute `command` (`cmd.exe /C`) dans le service de l'agent, en
    /// LocalSystem (réponse : `ExecResult`).
    pub fn exec(&self, id: u64, command: &str, timeout_ms: u64) -> Result<(), AgentError> {
        self.send(&HostMessage::Exec {
            id,
            command: command.to_string(),
            timeout_ms,
        })
    }

    /// Exécute `command` dans Windows (service de l'agent, `cmd.exe /C`) et renvoie sa sortie
    /// (ajoutée du code de sortie si non nul). Bloquant jusqu'à `timeout` (+ 15 s de marge).
    pub fn exec_sync(&self, command: &str, timeout: Duration) -> Result<String, AgentError> {
        if lock(&self.inner.info).is_none() {
            return Err(AgentError::NotConnected);
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst) + (1 << 40);
        let (tx, rx) = std::sync::mpsc::channel();
        lock(&self.inner.exec_wait).insert(id, tx);
        let sent = self.exec(id, command, timeout.as_millis() as u64);
        let result = match sent {
            Ok(()) => rx
                .recv_timeout(timeout + Duration::from_secs(15))
                .map_err(|_| AgentError::Update("pas de réponse de l'agent à la commande".into())),
            Err(e) => Err(e),
        };
        lock(&self.inner.exec_wait).remove(&id);
        result
    }

    /// Fait signaler par l'invité toute la place inutilisée de ses disques : le disque virtuel la rend aussitôt au Mac. Bloquant.
    pub fn reclaim_space(&self) -> Result<(), AgentError> {
        const DONE: &str = "FV-RECLAIM-OK";
        // `fstrim` : 64 = une partie des systèmes de fichiers seulement (les autres ne savent pas faire).
        let command = if self.is_linux_guest() {
            format!("fstrim -a; r=$?; if [ $r -eq 0 ] || [ $r -eq 64 ]; then echo {DONE}; fi")
        } else {
            format!("%SystemRoot%\\System32\\defrag.exe %SystemDrive% /L && echo {DONE}")
        };
        let out = self.exec_sync(&command, Duration::from_secs(600))?;
        if out.contains(DONE) {
            return Ok(());
        }
        let last = out.lines().map(str::trim).rfind(|l| !l.is_empty());
        Err(AgentError::Update(format!(
            "le système de la VM n'a pas pu libérer la place : {}",
            last.unwrap_or("?")
        )))
    }

    /// Opération sur le pilote 3D (viogpu3d) dans Windows. `Install` envoie d'abord le paquet
    /// (dossier `package` ou [`fv_backend::tools_media::find_gpu_driver_dir`]) par morceaux, puis
    /// attend le compte rendu du service (certificats, mode test si `testsigning`, `pnputil`).
    /// `Uninstall` : retour au pilote 2D ; `testsigning` désactive aussi le mode test. Bloquant
    /// (jusqu'à plusieurs minutes) : hors du fil principal. L'agent doit être connecté.
    pub fn gpu_driver(
        &self,
        action: fv_agent_proto::GpuDriverAction,
        package: Option<&Path>,
        testsigning: bool,
    ) -> Result<GpuDriverReport, AgentError> {
        self.inner.gpu_driver(action, package, testsigning, false)
    }

    /// Comme [`AgentLink::gpu_driver`], avec le retrait **explicite** des politiques Code
    /// Integrity actives (`remove_ci_policy`) qui empêchent le chargement du pilote : sans cet
    /// indicateur, l'installation échoue à l'étape `politique-ci` sans rien modifier.
    pub fn gpu_driver_with_options(
        &self,
        action: fv_agent_proto::GpuDriverAction,
        package: Option<&Path>,
        testsigning: bool,
        remove_ci_policy: bool,
    ) -> Result<GpuDriverReport, AgentError> {
        self.inner
            .gpu_driver(action, package, testsigning, remove_ci_policy)
    }

    /// Demande les informations de l'invité (réponse : `AgentEvent::GuestInfo`, agent Linux).
    pub fn request_info(&self) -> Result<(), AgentError> {
        self.send(&HostMessage::Info)
    }

    /// Demande les informations de l'invité et attend la réponse (au plus `timeout`). Un agent
    /// qui ne connaît pas `Info` (Windows) ne répond pas : `Ok(None)`.
    pub fn guest_info(
        &self,
        timeout: Duration,
    ) -> Result<Option<fv_agent_proto::GuestInfo>, AgentError> {
        if lock(&self.inner.info).is_none() {
            return Err(AgentError::NotConnected);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        lock(&self.inner.info_wait).push(tx);
        self.request_info()?;
        Ok(rx.recv_timeout(timeout).ok())
    }

    /// Demande à l'agent son rapport de diagnostic (réponse : `AgentEvent::Diagnostics`).
    pub fn diagnose(&self) -> Result<(), AgentError> {
        self.send(&HostMessage::Diagnose)
    }

    /// Envoie à l'agent la demande de montage du dossier partagé configuré. `Ok(false)` si rien
    /// n'est à monter (aucun dossier, ou moteur lancé sans la redirection SMB : redémarrer la VM).
    pub fn mount_share(&self) -> Result<bool, AgentError> {
        self.inner.mount_share()
    }

    /// Demande à l'agent de démonter un dossier : le lecteur `letter` sous Windows, le dossier
    /// `name` sous Linux (vide : tous).
    pub fn unmount_share(&self, name: &str, letter: char) -> Result<(), AgentError> {
        if self.is_linux_guest() {
            return self.send(&HostMessage::UnmountFolder { name: name.into() });
        }
        self.send(&HostMessage::UnmountShare {
            letter: letter.to_string(),
        })
    }

    /// La partition du système est en cours d'extension (voir [`crate::hardware`]).
    pub fn is_growing_disk(&self) -> bool {
        self.inner.growing.load(Ordering::SeqCst)
    }

    /// L'invité annoncé par l'agent est-il un Linux ?
    pub fn is_linux_guest(&self) -> bool {
        self.inner.is_linux()
    }

    /// Linux (étape 16e) : demande à l'agent de copier des chemins de l'invité dans la boîte
    /// d'envoi. Renvoie l'identifiant de l'export (`ExportProgress` puis `ExportResult`) ; les
    /// éléments se livrent ensuite comme ceux d'un export Windows.
    pub fn fetch_files(&self, paths: &[String]) -> Result<String, AgentError> {
        self.inner
            .export_availability()
            .map_err(AgentError::Transfer)?;
        let id = fv_backend::transfer::new_id().map_err(|e| AgentError::Transfer(e.to_string()))?;
        self.send(&HostMessage::FetchFiles {
            id: id.clone(),
            paths: paths.to_vec(),
        })?;
        Ok(id)
    }

    /// Dernier résultat de montage signalé par l'agent depuis la connexion.
    pub fn mount_state(&self) -> Option<MountState> {
        lock(&self.inner.mounts).last().cloned()
    }

    /// Derniers résultats, un par dossier (lecteur sous Windows, nom sous Linux).
    pub fn mount_states(&self) -> Vec<MountState> {
        lock(&self.inner.mounts).clone()
    }

    /// Dernier résultat de connexion au partage de transfert signalé par l'agent.
    pub fn transfer_state(&self) -> Option<TransferState> {
        lock(&self.inner.last_transfer).clone()
    }

    /// Le glisser-déposer est-il possible maintenant ? `Ok` ou la raison, lisible : agent
    /// absent, Samba absent, VM lancée avant l'activation du partage de transfert.
    pub fn drop_availability(&self) -> Result<(), String> {
        self.inner.drop_availability()
    }

    /// Prépare un dépôt : clone `inputs` (URL `file://` ou chemins absolus) dans le partage de
    /// transfert. Bloquant le temps du clonage (instantané sur APFS) ; à appeler hors du fil
    /// principal. Le dépôt est supprimé après l'accusé de l'agent (+ marge) ou, à défaut, par
    /// le nettoyage de 24 h.
    pub fn prepare_drop(&self, inputs: &[String]) -> Result<DropTicket, AgentError> {
        self.inner
            .drop_availability()
            .map_err(AgentError::Transfer)?;
        let bundle = self
            .inner
            .bundle
            .as_ref()
            .ok_or_else(|| AgentError::Transfer("lien sans bundle de VM".into()))?;
        fv_backend::transfer::cleanup_bundle(bundle);
        let ticket = fv_backend::transfer::prepare_drop(bundle, inputs)
            .map_err(|e| AgentError::Transfer(e.to_string()))?;
        lock(&self.inner.drops).insert(ticket.id.clone(), None);
        Ok(ticket)
    }

    /// L'export de fichiers de Windows est-il possible maintenant ? `Ok` ou la raison, lisible :
    /// agent absent, Samba absent, VM lancée avant l'existence de la boîte d'envoi.
    pub fn export_availability(&self) -> Result<(), String> {
        self.inner.export_availability()
    }

    /// Demande à l'agent de copier les fichiers de `source` dans la boîte d'envoi. Renvoie
    /// l'identifiant de l'export ; progression et fin arrivent en `ExportProgress` /
    /// `ExportResult`. Les éléments sont ensuite livrés par [`AgentLink::deliver_export`] ou
    /// [`AgentLink::deliver_export_item`], puis l'export est supprimé par
    /// [`AgentLink::discard_export`].
    pub fn export_files(&self, source: ExportSource) -> Result<String, AgentError> {
        self.inner
            .export_availability()
            .map_err(AgentError::Transfer)?;
        let id = fv_backend::transfer::new_id().map_err(|e| AgentError::Transfer(e.to_string()))?;
        self.send(&HostMessage::ExportFiles {
            id: id.clone(),
            source,
        })?;
        Ok(id)
    }

    /// Annule l'export `id` (réponse : `ExportResult { ok: false }`).
    pub fn export_cancel(&self, id: &str) -> Result<(), AgentError> {
        self.send(&HostMessage::ExportCancel { id: id.to_string() })
    }

    /// Glisser Windows → Mac : demande à l'agent de placer sa cible de glisser-déposer en
    /// `(x, y)` (pixels de l'écran Windows). Réponse : `AgentEvent::DragFiles`.
    pub fn drag_probe(&self, seq: u64, x: i32, y: i32) -> Result<(), AgentError> {
        self.send(&HostMessage::DragProbe { seq, x, y })
    }

    /// Fin du glisser côté Mac (`dropped` : déposé).
    pub fn drag_finish(&self, seq: u64, dropped: bool) -> Result<(), AgentError> {
        self.send(&HostMessage::DragFinish { seq, dropped })
    }

    /// Copier-coller Mac → Windows : clone `inputs` dans le partage de transfert puis demande à
    /// l'agent de les placer dans le presse-papiers de Windows. Bloquant le temps du clonage.
    /// Renvoie l'identifiant (réponse : `ClipboardPutResult`).
    pub fn put_clipboard_files(&self, inputs: &[String]) -> Result<String, AgentError> {
        let ticket = self.prepare_drop(inputs)?;
        // Pas d'accusé de dépôt pour le presse-papiers : le dossier reste jusqu'au nettoyage
        // de 24 h (Windows peut coller à tout moment).
        lock(&self.inner.drops).remove(&ticket.id);
        self.send(&HostMessage::ClipboardPutFiles {
            id: ticket.id.clone(),
            paths: ticket.unc_paths,
        })?;
        Ok(ticket.id)
    }

    fn outbox(&self) -> Result<PathBuf, AgentError> {
        let bundle = self
            .inner
            .bundle
            .as_ref()
            .ok_or_else(|| AgentError::Transfer("lien sans bundle de VM".into()))?;
        Ok(fv_backend::transfer::outbox_root(bundle))
    }

    /// Livre les éléments `names` d'un export terminé dans `dest_dir` (déplacement, noms
    /// uniques) et renvoie les chemins créés.
    pub fn deliver_export(
        &self,
        id: &str,
        names: &[String],
        dest_dir: &Path,
    ) -> Result<Vec<PathBuf>, AgentError> {
        fv_backend::transfer::deliver_in(&self.outbox()?, id, names, dest_dir)
            .map_err(|e| AgentError::Transfer(e.to_string()))
    }

    /// Livre l'élément `name` d'un export terminé à l'emplacement exact `dest` (promesse de
    /// fichier du Finder).
    pub fn deliver_export_item(&self, id: &str, name: &str, dest: &Path) -> Result<(), AgentError> {
        fv_backend::transfer::deliver_item_to(&self.outbox()?, id, name, dest)
            .map_err(|e| AgentError::Transfer(e.to_string()))
    }

    /// Chemin sur le Mac de l'élément `name` d'un export terminé (vérifié : présent, jamais un
    /// lien symbolique). Sert à annoncer des URL de fichiers sans les copier (presse-papiers).
    pub fn export_item_path(&self, id: &str, name: &str) -> Result<PathBuf, AgentError> {
        fv_backend::transfer::export_item(&self.outbox()?, id, name)
            .map_err(|e| AgentError::Transfer(e.to_string()))
    }

    /// Supprime un export de la boîte d'envoi (livré, annulé ou abandonné).
    pub fn discard_export(&self, id: &str) -> Result<(), AgentError> {
        fv_backend::transfer::remove_export(&self.outbox()?, id)
            .map_err(|e| AgentError::Transfer(e.to_string()))
    }

    /// Demande à l'agent de déposer les éléments `paths` (UNC du ticket) au point `(x, y)` de
    /// l'écran Windows (pixels). Réponse : `AgentEvent::DropResult`.
    pub fn drop_files(
        &self,
        id: &str,
        x: i32,
        y: i32,
        paths: Vec<String>,
    ) -> Result<(), AgentError> {
        self.send(&HostMessage::DropFiles {
            id: id.to_string(),
            x,
            y,
            paths,
        })
    }

    /// Délai entre l'accusé de l'agent et la suppression d'un dépôt (10 min par défaut ; réglable
    /// pour les tests).
    pub fn set_drop_margin(&self, margin: Duration) {
        self.inner
            .drop_margin_ms
            .store(margin.as_millis() as u64, Ordering::Relaxed);
    }

    /// Met à jour l'agent invité avec l'exécutable `exe` (par défaut l'exécutable embarqué,
    /// voir `fv_backend::tools_media::find_agent_exe`), sans condition : envoi par morceaux,
    /// puis attente de la réponse du service (qui vérifie taille et SHA-256 de bout en bout
    /// avant de remplacer son exécutable et de redémarrer). Bloquant (quelques secondes) :
    /// hors du fil principal. Renvoie le message de l'agent.
    pub fn update_agent(&self, exe: Option<&Path>) -> Result<String, AgentError> {
        let exe = match exe {
            Some(p) => p.to_path_buf(),
            None => {
                let linux = self.agent_info().is_some_and(|i| i.is_linux());
                embedded_agent(linux).ok_or_else(|| {
                    AgentError::Update(if linux {
                        "aucun fv-agent-linux embarqué (FV_AGENT_LINUX, ou lancer \
                         scripts/build-guest-linux.sh)"
                            .into()
                    } else {
                        "aucun fv-agent.exe embarqué (FV_AGENT_EXE, ou lancer scripts/build-guest.sh)"
                            .into()
                    })
                })?
            }
        };
        self.inner.update_agent(&exe)
    }

    /// Met à jour l'agent si l'empreinte annoncée dans son `Hello` diffère de celle de
    /// l'exécutable embarqué (celui de la famille de l'invité : Windows ou Linux). Au plus une
    /// tentative par exécutable et par connexion au relais (pas de boucle si l'agent revient avec
    /// une autre empreinte). Bloquant comme [`AgentLink::update_agent`] ; sans effet (et sans
    /// erreur) si rien n'est à faire.
    pub fn update_agent_if_needed(&self) -> Result<UpdateCheck, AgentError> {
        let info = self.agent_info().ok_or(AgentError::NotConnected)?;
        let Some(exe) = embedded_agent(info.is_linux()) else {
            return Ok(UpdateCheck::NoExe);
        };
        let embedded = fv_backend::tools_media::sha256_file(&exe)
            .map_err(|e| AgentError::Update(e.to_string()))?;
        if info.agent_build.is_empty() {
            return Ok(UpdateCheck::Unsupported);
        }
        if info.agent_build.eq_ignore_ascii_case(&embedded) {
            return Ok(UpdateCheck::UpToDate);
        }
        {
            let mut tried = lock(&self.inner.update_tried);
            if tried.contains(&embedded) {
                return Ok(UpdateCheck::AlreadyTried);
            }
            tried.push(embedded.clone());
        }
        info!(
            guest = %info.agent_build, host = %embedded,
            "empreinte de l'agent différente de l'exécutable embarqué : mise à jour"
        );
        self.inner.update_agent(&exe).map(UpdateCheck::Updated)
    }

    /// Attend que l'agent de l'invité soit celui de l'app (mis à jour ici, ou déjà en cours de mise à
    /// jour par ailleurs), `timeout` au plus. À appeler avant une opération qu'un agent ancien ne
    /// connaît pas ; si la mise à jour n'aboutit pas, l'opération est tentée quand même.
    pub fn ensure_current_agent(&self, timeout: Duration) {
        if matches!(
            self.update_agent_if_needed(),
            Ok(UpdateCheck::UpToDate | UpdateCheck::NoExe | UpdateCheck::Unsupported)
        ) {
            return;
        }
        let start = std::time::Instant::now();
        while start.elapsed() < timeout {
            let current = self.agent_info().is_some_and(|i| {
                embedded_agent(i.is_linux())
                    .and_then(|exe| fv_backend::tools_media::sha256_file(&exe).ok())
                    .is_some_and(|h| i.agent_build.eq_ignore_ascii_case(&h))
            });
            if current {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// Envoie un `Ping` et renvoie son identifiant (la réponse arrive en `AgentEvent::Pong`).
    pub fn ping(&self) -> Result<u64, AgentError> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        self.send(&HostMessage::Ping { id })?;
        Ok(id)
    }

    /// Ferme le lien et attend la fin du fil (idempotent).
    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        if let Some(s) = lock(&self.inner.writer).as_ref() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        if let Some(t) = lock(&self.thread).take() {
            let _ = t.join();
        }
    }
}

impl Drop for AgentLink {
    fn drop(&mut self) {
        self.close();
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    fn emit(&self, ev: AgentEvent) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.callback)(ev)));
    }

    fn send(&self, msg: &HostMessage) -> Result<(), AgentError> {
        let line = encode(msg)?;
        let mut guard = lock(&self.writer);
        let stream = guard.as_mut().ok_or(AgentError::NotConnected)?;
        stream.write_all(line.as_bytes())?;
        Ok(())
    }

    fn gpu_driver(
        &self,
        action: fv_agent_proto::GpuDriverAction,
        package: Option<&Path>,
        testsigning: bool,
        remove_ci_policy: bool,
    ) -> Result<GpuDriverReport, AgentError> {
        use fv_agent_proto::{GpuDriverAction, GpuDriverFileInfo};
        let _one = self.gpu_busy.try_lock().map_err(|_| {
            AgentError::Update("une opération sur le pilote 3D est déjà en cours".into())
        })?;
        if lock(&self.info).is_none() {
            return Err(AgentError::NotConnected);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        *lock(&self.gpu_wait) = Some((id, tx));
        let result = (|| {
            let mut files = Vec::new();
            if action == GpuDriverAction::Install {
                let dir = match package {
                    Some(p) => p.to_path_buf(),
                    None => fv_backend::tools_media::find_gpu_driver_dir().ok_or_else(|| {
                        AgentError::Update(
                            "paquet du pilote 3D introuvable (FV_GPU_DRIVER_DIR, ou                              scripts/build-viogpu3d.sh : target/guest/viogpu3d-arm64)"
                                .into(),
                        )
                    })?,
                };
                for name in fv_backend::tools_media::GPU_DRIVER_FILES {
                    let path = dir.join(name);
                    let Ok(data) = std::fs::read(&path) else {
                        // Les cinq premiers sont indispensables (le service le revérifie).
                        continue;
                    };
                    let mut offset = 0usize;
                    for chunk in data.chunks(UPDATE_CHUNK) {
                        self.send(&HostMessage::GpuDriverFile {
                            name: name.to_string(),
                            offset: offset as u64,
                            data_b64: fv_agent_proto::base64_encode(chunk),
                        })?;
                        offset += chunk.len();
                        // Un échec précoce (disque, nom) est déjà arrivé : inutile de continuer.
                        if let Ok(r) = rx.try_recv() {
                            return Ok(r);
                        }
                    }
                    if data.is_empty() {
                        self.send(&HostMessage::GpuDriverFile {
                            name: name.to_string(),
                            offset: 0,
                            data_b64: String::new(),
                        })?;
                    }
                    files.push(GpuDriverFileInfo {
                        name: name.to_string(),
                        size: data.len() as u64,
                        sha256: fv_backend::tools_media::sha256_bytes(&data),
                    });
                }
            }
            self.send(&HostMessage::GpuDriver {
                id,
                action,
                files,
                testsigning,
                remove_ci_policy,
            })?;
            // La lecture d'état est rapide : un agent qui ne répond pas (Windows redémarre) ne doit
            // pas bloquer l'appelant 5 minutes.
            let timeout = if action == GpuDriverAction::Status {
                GPU_STATUS_TIMEOUT
            } else {
                GPU_DRIVER_TIMEOUT
            };
            rx.recv_timeout(timeout).map_err(|_| {
                AgentError::Update(format!(
                    "pas de réponse de l'agent dans les {} s (agent trop ancien ? : « fvctl agent \
                     <vm> update »)",
                    timeout.as_secs()
                ))
            })
        })();
        *lock(&self.gpu_wait) = None;
        result
    }

    /// Envoie `exe` à l'agent par morceaux et attend son `UpdateResult`.
    fn update_agent(&self, exe: &Path) -> Result<String, AgentError> {
        let _one = self.updating.try_lock().map_err(|_| {
            AgentError::Update("une mise à jour de l'agent est déjà en cours".into())
        })?;
        let info = lock(&self.info)
            .clone()
            .ok_or_else(|| AgentError::Update("l'agent n'est pas connecté".into()))?;
        if info.agent_build.is_empty() {
            return Err(AgentError::Update(
                "cet agent est antérieur à la mise à jour par l'hôte : lancez Installer.cmd \
                 (média des outils) dans Windows une dernière fois"
                    .into(),
            ));
        }
        let data = std::fs::read(exe)
            .map_err(|e| AgentError::Update(format!("lecture de {} : {e}", exe.display())))?;
        // Le bon exécutable pour la famille de l'invité : jamais un .exe envoyé à Linux ni
        // l'inverse (l'agent revérifie de son côté l'en-tête avant de remplacer quoi que ce soit).
        let (magic, family): (&[u8], &str) = if info.is_linux() {
            (b"\x7fELF", "Linux")
        } else {
            (b"MZ", "Windows")
        };
        if data.len() < 64 || !data.starts_with(magic) {
            return Err(AgentError::Update(format!(
                "{} n'est pas un exécutable {family}",
                exe.display()
            )));
        }
        let sha = fv_backend::tools_media::sha256_bytes(&data);
        // L'app et `fvctl` peuvent vouloir mettre à jour le même agent au même instant.
        let mut turn = match &self.bundle {
            None => None,
            Some(b) => match UpdateLock::acquire(&b.run_dir(), &sha, UPDATE_REPLY_TIMEOUT) {
                Ok(Acquired::Go(l)) => Some(l),
                Ok(Acquired::JustDone) => {
                    return Ok("un autre programme vient d'installer cette version".into())
                }
                Err(e) => {
                    return Err(AgentError::Update(format!(
                        "une autre mise à jour de l'agent est en cours ({e})"
                    )))
                }
            },
        };
        info!(exe = %exe.display(), size = data.len(), %sha, "envoi de la mise à jour de l'agent");
        let (tx, rx) = std::sync::mpsc::channel();
        *lock(&self.update_wait) = Some(tx);
        let result = (|| {
            let mut offset = 0usize;
            for chunk in data.chunks(UPDATE_CHUNK) {
                self.send(&HostMessage::UpdateAgentChunk {
                    offset: offset as u64,
                    data_b64: fv_agent_proto::base64_encode(chunk),
                })?;
                offset += chunk.len();
                // Un échec précoce (offset, disque) est déjà arrivé : inutile de continuer.
                if let Ok((ok, message)) = rx.try_recv() {
                    return Ok((ok, message));
                }
            }
            self.send(&HostMessage::UpdateAgentCommit {
                sha256: sha.clone(),
                size: data.len() as u64,
            })?;
            rx.recv_timeout(UPDATE_REPLY_TIMEOUT).map_err(|_| {
                AgentError::Update(format!(
                    "pas de réponse de l'agent dans les {} s (mise à jour peut-être appliquée : \
                     vérifiez « fvctl agent <vm> status »)",
                    UPDATE_REPLY_TIMEOUT.as_secs()
                ))
            })
        })();
        *lock(&self.update_wait) = None;
        match result? {
            (true, message) => {
                if let Some(l) = &mut turn {
                    l.done(&sha);
                }
                Ok(message)
            }
            (false, message) => Err(AgentError::Update(message)),
        }
    }

    /// Linux démarré avec virtio-fs (étape 19e) : les dossiers avec lesquels le moteur tourne.
    fn virtiofs_shares(&self) -> Option<Vec<fv_backend::sharing::FsShare>> {
        if !self.is_linux() {
            return None;
        }
        fv_backend::sharing::virtiofs_active(self.bundle.as_ref()?)
    }

    /// L'agent annonce-t-il virtio-fs (agent à jour et noyau capable) ?
    /// Transmet au moteur la place des écrans de la VM, quand elle change.
    fn place_screens(&self, screens: &[Rect]) {
        let Some(bundle) = self.bundle.as_ref().filter(|_| !screens.is_empty()) else {
            return;
        };
        let mut placed = lock(&self.placed);
        if *placed == screens {
            return;
        }
        let rects: Vec<_> = screens
            .iter()
            .map(|r| (r.x, r.y, r.width, r.height))
            .collect();
        match fv_backend::usb::set_screens(bundle, &rects) {
            Ok(()) => *placed = screens.to_vec(),
            Err(e) => warn!("place des écrans : {e}"),
        }
    }

    fn agent_has(&self, feature: &str) -> bool {
        lock(&self.info)
            .as_ref()
            .is_some_and(|i| i.has_feature(feature))
    }

    fn mount_share(&self) -> Result<bool, AgentError> {
        let Some(bundle) = &self.bundle else {
            return Ok(false);
        };
        let Ok(config) = bundle.load() else {
            return Ok(false);
        };
        let folders = &config.sharing.folders;
        // Linux : plus de dossier configuré, l'agent démonte et oublie ceux qu'il garde.
        if self.is_linux() && folders.is_empty() {
            self.send(&HostMessage::UnmountFolder {
                name: String::new(),
            })?;
            return Ok(false);
        }
        // Un agent Linux d'avant les dossiers multiples n'en garde qu'un.
        let limit = if self.agent_has(fv_agent_proto::FEATURE_FOLDERS) {
            folders.len()
        } else {
            1
        };
        let others = |name: &str| -> Vec<String> {
            let names = folders.iter().take(limit).map(|f| f.name.clone());
            names.filter(|n| n != name).collect()
        };
        // Linux en virtio-fs : pas de Samba, pas de mot de passe ; seul compte ce qu'a le moteur.
        if let Some(shares) = self.virtiofs_shares() {
            // Un dossier ajouté depuis le démarrage n'a pas encore de périphérique.
            let started: Vec<_> = folders
                .iter()
                .take(limit)
                .filter_map(|f| {
                    let s = shares.iter().find(|s| s.is_folder() && s.path == f.path)?;
                    Some((f, s))
                })
                .collect();
            if started.is_empty() {
                return Ok(false);
            }
            if !self.agent_has(fv_agent_proto::FEATURE_VIRTIOFS) {
                warn!(
                    "dossier partagé : l'agent de l'invité ou son noyau ne gère pas virtio-fs \
                     (mettez l'agent à jour, ou réglez la pile sur « cifs »)"
                );
                return Ok(false);
            }
            for (folder, share) in started {
                self.send(&HostMessage::MountVirtiofs {
                    tag: share.tag.clone(),
                    name: folder.name.clone(),
                    read_only: share.read_only,
                    others: others(&folder.name),
                })?;
            }
            return Ok(true);
        }
        let requests = fv_backend::sharing::mount_requests(bundle, &config);
        let sent = !requests.is_empty();
        // Le mot de passe n'est jamais journalisé : `MountShare` le masque dans `Debug`.
        if self.is_linux() {
            for req in requests.into_iter().take(limit) {
                self.send(&HostMessage::MountFolder {
                    unc: req.unc,
                    user: req.user,
                    password: Secret::new(req.password),
                    others: others(&req.label),
                    name: req.label,
                    read_only: req.read_only,
                })?;
            }
            return Ok(sent);
        }
        for req in requests {
            self.send(&HostMessage::MountShare {
                unc: req.unc,
                user: req.user,
                password: Secret::new(req.password),
                letter: req.letter.to_string(),
                label: req.label,
            })?;
        }
        Ok(sent)
    }

    /// Envoie à l'agent la connexion au partage de transfert (idempotent). `Ok(false)` si le
    /// transfert n'est pas disponible (voir [`fv_backend::sharing::transfer_request`]).
    fn mount_transfer(&self) -> Result<bool, AgentError> {
        let Some(bundle) = &self.bundle else {
            return Ok(false);
        };
        if let Some(shares) = self.virtiofs_shares() {
            let has = |t: &str| shares.iter().any(|s| s.tag == t);
            if !(has(fv_backend::sharing::FS_TAG_TRANSFER)
                && has(fv_backend::sharing::FS_TAG_OUTBOX))
                || !self.agent_has(fv_agent_proto::FEATURE_VIRTIOFS)
            {
                return Ok(false);
            }
            self.send(&HostMessage::MountTransferVirtiofs {
                transfer_tag: fv_backend::sharing::FS_TAG_TRANSFER.into(),
                outbox_tag: fv_backend::sharing::FS_TAG_OUTBOX.into(),
            })?;
            return Ok(true);
        }
        let Ok(req) = fv_backend::sharing::transfer_request(bundle) else {
            return Ok(false);
        };
        self.send(&HostMessage::MountTransfer {
            unc: req.unc,
            user: req.user,
            password: Secret::new(req.password),
        })?;
        Ok(true)
    }

    /// Les Hello arrivent en rafale (un par lien qui se connecte au relais, plus les réponses de
    /// l'agent à chacun) : une demande au plus par type toutes les `MOUNT_MIN_INTERVAL` et par
    /// lien. `true` si elle peut partir ; sinon elle est retenue jusqu'à la fin du délai.
    fn mount_allowed(&self, sent: &Mutex<Option<Instant>>, held: &AtomicBool) -> bool {
        let min = Duration::from_millis(self.mount_interval_ms.load(Ordering::SeqCst));
        let due = mount_due(&mut lock(sent), Instant::now(), min);
        held.store(!due, Ordering::SeqCst);
        due
    }

    fn request_mount(&self) {
        if self.mount_allowed(&self.mount_sent, &self.mount_held) {
            match self.mount_share() {
                Ok(true) => {}
                Ok(false) => *lock(&self.mount_sent) = None,
                Err(e) => warn!("montage du dossier partagé non demandé : {e}"),
            }
        }
    }

    /// Partage de transfert du glisser-déposer : idem, toujours présent.
    fn request_transfer(&self) {
        if self.mount_allowed(&self.transfer_sent, &self.transfer_held) {
            match self.mount_transfer() {
                Ok(true) => {}
                Ok(false) => *lock(&self.transfer_sent) = None,
                Err(e) => warn!("connexion au partage de transfert non demandée : {e}"),
            }
        }
    }

    /// Disque agrandi pendant l'arrêt : fait étendre la partition du système (réponse traitée
    /// dans `handle`, rien ne bloque la lecture).
    fn request_disk_grow(&self) {
        let Some(bundle) = &self.bundle else { return };
        if let Some(command) = crate::hardware::grow_command(bundle, self.is_linux()) {
            let sent = self.send(&HostMessage::Exec {
                id: crate::hardware::GROW_EXEC_ID,
                command,
                timeout_ms: crate::hardware::GROW_TIMEOUT_MS,
            });
            self.growing.store(sent.is_ok(), Ordering::SeqCst);
        }
    }

    fn is_linux(&self) -> bool {
        lock(&self.info).as_ref().is_some_and(AgentInfo::is_linux)
    }

    fn drop_availability(&self) -> Result<(), String> {
        let bundle = self
            .bundle
            .as_ref()
            .ok_or_else(|| "lien sans bundle de VM".to_string())?;
        if lock(&self.info).is_none() {
            return Err("l'agent invité n'est pas connecté".into());
        }
        if self.virtiofs_shares().is_some() {
            // Linux en virtio-fs : le transfert passe par les périphériques du moteur.
            return self
                .agent_has(fv_agent_proto::FEATURE_VIRTIOFS)
                .then_some(())
                .ok_or_else(|| {
                    "l'agent de l'invité ne gère pas virtio-fs : mettez-le à jour".into()
                });
        }
        fv_backend::sharing::transfer_request(bundle).map(|_| ())
    }

    /// L'export est possible si le transfert l'est et que la configuration du serveur SMB de la VM
    /// (`fv-smbd`, ou l'ancien Samba) contient la boîte d'envoi (VM démarrée avec une version
    /// antérieure : à redémarrer).
    fn export_availability(&self) -> Result<(), String> {
        self.drop_availability()?;
        if self.virtiofs_shares().is_some() {
            return Ok(());
        }
        let bundle = self.bundle.as_ref().expect("drop_availability a vérifié");
        let layout = fv_backend::sharing::ShareLayout::new(bundle);
        let has_outbox = [layout.rust_conf(), layout.conf()].iter().any(|p| {
            std::fs::read_to_string(p).is_ok_and(|c| c.contains(fv_backend::sharing::OUTBOX_SHARE))
        });
        if !has_outbox {
            return Err(
                "la VM a été démarrée avant l'existence de la boîte d'envoi : \
                        redémarrez-la pour copier des fichiers de Windows vers le Mac"
                    .into(),
            );
        }
        Ok(())
    }

    /// Supprime les dépôts accusés depuis plus de `drop_margin`.
    fn reap_drops(&self) {
        let margin = Duration::from_millis(self.drop_margin_ms.load(Ordering::Relaxed));
        let Some(bundle) = &self.bundle else {
            return;
        };
        let due: Vec<String> = {
            let mut drops = lock(&self.drops);
            let due: Vec<String> = drops
                .iter()
                .filter(|(_, done)| done.is_some_and(|t| t.elapsed() >= margin))
                .map(|(id, _)| id.clone())
                .collect();
            for id in &due {
                drops.remove(id);
            }
            due
        };
        let root = fv_backend::sharing::ShareLayout::new(bundle).transfer_dir();
        for id in due {
            if let Err(e) = fv_backend::transfer::remove_drop(&root, &id) {
                warn!("dépôt {id} non supprimé : {e}");
            } else {
                debug!("dépôt {id} supprimé");
            }
        }
    }

    /// Fichiers annoncés par l'invité : leurs noms deviennent des noms de fichiers sur le Mac. Un
    /// seul nom qui n'est pas un simple nom (chemin, `..`) fait refuser toute la liste.
    fn trusted_entries(items: Vec<fv_agent_proto::FileItem>) -> Vec<fv_agent_proto::FileItem> {
        let bad = items
            .iter()
            .find(|e| fv_backend::transfer::validate_export_name(&e.name).is_err());
        if let Some(e) = bad {
            warn!(
                "fichiers annoncés refusés : nom « {} »",
                e.name.escape_debug()
            );
            return Vec::new();
        }
        items
    }

    fn sleep_unless_closed(&self, total: Duration) {
        let mut left = total;
        while !left.is_zero() && !self.closed.load(Ordering::SeqCst) {
            let step = left.min(POLL);
            std::thread::sleep(step);
            left -= step;
        }
    }

    fn run(&self) {
        while !self.closed.load(Ordering::SeqCst) {
            match UnixStream::connect(&self.path) {
                Ok(stream) => {
                    self.session(stream);
                }
                Err(e) => debug!(path = %self.path.display(), "agent.sock indisponible : {e}"),
            }
            self.sleep_unless_closed(RECONNECT_DELAY);
        }
    }

    /// Une connexion : `Hello`, puis lecture jusqu'à la perte du socket.
    fn session(&self, mut stream: UnixStream) {
        let Ok(writer) = stream.try_clone() else {
            return;
        };
        let _ = writer.set_write_timeout(Some(WRITE_TIMEOUT));
        let _ = stream.set_read_timeout(Some(POLL));
        *lock(&self.writer) = Some(writer);
        lock(&self.update_tried).clear();
        info!(path = %self.path.display(), "canal agent connecté");
        let _ = self.send(&HostMessage::Hello {
            host_version: env!("CARGO_PKG_VERSION").to_string(),
        });

        let mut splitter = LineSplitter::new();
        let mut buf = vec![0u8; 64 * 1024];
        while !self.closed.load(Ordering::SeqCst) {
            self.reap_drops();
            if self.mount_held.load(Ordering::SeqCst) {
                self.request_mount();
            }
            if self.transfer_held.load(Ordering::SeqCst) {
                self.request_transfer();
            }
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    for line in splitter.push(&buf[..n]) {
                        match line.and_then(|l| decode::<GuestMessage>(&l)) {
                            Ok(msg) => self.handle(msg),
                            Err(e) => warn!("message de l'agent ignoré : {e}"),
                        }
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => break,
            }
        }

        *lock(&self.writer) = None;
        let was_connected = lock(&self.info).take().is_some();
        lock(&self.mounts).clear();
        *lock(&self.last_transfer) = None;
        *lock(&self.mount_sent) = None;
        *lock(&self.transfer_sent) = None;
        self.mount_held.store(false, Ordering::SeqCst);
        self.transfer_held.store(false, Ordering::SeqCst);
        info!("canal agent fermé");
        if was_connected && !self.closed.load(Ordering::SeqCst) {
            self.emit(AgentEvent::Disconnected);
        }
    }

    fn handle(&self, msg: GuestMessage) {
        match msg {
            GuestMessage::Hello {
                agent_version,
                os_version,
                hostname,
                user,
                agent_build,
                os,
                features,
            } => {
                let info = AgentInfo {
                    agent_version,
                    os_version,
                    hostname,
                    user,
                    agent_build,
                    os: if os.is_empty() { "windows".into() } else { os },
                    features,
                };
                // Étape 19e : mémorise si l'agent Linux (et son noyau) gère virtio-fs ; le réglage
                // « auto » des dossiers partagés s'en sert au prochain démarrage de la VM.
                if info.is_linux() {
                    if let Some(bundle) = &self.bundle {
                        fv_backend::sharing::record_virtiofs_support(
                            bundle,
                            info.has_feature(fv_agent_proto::FEATURE_VIRTIOFS),
                        );
                    }
                }
                // Un Hello répété (réponse à notre Hello) ne ré-annonce pas un agent identique.
                let changed = lock(&self.info).replace(info.clone()).as_ref() != Some(&info);
                if changed {
                    self.emit(AgentEvent::Connected(info));
                }
                // Agent différent (mis à jour, ou session ouverte) : il ne sait rien des demandes
                // déjà envoyées, on les refait sans attendre.
                if changed {
                    *lock(&self.mount_sent) = None;
                    *lock(&self.transfer_sent) = None;
                }
                // À chaque Hello (même répété : l'agent a pu redémarrer) : monter le dossier
                // partagé et connecter le partage de transfert. Idempotent côté agent.
                self.request_mount();
                self.request_transfer();
                if changed {
                    self.request_disk_grow();
                }
            }
            GuestMessage::Pong { id } => self.emit(AgentEvent::Pong(id)),
            GuestMessage::ClipboardChanged { text } => self.emit(AgentEvent::Clipboard(text)),
            GuestMessage::ResolutionResult {
                ok,
                width,
                height,
                message,
            } => self.emit(AgentEvent::ResolutionResult {
                ok,
                width,
                height,
                message,
            }),
            GuestMessage::ScaleResult { ok, percent } => {
                self.emit(AgentEvent::ScaleResult { ok, percent })
            }
            GuestMessage::Log { level, text } => self.emit(AgentEvent::Log { level, text }),
            GuestMessage::Diagnostics { text } => self.emit(AgentEvent::Diagnostics(text)),
            GuestMessage::Session(s) => {
                self.place_screens(&s.screens);
                self.emit(AgentEvent::Session(*s))
            }
            GuestMessage::Info(i) => {
                for tx in lock(&self.info_wait).drain(..) {
                    let _ = tx.send(i.clone());
                }
                self.emit(AgentEvent::GuestInfo(i));
            }
            GuestMessage::MountResult {
                ok,
                letter,
                message,
            } => {
                info!(ok, %letter, %message, "résultat du montage du dossier partagé");
                // Échec : le prochain Hello redemande sans attendre `MOUNT_MIN_INTERVAL`. Au
                // démarrage de Windows, le service répond « pas de session » puis l'assistant de la
                // session s'annonce une fraction de seconde après : il doit recevoir la demande.
                if !ok {
                    *lock(&self.mount_sent) = None;
                }
                {
                    let mut mounts = lock(&self.mounts);
                    mounts.retain(|m| m.letter != letter);
                    mounts.push(MountState {
                        ok,
                        letter: letter.clone(),
                        message: message.clone(),
                    });
                }
                self.emit(AgentEvent::MountResult {
                    ok,
                    letter,
                    message,
                });
            }
            GuestMessage::TransferResult { ok, message } => {
                info!(ok, %message, "résultat de la connexion au partage de transfert");
                // Même raison que pour `MountResult`.
                if !ok {
                    *lock(&self.transfer_sent) = None;
                }
                *lock(&self.last_transfer) = Some(TransferState {
                    ok,
                    message: message.clone(),
                });
                self.emit(AgentEvent::TransferResult { ok, message });
            }
            GuestMessage::DropResult {
                id,
                ok,
                effect,
                message,
            } => {
                info!(%id, ok, effect, %message, "résultat du glisser-déposer");
                // Accusé : le dépôt sera supprimé après la marge (l'Explorateur copie encore).
                if let Some(done) = lock(&self.drops).get_mut(&id) {
                    *done = Some(Instant::now());
                }
                self.emit(AgentEvent::DropResult {
                    id,
                    ok,
                    effect,
                    message,
                });
            }
            GuestMessage::ClipboardFiles {
                seq,
                items,
                total_size,
                replay,
            } => {
                let items = Self::trusted_entries(items);
                info!(
                    seq,
                    n = items.len(),
                    total_size,
                    "fichiers dans le presse-papiers de Windows"
                );
                self.emit(AgentEvent::ClipboardFiles {
                    seq,
                    items,
                    total_size,
                    replay,
                });
            }
            GuestMessage::ExportProgress {
                id,
                done_bytes,
                total_bytes,
            } => self.emit(AgentEvent::ExportProgress {
                id,
                done_bytes,
                total_bytes,
            }),
            GuestMessage::ExportResult {
                id,
                ok,
                message,
                items,
            } => {
                info!(%id, ok, %message, n = items.len(), "résultat de l'export de fichiers");
                if !ok {
                    // Personne ne livrera cet export : on ne garde pas ses restes.
                    if let Some(bundle) = &self.bundle {
                        let root = fv_backend::transfer::outbox_root(bundle);
                        let _ = fv_backend::transfer::remove_export(&root, &id);
                    }
                }
                self.emit(AgentEvent::ExportResult {
                    id,
                    ok,
                    message,
                    items,
                });
            }
            GuestMessage::DragFiles {
                seq,
                items,
                total_size,
            } => {
                let items = Self::trusted_entries(items);
                info!(
                    seq,
                    n = items.len(),
                    total_size,
                    "fichiers du glisser de Windows"
                );
                self.emit(AgentEvent::DragFiles {
                    seq,
                    items,
                    total_size,
                });
            }
            GuestMessage::ClipboardPutResult { id, ok, message } => {
                info!(%id, ok, %message, "résultat du presse-papiers de fichiers vers Windows");
                self.emit(AgentEvent::ClipboardPutResult { id, ok, message });
            }
            // Le relais d'agent retire la demande d'identité d'un clone sur ce message ; l'hôte
            // n'a rien d'autre à en faire que le journaliser.
            GuestMessage::IdentityResult {
                ok,
                hostname,
                message,
                ..
            } => info!(ok, %hostname, %message, "identité du clone"),
            GuestMessage::UpdateResult { ok, message } => {
                info!(ok, %message, "résultat de la mise à jour de l'agent");
                if let Some(tx) = lock(&self.update_wait).as_ref() {
                    let _ = tx.send((ok, message.clone()));
                }
                self.emit(AgentEvent::UpdateResult { ok, message });
            }
            GuestMessage::WindowsUpdate { seq, mut windows } => {
                windows.truncate(MAX_WINDOWS);
                self.emit(AgentEvent::WindowsUpdate { seq, windows })
            }
            GuestMessage::WindowIcon { id, png_b64 } => {
                match fv_agent_proto::base64_decode(&png_b64) {
                    Ok(png) if safe_icon(&png) => self.emit(AgentEvent::WindowIcon { id, png }),
                    Ok(_) => warn!("icône de fenêtre {id} refusée"),
                    Err(e) => warn!("icône de fenêtre {id} ignorée : {e}"),
                }
            }
            GuestMessage::AppIcon {
                app_id,
                exe_path,
                png_b64,
            } => match fv_agent_proto::base64_decode(&png_b64) {
                Ok(png) if !safe_icon(&png) => warn!("icône d'application {exe_path} refusée"),
                Ok(png) => self.emit(AgentEvent::AppIcon {
                    app_id,
                    exe_path,
                    png,
                }),
                Err(e) => warn!("icône d'application {exe_path} ignorée : {e}"),
            },
            GuestMessage::CoherenceResult {
                ok,
                enabled,
                message,
            } => {
                info!(ok, enabled, %message, "résultat du mode Cohérence");
                self.emit(AgentEvent::CoherenceResult {
                    ok,
                    enabled,
                    message,
                });
            }
            GuestMessage::LaunchResult { ok, message } => {
                self.emit(AgentEvent::LaunchResult { ok, message })
            }
            GuestMessage::GpuDriverResult {
                id,
                ok,
                step,
                message,
                reboot_required,
                status,
            } => {
                info!(ok, %step, %message, "résultat de l'opération sur le pilote 3D");
                let report = GpuDriverReport {
                    ok,
                    step,
                    message,
                    reboot_required,
                    status,
                };
                // Réponse tardive à une demande abandonnée : ne pas la prendre pour la nôtre (0 : échec
                // d'un fichier déposé, avant la demande elle-même).
                if let Some((want, tx)) = lock(&self.gpu_wait).as_ref() {
                    if id == *want || id == 0 {
                        let _ = tx.send(report.clone());
                    }
                }
                self.emit(AgentEvent::GpuDriverResult(report));
            }
            GuestMessage::ExecResult {
                id,
                ok,
                exit_code,
                timed_out,
                output,
            } => {
                if id == crate::hardware::GROW_EXEC_ID {
                    self.growing.store(false, Ordering::SeqCst);
                    if let Some(bundle) = &self.bundle {
                        let state = crate::hardware::grow_finished(bundle, &output);
                        info!(
                            ?state,
                            output = output.trim(),
                            "extension de la partition du système"
                        );
                    }
                }
                if let Some(tx) = lock(&self.exec_wait).get(&id) {
                    let mut text = output.clone();
                    if timed_out {
                        text.push_str("\n[délai dépassé]");
                    } else if exit_code != 0 {
                        text.push_str(&format!("\n[code de sortie {exit_code}]"));
                    }
                    let _ = tx.send(text);
                }
                self.emit(AgentEvent::ExecResult {
                    id,
                    ok,
                    exit_code,
                    timed_out,
                    output,
                });
            }
        }
    }
}

/// Fenêtres prises en compte dans une liste : chacune devient une vraie fenêtre du Mac.
const MAX_WINDOWS: usize = 256;

/// Icône venue de la VM : un PNG, de taille raisonnable *une fois décodé*. Vérifié avant de la
/// confier au décodeur d'images du système.
fn safe_icon(png: &[u8]) -> bool {
    const MAX_SIDE: u32 = 1024;
    let side = |at: usize| {
        png.get(at..at + 4)
            .and_then(|b| b.try_into().ok())
            .map_or(0, u32::from_be_bytes)
    };
    png.len() <= 2 * 1024 * 1024
        && png.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
        && (1..=MAX_SIDE).contains(&side(16))
        && (1..=MAX_SIDE).contains(&side(20))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fv_agent_proto::LineSplitter;
    use std::fs;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc::{channel, Receiver};

    /// Début d'un PNG de 32 × 32.
    const ICON: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x20\0\0\0\x20";

    #[test]
    fn icones_de_la_vm_controlees() {
        assert!(safe_icon(ICON));
        let mut big = ICON.to_vec();
        big[17] = 1; // 65568 pixels de large
        assert!(!safe_icon(&big));
        assert!(!safe_icon(b"GIF89a"));
        assert!(!safe_icon(&ICON[..20]));
    }

    #[test]
    fn montages_en_rafale_dedoublonnes() {
        let t0 = Instant::now();
        let min = Duration::from_secs(10);
        let mut last = None;
        assert!(mount_due(&mut last, t0, min));
        // Rafale de Hello : une seule demande.
        for ms in [1, 50, 900, 9_999] {
            assert!(!mount_due(&mut last, t0 + Duration::from_millis(ms), min));
        }
        // Plus tard (agent redémarré) : de nouveau permis.
        assert!(mount_due(&mut last, t0 + Duration::from_secs(10), min));
    }

    fn recv(rx: &Receiver<AgentEvent>) -> AgentEvent {
        rx.recv_timeout(Duration::from_secs(5))
            .expect("événement attendu")
    }

    fn guest_hello() -> GuestMessage {
        GuestMessage::Hello {
            agent_version: "0.1.0".into(),
            os_version: "10.0.26100".into(),
            hostname: "PC".into(),
            user: "u".into(),
            agent_build: String::new(),
            os: String::new(),
            features: Vec::new(),
        }
    }

    fn write_msg(s: &mut UnixStream, m: &GuestMessage) {
        s.write_all(encode(m).unwrap().as_bytes()).unwrap();
    }

    fn read_msg(r: &mut BufReader<UnixStream>) -> HostMessage {
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        decode(&line).unwrap()
    }

    #[test]
    fn agent_linux_annonce_son_systeme_et_repond_a_info() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let link = AgentLink::connect_path(&path, move |e| {
            let _ = tx.lock().unwrap().send(e);
        });
        let (mut sock, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(sock.try_clone().unwrap());
        assert!(matches!(read_msg(&mut reader), HostMessage::Hello { .. }));
        let mut hello = guest_hello();
        if let GuestMessage::Hello { os, .. } = &mut hello {
            *os = "linux".into();
        }
        write_msg(&mut sock, &hello);
        let info = match recv(&rx) {
            AgentEvent::Connected(i) => i,
            e => panic!("{e:?}"),
        };
        assert!(info.is_linux());
        // Un Hello sans `os` (agent Windows d'avant 16c) reste Windows.
        write_msg(&mut sock, &guest_hello());
        assert!(!info.os.is_empty());

        let answer = std::thread::spawn(move || {
            assert_eq!(read_msg(&mut reader), HostMessage::Info);
            write_msg(
                &mut sock,
                &GuestMessage::Info(fv_agent_proto::GuestInfo {
                    os: "linux".into(),
                    distro: "Debian GNU/Linux 13".into(),
                    distro_id: "debian".into(),
                    hostname: "PC".into(),
                    ..Default::default()
                }),
            );
            sock
        });
        let g = link
            .guest_info(Duration::from_secs(5))
            .unwrap()
            .expect("réponse attendue");
        assert_eq!(g.distro_id, "debian");
        let _sock = answer.join().unwrap();
    }

    #[test]
    fn dialogue_avec_un_faux_agent_et_reconnexion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let link = AgentLink::connect_path(&path, move |e| {
            let _ = tx.lock().unwrap().send(e);
        });

        let (mut sock, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(sock.try_clone().unwrap());
        assert!(matches!(
            read_msg(&mut reader),
            HostMessage::Hello { host_version } if !host_version.is_empty()
        ));
        write_msg(&mut sock, &guest_hello());
        let info = match recv(&rx) {
            AgentEvent::Connected(i) => i,
            e => panic!("{e:?}"),
        };
        assert_eq!(info.hostname, "PC");
        assert_eq!(link.agent_info(), Some(info));
        assert!(link.is_socket_connected());

        // Hello répété identique : pas de nouvel événement ; puis presse-papiers, pong, résolution.
        write_msg(&mut sock, &guest_hello());
        write_msg(
            &mut sock,
            &GuestMessage::ClipboardChanged {
                text: "salut\nmonde".into(),
            },
        );
        assert_eq!(recv(&rx), AgentEvent::Clipboard("salut\nmonde".into()));
        // Ligne invalide ignorée, la suite passe.
        sock.write_all(b"n'importe quoi\n").unwrap();
        write_msg(&mut sock, &GuestMessage::Pong { id: 9 });
        assert_eq!(recv(&rx), AgentEvent::Pong(9));
        write_msg(
            &mut sock,
            &GuestMessage::ResolutionResult {
                ok: true,
                width: 1920,
                height: 1080,
                message: String::new(),
            },
        );
        assert!(matches!(
            recv(&rx),
            AgentEvent::ResolutionResult {
                ok: true,
                width: 1920,
                height: 1080,
                ..
            }
        ));

        // Hôte → invité.
        link.set_clipboard("é\nx").unwrap();
        assert_eq!(
            read_msg(&mut reader),
            HostMessage::ClipboardSet {
                text: "é\nx".into()
            }
        );
        link.shutdown(true).unwrap();
        assert_eq!(
            read_msg(&mut reader),
            HostMessage::Shutdown { reboot: true }
        );
        link.request_resolution(800, 600).unwrap();
        assert_eq!(
            read_msg(&mut reader),
            HostMessage::SetResolution {
                width: 800,
                height: 600
            }
        );
        link.set_display_scale(200).unwrap();
        assert_eq!(
            read_msg(&mut reader),
            HostMessage::SetDisplayScale { percent: 200 }
        );
        write_msg(
            &mut sock,
            &GuestMessage::ScaleResult {
                ok: true,
                percent: 200,
            },
        );
        assert_eq!(
            recv(&rx),
            AgentEvent::ScaleResult {
                ok: true,
                percent: 200
            }
        );
        link.diagnose().unwrap();
        assert_eq!(read_msg(&mut reader), HostMessage::Diagnose);
        write_msg(
            &mut sock,
            &GuestMessage::Diagnostics {
                text: "rapport\nligne 2".into(),
            },
        );
        assert_eq!(
            recv(&rx),
            AgentEvent::Diagnostics("rapport\nligne 2".into())
        );
        let id = link.ping().unwrap();
        assert_eq!(read_msg(&mut reader), HostMessage::Ping { id });

        // Perte du socket : Disconnected, puis reconnexion automatique avec un nouveau Hello.
        drop(reader);
        drop(sock);
        assert_eq!(recv(&rx), AgentEvent::Disconnected);
        assert!(matches!(
            link.send(&HostMessage::Ping { id: 1 }),
            Err(AgentError::NotConnected)
        ));
        let (mut sock2, _) = listener.accept().unwrap();
        let mut reader2 = BufReader::new(sock2.try_clone().unwrap());
        assert!(matches!(read_msg(&mut reader2), HostMessage::Hello { .. }));
        write_msg(&mut sock2, &guest_hello());
        assert!(matches!(recv(&rx), AgentEvent::Connected(_)));

        let t = std::time::Instant::now();
        link.close();
        assert!(t.elapsed() < Duration::from_secs(2), "fermeture rapide");
        assert!(link.send(&HostMessage::Ping { id: 2 }).is_err());
    }

    /// Faux service : réassemble les morceaux, vérifie taille et empreinte, répond.
    fn fake_update_service(
        mut sock: UnixStream,
        mut reader: BufReader<UnixStream>,
        reply_ok: bool,
    ) -> Vec<u8> {
        let mut data = Vec::new();
        loop {
            match read_msg(&mut reader) {
                HostMessage::UpdateAgentChunk { offset, data_b64 } => {
                    assert_eq!(offset, data.len() as u64, "morceaux consécutifs");
                    data.extend(fv_agent_proto::base64_decode(&data_b64).unwrap());
                }
                HostMessage::UpdateAgentCommit { sha256, size } => {
                    assert_eq!(size, data.len() as u64);
                    assert_eq!(sha256, fv_backend::tools_media::sha256_bytes(&data));
                    write_msg(
                        &mut sock,
                        &GuestMessage::UpdateResult {
                            ok: reply_ok,
                            message: if reply_ok { "en place" } else { "refusé" }.into(),
                        },
                    );
                    return data;
                }
                HostMessage::Hello { .. } | HostMessage::MountTransfer { .. } => {}
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn mise_a_jour_de_l_agent_par_morceaux() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let link = AgentLink::connect_path(&path, move |e| {
            let _ = tx.lock().unwrap().send(e);
        });
        let (mut sock, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(sock.try_clone().unwrap());
        assert!(matches!(read_msg(&mut reader), HostMessage::Hello { .. }));

        // Exécutable factice de ~100 Kio (3,x morceaux) : MZ + octets variés.
        let mut exe: Vec<u8> = (0..=255u8).cycle().take(100_000).collect();
        exe[..2].copy_from_slice(b"MZ");
        let exe_path = dir.path().join("fv-agent.exe");
        fs::write(&exe_path, &exe).unwrap();

        // Agent trop ancien (Hello sans empreinte) : refus net, rien d'envoyé.
        write_msg(&mut sock, &guest_hello());
        assert!(matches!(recv(&rx), AgentEvent::Connected(_)));
        let err = link.update_agent(Some(&exe_path)).unwrap_err().to_string();
        assert!(err.contains("Installer.cmd"), "{err}");

        // Agent récent : envoi, réassemblage, réponse.
        let mut hello = guest_hello();
        if let GuestMessage::Hello { agent_build, .. } = &mut hello {
            *agent_build = "ab".repeat(32);
        }
        write_msg(&mut sock, &hello);
        assert!(matches!(recv(&rx), AgentEvent::Connected(i) if !i.agent_build.is_empty()));
        let guest = std::thread::spawn(move || fake_update_service(sock, reader, true));
        let msg = link.update_agent(Some(&exe_path)).unwrap();
        assert_eq!(msg, "en place");
        assert_eq!(guest.join().unwrap(), exe);
        assert!(matches!(
            recv(&rx),
            AgentEvent::UpdateResult { ok: true, .. }
        ));

        // Fichier qui n'est pas un exécutable Windows : refusé avant tout envoi.
        let bad = dir.path().join("x.bin");
        fs::write(&bad, vec![0u8; 100]).unwrap();
        assert!(link.update_agent(Some(&bad)).is_err());
    }

    #[test]
    fn mise_a_jour_refusee_par_l_agent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let link = AgentLink::connect_path(&path, move |e| {
            let _ = tx.lock().unwrap().send(e);
        });
        let (mut sock, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(sock.try_clone().unwrap());
        assert!(matches!(read_msg(&mut reader), HostMessage::Hello { .. }));
        let mut hello = guest_hello();
        if let GuestMessage::Hello { agent_build, .. } = &mut hello {
            *agent_build = "cd".repeat(32);
        }
        write_msg(&mut sock, &hello);
        assert!(matches!(recv(&rx), AgentEvent::Connected(_)));
        let mut exe = vec![1u8; 70_000];
        exe[..2].copy_from_slice(b"MZ");
        let exe_path = dir.path().join("fv-agent.exe");
        fs::write(&exe_path, &exe).unwrap();
        let guest = std::thread::spawn(move || fake_update_service(sock, reader, false));
        let err = link.update_agent(Some(&exe_path)).unwrap_err().to_string();
        assert_eq!(err, "refusé");
        guest.join().unwrap();
    }

    #[test]
    fn mise_a_jour_automatique_selon_l_empreinte() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let link = AgentLink::connect_path(&path, move |e| {
            let _ = tx.lock().unwrap().send(e);
        });
        let (mut sock, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(sock.try_clone().unwrap());
        assert!(matches!(read_msg(&mut reader), HostMessage::Hello { .. }));

        let mut exe = vec![7u8; 50_000];
        exe[..2].copy_from_slice(b"MZ");
        let exe_path = dir.path().join("fv-agent.exe");
        fs::write(&exe_path, &exe).unwrap();
        let embedded = fv_backend::tools_media::sha256_bytes(&exe);
        // Seul test du processus à lire FV_AGENT_EXE.
        std::env::set_var("FV_AGENT_EXE", &exe_path);

        let hello = |build: &str| {
            let mut h = guest_hello();
            if let GuestMessage::Hello { agent_build, .. } = &mut h {
                *agent_build = build.to_string();
            }
            h
        };
        // Pas d'empreinte (ancien agent) : non pris en charge, rien d'envoyé.
        write_msg(&mut sock, &hello(""));
        assert!(matches!(recv(&rx), AgentEvent::Connected(_)));
        assert_eq!(
            link.update_agent_if_needed().unwrap(),
            UpdateCheck::Unsupported
        );
        // Même empreinte : à jour.
        write_msg(&mut sock, &hello(&embedded.to_uppercase()));
        assert!(matches!(recv(&rx), AgentEvent::Connected(_)));
        assert_eq!(
            link.update_agent_if_needed().unwrap(),
            UpdateCheck::UpToDate
        );
        // Empreinte différente : mise à jour, une seule fois par connexion.
        write_msg(&mut sock, &hello(&"00".repeat(32)));
        assert!(matches!(recv(&rx), AgentEvent::Connected(_)));
        let _keep_open = sock.try_clone().unwrap();
        let guest = std::thread::spawn(move || fake_update_service(sock, reader, true));
        assert_eq!(
            link.update_agent_if_needed().unwrap(),
            UpdateCheck::Updated("en place".into())
        );
        assert_eq!(guest.join().unwrap(), exe);
        // L'agent revient avec une autre empreinte (échec silencieux d'une mise à jour) : pas de
        // nouvelle tentative pendant cette connexion.
        assert_eq!(
            link.update_agent_if_needed().unwrap(),
            UpdateCheck::AlreadyTried
        );
        std::env::remove_var("FV_AGENT_EXE");
    }

    #[test]
    fn socket_absent_puis_apparition() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.sock");
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let link = AgentLink::connect_path(&path, move |e| {
            let _ = tx.lock().unwrap().send(e);
        });
        std::thread::sleep(Duration::from_millis(300));
        assert!(!link.is_socket_connected() && link.agent_info().is_none());
        assert!(matches!(link.ping(), Err(AgentError::NotConnected)));
        let listener = UnixListener::bind(&path).unwrap();
        let (mut sock, _) = listener.accept().unwrap();
        write_msg(&mut sock, &guest_hello());
        assert!(matches!(recv(&rx), AgentEvent::Connected(_)));
        // Fermeture côté lien pendant la connexion : pas de Disconnected parasite.
        link.close();
        assert!(rx.try_recv().is_err());
        let mut rest = LineSplitter::new();
        let mut buf = [0u8; 1024];
        let n = sock.read(&mut buf).unwrap();
        assert!(rest.push(&buf[..n])[0].is_ok());
    }

    #[test]
    fn montage_du_partage_apres_hello_sans_fuite_du_mot_de_passe() {
        use fv_backend::sharing::ShareLayout;
        use fv_config::SharedFolder;
        // Chemin court : limite des sockets Unix.
        let dir = tempfile::Builder::new()
            .prefix("fm")
            .tempdir_in("/tmp")
            .unwrap();
        let bundle = VmBundle::at(dir.path().join("v.fvm"));
        let mut config = fv_config::VmConfig::new("v");
        config.sharing.folders.push(SharedFolder {
            name: "Mac".into(),
            path: "/tmp".into(),
            read_only: false,
            letter: None,
        });
        bundle.create(&config).unwrap();
        let layout = ShareLayout::new(&bundle);
        fs::create_dir_all(layout.root()).unwrap();
        fs::write(layout.password_file(), "abcdefghijklmnopqrstuvwx").unwrap();
        let listener = UnixListener::bind(bundle.agent_socket()).unwrap();
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let link = AgentLink::connect(&bundle, move |e| {
            let _ = tx.lock().unwrap().send(e);
        });
        let (mut sock, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(sock.try_clone().unwrap());
        assert!(matches!(read_msg(&mut reader), HostMessage::Hello { .. }));
        // Sans marqueur (moteur sans redirection SMB) : aucun montage demandé.
        write_msg(&mut sock, &guest_hello());
        assert!(matches!(recv(&rx), AgentEvent::Connected(_)));
        assert!(!link.mount_share().unwrap());
        // Avec marqueur : MountShare après le Hello suivant.
        fs::write(bundle.share_active_marker(), "").unwrap();
        write_msg(&mut sock, &guest_hello());
        // Le marqueur a pu apparaître entre les deux demandes du premier Hello : un MountTransfer seul
        // arrive alors avant.
        let demande = loop {
            match read_msg(&mut reader) {
                HostMessage::MountTransfer { .. } => {}
                autre => break autre,
            }
        };
        let HostMessage::MountShare {
            unc,
            letter,
            label,
            password,
            ..
        } = demande
        else {
            panic!("MountShare attendu");
        };
        assert_eq!(
            (unc.as_str(), letter.as_str(), label.as_str()),
            (r"\\10.0.2.4\Mac", "Z", "Mac")
        );
        assert_eq!(password.expose(), "abcdefghijklmnopqrstuvwx");
        write_msg(
            &mut sock,
            &GuestMessage::MountResult {
                ok: true,
                letter: "Z".into(),
                message: "Monté".into(),
            },
        );
        assert_eq!(
            recv(&rx),
            AgentEvent::MountResult {
                ok: true,
                letter: "Z".into(),
                message: "Monté".into()
            }
        );
        assert_eq!(link.mount_state().unwrap().letter, "Z");
        link.unmount_share("Mac", 'Z').unwrap();
        // Chaque Hello a produit MountShare puis MountTransfer (un Hello de plus peut s'être
        // glissé selon la course avec la création du marqueur) ; UnmountShare vient ensuite.
        let mut transfer = None;
        let last = loop {
            match read_msg(&mut reader) {
                HostMessage::MountShare { .. } => {}
                HostMessage::MountTransfer {
                    unc,
                    user,
                    password,
                } => transfer = Some((unc, user, password)),
                autre => break autre,
            }
        };
        assert_eq!(last, HostMessage::UnmountShare { letter: "Z".into() });
        let (unc, user, password) = transfer.expect("MountTransfer attendu après MountShare");
        assert_eq!(unc, r"\\10.0.2.4\FerrovisorTransfer");
        assert!(!user.is_empty());
        assert_eq!(password.expose(), "abcdefghijklmnopqrstuvwx");
        assert!(!format!("{password:?}").contains("abcdefgh"));
        link.close();
    }

    #[test]
    fn glisser_deposer_prepare_envoie_accuse_et_nettoie() {
        use fv_backend::sharing::ShareLayout;
        let dir = tempfile::Builder::new()
            .prefix("fd")
            .tempdir_in("/tmp")
            .unwrap();
        let bundle = VmBundle::at(dir.path().join("v.fvm"));
        let config = fv_config::VmConfig::new("v");
        bundle.create(&config).unwrap();
        let layout = ShareLayout::new(&bundle);
        fs::create_dir_all(layout.root()).unwrap();
        fs::write(layout.password_file(), "abcdefghijklmnopqrstuvwx").unwrap();
        let listener = UnixListener::bind(bundle.agent_socket()).unwrap();
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let link = AgentLink::connect(&bundle, move |e| {
            let _ = tx.lock().unwrap().send(e);
        });
        let src = dir.path().join("Mon fichier.txt");
        fs::write(&src, "contenu").unwrap();
        let input = vec![src.display().to_string()];

        // Agent absent : refus clair, rien n'est cloné.
        let e = link.prepare_drop(&input).unwrap_err().to_string();
        assert!(e.contains("agent"), "{e}");
        let (mut sock, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(sock.try_clone().unwrap());
        assert!(matches!(read_msg(&mut reader), HostMessage::Hello { .. }));
        write_msg(&mut sock, &guest_hello());
        assert!(matches!(recv(&rx), AgentEvent::Connected(_)));
        // Agent là, mais moteur lancé sans redirection SMB : il faut redémarrer la VM.
        let e = link.prepare_drop(&input).unwrap_err().to_string();
        assert!(
            e.contains("redémarrez") || e.contains("Samba") || e.contains("fv-smbd"),
            "{e}"
        );
        assert!(!layout.transfer_dir().exists());

        // Redirection active : MountTransfer au Hello suivant, puis dépôt.
        fs::write(bundle.share_active_marker(), "").unwrap();
        write_msg(&mut sock, &guest_hello());
        assert!(matches!(
            read_msg(&mut reader),
            HostMessage::MountTransfer { .. }
        ));
        // Démarrage de Windows : le service refuse (aucune session), puis l'assistant s'annonce
        // aussitôt. Sans nouvelle demande, le glisser-déposer resterait impossible.
        write_msg(
            &mut sock,
            &GuestMessage::TransferResult {
                ok: false,
                message: "aucune session".into(),
            },
        );
        assert!(matches!(
            recv(&rx),
            AgentEvent::TransferResult { ok: false, .. }
        ));
        write_msg(&mut sock, &guest_hello());
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert!(matches!(
            read_msg(&mut reader),
            HostMessage::MountTransfer { .. }
        ));
        write_msg(
            &mut sock,
            &GuestMessage::TransferResult {
                ok: true,
                message: "connecté".into(),
            },
        );
        assert_eq!(
            recv(&rx),
            AgentEvent::TransferResult {
                ok: true,
                message: "connecté".into()
            }
        );
        assert!(link.transfer_state().unwrap().ok);
        link.drop_availability().unwrap();
        link.set_drop_margin(Duration::from_millis(300));
        let ticket = link.prepare_drop(&input).unwrap();
        let on_disk = layout.transfer_dir().join(&ticket.id);
        assert_eq!(
            fs::read_to_string(on_disk.join("Mon fichier.txt")).unwrap(),
            "contenu"
        );
        assert_eq!(ticket.unc_paths.len(), 1);
        link.drop_files(&ticket.id, 640, -3, ticket.unc_paths.clone())
            .unwrap();
        // Le Hello initial a pu, selon la course avec le marqueur, produire un MountTransfer de plus.
        let mut next = read_msg(&mut reader);
        while matches!(next, HostMessage::MountTransfer { .. }) {
            next = read_msg(&mut reader);
        }
        assert_eq!(
            next,
            HostMessage::DropFiles {
                id: ticket.id.clone(),
                x: 640,
                y: -3,
                paths: ticket.unc_paths.clone()
            }
        );
        // Tant que l'agent n'a pas accusé, le dépôt reste (même au-delà de la marge).
        std::thread::sleep(Duration::from_millis(600));
        assert!(on_disk.exists());
        write_msg(
            &mut sock,
            &GuestMessage::DropResult {
                id: ticket.id.clone(),
                ok: true,
                effect: 1,
                message: "déposé".into(),
            },
        );
        assert_eq!(
            recv(&rx),
            AgentEvent::DropResult {
                id: ticket.id.clone(),
                ok: true,
                effect: 1,
                message: "déposé".into()
            }
        );
        // Accusé : supprimé après la marge, pas avant.
        assert!(on_disk.exists());
        let t = std::time::Instant::now();
        while on_disk.exists() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!on_disk.exists(), "dépôt supprimé après la marge");
        assert!(src.exists(), "la source n'est jamais touchée");
        link.close();
    }

    /// Agent relancé juste après la première demande (mise à jour au démarrage de la VM, ou simple
    /// relance) : il a oublié le partage, la demande doit lui être refaite.
    #[test]
    fn agent_relance_recoit_a_nouveau_la_demande_de_transfert() {
        use fv_backend::sharing::ShareLayout;
        let dir = tempfile::Builder::new().prefix("fr").tempdir().unwrap();
        let bundle = VmBundle::at(dir.path().join("v.fvm"));
        bundle.create(&fv_config::VmConfig::new("v")).unwrap();
        let layout = ShareLayout::new(&bundle);
        fs::create_dir_all(layout.root()).unwrap();
        fs::write(layout.password_file(), "abcdefghijklmnopqrstuvwx").unwrap();
        fs::write(bundle.share_active_marker(), "").unwrap();
        let listener = UnixListener::bind(bundle.agent_socket()).unwrap();
        let link = AgentLink::connect(&bundle, |_| {});
        let (mut sock, _) = listener.accept().unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut reader = BufReader::new(sock.try_clone().unwrap());
        let mut transfer = |what: &str| {
            let m = read_msg(&mut reader);
            assert!(matches!(m, HostMessage::MountTransfer { .. }), "{what}");
        };
        let hello = |build: &str| match guest_hello() {
            GuestMessage::Hello {
                agent_version,
                os_version,
                hostname,
                user,
                os,
                features,
                ..
            } => GuestMessage::Hello {
                agent_version,
                os_version,
                hostname,
                user,
                agent_build: build.into(),
                os,
                features,
            },
            m => m,
        };
        assert!(matches!(
            read_msg(&mut BufReader::with_capacity(1, sock.try_clone().unwrap())),
            HostMessage::Hello { .. }
        ));
        write_msg(&mut sock, &hello("aa"));
        transfer("première demande");
        // Mis à jour : autre empreinte, demande immédiate malgré les 10 s.
        write_msg(&mut sock, &hello("bb"));
        transfer("agent mis à jour");
        // Même agent relancé : la demande retenue part à la fin du délai, une seule fois.
        link.inner.mount_interval_ms.store(400, Ordering::SeqCst);
        let t = Instant::now();
        write_msg(&mut sock, &hello("bb"));
        write_msg(&mut sock, &hello("bb"));
        transfer("agent relancé");
        assert!(t.elapsed() < Duration::from_secs(3));
        sock.set_read_timeout(Some(Duration::from_millis(900)))
            .unwrap();
        let mut b = [0u8; 1];
        assert!(sock.read(&mut b).is_err(), "pas de demande de plus");
        link.close();
    }

    #[test]
    fn fichiers_de_windows_export_livraison_glisser_et_presse_papiers() {
        use fv_backend::sharing::ShareLayout;
        let dir = tempfile::Builder::new()
            .prefix("fx")
            .tempdir_in("/tmp")
            .unwrap();
        let bundle = VmBundle::at(dir.path().join("v.fvm"));
        bundle.create(&fv_config::VmConfig::new("v")).unwrap();
        let layout = ShareLayout::new(&bundle);
        fs::create_dir_all(layout.root()).unwrap();
        fs::write(layout.password_file(), "abcdefghijklmnopqrstuvwx").unwrap();
        fs::write(bundle.share_active_marker(), "").unwrap();
        let listener = UnixListener::bind(bundle.agent_socket()).unwrap();
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let link = AgentLink::connect(&bundle, move |e| {
            let _ = tx.lock().unwrap().send(e);
        });
        let (mut sock, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(sock.try_clone().unwrap());
        assert!(matches!(read_msg(&mut reader), HostMessage::Hello { .. }));
        write_msg(&mut sock, &guest_hello());
        assert!(matches!(recv(&rx), AgentEvent::Connected(_)));
        let next = |r: &mut BufReader<UnixStream>| loop {
            match read_msg(r) {
                HostMessage::MountTransfer { .. } => continue,
                m => return m,
            }
        };

        // Sans boîte d'envoi dans smb.conf (VM démarrée avant la phase) : refus explicite.
        fs::write(layout.conf(), "[global]\n[FerrovisorTransfer]\n").unwrap();
        let e = link.export_files(ExportSource::Clipboard(1)).unwrap_err();
        assert!(e.to_string().contains("boîte d'envoi"), "{e}");
        fs::write(layout.conf(), "[FerrovisorTransfer]\n[FerrovisorOutbox]\n").unwrap();
        link.export_availability().unwrap();
        // VM qui n'a jamais connu Samba : seule la configuration de `fv-smbd` existe.
        fs::remove_file(layout.conf()).unwrap();
        link.export_availability().unwrap_err();
        fv_backend::sharing::write_rust_conf(&bundle, &[], "essai").unwrap();
        link.export_availability().unwrap();

        // L'agent annonce des fichiers copiés.
        let items = vec![FileItem {
            name: "a.txt".into(),
            is_dir: false,
            size: 5,
        }];
        write_msg(
            &mut sock,
            &GuestMessage::ClipboardFiles {
                seq: 9,
                items: items.clone(),
                total_size: 5,
                replay: false,
            },
        );
        assert_eq!(
            recv(&rx),
            AgentEvent::ClipboardFiles {
                seq: 9,
                items: items.clone(),
                total_size: 5,
                replay: false
            }
        );

        // Export : message, progression, résultat, livraison, nettoyage.
        let id = link.export_files(ExportSource::Clipboard(9)).unwrap();
        assert!(fv_backend::transfer::is_drop_id(&id));
        assert_eq!(
            next(&mut reader),
            HostMessage::ExportFiles {
                id: id.clone(),
                source: ExportSource::Clipboard(9)
            }
        );
        write_msg(
            &mut sock,
            &GuestMessage::ExportProgress {
                id: id.clone(),
                done_bytes: 2,
                total_bytes: 5,
            },
        );
        assert_eq!(
            recv(&rx),
            AgentEvent::ExportProgress {
                id: id.clone(),
                done_bytes: 2,
                total_bytes: 5
            }
        );
        let export = layout.outbox_dir().join(&id);
        fs::create_dir_all(&export).unwrap();
        fs::write(export.join("a.txt"), "alpha").unwrap();
        write_msg(
            &mut sock,
            &GuestMessage::ExportResult {
                id: id.clone(),
                ok: true,
                message: String::new(),
                items: vec!["a.txt".into()],
            },
        );
        assert!(matches!(
            recv(&rx),
            AgentEvent::ExportResult { ok: true, .. }
        ));
        let dest = dir.path().join("Bureau");
        let out = link
            .deliver_export(&id, &["a.txt".to_string()], &dest)
            .unwrap();
        assert_eq!(fs::read_to_string(&out[0]).unwrap(), "alpha");
        link.discard_export(&id).unwrap();
        assert!(!export.exists());

        // Un export en échec est supprimé tout de suite (restes partiels).
        let id2 = link.export_files(ExportSource::Drag(4)).unwrap();
        let _ = next(&mut reader);
        let partial = layout.outbox_dir().join(&id2);
        fs::create_dir_all(&partial).unwrap();
        fs::write(partial.join("moitie.bin"), "x").unwrap();
        write_msg(
            &mut sock,
            &GuestMessage::ExportResult {
                id: id2.clone(),
                ok: false,
                message: "annulé".into(),
                items: vec![],
            },
        );
        assert!(matches!(
            recv(&rx),
            AgentEvent::ExportResult { ok: false, .. }
        ));
        assert!(!partial.exists());
        link.export_cancel(&id2).unwrap();
        assert_eq!(
            next(&mut reader),
            HostMessage::ExportCancel { id: id2.clone() }
        );

        // Glisser : sonde, résultat, fin.
        link.drag_probe(5, 1919, 40).unwrap();
        assert_eq!(
            next(&mut reader),
            HostMessage::DragProbe {
                seq: 5,
                x: 1919,
                y: 40
            }
        );
        write_msg(
            &mut sock,
            &GuestMessage::DragFiles {
                seq: 5,
                items: items.clone(),
                total_size: 5,
            },
        );
        assert!(matches!(recv(&rx), AgentEvent::DragFiles { seq: 5, .. }));
        // Un nom qui est un chemin : rien n'est proposé au Finder.
        let mut pieges = items.clone();
        pieges[0].name = "../../Library/LaunchAgents/x.plist".into();
        write_msg(
            &mut sock,
            &GuestMessage::DragFiles {
                seq: 6,
                items: pieges,
                total_size: 5,
            },
        );
        match recv(&rx) {
            AgentEvent::DragFiles { seq: 6, items, .. } => assert!(items.is_empty()),
            e => panic!("{e:?}"),
        }
        link.drag_finish(5, true).unwrap();
        assert_eq!(
            next(&mut reader),
            HostMessage::DragFinish {
                seq: 5,
                dropped: true
            }
        );

        // Mac → Windows : clonage dans le transfert puis ClipboardPutFiles ; pas d'accusé de
        // dépôt (le dossier reste jusqu'au nettoyage de 24 h).
        let src = dir.path().join("copie.txt");
        fs::write(&src, "mac").unwrap();
        let pid = link
            .put_clipboard_files(&[src.display().to_string()])
            .unwrap();
        match next(&mut reader) {
            HostMessage::ClipboardPutFiles { id, paths } => {
                assert_eq!(id, pid);
                assert_eq!(paths.len(), 1);
                assert!(
                    paths[0].ends_with(&format!(r"\{pid}\copie.txt")),
                    "{paths:?}"
                );
            }
            m => panic!("{m:?}"),
        }
        assert!(layout.transfer_dir().join(&pid).join("copie.txt").is_file());
        write_msg(
            &mut sock,
            &GuestMessage::ClipboardPutResult {
                id: pid.clone(),
                ok: true,
                message: String::new(),
            },
        );
        assert!(matches!(
            recv(&rx),
            AgentEvent::ClipboardPutResult { ok: true, .. }
        ));

        // Cohérence : commandes de l'hôte, liste des fenêtres, icône et bail.
        let area = Rect {
            x: 0,
            y: 50,
            width: 2000,
            height: 1000,
        };
        link.set_coherence(true, Some(area), 8000, None).unwrap();
        assert_eq!(
            next(&mut reader),
            HostMessage::Coherence {
                enabled: true,
                work_area: Some(area),
                lease_ms: 8000,
                restore_size: None
            }
        );
        link.window_activate(9).unwrap();
        assert_eq!(next(&mut reader), HostMessage::WindowActivate { id: 9 });
        link.list_windows().unwrap();
        assert_eq!(next(&mut reader), HostMessage::ListWindows);
        write_msg(
            &mut sock,
            &GuestMessage::WindowsUpdate {
                seq: 3,
                windows: vec![],
            },
        );
        assert!(matches!(
            recv(&rx),
            AgentEvent::WindowsUpdate { seq: 3, .. }
        ));
        write_msg(
            &mut sock,
            &GuestMessage::WindowIcon {
                id: 9,
                png_b64: fv_agent_proto::base64_encode(ICON),
            },
        );
        match recv(&rx) {
            AgentEvent::WindowIcon { id: 9, png } => assert_eq!(png, ICON),
            e => panic!("{e:?}"),
        }
        write_msg(
            &mut sock,
            &GuestMessage::AppIcon {
                app_id: "A!B".into(),
                exe_path: r"C:\a.exe".into(),
                png_b64: fv_agent_proto::base64_encode(ICON),
            },
        );
        match recv(&rx) {
            AgentEvent::AppIcon {
                app_id,
                exe_path,
                png,
            } => {
                assert_eq!((app_id.as_str(), exe_path.as_str()), ("A!B", r"C:\a.exe"));
                assert_eq!(png, ICON);
            }
            e => panic!("{e:?}"),
        }
        write_msg(
            &mut sock,
            &GuestMessage::CoherenceResult {
                ok: true,
                enabled: true,
                message: String::new(),
            },
        );
        assert!(matches!(
            recv(&rx),
            AgentEvent::CoherenceResult {
                ok: true,
                enabled: true,
                ..
            }
        ));
        link.close();
    }
}
