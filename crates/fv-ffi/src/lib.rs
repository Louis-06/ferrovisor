//! Bindings UniFFI : expose le cœur Rust (`fv-core`) à l'application SwiftUI.

use std::path::PathBuf;
use std::sync::Arc;

use fv_backend::{BackendError, VmState as CoreState};
use fv_config::{
    ConfigError, GuestOs, HostInfo, KeyboardMode as CoreKeyboard, ResizeMode as CoreResize,
};
use fv_core::{CoreError, CreateRequest, Manager, VmInfo as CoreInfo};

mod agent;
mod capture;
mod coherence;
mod display;
mod images;
mod logic;
mod network;
mod snapshot;
mod topology;
mod tunnel;
pub use agent::{AgentInfo, AgentListener, AgentSession, DropTicket, FileEntry};
pub use display::{clamp_display_size, DisplaySession, DisplaySize, FrameSize};
pub use images::{CancelToken, CatalogImage, ImageCacheState, ImageListener, ImagePhase};
pub use logic::{
    EgressHealth, FirewallTemplateInfo, ForwardHealth, LinuxDistroChoice, LinuxSource, ShapeForm,
    ShapeFormError, TunnelForm, TunnelFormKind, TunnelFormMode,
};
pub use snapshot::{ProgressListener, RestoreResult, SnapshotInfo};
pub use topology::{
    TopoChip, TopoChipRole, TopoDrop, TopoDropResult, TopoEdge, TopoEdgeEnds, TopoEdgeKind,
    TopoKind, TopoNode, TopoPoint, TopoSize, TopoStat, TopoState, TopoTone, TopoVerdict, TopoVm,
    TopologyGraph, TopologyInput,
};

uniffi::setup_scaffolding!();

/// Version de Ferrovisor (celle du workspace).
#[uniffi::export]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// Traduit un texte que l'app a reçu sans passer par le cœur (sortie de l'installateur réseau ou
/// d'`osascript`), ligne par ligne.
#[uniffi::export]
pub fn translate_text(text: String) -> String {
    fv_i18n::tr(text)
}

/// Langue des textes venus de Rust : à appeler au lancement, avant tout autre appel.
#[uniffi::export]
pub fn set_display_english(on: bool) {
    fv_i18n::set_english(on);
}

/// Version plus récente publiée sur GitHub.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NewRelease {
    pub version: String,
    /// Page à ouvrir dans le navigateur.
    pub url: String,
    /// Notes de version (Markdown).
    pub notes: String,
    /// Taille de l'image disque ; `nil` : à prendre sur la page.
    pub dmg_size: Option<u64>,
}

/// Cherche une version plus récente (requête réseau : jamais sur le fil de l'interface).
#[uniffi::export]
pub fn check_new_release() -> Result<Option<NewRelease>, FvError> {
    match fv_catalog::release::check(env!("CARGO_PKG_VERSION")) {
        Ok(r) => Ok(r.map(|r| NewRelease {
            version: r.version,
            url: r.url,
            notes: r.notes,
            dmg_size: r.dmg_size,
        })),
        Err(e) => Err(FvError::Backend {
            message: fv_i18n::tr(e.to_string()),
        }),
    }
}

/// État d'exécution d'une VM.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum VmState {
    Stopped,
    Starting,
    Running,
    Stopping,
    Error { message: String },
}

impl From<CoreState> for VmState {
    fn from(s: CoreState) -> Self {
        match s {
            CoreState::Stopped => Self::Stopped,
            CoreState::Starting => Self::Starting,
            CoreState::Running => Self::Running,
            CoreState::Stopping => Self::Stopping,
            CoreState::Error(message) => Self::Error {
                message: fv_i18n::tr(message),
            },
        }
    }
}

/// Étape de l'installation automatique de Windows (`fvctl create --unattended`, phase 12b).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum InstallPhase {
    /// Pas d'installation automatique (ou ISO déjà éjectée).
    None,
    /// Prête, ou interrompue par un arrêt forcé : le démarrage la relance.
    Pending,
    /// La VM installe Windows.
    Installing,
    /// Windows s'est éteint, installation finie : éjection de l'ISO et redémarrage à faire
    /// (`finish_install`, ou simplement `start_vm`).
    Finalizing,
    /// Installation Linux : l'installateur a signalé un échec (journal série conservé).
    Failed,
    /// Installation Linux : aucun résultat dans le délai imparti.
    TimedOut,
}

impl From<fv_core::InstallPhase> for InstallPhase {
    fn from(p: fv_core::InstallPhase) -> Self {
        match p {
            fv_core::InstallPhase::None => Self::None,
            fv_core::InstallPhase::Pending => Self::Pending,
            fv_core::InstallPhase::Installing => Self::Installing,
            fv_core::InstallPhase::Finalizing => Self::Finalizing,
            fv_core::InstallPhase::Failed => Self::Failed,
            fv_core::InstallPhase::TimedOut => Self::TimedOut,
        }
    }
}

/// Résultat de la reconnaissance d'une ISO Linux (`FvManager::inspect_iso`).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct IsoInspection {
    /// Debian, Kali, Ubuntu Server ou Fedora reconnu.
    pub recognized: bool,
    /// L'installation automatique est possible avec cette ISO.
    pub supported: bool,
    /// `debian`, `kali`, `ubuntu`, `fedora` ; vide si non reconnue.
    pub distro: String,
    pub description: String,
    pub label: String,
    /// `aarch64`, `x86_64` ou vide.
    pub arch: String,
    /// Phrase en français pour l'utilisateur.
    pub message: String,
}

/// Étape de l'activation/désactivation automatique de la 3D (phase 14).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Gpu3dPhase {
    /// Aucune opération en attente.
    None,
    /// Armée : commence dès que Windows tourne avec l'agent connecté.
    Pending,
    /// Installation du pilote dans Windows en cours.
    Installing,
    /// Pilote installé, redémarrage de Windows puis vérification.
    Verifying,
    /// Désinstallation du pilote, arrêt de Windows, retour en 2D.
    Uninstalling,
    /// La dernière opération a échoué (`gpu3d_error`).
    Failed,
}

impl From<fv_core::Gpu3dPhase> for Gpu3dPhase {
    fn from(p: fv_core::Gpu3dPhase) -> Self {
        match p {
            fv_core::Gpu3dPhase::None => Self::None,
            fv_core::Gpu3dPhase::Pending => Self::Pending,
            fv_core::Gpu3dPhase::Installing => Self::Installing,
            fv_core::Gpu3dPhase::Verifying => Self::Verifying,
            fv_core::Gpu3dPhase::Uninstalling => Self::Uninstalling,
            fv_core::Gpu3dPhase::Failed => Self::Failed,
        }
    }
}

/// Traitement du clavier du Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum KeyboardMode {
    /// Traduit les caractères vers la disposition de l'invité.
    Translate,
    /// Envoie les positions physiques des touches.
    Physical,
}

impl From<CoreKeyboard> for KeyboardMode {
    fn from(m: CoreKeyboard) -> Self {
        match m {
            CoreKeyboard::Translate => Self::Translate,
            CoreKeyboard::Physical => Self::Physical,
        }
    }
}

impl From<KeyboardMode> for CoreKeyboard {
    fn from(m: KeyboardMode) -> Self {
        match m {
            KeyboardMode::Translate => Self::Translate,
            KeyboardMode::Physical => Self::Physical,
        }
    }
}

/// Suivi de la taille de la fenêtre Écran par la résolution de l'invité.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum DisplayResize {
    /// La résolution suit la fenêtre.
    Auto,
    /// Résolution laissée telle quelle.
    Fixed,
}

impl From<CoreResize> for DisplayResize {
    fn from(m: CoreResize) -> Self {
        match m {
            CoreResize::Auto => Self::Auto,
            CoreResize::Fixed => Self::Fixed,
        }
    }
}

impl From<DisplayResize> for CoreResize {
    fn from(m: DisplayResize) -> Self {
        match m {
            DisplayResize::Auto => Self::Auto,
            DisplayResize::Fixed => Self::Fixed,
        }
    }
}

/// Modification des réglages d'écran (étape 20a) ; les champs `None` restent inchangés.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DisplayChange {
    pub resize: Option<DisplayResize>,
    /// Résolution imposée (les deux ensemble) : ajustée et bornée côté Rust.
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Échelle de l'invité en % ; ignorée si `auto_scale`.
    pub scale_percent: Option<u32>,
    /// Revenir à l'échelle automatique.
    pub auto_scale: bool,
    pub retina: Option<bool>,
}

/// Résolution validée pour l'écran de l'invité (largeur multiple de 8, bornes du GPU virtio) ;
/// l'erreur est le message à montrer.
#[uniffi::export]
pub fn normalize_resolution(width: u32, height: u32) -> Result<DisplaySize, FvError> {
    fv_config::Resolution::normalize(width, height)
        .map(|r| DisplaySize {
            width: r.width,
            height: r.height,
        })
        .map_err(|message| FvError::InvalidConfig {
            message: fv_i18n::tr(message),
        })
}

/// Résolutions courantes proposées dans les réglages.
#[uniffi::export]
pub fn common_resolutions() -> Vec<DisplaySize> {
    fv_config::COMMON_RESOLUTIONS
        .iter()
        .filter_map(|&(w, h)| fv_config::Resolution::normalize(w, h).ok())
        .map(|r| DisplaySize {
            width: r.width,
            height: r.height,
        })
        .collect()
}

/// Échelles de l'invité proposées (en %).
#[uniffi::export]
pub fn guest_scales() -> Vec<u32> {
    fv_config::GUEST_SCALES.to_vec()
}

/// Appareil USB ou manette du Mac.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct UsbDeviceInfo {
    pub id: String,
    pub name: String,
    /// Branché à la VM demandée.
    pub attached: bool,
    /// Faux : macOS se le réserve.
    pub available: bool,
    pub disk: bool,
}

/// Description d'une VM.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct VmInfo {
    pub name: String,
    pub id: String,
    pub os: String,
    /// Invité Linux (étape 16a) : pas d'agent, pas d'outils Windows ; l'app adapte la fiche.
    pub is_linux: bool,
    /// Distribution Linux (« Ubuntu », « Kali Linux »…), si connue.
    pub linux_distro: Option<String>,
    /// Bureau graphique demandé à la création (`gnome`, `xfce`), `None` sans bureau (étape 16d).
    pub linux_desktop: Option<String>,
    pub cpus: u32,
    pub memory_mib: u64,
    pub disk_gib: u64,
    /// Disque agrandi, partition du système pas encore étendue.
    pub disk_grow_pending: bool,
    /// La partition du système n'a pas pu être étendue : raison à afficher.
    pub disk_grow_error: Option<String>,
    pub paused: bool,
    /// Figée faute de place sur le disque du Mac.
    pub disk_full: bool,
    pub suspended: bool,
    pub install_iso: Option<String>,
    /// Média « Outils Ferrovisor » attaché (lecteur FV_TOOLS dans l'invité).
    pub tools_attached: bool,
    pub keyboard_mode: KeyboardMode,
    /// Carte son présente (sortie sur les haut-parleurs du Mac).
    pub audio: bool,
    /// Micro du Mac disponible dans la VM.
    pub mic: bool,
    /// Virtualisation imbriquée (KVM dans la VM).
    pub nested: bool,
    /// Prises USB pour les appareils du Mac.
    pub usb_ports: bool,
    /// Écrans en plus du principal (0 à 2).
    pub extra_screens: u32,
    pub start_at_login: bool,
    /// Modèle : ne démarre pas, sert à créer d'autres VM.
    pub template: bool,
    /// Heures entre deux instantanés automatiques ; 0 : désactivés.
    pub auto_snapshot_hours: u32,
    pub auto_snapshot_keep: u32,
    /// Presse-papiers partagé avec l'invité (via l'agent).
    pub clipboard_sharing: bool,
    /// Résolution de l'invité : suit la fenêtre ou fixe.
    pub display_resize: DisplayResize,
    /// Haute résolution (un pixel invité par pixel physique).
    pub display_retina: bool,
    /// Résolution imposée en mode fixe (largeur ; hauteur) : `None` tant qu'aucune n'est choisie.
    pub display_fixed_width: Option<u32>,
    pub display_fixed_height: Option<u32>,
    /// Échelle de l'invité en % (100, 125, 150, 200) ; `None` : automatique.
    pub display_scale_percent: Option<u32>,
    /// Accélération 3D (expérimental) activée : pile 3D, `virtio-gpu-gl`, pilote viogpu3d.
    pub display_gpu3d: bool,
    /// Moteur natif (`fv-vmm`, Hypervisor.framework). Faux : VM de l'ancien moteur, qui ne
    /// démarre plus.
    pub engine_native: bool,
    /// La VM utilise le firmware Ferrovisor (Secure Boot compilé) au lieu de celui de Homebrew.
    pub firmware_ferrovisor: bool,
    /// Secure Boot demandé pour cette VM (clés enrôlées dans ses variables UEFI).
    pub secure_boot: bool,
    /// Pilote 3D installé dans Windows d'après Ferrovisor.
    pub gpu_driver_installed: bool,
    /// Pilote 3D signé par Microsoft : celui de la VM en 3D, sinon celui que l'app installerait.
    pub gpu_driver_signed: bool,
    pub shares: Vec<SharedFolderInfo>,
    pub state: VmState,
    /// Étape de l'installation automatique de Windows.
    pub install_phase: InstallPhase,
    /// Texte de progression de l'installation automatique (Linux : étape, durée).
    pub install_detail: Option<String>,
    /// Étape de l'activation/désactivation automatique de la 3D.
    pub gpu3d_phase: Gpu3dPhase,
    /// Texte de l'étape (« installation du pilote 3D… »), `None` hors opération.
    pub gpu3d_label: Option<String>,
    /// Dernier échec de l'opération automatique (message lisible, pistes de correction).
    pub gpu3d_error: Option<String>,
    /// Secure Boot était actif avant la 3D : proposer de le réactiver une fois la 3D coupée.
    pub restore_secure_boot: bool,
    /// La 3D s'activera toute seule une fois Windows installé.
    pub gpu3d_after_install: bool,
    /// Windows a l'ancien pilote de test alors que l'app livre le pilote signé par Microsoft.
    pub gpu_driver_upgrade: bool,
    /// La VM s'est arrêtée de façon inattendue (plantage du moteur, ni arrêt demandé ni
    /// extinction de Windows) : dernière ligne d'erreur du journal.
    pub unexpected_stop_detail: Option<String>,
    /// Journal du moteur à ouvrir (Finder, Console) pour l'arrêt inattendu.
    pub unexpected_stop_log: Option<String>,
}

/// Conséquences d'un changement de dossier partagé.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ShareChange {
    /// La VM tourne sans la redirection SMB : le partage ne sera actif qu'après un redémarrage.
    pub restart_needed: bool,
    /// Samba n'est pas installé (`brew install samba`).
    pub samba_missing: bool,
}

impl From<fv_core::ShareChange> for ShareChange {
    fn from(c: fv_core::ShareChange) -> Self {
        Self {
            restart_needed: c.restart_needed,
            samba_missing: c.samba_missing,
        }
    }
}

/// Un dossier du Mac partagé avec la VM.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SharedFolderInfo {
    /// Nom du partage : `/media/ferrovisor-<nom>` sous Linux.
    pub name: String,
    pub path: String,
    pub read_only: bool,
    /// Lecteur sous Windows.
    pub letter: String,
}

impl From<CoreInfo> for VmInfo {
    fn from(v: CoreInfo) -> Self {
        let c = v.config;
        let task = c.display.gpu_driver_task;
        let (is_linux, linux_distro) = (
            c.is_linux(),
            c.linux.as_ref().map(|l| l.distro.label().to_string()),
        );
        let linux_desktop = c
            .linux
            .as_ref()
            .and_then(|l| l.desktop.key())
            .map(str::to_string);
        Self {
            name: c.name,
            id: c.id.to_string(),
            os: match c.os {
                GuestOs::Windows11Arm => "Windows 11 ARM".to_string(),
                GuestOs::Linux => "Linux".to_string(),
            },
            is_linux,
            linux_distro,
            linux_desktop,
            cpus: c.cpus,
            memory_mib: c.memory_mib,
            disk_gib: c.disk_gib,
            paused: v.paused,
            disk_full: v.disk_full,
            suspended: v.suspended,
            disk_grow_pending: v.disk_grow == fv_core::GrowState::Pending,
            disk_grow_error: match v.disk_grow {
                fv_core::GrowState::Failed(reason) => Some(fv_i18n::tr(&reason).to_string()),
                _ => None,
            },
            install_iso: c.install_iso.map(|p| p.to_string_lossy().into_owned()),
            tools_attached: c.tools_media,
            keyboard_mode: c.keyboard.mode.into(),
            audio: c.audio,
            mic: c.mic,
            nested: c.nested,
            usb_ports: c.usb_ports,
            extra_screens: c.extra_screens,
            start_at_login: c.start_at_login,
            template: c.template,
            auto_snapshot_hours: c.auto_snapshots.every_hours,
            auto_snapshot_keep: c.auto_snapshots.keep,
            clipboard_sharing: c.sharing.clipboard,
            display_resize: c.display.resize.into(),
            display_retina: c.display.retina,
            display_fixed_width: c.display.fixed_resolution.map(|r| r.width),
            display_fixed_height: c.display.fixed_resolution.map(|r| r.height),
            display_scale_percent: c.display.scale_percent,
            display_gpu3d: c.display.gpu == fv_core::GpuMode::Virgl,
            engine_native: c.backend == fv_config::BackendKind::Native,
            firmware_ferrovisor: c.firmware.ferrovisor,
            secure_boot: c.firmware.secure_boot,
            gpu_driver_installed: c.display.gpu_driver_installed,
            gpu_driver_signed: if c.display.gpu == fv_config::GpuMode::Virgl
                || c.display.gpu_driver_installed
            {
                c.display.gpu_driver_signed
            } else {
                fv_backend::tools_media::gpu_driver_package_signed()
            },
            shares: c
                .sharing
                .folders
                .iter()
                .map(|f| SharedFolderInfo {
                    name: f.name.clone(),
                    path: f.path.to_string_lossy().into_owned(),
                    read_only: f.read_only,
                    letter: c.sharing.letter(f).to_string(),
                })
                .collect(),
            state: v.state.into(),
            install_phase: v.install.into(),
            install_detail: fv_i18n::tr_opt(v.install_detail.clone()),
            gpu3d_phase: v.gpu3d.into(),
            gpu3d_label: fv_i18n::tr_opt(v.gpu3d.label(task).map(str::to_string)),
            gpu3d_error: fv_i18n::tr_opt(c.display.gpu_driver_error),
            restore_secure_boot: c.display.restore_secure_boot,
            gpu3d_after_install: c.display.gpu3d_after_install,
            gpu_driver_upgrade: c.display.gpu_driver_installed
                && !c.display.gpu_driver_signed
                && fv_backend::tools_media::gpu_driver_package_signed(),
            unexpected_stop_detail: fv_i18n::tr_opt(
                v.unexpected_stop.as_ref().map(|u| u.detail.clone()),
            ),
            unexpected_stop_log: v
                .unexpected_stop
                .map(|u| u.log.to_string_lossy().into_owned()),
        }
    }
}

/// Paramètres de création d'une VM.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CreateVmRequest {
    pub name: String,
    pub iso_path: Option<String>,
    pub cpus: u32,
    pub memory_mib: u64,
    pub disk_gib: u64,
    /// Active Secure Boot si le firmware Ferrovisor est construit (sinon : comme avant, sans
    /// Secure Boot). Les clés sont créées et enrôlées automatiquement.
    pub secure_boot: bool,
    /// Installation de Windows entièrement automatique (comme `fvctl create --unattended`) :
    /// exige une ISO ; ignoré sans ISO.
    pub unattended: bool,
    /// Windows : 3D activée toute seule une fois Windows installé, si ce Mac le permet sans couper
    /// Secure Boot (voir `Manager::gpu3d_default`). Ignoré pour Linux.
    pub gpu3d: bool,
    /// VM Linux (sinon Windows 11 ARM). Ignore `unattended`.
    pub linux: Option<LinuxCreateRequest>,
}

/// Création d'une VM Linux (étape 16a) : image disque cloud (compte créé par cloud-init) ou ISO.
#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct LinuxCreateRequest {
    /// `ubuntu`, `debian`, `fedora`, `kali`, `alpine` ou `other`.
    pub distro: String,
    /// Image disque cloud (qcow2 ou brut) ; sans image, l'ISO de `CreateVmRequest.iso_path`.
    pub image_path: Option<String>,
    /// Image du catalogue (`ubuntu-26.04`, voir `image_catalog`), déjà téléchargée dans le cache
    /// (`fetch_image`) : exclusif avec `image_path`. La distribution vient du catalogue.
    pub catalog_id: Option<String>,
    /// Compte créé au premier démarrage (image cloud).
    pub username: Option<String>,
    /// Mot de passe du compte (image cloud) : seul son hachage est écrit, dans le média
    /// cloud-init du bundle ; jamais dans la configuration.
    pub password: Option<String>,
    /// Bureau graphique installé au premier démarrage (image cloud) : `none`, `default` (celui de
    /// la distribution : GNOME ou Xfce), `gnome` ou `xfce`. Chaîne vide : aucun.
    pub desktop: String,
    /// Sans ouverture de session automatique du compte (avec un bureau).
    pub no_autologin: bool,
    /// Langue (`fr_FR`), fuseau (`Europe/Paris`) et clavier (`fr`) de l'invité : `None` = ceux du
    /// Mac. Valeurs validées strictement à la création.
    pub locale: Option<String>,
    pub timezone: Option<String>,
    pub keyboard: Option<String>,
    /// Ne règle ni langue, ni fuseau, ni clavier (ceux de l'image).
    pub no_regional: bool,
}

impl std::fmt::Debug for LinuxCreateRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinuxCreateRequest")
            .field("distro", &self.distro)
            .field("image_path", &self.image_path)
            .field("catalog_id", &self.catalog_id)
            .field("username", &self.username)
            .field("desktop", &self.desktop)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .finish()
    }
}

/// État Secure Boot d'une VM, pour la fiche VM de l'app.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SecureBootInfo {
    /// Secure Boot sera actif au prochain démarrage (clés enrôlées, firmware Ferrovisor).
    pub effective: bool,
    pub configured: bool,
    /// Le firmware Ferrovisor est construit sur ce Mac (`scripts/build-firmware.sh`).
    pub firmware_available: bool,
    pub firmware_version: Option<String>,
    /// Une ligne par certificat enrôlé : « db : Microsoft Windows Production PCA 2011 ».
    pub certificates: Vec<String>,
    pub notes: Vec<String>,
}

impl From<CreateVmRequest> for CreateRequest {
    fn from(r: CreateVmRequest) -> Self {
        let iso = r.iso_path.map(PathBuf::from);
        let linux = r.linux.map(|l| {
            let distro = fv_config::LinuxDistro::parse(&l.distro).unwrap_or_default();
            fv_core::LinuxCreate {
                distro,
                desktop: match l.desktop.as_str() {
                    "default" => distro.default_desktop(),
                    "gnome" => fv_config::LinuxDesktop::Gnome,
                    "xfce" => fv_config::LinuxDesktop::Xfce,
                    _ => fv_config::LinuxDesktop::None,
                },
                no_autologin: l.no_autologin,
                regional: if l.no_regional {
                    None
                } else {
                    // Une valeur refusée par la validation fait retomber sur le Mac : `create`
                    // revalide, et l'app valide à la saisie.
                    fv_core::regional::choose(
                        l.locale.as_deref(),
                        l.timezone.as_deref(),
                        l.keyboard.as_deref(),
                    )
                    .ok()
                },
                image: l.image_path.map(PathBuf::from),
                catalog: l.catalog_id,
                username: l.username,
                password: l.password.map(fv_core::Secret::new),
            }
        });
        // Windows : autounattend ; Linux : installation automatique depuis une ISO (jamais avec
        // une image cloud, qui se configure seule).
        let unattended = r.unattended
            && iso.is_some()
            && linux
                .as_ref()
                .map_or(true, |l| l.image.is_none() && l.catalog.is_none());
        Self {
            name: r.name,
            iso,
            cpus: Some(r.cpus),
            memory_mib: Some(r.memory_mib),
            disk_gib: Some(r.disk_gib),
            secure_boot: if r.secure_boot {
                fv_core::SecureBootChoice::Auto
            } else {
                fv_core::SecureBootChoice::Off
            },
            no_disk: false,
            unattended,
            gpu3d: r.gpu3d && fv_core::gpu3d::default_on(),
            linux,
        }
    }
}

/// Résultat d'une vérification d'outil (`doctor`).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ToolCheck {
    pub name: String,
    pub path: Option<String>,
    pub ok: bool,
}

/// Limites de l'hôte pour la création de VM.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HostLimits {
    pub cpus: u32,
    pub memory_mib: u64,
    pub max_vm_memory_mib: u64,
}

/// Erreurs exposées à Swift (messages en français).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum FvError {
    #[error("{message}")]
    InvalidConfig { message: String },
    #[error("VM « {name} » introuvable")]
    NotFound { name: String },
    #[error("une VM nommée « {name} » existe déjà")]
    AlreadyExists { name: String },
    #[error("la VM est déjà en cours d'exécution")]
    AlreadyRunning,
    #[error("la VM n'est pas en cours d'exécution")]
    NotRunning,
    #[error("{message}")]
    Backend { message: String },
    #[error("{message}")]
    Io { message: String },
    /// Instantané à chaud impossible : proposer « Arrêter Windows et prendre l'instantané ».
    #[error("{message}")]
    LiveSnapshotUnsupported { message: String },
    /// Une restauration à chaud a échoué : la VM est incohérente, il faut forcer son arrêt.
    #[error("{message}")]
    VmUnstable { message: String },
    /// La mémoire d'un instantané ne peut pas être rechargée : rien n'a été modifié ; l'app peut
    /// proposer la restauration « disque seul » (Windows redémarre comme après une coupure).
    #[error("{message}")]
    MemoryNotRestorable { message: String },
    /// Une autre opération d'instantané ou de clone est en cours sur cette VM.
    #[error("{message}")]
    Busy { message: String },
    /// Opération annulée par l'utilisateur (téléchargement d'image).
    #[error("annulé")]
    Cancelled,
}

impl From<CoreError> for FvError {
    fn from(e: CoreError) -> Self {
        let message = fv_i18n::tr(e.to_string());
        match e {
            CoreError::NotFound(name) => Self::NotFound { name },
            CoreError::AlreadyExists(name) => Self::AlreadyExists { name },
            CoreError::Running(_)
            | CoreError::Template(_)
            | CoreError::Suspend(_)
            | CoreError::GpuDriverInstalled(_)
            | CoreError::Gpu3d(_)
            | CoreError::Gpu3dNeedsSecureBootOff(_)
            | CoreError::SecureBoot(_)
            | CoreError::BackendChoice(_)
            | CoreError::LegacyEngine(_)
            | CoreError::Install(_)
            | CoreError::Transfer(_)
            | CoreError::Network(_) => Self::Backend { message },
            CoreError::Hardware(_)
            | CoreError::Usb(_)
            | CoreError::Display(_)
            | CoreError::Share(_) => Self::InvalidConfig { message },
            CoreError::SnapshotNotFound(_) | CoreError::Snapshot(_) => Self::Backend { message },
            CoreError::SnapshotExists(_) | CoreError::InvalidSnapshotName(_) => {
                Self::InvalidConfig { message }
            }
            CoreError::LiveUnsupported(_) => Self::LiveSnapshotUnsupported { message },
            CoreError::Unstable(_) => Self::VmUnstable { message },
            CoreError::MemoryNotRestorable(_) => Self::MemoryNotRestorable { message },
            CoreError::Busy(_) => Self::Busy { message },
            CoreError::InvalidIso { .. } => Self::InvalidConfig { message },
            CoreError::Io { .. } => Self::Io { message },
            CoreError::Image(fv_catalog::CatalogError::Cancelled) => Self::Cancelled,
            CoreError::Image(fv_catalog::CatalogError::Io { .. }) => Self::Io { message },
            CoreError::Image(_) => Self::Backend { message },
            CoreError::Config(c) => config_error(c, message),
            CoreError::Backend(BackendError::AlreadyRunning) => Self::AlreadyRunning,
            CoreError::Backend(BackendError::NotRunning) => Self::NotRunning,
            CoreError::Backend(BackendError::Config(c)) => config_error(c, message),
            CoreError::Backend(BackendError::Io { .. }) => Self::Io { message },
            CoreError::Backend(BackendError::Share(_)) => Self::InvalidConfig { message },
            CoreError::Backend(_) => Self::Backend { message },
        }
    }
}

fn config_error(c: ConfigError, message: String) -> FvError {
    match c {
        ConfigError::InvalidName(_)
        | ConfigError::InvalidCpus { .. }
        | ConfigError::InvalidMemory { .. }
        | ConfigError::InvalidDisk(_) => FvError::InvalidConfig { message },
        ConfigError::BundleExists(_) => FvError::AlreadyExists {
            name: String::new(),
        },
        ConfigError::BundleNotFound(_) => FvError::NotFound {
            name: String::new(),
        },
        _ => FvError::Io { message },
    }
}

/// Point d'entrée : gestionnaire de VM.
#[derive(uniffi::Object)]
pub struct FvManager {
    manager: Manager,
}

#[uniffi::export]
impl FvManager {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            manager: Manager::new(),
        })
    }

    pub fn list_vms(&self) -> Result<Vec<VmInfo>, FvError> {
        Ok(self.manager.list()?.into_iter().map(Into::into).collect())
    }

    /// Ce que le moteur natif ne peut pas honorer pour cette demande sur cette machine (vide :
    /// rien ne s'oppose). À afficher dans l'assistant ; la création refuse de toute façon.
    pub fn new_vm_blockers(&self, req: CreateVmRequest) -> Vec<String> {
        fv_i18n::tr_all({
            let req: CreateRequest = req.into();
            fv_core::native_blockers(&req)
        })
    }

    pub fn create_vm(&self, req: CreateVmRequest) -> Result<VmInfo, FvError> {
        Ok(self.manager.create(req.into())?.into())
    }

    /// Bloquant (jusqu'à ~12 s avec l'appui automatique) : à appeler hors du thread principal.
    pub fn start_vm(&self, name: String) -> Result<(), FvError> {
        use std::time::Duration;
        self.manager.start(&name)?;
        if self.manager.needs_autokey(&name).unwrap_or(false) {
            self.manager
                .autokey(&name, Duration::from_secs(12), Duration::from_millis(500))?;
        }
        Ok(())
    }

    pub fn stop_vm(&self, name: String, force: bool) -> Result<(), FvError> {
        if force {
            Ok(self.manager.stop(&name, false)?)
        } else {
            // Par l'agent invité s'il répond (arrêt du système), sinon extinction ACPI.
            self.manager
                .stop_via_agent(&name, std::time::Duration::from_secs(60))?;
            Ok(())
        }
    }

    /// Termine l'installation automatique d'une VM éteinte par Windows : éjecte l'ISO, le média
    /// autounattend et celui des outils, puis redémarre la VM dans sa configuration normale. Une
    /// seule tentative ; refusé si l'installation n'est pas réellement terminée (arrêt forcé).
    /// Bloquant : à appeler hors du thread principal.
    pub fn finish_install(&self, name: String) -> Result<(), FvError> {
        self.manager.complete_install(&name)?;
        Ok(())
    }

    /// Reconnaît une ISO Linux (lecture seule, bornée) : distribution, architecture, installation
    /// automatique possible ou non, et pourquoi.
    pub fn inspect_iso(&self, path: String) -> IsoInspection {
        match fv_core::inspect_iso(std::path::Path::new(&path)) {
            Ok(i) => IsoInspection {
                recognized: i.installer.is_some(),
                supported: i.supported(),
                distro: i.installer.map(|x| x.key().to_string()).unwrap_or_default(),
                description: fv_i18n::tr(i.description.clone()),
                label: i.label.clone(),
                arch: match i.arch {
                    fv_core::IsoArch::Aarch64 => "aarch64",
                    fv_core::IsoArch::X86_64 => "x86_64",
                    fv_core::IsoArch::Unknown => "",
                }
                .to_string(),
                message: fv_i18n::tr(i.message()),
            },
            Err(e) => IsoInspection {
                recognized: false,
                supported: false,
                distro: String::new(),
                description: String::new(),
                label: String::new(),
                arch: String::new(),
                message: fv_i18n::tr(format!(
                    "ISO illisible : {e}. L'installation assistée (manuelle) reste possible."
                )),
            },
        }
    }

    /// Reprend une installation automatique Linux en échec ou interrompue : disque vierge, puis
    /// redémarrage. Bloquant.
    pub fn retry_install(&self, name: String) -> Result<(), FvError> {
        self.manager.retry_install(&name)?;
        Ok(())
    }

    /// Abandonne l'installation automatique Linux (annulation, ou reprise en manuel) : arrête la
    /// VM, efface le média de réponses et le disque ; l'ISO reste attachée.
    pub fn revert_install_to_manual(&self, name: String) -> Result<(), FvError> {
        self.manager.revert_to_manual(&name)?;
        Ok(())
    }

    /// Le démarrage repart-il d'un disque vierge (installation automatique interrompue) ?
    pub fn start_erases_disk(&self, name: String) -> Result<bool, FvError> {
        Ok(self.manager.start_erases_disk(&name)?)
    }

    pub fn eject_iso(&self, name: String) -> Result<(), FvError> {
        self.manager.eject(&name)?;
        Ok(())
    }

    /// Attache le média « Outils Ferrovisor » (à chaud si la VM tourne). Bloquant : le premier
    /// appel télécharge ~880 Mo de pilotes virtio-win ; à appeler hors du thread principal.
    pub fn attach_tools(&self, name: String) -> Result<(), FvError> {
        self.manager.attach_tools(&name, None)?;
        Ok(())
    }

    /// Retire le média des outils (à chaud si la VM tourne).
    pub fn detach_tools(&self, name: String) -> Result<(), FvError> {
        self.manager.detach_tools(&name)?;
        Ok(())
    }

    /// Change le mode clavier de la VM (persisté ; effet immédiat sur l'écran ouvert si l'app
    /// relit le mode).
    pub fn set_keyboard_mode(&self, name: String, mode: KeyboardMode) -> Result<(), FvError> {
        self.manager.set_keyboard_mode(&name, mode.into())?;
        Ok(())
    }

    /// Active ou coupe le partage du presse-papiers (persisté).
    pub fn set_clipboard_sharing(&self, name: String, enabled: bool) -> Result<(), FvError> {
        self.manager.set_clipboard_sharing(&name, enabled)?;
        Ok(())
    }

    /// Partage un dossier du Mac de plus. Persisté ; actif au prochain démarrage de la VM si elle
    /// tourne sans la redirection SMB (`restart_needed`).
    pub fn add_share(
        &self,
        name: String,
        path: String,
        read_only: bool,
    ) -> Result<ShareChange, FvError> {
        let ch = self
            .manager
            .add_share(&name, std::path::Path::new(&path), read_only)?;
        Ok(ch.into())
    }

    /// Retire le dossier `share` (persisté).
    pub fn remove_share(&self, name: String, share: String) -> Result<ShareChange, FvError> {
        Ok(self.manager.remove_share(&name, &share)?.into())
    }

    pub fn set_share_read_only(
        &self,
        name: String,
        share: String,
        read_only: bool,
    ) -> Result<ShareChange, FvError> {
        let ch = self.manager.set_share_read_only(&name, &share, read_only)?;
        Ok(ch.into())
    }

    /// Samba (Homebrew) est-il installé ?
    pub fn samba_installed(&self) -> bool {
        fv_core::share_tools_present()
    }

    /// Règle le suivi de la taille de la fenêtre (persisté).
    pub fn set_display_resize(&self, name: String, mode: DisplayResize) -> Result<(), FvError> {
        self.manager.set_display_resize(&name, mode.into())?;
        Ok(())
    }

    /// Active ou coupe l'accélération 3D (expérimental ; VM arrêtée ; au prochain démarrage).
    /// Le retour au 2D est refusé tant que le pilote 3D est installé dans Windows.
    pub fn set_display_gpu3d(&self, name: String, enabled: bool) -> Result<(), FvError> {
        let gpu = if enabled {
            fv_core::GpuMode::Virgl
        } else {
            fv_core::GpuMode::Virtio
        };
        self.manager.set_display_gpu(&name, gpu)?;
        Ok(())
    }

    /// Les nouvelles VM Windows ont-elles la 3D par défaut sur ce Mac (avec Secure Boot) ?
    pub fn gpu3d_default(&self) -> bool {
        fv_core::gpu3d::default_on()
    }

    /// La 3D est-elle utilisable sur cet hôte ? (`None` : oui ; sinon le message à afficher :
    /// pile de rendu ou paquet du pilote absents.)
    pub fn gpu3d_unavailable_reason(&self) -> Option<String> {
        fv_i18n::tr_opt(fv_core::gpu3d::host_problem())
    }

    /// Idem pour une VM **Linux** : seule la pile de rendu est requise (aucun pilote à installer).
    pub fn gpu3d_linux_unavailable_reason(&self) -> Option<String> {
        fv_i18n::tr_opt(fv_core::gpu3d::linux_host_problem())
    }

    /// Active la 3D (VM arrêtée) et arme l'installation automatique du pilote : au prochain
    /// démarrage, dès que l'agent est connecté, il s'installe tout seul (mode test, redémarrage
    /// de Windows). Secure Boot actif : refusé tant que `cut_secure_boot` est faux (l'app demande
    /// d'abord confirmation) ; vrai, Secure Boot est coupé.
    pub fn enable_gpu3d(&self, name: String, cut_secure_boot: bool) -> Result<(), FvError> {
        self.manager.enable_3d(&name, cut_secure_boot)?;
        Ok(())
    }

    /// Désactive la 3D. `true` : le pilote est installé dans Windows, sa désinstallation est
    /// armée (VM en marche avec l'agent : elle arrête ensuite Windows et repasse la VM en 2D) ;
    /// `false` : la VM est déjà repassée en 2D.
    pub fn disable_gpu3d(&self, name: String) -> Result<bool, FvError> {
        Ok(self.manager.disable_3d(&name)?.1)
    }

    /// Relance l'installation automatique après un échec.
    pub fn retry_gpu3d(&self, name: String) -> Result<(), FvError> {
        self.manager.retry_3d(&name)?;
        Ok(())
    }

    /// Réactive Secure Boot (VM arrêtée, 3D coupée et pilote retiré).
    pub fn restore_secure_boot(&self, name: String) -> Result<(), FvError> {
        self.manager.restore_secure_boot(&name)?;
        Ok(())
    }

    /// État Secure Boot d'une VM (firmware, clés enrôlées dans ses variables UEFI).
    pub fn secure_boot_info(&self, name: String) -> Result<SecureBootInfo, FvError> {
        let r = self.manager.secure_boot_report(&name)?;
        let mut certificates = Vec::new();
        if let Some(v) = &r.vars {
            for (label, list) in [("PK", &v.pk), ("KEK", &v.kek), ("db", &v.db)] {
                certificates.extend(list.iter().map(|e| format!("{label} : {}", e.name)));
            }
            if v.dbx_entries > 0 {
                certificates.push(format!("dbx : {} révocations", v.dbx_entries));
            }
        }
        Ok(SecureBootInfo {
            effective: r.effective,
            configured: r.configured,
            firmware_available: r.firmware_available,
            firmware_version: r.firmware_version,
            certificates: fv_i18n::tr_all(certificates),
            notes: fv_i18n::tr_all(r.notes),
        })
    }

    /// Active ou coupe Secure Boot (VM arrêtée) : bascule sur le firmware Ferrovisor et enrôle
    /// les clés (ou les retire). Refusé tant que la 3D est utilisée (mode test de Windows).
    pub fn set_secure_boot(&self, name: String, enabled: bool) -> Result<(), FvError> {
        self.manager.set_secure_boot(&name, enabled)?;
        Ok(())
    }

    /// Active ou coupe la haute résolution Retina (persisté).
    /// Réglages d'écran en un bloc (mode, résolution fixe, échelle, Retina), validés puis
    /// persistés ; la VM en marche les applique à chaud (par l'app ou `apply_display_live`).
    pub fn update_display(&self, name: String, change: DisplayChange) -> Result<(), FvError> {
        let resolution = match (change.width, change.height) {
            (Some(w), Some(h)) => Some((w, h)),
            _ => None,
        };
        let scale_percent = if change.auto_scale {
            Some(None)
        } else {
            change.scale_percent.map(Some)
        };
        self.manager.update_display(
            &name,
            &fv_core::DisplayUpdate {
                mode: change.resize.map(Into::into),
                resolution,
                scale_percent,
                retina: change.retina,
                require_resolution: false,
            },
        )?;
        Ok(())
    }

    /// Envoie à chaud la résolution fixe à une VM en marche (GPU virtio) ; sans effet sinon.
    pub fn apply_display_live(&self, name: String) -> Result<Option<DisplaySize>, FvError> {
        Ok(self
            .manager
            .apply_display_live(&name)?
            .map(|r| DisplaySize {
                width: r.width,
                height: r.height,
            }))
    }

    /// Fige la VM (elle garde sa mémoire).
    pub fn pause_vm(&self, name: String) -> Result<(), FvError> {
        Ok(self.manager.pause(&name)?)
    }

    pub fn unpause_vm(&self, name: String) -> Result<(), FvError> {
        Ok(self.manager.unpause(&name)?)
    }

    /// Enregistre la mémoire puis éteint ; `start_vm` reprend.
    pub fn suspend_vm(&self, name: String) -> Result<(), FvError> {
        Ok(self.manager.suspend(&name, &|_| {})?)
    }

    pub fn discard_suspended(&self, name: String) -> Result<(), FvError> {
        Ok(self.manager.discard_suspended(&name)?)
    }

    /// Change vCPU, mémoire et taille du disque (VM arrêtée ; le disque ne fait que grandir).
    pub fn update_hardware(
        &self,
        name: String,
        cpus: u32,
        memory_mib: u64,
        disk_gib: u64,
    ) -> Result<(), FvError> {
        self.manager.update_hardware(
            &name,
            &fv_core::HardwareUpdate {
                cpus: Some(cpus),
                memory_mib: Some(memory_mib),
                disk_gib: Some(disk_gib),
            },
        )?;
        Ok(())
    }

    /// Rapport de diagnostic sans donnée personnelle (long : hors du fil de l'interface).
    pub fn export_diagnostic(&self, path: String) -> Result<(), FvError> {
        Ok(self
            .manager
            .export_diagnostic(std::path::Path::new(&path))?)
    }

    pub fn set_template(&self, name: String, on: bool) -> Result<(), FvError> {
        self.manager.set_template(&name, on)?;
        Ok(())
    }

    pub fn set_start_at_login(&self, name: String, on: bool) -> Result<(), FvError> {
        self.manager.set_start_at_login(&name, on)?;
        Ok(())
    }

    /// Nombre d'écrans en plus du principal (VM arrêtée ; persisté).
    pub fn set_extra_screens(&self, name: String, extra: u32) -> Result<(), FvError> {
        self.manager.set_extra_screens(&name, extra)?;
        Ok(())
    }

    /// Ajoute ou retire les prises USB (VM arrêtée ; persisté).
    pub fn set_usb_ports(&self, name: String, on: bool) -> Result<(), FvError> {
        self.manager.set_usb_ports(&name, on)?;
        Ok(())
    }

    /// Appareils USB et manettes du Mac, avec ceux que la VM utilise.
    pub fn usb_devices(&self, name: String) -> Result<Vec<UsbDeviceInfo>, FvError> {
        let used = self.manager.usb_attached(&name)?;
        Ok(fv_usb::list()
            .into_iter()
            .map(|d| UsbDeviceInfo {
                attached: used.contains(&d.id),
                available: d.kind != fv_usb::Kind::Blocked,
                disk: d.kind == fv_usb::Kind::Disk,
                id: d.id,
                name: d.name,
            })
            .collect())
    }

    /// Branche un appareil à la VM. Pour un disque, macOS demande l'accord de l'utilisateur.
    pub fn usb_attach(&self, name: String, id: String) -> Result<(), FvError> {
        self.manager.usb_attach(&name, &id)?;
        Ok(())
    }

    /// Rend un appareil au Mac.
    pub fn usb_detach(&self, name: String, id: String) -> Result<(), FvError> {
        self.manager.usb_detach(&name, &id)?;
        Ok(())
    }

    /// Active ou coupe la virtualisation imbriquée (VM Linux arrêtée ; persisté).
    pub fn set_nested(&self, name: String, on: bool) -> Result<(), FvError> {
        self.manager.set_nested(&name, on)?;
        Ok(())
    }

    /// Donne ou retire à la VM le micro du Mac (VM arrêtée ; persisté).
    pub fn set_mic(&self, name: String, on: bool) -> Result<(), FvError> {
        self.manager.set_mic(&name, on)?;
        Ok(())
    }

    /// Ajoute ou retire la carte son (VM arrêtée ; persisté).
    pub fn set_audio(&self, name: String, on: bool) -> Result<(), FvError> {
        self.manager.set_audio(&name, on)?;
        Ok(())
    }

    pub fn set_display_retina(&self, name: String, retina: bool) -> Result<(), FvError> {
        self.manager.set_display_retina(&name, retina)?;
        Ok(())
    }

    pub fn delete_vm(&self, name: String) -> Result<(), FvError> {
        Ok(self.manager.delete(&name)?)
    }

    pub fn vm_status(&self, name: String) -> Result<VmState, FvError> {
        Ok(self.manager.status(&name)?.into())
    }

    pub fn doctor(&self) -> Vec<ToolCheck> {
        self.manager
            .doctor()
            .into_iter()
            .map(|c| ToolCheck {
                name: c.name,
                path: c.path.map(|p| p.to_string_lossy().into_owned()),
                ok: c.ok,
            })
            .collect()
    }

    /// Dossier contenant les bundles `.fvm`.
    pub fn vms_root_path(&self) -> String {
        self.manager.root().to_string_lossy().into_owned()
    }

    pub fn host_limits(&self) -> HostLimits {
        let h = HostInfo::detect();
        let memory_mib = h.memory_mib.unwrap_or(16384);
        HostLimits {
            cpus: h.cpus,
            memory_mib,
            max_vm_memory_mib: memory_mib / 4 * 3,
        }
    }
}

/// Les tests modifient `FV_HOME` (global au processus) : ils s'excluent mutuellement.
#[cfg(test)]
pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    /// Sans firmware sur la machine (CI), en désigne un factice : ces tests créent des VM sans les démarrer.
    pub(crate) fn firmware_d_essai() {
        static FAUX: std::sync::OnceLock<Option<tempfile::TempDir>> = std::sync::OnceLock::new();
        FAUX.get_or_init(|| {
            if fv_backend::native::native_firmware_dir_for(true).is_some() {
                return None;
            }
            let d = tempfile::tempdir().unwrap();
            for f in [
                fv_backend::native::FIRMWARE_CODE,
                fv_backend::native::FIRMWARE_VARS,
            ] {
                std::fs::write(d.path().join(f), [0u8; 4096]).unwrap();
            }
            std::env::set_var("FV_VMM_FIRMWARE_DIR", d.path());
            Some(d)
        });
    }

    #[test]
    fn version_non_vide() {
        assert!(!version().is_empty());
    }

    #[test]
    fn mode_clavier() {
        assert_eq!(
            KeyboardMode::from(CoreKeyboard::Physical),
            KeyboardMode::Physical
        );
        assert_eq!(
            CoreKeyboard::from(KeyboardMode::Translate),
            CoreKeyboard::Translate
        );
    }

    #[test]
    fn affichage_resize_et_retina() {
        assert_eq!(DisplayResize::from(CoreResize::Fixed), DisplayResize::Fixed);
        assert_eq!(CoreResize::from(DisplayResize::Auto), CoreResize::Auto);
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FV_HOME", dir.path());
        crate::tests::firmware_d_essai();
        let m = FvManager::new();
        m.create_vm(CreateVmRequest {
            name: "d".into(),
            iso_path: None,
            cpus: 1,
            memory_mib: 512,
            disk_gib: 1,
            secure_boot: false,
            unattended: false,
            gpu3d: false,
            linux: None,
        })
        .unwrap();
        let v = &m.list_vms().unwrap()[0];
        assert_eq!(
            (v.display_resize, v.display_retina),
            (DisplayResize::Auto, true)
        );
        m.set_display_resize("d".into(), DisplayResize::Fixed)
            .unwrap();
        m.set_display_retina("d".into(), false).unwrap();
        let v = &m.list_vms().unwrap()[0];
        assert_eq!(
            (v.display_resize, v.display_retina),
            (DisplayResize::Fixed, false)
        );
    }

    #[test]
    fn dossier_partage() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FV_HOME", dir.path());
        crate::tests::firmware_d_essai();
        let m = FvManager::new();
        m.create_vm(CreateVmRequest {
            name: "p".into(),
            iso_path: None,
            cpus: 1,
            memory_mib: 512,
            disk_gib: 1,
            secure_boot: false,
            unattended: false,
            gpu3d: false,
            linux: None,
        })
        .unwrap();
        let v = &m.list_vms().unwrap()[0];
        assert!(v.shares.is_empty());
        let elsewhere = tempfile::tempdir().unwrap();
        let add =
            |p: &std::path::Path, ro| m.add_share("p".into(), p.to_string_lossy().into_owned(), ro);
        let refused = |r| matches!(r, Err(FvError::InvalidConfig { .. }));
        assert!(refused(add(dir.path(), false)));
        assert!(refused(add("/n/existe/pas".as_ref(), false)));
        for d in ["a partager", "Photos"] {
            let shared = elsewhere.path().join(d);
            std::fs::create_dir_all(&shared).unwrap();
            assert!(!add(&shared, true).unwrap().restart_needed);
            assert!(refused(add(&shared, true)), "déjà partagé");
        }
        m.set_share_read_only("p".into(), "Photos".into(), false)
            .unwrap();
        let shares = m.list_vms().unwrap().remove(0).shares;
        let seen: Vec<_> = shares
            .iter()
            .map(|s| (s.name.as_str(), s.read_only, s.letter.as_str()))
            .collect();
        assert_eq!(seen, [("Mac", true, "Z"), ("Photos", false, "Y")]);
        m.remove_share("p".into(), "Mac".into()).unwrap();
        assert!(refused(m.remove_share("p".into(), "Mac".into())));
        assert_eq!(m.list_vms().unwrap()[0].shares.len(), 1);
    }

    #[test]
    fn conversion_etat() {
        assert_eq!(VmState::from(CoreState::Running), VmState::Running);
        assert_eq!(
            VmState::from(CoreState::Error("x".into())),
            VmState::Error {
                message: "x".into()
            }
        );
    }

    #[test]
    fn conversion_erreurs() {
        assert_eq!(
            FvError::from(CoreError::NotFound("a".into())),
            FvError::NotFound { name: "a".into() }
        );
        assert_eq!(
            FvError::from(CoreError::Backend(BackendError::AlreadyRunning)),
            FvError::AlreadyRunning
        );
        let e = FvError::from(CoreError::Config(ConfigError::InvalidName("../x".into())));
        assert!(matches!(e, FvError::InvalidConfig { ref message } if message.contains("../x")));
    }

    #[test]
    fn conversion_requete() {
        let r: CreateRequest = CreateVmRequest {
            name: "n".into(),
            iso_path: Some("/a.iso".into()),
            cpus: 2,
            memory_mib: 2048,
            disk_gib: 64,
            secure_boot: true,
            unattended: false,
            gpu3d: false,
            linux: None,
        }
        .into();
        assert_eq!(r.secure_boot, fv_core::SecureBootChoice::Auto);
        assert_eq!(r.iso, Some(PathBuf::from("/a.iso")));
        assert_eq!(r.cpus, Some(2));
    }

    #[test]
    fn conversion_requete_linux() {
        let r: CreateRequest = CreateVmRequest {
            name: "u".into(),
            iso_path: None,
            cpus: 2,
            memory_mib: 2048,
            disk_gib: 16,
            secure_boot: true,
            unattended: true,
            gpu3d: false,
            linux: Some(LinuxCreateRequest {
                distro: "kali".into(),
                image_path: Some("/c.img".into()),
                catalog_id: None,
                username: Some("louis".into()),
                password: Some("secret-x".into()),
                desktop: "default".into(),
                no_autologin: false,
                locale: None,
                timezone: None,
                keyboard: None,
                no_regional: true,
            }),
        }
        .into();
        let l = r.linux.unwrap();
        assert_eq!(
            l.desktop,
            fv_config::LinuxDesktop::Xfce,
            "Kali : Xfce par défaut"
        );
        assert_eq!(l.distro, fv_config::LinuxDistro::Kali);
        assert_eq!(l.image, Some(PathBuf::from("/c.img")));
        assert_eq!(l.password.unwrap().expose(), "secret-x");
        assert!(!r.unattended, "jamais d'installation Windows pour Linux");
        // Le mot de passe n'apparaît pas dans Debug.
        let d = format!(
            "{:?}",
            LinuxCreateRequest {
                distro: "x".into(),
                image_path: None,
                catalog_id: None,
                username: None,
                password: Some("secret-x".into()),
                desktop: String::new(),
                no_autologin: false,
                locale: None,
                timezone: None,
                keyboard: None,
                no_regional: true,
            }
        );
        assert!(!d.contains("secret-x"));
    }

    #[test]
    fn aller_retour_create_list_delete() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FV_HOME", dir.path());
        crate::tests::firmware_d_essai();
        let m = FvManager::new();
        assert!(m.list_vms().unwrap().is_empty());
        let info = m
            .create_vm(CreateVmRequest {
                name: "t".into(),
                iso_path: None,
                cpus: 1,
                memory_mib: 512,
                disk_gib: 1,
                secure_boot: false,
                unattended: false,
                gpu3d: false,
                linux: None,
            })
            .unwrap();
        assert_eq!(info.state, VmState::Stopped);
        assert_eq!(m.list_vms().unwrap().len(), 1);
        assert_eq!(m.vm_status("t".into()).unwrap(), VmState::Stopped);
        assert!(matches!(
            m.create_vm(CreateVmRequest {
                name: "t".into(),
                iso_path: None,
                cpus: 1,
                memory_mib: 512,
                disk_gib: 1,
                secure_boot: false,
                unattended: false,
                gpu3d: false,
                linux: None,
            }),
            Err(FvError::AlreadyExists { .. })
        ));
        m.delete_vm("t".into()).unwrap();
        assert!(m.list_vms().unwrap().is_empty());
        assert!(matches!(
            m.delete_vm("t".into()),
            Err(FvError::NotFound { .. })
        ));
    }

    #[test]
    fn instantanes_et_clone_a_froid() {
        use std::sync::Mutex;
        struct Rec(Mutex<Vec<String>>);
        impl ProgressListener for Rec {
            fn on_progress(&self, phase: String, _: Option<f64>) {
                self.0.lock().unwrap().push(phase);
            }
        }
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FV_HOME", dir.path());
        crate::tests::firmware_d_essai();
        let m = FvManager::new();
        m.create_vm(CreateVmRequest {
            name: "s".into(),
            iso_path: None,
            cpus: 1,
            memory_mib: 512,
            disk_gib: 1,
            secure_boot: false,
            unattended: false,
            gpu3d: false,
            linux: None,
        })
        .unwrap();
        assert!(m.list_snapshots("s".into()).unwrap().is_empty());
        let rec = Arc::new(Rec(Mutex::new(Vec::new())));
        let snap = m
            .take_snapshot("s".into(), "Départ".into(), "d".into(), Some(rec.clone()))
            .unwrap();
        assert!(!snap.is_live && snap.current && snap.disk_present);
        assert_eq!(snap.memory_mib, 512);
        assert!(rec.0.lock().unwrap().iter().any(|p| p.contains("disque")));
        assert!(matches!(
            m.take_snapshot("s".into(), "Départ".into(), String::new(), None),
            Err(FvError::InvalidConfig { .. })
        ));
        let r = m
            .restore_snapshot("s".into(), "Départ".into(), false, true, None)
            .unwrap();
        assert!(!r.resumed_memory && r.warning.is_none());
        let c = m
            .clone_vm(
                "s".into(),
                "s2".into(),
                crate::snapshot::CloneSettings {
                    keep_snapshots: true,
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        assert_eq!(c.name, "s2");
        assert_eq!(m.list_snapshots("s2".into()).unwrap().len(), 1);
        m.delete_snapshot("s".into(), snap.id).unwrap();
        assert!(m.list_snapshots("s".into()).unwrap().is_empty());
        assert!(matches!(
            m.delete_snapshot("s".into(), "x".into()),
            Err(FvError::Backend { .. })
        ));
    }

    #[test]
    fn erreurs_d_instantane() {
        assert!(matches!(
            FvError::from(CoreError::LiveUnsupported("x".into())),
            FvError::LiveSnapshotUnsupported { .. }
        ));
        assert!(matches!(
            FvError::from(CoreError::Unstable("x".into())),
            FvError::VmUnstable { .. }
        ));
        assert!(matches!(
            FvError::from(CoreError::MemoryNotRestorable("x".into())),
            FvError::MemoryNotRestorable { .. }
        ));
        assert!(matches!(
            FvError::from(CoreError::Busy("x".into())),
            FvError::Busy { .. }
        ));
    }

    #[test]
    fn limites_hote() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let l = FvManager::new().host_limits();
        assert!(l.cpus >= 1 && l.max_vm_memory_mib <= l.memory_mib);
    }

    #[test]
    fn reglages_d_ecran_20a() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FV_HOME", dir.path());
        crate::tests::firmware_d_essai();
        let m = FvManager::new();
        m.create_vm(CreateVmRequest {
            name: "e".into(),
            iso_path: None,
            cpus: 1,
            memory_mib: 512,
            disk_gib: 1,
            secure_boot: false,
            unattended: false,
            gpu3d: false,
            linux: None,
        })
        .unwrap();
        let v = m.list_vms().unwrap().remove(0);
        assert_eq!(
            (v.display_fixed_width, v.display_scale_percent),
            (None, None)
        );
        m.update_display(
            "e".into(),
            DisplayChange {
                resize: Some(DisplayResize::Fixed),
                width: Some(1366),
                height: Some(768),
                scale_percent: Some(125),
                auto_scale: false,
                retina: None,
            },
        )
        .unwrap();
        let v = m.list_vms().unwrap().remove(0);
        assert_eq!(v.display_resize, DisplayResize::Fixed);
        assert_eq!(
            (v.display_fixed_width, v.display_fixed_height),
            (Some(1360), Some(768))
        );
        assert_eq!(v.display_scale_percent, Some(125));
        let bad = DisplayChange {
            resize: None,
            width: Some(100),
            height: Some(100),
            scale_percent: None,
            auto_scale: false,
            retina: None,
        };
        assert!(m.update_display("e".into(), bad).is_err());
        assert!(normalize_resolution(1920, 1080).is_ok());
        assert!(normalize_resolution(9000, 9000).is_err());
        assert_eq!(common_resolutions().len(), 11);
        assert_eq!(guest_scales(), vec![100, 125, 150, 200]);
        assert_eq!(m.apply_display_live("e".into()).unwrap(), None);
    }
}
