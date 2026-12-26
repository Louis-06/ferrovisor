//! Façade haut niveau : créer, lister, démarrer, arrêter, supprimer des VM.

pub mod agent;
mod agent_update_lock;
mod auto_snapshot;
pub mod capture;
mod clone;
mod diagnostic;
mod fsutil;
pub mod gpu3d;
pub mod hardware;
pub mod install;
pub mod linux_install;
#[cfg(test)]
mod linux_tests;
pub mod logic;
pub mod network;
mod secureboot;
mod snapshot;
mod suspend;
#[cfg(test)]
mod testutil;
mod transfer;
pub mod tunnel;

pub use clone::CloneOptions;
pub use fv_backend::crash::UnexpectedStop;
pub use fv_backend::regional;
pub use fv_backend::{Progress, ProgressFn};
pub use fv_image::linuxinstall::{
    detect::{inspect as inspect_iso, IsoInfo},
    Arch as IsoArch, Installer,
};
pub use gpu3d::{Gpu3dEvent, Gpu3dOutcome, Gpu3dPhase, Gpu3dTimings};
pub use hardware::{GrowState, HardwareUpdate};
pub use install::{InstallEvent, InstallOutcome, InstallPhase};
pub use secureboot::{SbEnv, SecureBootChoice, SecureBootReport};
pub use snapshot::{
    RestoreOptions, RestoreOutcome, Snapshot, SnapshotEntry, SnapshotHardware, SnapshotKind,
    SnapshotOrigin,
};
pub use transfer::{inspect_export, ExportSummary, EXPORT_EXTENSION};

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fv_backend::{Backend, BackendError, RunningVm, VmState};
use fv_config::{ConfigError, HostInfo, VmBundle, VmConfig, BUNDLE_EXTENSION};
use serde::Serialize;
use tracing::{info, warn};

use fv_backend::remove_unattend;
use fv_backend::tools_media;
pub use fv_backend::tools_media::ToolsMediaStatus;
pub use fv_backend::{doctor, missing_tools_command, DoctorCheck};

/// Seuil d'occupation du disque en dessous duquel il est considéré vierge.
const AUTOKEY_DISK_THRESHOLD: u64 = 1024 * 1024 * 1024;
pub use fv_backend::sharing::SAMBA_MISSING;
pub use fv_backend::StartOptions;
pub use fv_config::{
    vms_root, DisplayFrontend, GpuMode, GuestLayout, GuestOs, KeyboardMode, ResizeMode,
};

/// État du média `cidata` (`Manager::cidata_status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CidataStatus {
    /// `cidata.iso` existe (branché au prochain démarrage).
    pub attached: bool,
    /// L'invité a annoncé sa première configuration terminée sans erreur.
    pub finished: bool,
    pub running: bool,
}

/// Méthode d'un arrêt propre (voir [`Manager::stop_via_agent`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopMethod {
    /// L'agent invité a éteint le système.
    Agent,
    /// Bouton d'alimentation ACPI.
    Acpi,
}

/// Erreurs de la façade.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("VM « {0} » introuvable")]
    NotFound(String),
    #[error("une VM nommée « {0} » existe déjà")]
    AlreadyExists(String),
    #[error("la VM « {0} » est en cours d'exécution ; arrêtez-la d'abord")]
    Running(String),
    #[error(
        "« {0} » est un modèle : il ne démarre pas. Créez une VM à partir de lui, ou \
         retransformez-le en VM"
    )]
    Template(String),
    /// Retour au 2D refusé : le pilote 3D est installé dans Windows (erreur 43 sinon).
    #[error(
        "le pilote 3D est installé dans Windows de « {0} » : désinstallez-le d'abord \
         (démarrez la VM en 3D, puis « fvctl agent {0} gpu-driver uninstall » ou le réglage \
         de l'app), sinon l'affichage échouera (erreur 43)"
    )]
    GpuDriverInstalled(String),
    /// 3D automatique : pile de rendu ou paquet du pilote absents, état incohérent.
    #[error("{0}")]
    Gpu3d(String),
    /// L'activation de la 3D coupe Secure Boot : à confirmer par l'utilisateur.
    #[error(
        "la 3D de « {0} » exige de couper Secure Boot : le pilote 3D n'est signé que par un \
         certificat de test, que Windows n'accepte qu'en mode test (filigrane « Mode test » sur \
         le bureau). Confirmez pour couper Secure Boot et activer la 3D"
    )]
    Gpu3dNeedsSecureBootOff(String),
    /// Installation automatique : fin non reconnue, éjection ou redémarrage impossible.
    #[error("{0}")]
    Install(String),
    /// Choix du moteur impossible : option que le moteur natif ne gère pas.
    #[error("{0}")]
    BackendChoice(String),
    /// VM de l'ancien moteur : démarrage et instantanés refusés.
    #[error("{0}")]
    LegacyEngine(String),
    /// Secure Boot : firmware, clés ou certificats Microsoft indisponibles ou invalides.
    #[error("Secure Boot : {0}")]
    SecureBoot(String),
    /// Réseaux virtuels (`fv-netd`, cartes des VM).
    #[error("réseau : {0}")]
    Network(String),
    /// Réglage d'écran refusé (résolution ou échelle hors bornes, mode incohérent).
    #[error("écran : {0}")]
    Display(String),
    /// Pause ou suspension refusée ou en échec ; ou opération interdite sur une VM suspendue.
    #[error("{0}")]
    Suspend(String),
    /// Appareil USB : branchement ou retrait refusé.
    #[error("{0}")]
    Usb(String),
    /// Mémoire, processeurs ou disque refusés.
    #[error("{0}")]
    Hardware(String),
    #[error("instantané « {0} » introuvable")]
    SnapshotNotFound(String),
    #[error("un instantané nommé « {0} » existe déjà")]
    SnapshotExists(String),
    #[error("nom d'instantané invalide : {0}")]
    InvalidSnapshotName(String),
    #[error("{0}")]
    Transfer(String),
    #[error("{0}")]
    Share(String),
    /// Refus ou échec propre : l'état de la VM est resté intact.
    #[error("{0}")]
    Snapshot(String),
    /// L'instantané à chaud est impossible avec cette VM (appareil non migrable) : proposer
    /// « Arrêter Windows et prendre l'instantané ».
    #[error("{0}")]
    LiveUnsupported(String),
    /// Une restauration à chaud a échoué : la VM est dans un état incohérent, à arrêter.
    #[error("{0}")]
    Unstable(String),
    /// La mémoire d'un instantané à chaud ne peut pas être rechargée (matériel changé, média
    /// des outils absent, chargement en échec) : rien n'a été modifié ; seule la restauration
    /// explicite « disque seul » (Windows redémarre comme après une coupure de courant) reste.
    #[error("{0}")]
    MemoryNotRestorable(String),
    #[error("une autre opération est déjà en cours sur la VM « {0} »")]
    Busy(String),
    #[error("image ISO invalide ({path}) : {reason}")]
    InvalidIso { path: PathBuf, reason: String },
    #[error("{context} : {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
    /// Catalogue d'images cloud : téléchargement, somme, extraction.
    #[error(transparent)]
    Image(#[from] fv_catalog::CatalogError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Backend(#[from] BackendError),
}

/// Mot de passe en mémoire seulement : `Debug` ne l'affiche jamais (journaux, traces).
#[derive(Clone, Default)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// Création d'une VM Linux (étape 16a) : distribution et premier démarrage.
#[derive(Debug, Clone, Default)]
pub struct LinuxCreate {
    pub distro: fv_config::LinuxDistro,
    /// Image disque cloud (qcow2 ou brut) : convertie en disque brut dans le bundle, configurée
    /// au premier démarrage par un média cloud-init `cidata`. Sans image : installation par ISO.
    pub image: Option<PathBuf>,
    /// Image du catalogue (`ubuntu-26.04`, voir `fv_catalog`), déjà dans le cache (`fetch_image`) :
    /// sa somme est vérifiée avant usage ; la distribution, le groupe administrateur et la
    /// taille minimale du disque viennent du catalogue. Exclusif avec `image`.
    pub catalog: Option<String>,
    /// Compte créé par cloud-init (obligatoire avec `image` ou `catalog`).
    pub username: Option<String>,
    /// Mot de passe du compte (obligatoire avec `image`) : seul son hachage est écrit, dans le
    /// média `cidata` du bundle ; jamais dans `config.json`.
    pub password: Option<Secret>,
    /// Bureau graphique installé au premier démarrage (image cloud uniquement ; défaut : aucun).
    pub desktop: fv_config::LinuxDesktop,
    /// Pas d'ouverture de session automatique du compte (défaut : ouverture automatique, pour que
    /// la VM affiche son bureau dès le démarrage).
    pub no_autologin: bool,
    /// Langue, fuseau horaire et clavier de l'invité (étape 16e) : `None` = ceux de l'image ;
    /// `fvctl` et l'app y mettent par défaut ceux du Mac ([`regional::detect_host`]).
    pub regional: Option<fv_agent_proto::regional::Regional>,
}

/// Disposition de clavier des bureaux installés à la création (clavier français du Mac).
pub const DESKTOP_KEYBOARD: &str = "fr";

/// Paramètres de création d'une VM (les `None` prennent les valeurs par défaut).
#[derive(Debug, Clone, Default)]
pub struct CreateRequest {
    pub name: String,
    pub iso: Option<PathBuf>,
    pub cpus: Option<u32>,
    pub memory_mib: Option<u64>,
    pub disk_gib: Option<u64>,
    /// Firmware et Secure Boot de la nouvelle VM (défaut : firmware de Homebrew, sans Secure Boot).
    pub secure_boot: SecureBootChoice,
    /// N'attache aucun disque à une VM native (VM jetable de `fvctl native-smoke`, qui démarre le
    /// firmware « shell » : il ne sait pas démarrer avec un disque).
    pub no_disk: bool,
    /// Installation entièrement automatique (voir `VmConfig::unattended`) ; exige une ISO.
    pub unattended: bool,
    /// Windows : 3D activée toute seule une fois Windows installé (voir
    /// `DisplayConfig::gpu3d_after_install`). Ignoré pour Linux ; l'appelant vérifie avant que la 3D est
    /// possible avec Secure Boot ([`gpu3d::default_on`]).
    pub gpu3d: bool,
    /// VM Linux (sinon : Windows 11 ARM).
    pub linux: Option<LinuxCreate>,
}

/// Options de création que le moteur natif ne peut pas honorer sur cette machine. Vérifié dans le
/// code ; la création est **refusée** (jamais de repli sur un autre moteur) avec ces raisons.
///
/// Secure Boot n'en est plus une depuis la phase 13 : l'enrôlement des clés écrit `efi-vars.fd`,
/// que le natif passe en `--vars` au firmware Ferrovisor.
///
/// L'image ISO d'installation n'en est plus une depuis la phase 12 (lecteur de CD-ROM AHCI, média
/// `autounattend` et média des outils, voir `docs/phase-12.md`), sauf si le firmware installé est
/// antérieur à cette pile.
pub fn native_blockers(req: &CreateRequest) -> Vec<String> {
    native_blockers_with(req, native_firmware_reads_cdrom())
}

/// Le firmware de production du moteur natif sait-il lire l'ISO (pile AHCI, phase 12) ?
pub fn native_firmware_reads_cdrom() -> bool {
    fv_backend::native::native_firmware_dir_for(true)
        .is_some_and(|dir| fv_backend::native::firmware_has_cdrom(&dir))
}

/// [`native_blockers`] avec l'état du firmware donné (testable sans dépendre de la machine).
pub fn native_blockers_with(req: &CreateRequest, firmware_reads_cdrom: bool) -> Vec<String> {
    let mut v = Vec::new();
    // L'ISO demande un firmware natif avec la pile AHCI (phase 12) ; sans lui la VM serait
    // refusée au démarrage.
    let needs_cdrom = req.iso.is_some() || req.linux.as_ref().is_some_and(|l| l.image.is_some());
    if needs_cdrom && !firmware_reads_cdrom {
        v.push(
            "installation depuis l'ISO : le firmware du moteur natif n'a pas encore le lecteur \
             de CD-ROM (reconstruisez-le avec scripts/build-firmware.sh)"
                .to_string(),
        );
    }
    v
}

/// Refuse la création si le moteur natif ne peut pas honorer la demande (voir [`native_blockers`]).
fn check_native_blockers(req: &CreateRequest, firmware_reads_cdrom: bool) -> Result<(), CoreError> {
    let blockers = native_blockers_with(req, firmware_reads_cdrom);
    if blockers.is_empty() {
        return Ok(());
    }
    Err(CoreError::BackendChoice(format!(
        "le moteur natif ne gère pas cette combinaison : {}.",
        blockers.join(" ; ")
    )))
}

/// Modification des réglages d'écran (étape 20a) ; `None` : champ inchangé.
#[derive(Debug, Clone, Default)]
pub struct DisplayUpdate {
    pub mode: Option<ResizeMode>,
    /// Résolution imposée (largeur, hauteur) ; ajustée et bornée par [`fv_config::Resolution::normalize`].
    pub resolution: Option<(u32, u32)>,
    /// Échelle de l'invité : `Some(None)` = automatique.
    pub scale_percent: Option<Option<u32>>,
    pub retina: Option<bool>,
    /// Refuse le mode fixe sans aucune résolution connue (CLI ; l'app en propose toujours une).
    pub require_resolution: bool,
}

/// Une VM, sa configuration, son emplacement et son état.
#[derive(Debug, Clone, Serialize)]
pub struct VmInfo {
    pub config: VmConfig,
    pub path: PathBuf,
    pub state: VmState,
    /// Étape de l'installation automatique de Windows (`none` hors installation).
    pub install: InstallPhase,
    /// Texte de progression de l'installation (Linux : étape, durée ; Windows : phase).
    pub install_detail: Option<String>,
    /// Étape de l'activation/désactivation automatique de la 3D (`none` hors opération).
    pub gpu3d: Gpu3dPhase,
    /// Extension de la partition du système après l'agrandissement du disque.
    pub disk_grow: GrowState,
    /// VM figée (elle tourne, mais l'invité ne s'exécute pas).
    pub paused: bool,
    /// Figée par le moteur : le disque du Mac est plein.
    pub disk_full: bool,
    /// VM éteinte dont la mémoire est enregistrée : le prochain démarrage la reprend.
    pub suspended: bool,
    /// La VM s'est arrêtée de façon inattendue pendant sa dernière séance (plantage du moteur) :
    /// dernière ligne d'erreur et journal. `None` : en marche, arrêt demandé ou extinction normale.
    pub unexpected_stop: Option<UnexpectedStop>,
}

/// Résultat d'un changement de dossier partagé.
#[derive(Debug, Clone, Serialize)]
pub struct ShareChange {
    pub info: VmInfo,
    /// La VM tourne sans la redirection SMB du moteur : le partage ne sera actif qu'après un
    /// redémarrage de la VM (la ligne de commande du moteur ne change pas à chaud).
    pub restart_needed: bool,
    /// Le serveur SMB de la VM est introuvable (Samba : `brew install samba` ; Rust : `fv-smbd`).
    pub samba_missing: bool,
}

/// État du partage d'une VM.
#[derive(Debug, Clone, Serialize)]
pub struct ShareState {
    /// Un serveur SMB est disponible pour cette VM (`fv-smbd` ou Samba, selon le réglage).
    pub samba_installed: bool,
    /// Serveur SMB de la VM : `rust`, `samba` ou `none` (virtio-fs).
    pub server: String,
    pub folders: Vec<fv_config::SharedFolder>,
    pub drive_letter: char,
    /// Le moteur a été lancé avec la redirection SMB (VM en marche).
    pub forwarded: bool,
    /// Le moteur tourne avec virtio-fs (VM Linux) : pas de Samba pour cette VM.
    #[serde(default)]
    pub virtiofs: bool,
    pub running: bool,
}

/// Crée un disque brut creux de `gib` Gio (échoue s'il existe : ne jamais écraser un disque).
fn create_sparse_raw_disk(path: &Path, gib: u64) -> Result<(), CoreError> {
    let io = |context: String, source| CoreError::Io { context, source };
    let f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| io(format!("création du disque {}", path.display()), e))?;
    f.set_len(gib * 1024 * 1024 * 1024)
        .map_err(|e| io(format!("dimensionnement du disque {}", path.display()), e))
}

/// Image cloud prête à être installée : source, média `cidata` déjà construit (hachage compris).
struct CloudSetup {
    image: PathBuf,
    cidata: Vec<u8>,
    /// Image dans une archive `tar.xz` (Kali) : nom du membre à extraire.
    archive_member: Option<&'static str>,
}

fn image_err(e: fv_image::ImageError) -> CoreError {
    CoreError::InvalidIso {
        path: PathBuf::new(),
        reason: e.to_string(),
    }
}

fn prepare_cloud_image(
    image: &Path,
    username: Option<&str>,
    password: Option<&Secret>,
    distro: fv_config::LinuxDistro,
    config: &VmConfig,
    entry: Option<&fv_catalog::Entry>,
    (desktop, autologin, regional): (
        fv_config::LinuxDesktop,
        bool,
        Option<fv_agent_proto::regional::Regional>,
    ),
) -> Result<CloudSetup, CoreError> {
    let abs = fs::canonicalize(image).map_err(|e| CoreError::InvalidIso {
        path: image.to_path_buf(),
        reason: e.to_string(),
    })?;
    if !abs.is_file() {
        return Err(CoreError::InvalidIso {
            path: image.to_path_buf(),
            reason: "n'est pas un fichier".into(),
        });
    }
    let missing = |what: &str| CoreError::InvalidIso {
        path: image.to_path_buf(),
        reason: format!("une image cloud exige {what} (compte créé au premier démarrage)"),
    };
    let username = username.ok_or_else(|| missing("un nom d'utilisateur (--user)"))?;
    let password = password.ok_or_else(|| missing("un mot de passe"))?;
    fv_image::cloudinit::validate_username(username).map_err(image_err)?;
    fv_image::cloudinit::validate_password(password.expose()).map_err(image_err)?;
    let hash = fv_image::crypt::hash_password(password.expose());
    if let Some(e) = entry {
        if username == e.default_user {
            return Err(CoreError::InvalidIso {
                path: image.to_path_buf(),
                reason: format!(
                    "le compte « {username} » est celui que l'image {} crée elle-même : choisissez \
                     un autre nom",
                    e.name
                ),
            });
        }
    }
    let groups: &[&str] = match (entry, distro) {
        (Some(e), _) => e.admin_groups,
        (None, fv_config::LinuxDistro::Fedora) => &["wheel"],
        (None, _) => &["sudo", "adm"],
    };
    let hostname = fv_image::cloudinit::sanitize_hostname(&config.name);
    let instance = fv_image::cloudinit::new_instance_id();
    // Agent Linux embarqué dans le média `cidata` : installé hors ligne au premier démarrage.
    let agent = fv_backend::tools_media::find_linux_agent().and_then(|p| match fs::read(&p) {
        Ok(b) => Some(b),
        Err(e) => {
            tracing::warn!(path = %p.display(), "agent Linux illisible : {e}");
            None
        }
    });
    if agent.is_none() {
        tracing::warn!(
            "agent Linux introuvable (FV_AGENT_LINUX, Resources, guest ; scripts/build-guest-linux.sh) : \
             la VM sera créée sans agent"
        );
    }
    if desktop.key().is_some() && agent.is_none() {
        return Err(CoreError::InvalidIso {
            path: image.to_path_buf(),
            reason: "un bureau est installé par l'agent Linux, introuvable (FV_AGENT_LINUX, \
                     Resources, guest ; scripts/build-guest-linux.sh)"
                .into(),
        });
    }
    let cidata = fv_image::cloudinit::build_iso(&fv_image::cloudinit::CloudInit {
        instance_id: &instance,
        hostname: &hostname,
        username,
        password_hash: &hash,
        groups,
        agent: agent.as_deref(),
        desktop: desktop.key().map(|kind| fv_image::cloudinit::DesktopSeed {
            kind,
            keyboard: DESKTOP_KEYBOARD,
            autologin,
        }),
        regional: regional.as_ref(),
    })
    .map_err(image_err)?;
    let archive_member = match entry.map(|e| e.format) {
        Some(fv_catalog::Format::TarXzRaw { member }) => Some(member),
        _ => None,
    };
    Ok(CloudSetup {
        image: abs,
        cidata,
        archive_member,
    })
}

/// Installation automatique Linux prête à être écrite dans le bundle.
struct LinuxUnattended {
    installer: fv_image::linuxinstall::Installer,
    /// `answers.iso` complet (contient le hachage du mot de passe).
    answers: Vec<u8>,
    state: linux_install::LinuxInstallState,
}

/// Écrit un fichier lisible par le seul propriétaire (0600).
fn write_private(path: &Path, data: &[u8]) -> Result<(), CoreError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let io = |source| CoreError::Io {
        context: format!("écriture de {}", path.display()),
        source,
    };
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(io)?;
    f.write_all(data).map_err(io)?;
    f.sync_all().map_err(io)
}

/// Reconnaît l'ISO, valide le compte et construit le média d'amorçage et de réponses.
fn prepare_linux_unattended(
    iso: &Path,
    l: &LinuxCreate,
    config: &VmConfig,
) -> Result<LinuxUnattended, CoreError> {
    use fv_image::linuxinstall::{answers::Plan, detect, media};
    let abs = fs::canonicalize(iso).map_err(|e| CoreError::InvalidIso {
        path: iso.to_path_buf(),
        reason: e.to_string(),
    })?;
    let bad = |reason: String| CoreError::InvalidIso {
        path: iso.to_path_buf(),
        reason,
    };
    let mut reader = fv_image::isoread::IsoReader::open(&abs).map_err(image_err)?;
    let info = detect::inspect_reader(&mut reader);
    let installer = match (info.installer, info.supported()) {
        (Some(i), true) => i,
        _ => return Err(bad(info.message())),
    };
    let username = l.username.as_deref().ok_or_else(|| {
        bad("l'installation automatique exige un nom d'utilisateur (--user)".into())
    })?;
    let password = l
        .password
        .as_ref()
        .ok_or_else(|| bad("l'installation automatique exige un mot de passe".into()))?;
    fv_image::cloudinit::validate_username(username).map_err(image_err)?;
    fv_image::cloudinit::validate_password(password.expose()).map_err(image_err)?;
    let hash = fv_image::crypt::hash_password(password.expose());
    let agent = fv_backend::tools_media::find_linux_agent()
        .ok_or_else(|| {
            bad("agent Linux introuvable (FV_AGENT_LINUX, Resources, guest ; scripts/build-guest-linux.sh) : \
                 l'installation automatique l'installe dans le système"
                .into())
        })
        .and_then(|p| fs::read(&p).map_err(|e| bad(format!("agent Linux illisible : {e}"))))?;
    let regional = l
        .regional
        .clone()
        .unwrap_or_else(fv_agent_proto::regional::fallback);
    let hostname = fv_image::cloudinit::sanitize_hostname(&config.name);
    let plan = Plan {
        installer,
        hostname: &hostname,
        username,
        password_hash: &hash,
        regional: &regional,
        desktop: l
            .desktop
            .key()
            .map(|kind| fv_image::cloudinit::DesktopSeed {
                kind,
                keyboard: DESKTOP_KEYBOARD,
                autologin: !l.no_autologin,
            }),
        agent: true,
        iso_label: &info.label,
    };
    let efi = detect::collect_efi(&mut reader).map_err(image_err)?;
    let answers = media::build(&plan, &info, &efi, Some(&agent)).map_err(image_err)?;
    Ok(LinuxUnattended {
        installer,
        answers,
        state: linux_install::LinuxInstallState::new(installer.key(), &info.description),
    })
}

fn install_cloud_disk(bundle: &VmBundle, c: &CloudSetup, disk_gib: u64) -> Result<(), CoreError> {
    let want = disk_gib * 1024 * 1024 * 1024;
    let dst = bundle.raw_disk_path();
    if let Some(member) = c.archive_member {
        // Archive tar.xz (Kali) : image brute extraite en Rust, restée creuse.
        let cancel = std::sync::atomic::AtomicBool::new(false);
        fv_catalog::tarxz::extract_member(&c.image, member, &dst, &cancel, &mut |_, _| {})?;
        let f = fs::OpenOptions::new()
            .write(true)
            .open(&dst)
            .map_err(|e| CoreError::Io {
                context: "ouverture du disque".into(),
                source: e,
            })?;
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if len < want {
            f.set_len(want).map_err(|e| CoreError::Io {
                context: "agrandissement du disque".into(),
                source: e,
            })?;
        }
    } else if fv_image::qcow2::is_qcow2(&c.image) {
        fv_image::qcow2::convert_to_raw(&c.image, &dst, want).map_err(image_err)?;
    } else {
        // Image brute : copie (clone APFS quand c'est possible), puis agrandissement.
        fs::copy(&c.image, &dst).map_err(|e| CoreError::Io {
            context: format!("copie de {}", c.image.display()),
            source: e,
        })?;
        let f = fs::OpenOptions::new()
            .write(true)
            .open(&dst)
            .map_err(|e| CoreError::Io {
                context: "ouverture du disque".into(),
                source: e,
            })?;
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if len < want {
            f.set_len(want).map_err(|e| CoreError::Io {
                context: "agrandissement du disque".into(),
                source: e,
            })?;
        }
    }
    fs::write(bundle.cidata_iso(), &c.cidata).map_err(|e| CoreError::Io {
        context: "écriture du média cidata".into(),
        source: e,
    })
}

/// Un serveur SMB est-il disponible (`fv-smbd` de Ferrovisor, ou Samba de Homebrew) ?
pub fn share_tools_present() -> bool {
    fv_backend::sharing::smbd_rust_binary().is_some()
        || fv_backend::sharing::SambaTools::locate().is_some()
}

/// Écrase de zéros puis supprime un fichier contenant un hachage (média `cidata`, média de
/// réponses). Renvoie `true` si le fichier a disparu. Au mieux sur APFS (copie sur écriture).
pub(crate) fn wipe_and_remove(path: &Path) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    // Un lien n'est jamais suivi : seul le lien est supprimé, pas ce qu'il désigne.
    let opened = fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .and_then(|m| {
            let f = fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)
                .ok()?;
            Some((f, m.len()))
        });
    if let Some((f, len)) = opened {
        {
            use std::io::Write;
            let mut w = std::io::BufWriter::new(f);
            let zeros = [0u8; 65536];
            let mut left = len;
            while left > 0 {
                let n = left.min(zeros.len() as u64) as usize;
                if w.write_all(&zeros[..n]).is_err() {
                    break;
                }
                left -= n as u64;
            }
            let _ = w.flush();
            let _ = w.get_ref().sync_all();
        }
    }
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Gestionnaire de VM.
pub struct Manager {
    root: PathBuf,
    backend: Box<dyn Backend>,
    host: HostInfo,
    sb: SbEnv,
    /// Cache des images cloud du catalogue (`<données>/images`).
    images: fv_catalog::Cache,
}

fn share_index(s: &fv_config::SharingConfig, share: &str) -> Result<usize, CoreError> {
    s.folders
        .iter()
        .position(|f| f.name == share)
        .ok_or_else(|| CoreError::Share(format!("aucun dossier partagé nommé « {share} »")))
}

impl Manager {
    /// Gestionnaire par défaut : dossier `vms_root()` et moteur natif.
    pub fn new() -> Self {
        Self::with_backend(vms_root(), Box::new(fv_backend::NativeBackend::new()))
    }

    /// Gestionnaire avec racine et backend explicites.
    pub fn with_backend(root: PathBuf, backend: Box<dyn Backend>) -> Self {
        Self {
            root,
            backend,
            host: HostInfo::detect(),
            sb: SbEnv::default(),
            images: fv_catalog::Cache::default_location(),
        }
    }

    /// Remplace le cache des images cloud (tests).
    pub fn with_image_cache(mut self, cache: fv_catalog::Cache) -> Self {
        self.images = cache;
        self
    }

    /// Cache des images cloud du catalogue.
    pub fn image_cache(&self) -> &fv_catalog::Cache {
        &self.images
    }

    /// Télécharge l'image disque d'une nouvelle version de l'app, vérifiée, dans `updates`.
    pub fn fetch_update(
        &self,
        release: &fv_catalog::release::NewRelease,
        opts: &fv_catalog::FetchOptions<'_>,
    ) -> Result<PathBuf, CoreError> {
        let cache = fv_catalog::Cache::new(self.data_root().join("updates"));
        Ok(fv_catalog::release::download(release, &cache, opts)?)
    }

    /// Le catalogue avec l'état de chaque image dans le cache.
    pub fn images(&self) -> Vec<(&'static fv_catalog::Entry, fv_catalog::CacheState)> {
        fv_catalog::entries()
            .iter()
            .map(|e| (e, self.images.state(e)))
            .collect()
    }

    fn catalog_entry(id: &str) -> Result<&'static fv_catalog::Entry, CoreError> {
        fv_catalog::find(id).ok_or_else(|| fv_catalog::CatalogError::Unknown(id.into()).into())
    }

    /// Télécharge (ou reprend) l'image `id` dans le cache, vérifiée. Long : hors du fil principal.
    pub fn fetch_image(
        &self,
        id: &str,
        opts: &fv_catalog::FetchOptions<'_>,
    ) -> Result<PathBuf, CoreError> {
        Ok(fv_catalog::fetch(
            Self::catalog_entry(id)?,
            &self.images,
            opts,
        )?)
    }

    /// Relit l'image du cache et compare sa somme à celle du catalogue.
    pub fn verify_image(
        &self,
        id: &str,
        cancel: &std::sync::atomic::AtomicBool,
        progress: &dyn Fn(&fv_catalog::Progress),
    ) -> Result<(), CoreError> {
        Ok(self
            .images
            .verify(Self::catalog_entry(id)?, cancel, progress)?)
    }

    /// Retire l'image du cache ; renvoie la place libérée.
    pub fn remove_image(&self, id: &str) -> Result<u64, CoreError> {
        Ok(self.images.remove(Self::catalog_entry(id)?)?)
    }

    /// Image du catalogue demandée par `req.linux.catalog` : présente dans le cache, somme
    /// vérifiée ; renseigne `image` et la distribution.
    fn resolve_catalog_image(
        &self,
        req: &mut CreateRequest,
    ) -> Result<Option<&'static fv_catalog::Entry>, CoreError> {
        let Some(l) = req.linux.as_mut() else {
            return Ok(None);
        };
        let Some(id) = l.catalog.clone() else {
            return Ok(None);
        };
        let bad = |reason: String| CoreError::InvalidIso {
            path: PathBuf::new(),
            reason,
        };
        if l.image.is_some() || req.iso.is_some() {
            return Err(bad("une image du catalogue exclut --image et --iso".into()));
        }
        let e = Self::catalog_entry(&id)?;
        match self.images.state(e) {
            fv_catalog::CacheState::Present { .. } => {}
            fv_catalog::CacheState::Absent | fv_catalog::CacheState::Partial { .. } => {
                return Err(bad(format!(
                    "l'image {} n'est pas dans le cache : téléchargez-la d'abord (fvctl images pull {})",
                    e.name, e.id
                )));
            }
            fv_catalog::CacheState::WrongSize { bytes } => {
                return Err(bad(format!(
                    "l'image {} du cache a une taille inattendue ({bytes} octets) : supprimez-la \
                     (fvctl images remove {})",
                    e.name, e.id
                )));
            }
        }
        self.images
            .verify(e, &std::sync::atomic::AtomicBool::new(false), &|_| {})?;
        l.image = Some(self.images.path_of(e));
        l.distro = e.distro;
        Ok(Some(e))
    }

    /// Remplace l'environnement Secure Boot (clés, firmware, certificats Microsoft) : tests.
    pub fn with_secure_boot_env(mut self, sb: SbEnv) -> Self {
        self.sb = sb;
        self
    }

    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    fn bundle(&self, name: &str) -> Result<VmBundle, CoreError> {
        Ok(VmBundle::named(&self.root, name)?)
    }

    /// `path` est-il le dossier que désigne le nom `name` ? Comparaison par fichier, et non par
    /// texte : APFS ne distingue ni la casse ni la forme Unicode des accents.
    fn is_bundle_of(&self, path: &Path, name: &str) -> bool {
        use std::os::unix::fs::MetadataExt;
        let id = |p: &Path| fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
        self.bundle(name)
            .is_ok_and(|b| id(b.root()).is_some_and(|i| Some(i) == id(path)))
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
        let install = install::phase_of(&config, &bundle, &state);
        let gpu3d = gpu3d::phase_of(&config, &bundle, &state);
        let unexpected_stop = (state == VmState::Stopped)
            .then(|| fv_backend::crash::unexpected_stop(&bundle))
            .flatten();
        let paused = suspend::is_paused(&bundle, &state);
        Ok(VmInfo {
            config: config.clone(),
            path: bundle.root().to_path_buf(),
            state,
            install_detail: install.label_for(&config, &bundle),
            install,
            gpu3d,
            disk_grow: hardware::grow_state(&bundle),
            paused,
            disk_full: paused && suspend::paused_by_full_disk(&bundle),
            suspended: suspend::suspended_id(&bundle).is_some(),
            unexpected_stop,
        })
    }

    /// Diagnostic des outils de l'hôte : moteur natif, firmware, `swtpm`, `smbd`, et la pile 3D si
    /// une VM l'utilise. Les VM de l'ancien moteur sont comptées.
    pub fn doctor(&self) -> Vec<DoctorCheck> {
        let vms = self.list().unwrap_or_default();
        let ctx = fv_backend::DoctorContext {
            legacy_vms: vms
                .iter()
                .filter(|v| v.config.backend == fv_config::BackendKind::Qemu)
                .count(),
            uses_3d: vms
                .iter()
                .any(|v| v.config.display.gpu == fv_config::GpuMode::Virgl),
        };
        fv_backend::doctor_with(&ctx)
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
                // Les actions retrouvent une VM par son nom : un dossier copié ou renommé à la main,
                // dont la configuration porte le nom d'une autre VM, agirait sur cette autre VM.
                Ok(info) if !self.is_bundle_of(&path, &info.config.name) => warn!(
                    path = %path.display(),
                    name = %info.config.name,
                    "bundle ignoré : le nom de la VM ne correspond pas au dossier"
                ),
                Ok(info) => vms.push(info),
                Err(e) => warn!(path = %path.display(), %e, "bundle ignoré"),
            }
        }
        vms.sort_by(|a, b| a.config.name.cmp(&b.config.name));
        Ok(vms)
    }

    /// Crée une VM (bundle, configuration, disque, variables UEFI).
    pub fn create(&self, mut req: CreateRequest) -> Result<VmInfo, CoreError> {
        fv_config::validate_new_name(&req.name)?;
        if let Some(m) = req.memory_mib {
            crate::hardware::check_min_memory(m)?;
        }
        // Image du catalogue : retrouvée dans le cache et vérifiée avant tout effet de bord.
        let catalog_entry = self.resolve_catalog_image(&mut req)?;
        // Refus d'une combinaison impossible, avant tout effet de bord. Les tests du crate ne
        // dépendent pas du firmware installé sur la machine.
        check_native_blockers(&req, cfg!(test) || native_firmware_reads_cdrom())?;
        let mut config = match &req.linux {
            None => VmConfig::new(&req.name),
            Some(l) => {
                if l.image.is_some() && req.iso.is_some() {
                    return Err(CoreError::InvalidIso {
                        path: req.iso.clone().unwrap_or_default(),
                        reason: "une VM Linux se crée depuis une ISO (--iso) ou une image cloud \
                                 (--image), pas les deux"
                            .into(),
                    });
                }
                VmConfig::new_linux(
                    &req.name,
                    fv_config::LinuxConfig {
                        distro: l.distro,
                        source: if l.image.is_some() {
                            fv_config::LinuxSource::CloudImage
                        } else {
                            fv_config::LinuxSource::Iso
                        },
                        username: l.image.as_ref().and(l.username.clone()),
                        desktop: l.desktop,
                    },
                )
            }
        };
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
        // Réseau : les nouvelles VM passent par `fv-netd`, réseau « partage » (NAT, DHCP, DNS) ;
        // les VM créées avant l'étape 15a gardent le mode `user` historique.
        config.network.adapters = vec![fv_config::NetAdapter::new(fv_config::DEFAULT_NETWORK)];
        if req.unattended
            && config.is_linux()
            && (req.iso.is_none() || req.linux.as_ref().is_some_and(|l| l.image.is_some()))
        {
            return Err(CoreError::InvalidIso {
                path: PathBuf::new(),
                reason: "--unattended pour Linux exige une ISO d'installateur (--iso) ; une \
                         image cloud se configure déjà seule (cloud-init)"
                    .into(),
            });
        }
        if req.unattended {
            if config.install_iso.is_none() {
                return Err(CoreError::InvalidIso {
                    path: PathBuf::new(),
                    reason: "--unattended exige une image ISO d'installation (--iso)".into(),
                });
            }
            config.unattended = true;
        }
        config.validate_with(&self.host)?;
        if let Some(e) = catalog_entry {
            if config.disk_gib < e.min_disk_gib {
                return Err(CoreError::InvalidIso {
                    path: PathBuf::new(),
                    reason: format!(
                        "l'image {} exige un disque d'au moins {} Gio (demandé : {} Gio)",
                        e.name, e.min_disk_gib, config.disk_gib
                    ),
                });
            }
        }
        if let Some(l) = req.linux.as_ref().filter(|l| l.desktop.key().is_some()) {
            let bad = |reason: String| CoreError::InvalidIso {
                path: PathBuf::new(),
                reason,
            };
            if l.image.is_none() && !req.unattended {
                return Err(bad(
                    "un bureau s'installe par cloud-init ou par l'installation automatique : il \
                     exige une image cloud (--cloud ou --image) ou --unattended avec une ISO"
                        .into(),
                ));
            }
            if !req.unattended && l.desktop != l.distro.default_desktop() {
                return Err(bad(format!(
                    "le bureau {} n'est pas proposé pour {} (bureau par défaut : {})",
                    l.desktop.label(),
                    l.distro.label(),
                    l.distro.default_desktop().label()
                )));
            }
            if config.disk_gib < fv_config::DESKTOP_MIN_DISK_GIB {
                return Err(bad(format!(
                    "un bureau demande un disque d'au moins {} Gio (demandé : {} Gio)",
                    fv_config::DESKTOP_MIN_DISK_GIB,
                    config.disk_gib
                )));
            }
            if config.memory_mib < fv_config::DESKTOP_MIN_MEMORY_MIB {
                return Err(bad(format!(
                    "un bureau demande au moins {} Mio de mémoire, 4096 conseillés (demandé : {} Mio)",
                    fv_config::DESKTOP_MIN_MEMORY_MIB,
                    config.memory_mib
                )));
            }
        }
        // Image cloud : compte et mot de passe vérifiés avant tout effet de bord ; le hachage est
        // calculé ici (le mot de passe ne va pas plus loin).
        let cloud = match &req.linux {
            Some(LinuxCreate {
                image: Some(image),
                username,
                password,
                distro,
                desktop,
                no_autologin,
                regional,
                ..
            }) => Some(prepare_cloud_image(
                image,
                username.as_deref(),
                password.as_ref(),
                *distro,
                &config,
                catalog_entry,
                (*desktop, !*no_autologin, regional.clone()),
            )?),
            _ => None,
        };

        // Installation automatique depuis une ISO Linux : reconnaissance, réponses et média
        // d'amorçage construits avant tout effet de bord.
        let mut eff_distro = req.linux.as_ref().map(|l| l.distro);
        let unattended_linux = match (&req.linux, req.unattended, &req.iso) {
            (Some(l), true, Some(iso)) => {
                let u = prepare_linux_unattended(iso, l, &config)?;
                let d = fv_config::LinuxDistro::parse(u.installer.key())
                    .unwrap_or(fv_config::LinuxDistro::Other);
                eff_distro = Some(d);
                if let Some(lc) = config.linux.as_mut() {
                    lc.distro = d;
                    lc.username = l.username.clone();
                    if l.desktop != d.default_desktop() {
                        lc.desktop = l.desktop;
                    }
                }
                Some(u)
            }
            _ => None,
        };

        let bundle = self.bundle(&config.name)?;
        if bundle.root().exists() {
            return Err(CoreError::AlreadyExists(config.name));
        }
        fs::create_dir_all(&self.root).map_err(|e| CoreError::Io {
            context: format!("création de {}", self.root.display()),
            source: e,
        })?;
        config.backend = fv_config::BackendKind::Native;
        config.display.gpu3d_after_install = req.gpu3d && config.is_windows();
        // Secure Boot : décidé et préparé AVANT de créer le bundle (réseau, clés), pour les deux
        // moteurs : `efi-vars.fd` enrôlé est écrit ici, avant `prepare`, qui ne copie le modèle de
        // variables du firmware que si le fichier n'existe pas (l'enrôlement n'est jamais écrasé).
        // Linux : les ISO et images de distributions sans shim signé (Alpine, inconnues) ne
        // démarrent pas avec Secure Boot ; `auto` y reste donc sans.
        let sb_choice = match (&req.linux, req.secure_boot) {
            (Some(_), SecureBootChoice::Auto)
                if matches!(
                    eff_distro,
                    Some(
                        fv_config::LinuxDistro::Alpine
                            | fv_config::LinuxDistro::Other
                            | fv_config::LinuxDistro::Kali
                    )
                ) || catalog_entry.is_some_and(|e| !e.secure_boot) =>
            {
                SecureBootChoice::Off
            }
            (_, c) => c,
        };
        let prepared = self.prepare_new_vm_secure_boot(sb_choice)?;
        if let Some(p) = &prepared {
            config.firmware = fv_config::FirmwareConfig {
                ferrovisor: true,
                secure_boot: p.enroll.is_some(),
            };
        }
        // Construite à l'écart puis publiée d'un coup : elle n'apparaît, et ne peut démarrer, qu'une fois
        // complète ; une création coupée net ne laisse pas de VM sans disque.
        let dest = bundle;
        let building = clone::Building::begin(&self.root, &config.name)?;
        let bundle = building.bundle();
        bundle.create(&config)?;
        let result = (|| -> Result<(), CoreError> {
            if let Some(p) = &prepared {
                self.write_initial_vars(&bundle, p)?;
            }
            self.backend.prepare(&bundle)?;
            // Le moteur natif lit un disque brut (`disk.raw`, jamais du qcow2) : fichier creux de
            // la taille demandée (APFS : aucune place consommée avant l'usage).
            if let Some(c) = &cloud {
                // Disque : l'image cloud convertie en brut (Rust pur), agrandie à `disk_gib` ;
                // média cloud-init `cidata` à côté.
                install_cloud_disk(&bundle, c, config.disk_gib)?;
            } else if !req.no_disk {
                create_sparse_raw_disk(&bundle.raw_disk_path(), config.disk_gib)?;
            }
            if let Some(u) = &unattended_linux {
                write_private(&bundle.answers_iso(), &u.answers)?;
                linux_install::save(&bundle, &u.state).map_err(|e| CoreError::Io {
                    context: "écriture de l'état d'installation".into(),
                    source: e,
                })?;
            }
            Ok(())
        })();
        result?;
        building.publish(&dest)?;
        let bundle = dest;
        info!(name = %config.name, secure_boot = config.firmware.secure_boot, "VM créée");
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
        let bundle = self.existing_bundle(name)?;
        // VM de l'ancien moteur : refus net avant tout effet de bord (jamais de repli silencieux).
        self.refuse_legacy(&bundle)?;
        if self.backend.status(&bundle) == VmState::Stopped {
            // Au mieux : un instantané manqué n'empêche jamais de travailler.
            if let Err(e) = self.auto_snapshot(name, chrono::Utc::now()) {
                warn!(vm = name, %e, "instantané automatique non pris");
            }
        }
        // Tenu jusqu'à ce que la VM soit lancée : l'app et `fvctl` ne doivent pas la démarrer deux fois,
        // ni pendant un instantané, une restauration ou un clone.
        let _lock = snapshot::OpLock::acquire_suspended(&bundle, name)?;
        if bundle.load()?.template {
            return Err(CoreError::Template(name.to_string()));
        }
        if self.backend.status(&bundle) == VmState::Stopped {
            // Une restauration coupée net laisserait un disque et un TPM qui ne vont pas ensemble.
            snapshot::recover_interrupted(&bundle)?;
            suspend::clear_paused(&bundle);
            if let Some(id) = suspend::suspended_id(&bundle) {
                return self.resume_suspended(&bundle, name, &id);
            }
        }
        // Première configuration terminée à la séance précédente : le média `cidata` est retiré
        // avant ce démarrage (jamais pendant la séance : le lecteur est branché à chaud).
        self.finish_cidata_quiet(&bundle);
        // Installation Linux en échec : jamais de relance silencieuse (elle effacerait le disque
        // et le diagnostic) ; l'utilisateur choisit.
        if matches!(
            self.install_phase(name)?,
            InstallPhase::Failed | InstallPhase::TimedOut
        ) {
            return Err(CoreError::Install(format!(
                "l'installation automatique de « {name} » a échoué ou n'a pas abouti : \
                 `fvctl install {name} log` pour comprendre, `fvctl install {name} retry` pour \
                 recommencer, `fvctl install {name} manual` pour installer à la main"
            )));
        }
        // Rattrapage : l'installation automatique s'est terminée sans que personne ne finisse le
        // travail (app et fvctl fermés) : on éjecte d'abord, la VM démarre dans sa configuration
        // normale. Un arrêt forcé n'est jamais « terminé » (voir `install`).
        if self.install_phase(name)? == InstallPhase::Finalizing {
            info!(%name, "installation terminée non finalisée : éjection avant le démarrage");
            self.finalize_install(name)?;
        } else if self.install_phase(name)? == InstallPhase::Pending
            && bundle.agent_seen_marker().exists()
            && !bundle.load()?.is_linux()
        {
            info!(%name, "Windows installé, arrêt demandé avant la fin : éjection avant le démarrage");
            self.finalize_install_after_host_stop(name)?;
        }
        self.reset_interrupted_install(&bundle)?;
        self.enable_3d_after_install(&bundle, gpu3d::default_on())?;
        // Installation automatique : l'agent et les pilotes viennent du média des outils
        // (`Installer.cmd`). Sans lui Windows s'éteindrait sans agent, et l'installation
        // recommencerait sans fin : on le branche quel que soit le chemin de création.
        let config = bundle.load()?;
        if config.unattended
            && config.install_iso.is_some()
            && !config.tools_media
            && config.is_windows()
        {
            info!(%name, "installation automatique : média des outils branché");
            self.attach_tools(name, None)?;
        }
        // Secure Boot et 3D s'excluent (pilote signé par un certificat de test, voir
        // `set_secure_boot` et `set_display_gpu`) : refus explicite aussi au démarrage, quel que
        // soit le moteur, si une configuration modifiée à la main les combine.
        if config.gpu3d_excludes_secure_boot()
            && config.firmware.secure_boot
            && config.display.gpu == fv_config::GpuMode::Virgl
        {
            return Err(CoreError::SecureBoot(format!(
                "« {name} » combine la 3D et Secure Boot : le pilote 3D (mode test de Windows) \
                 ne se charge pas avec Secure Boot. Coupez l'un des deux : fvctl firmware {name} \
                 secure-boot off, ou fvctl gpu {name} virtio"
            )));
        }
        // Installation Linux : le journal série de la séance précédente (échec, interruption) est
        // gardé pour le diagnostic avant que `fv-vmm` ne le recrée.
        let linux_install = linux_install::applies(&config);
        if linux_install {
            self.keep_previous_install_log(&bundle);
        }
        let vm = self.backend.start(&bundle, opts)?;
        if linux_install {
            if let Some(mut st) = linux_install::load(&bundle) {
                st.started_at = Some(linux_install::now_secs());
                let _ = linux_install::save(&bundle, &st);
            }
        }
        Ok(vm)
    }

    /// Chemin du socket VNC de l'écran d'une VM (le bundle doit exister).
    pub fn vnc_socket(&self, name: &str) -> Result<PathBuf, CoreError> {
        Ok(self.existing_bundle(name)?.vnc_socket())
    }

    /// Commandes qui seraient lancées par `start`, sans rien exécuter.
    pub fn start_dry_run(&self, name: &str, opts: &StartOptions) -> Result<Vec<String>, CoreError> {
        let bundle = self.existing_bundle(name)?;
        self.refuse_legacy(&bundle)?;
        Ok(self.backend.dry_run(&bundle, opts)?)
    }

    /// Refuse une VM de l'ancien moteur (`backend:"qemu"`), que rien ici ne doit modifier.
    /// Une configuration illisible est laissée au chargement habituel (qui donnera son erreur).
    pub(crate) fn refuse_legacy(&self, bundle: &VmBundle) -> Result<(), CoreError> {
        match bundle.load() {
            Ok(c) if c.backend == fv_config::BackendKind::Qemu => Err(CoreError::LegacyEngine(
                fv_config::legacy_start_refusal(&c.name),
            )),
            _ => Ok(()),
        }
    }

    /// Arrête une VM (`graceful` : extinction ACPI ; sinon arrêt immédiat).
    pub fn stop(&self, name: &str, graceful: bool) -> Result<(), CoreError> {
        let bundle = self.existing_bundle(name)?;
        if graceful {
            // Un invité figé ne répondrait pas à la demande d'extinction.
            self.unpause_bundle(&bundle)?;
        }
        self.backend.stop(&bundle, graceful)?;
        // Extinction immédiate : le média de première configuration peut partir tout de suite.
        if self.backend.status(&bundle) == VmState::Stopped {
            self.finish_cidata_quiet(&bundle);
        }
        Ok(())
    }

    /// État du média de première configuration (`cidata`) d'une VM Linux.
    pub fn cidata_status(&self, name: &str) -> Result<CidataStatus, CoreError> {
        let b = self.existing_bundle(name)?;
        Ok(CidataStatus {
            attached: b.cidata_iso().is_file(),
            finished: b.provisioned_marker().exists(),
            running: self.backend.status(&b) != VmState::Stopped,
        })
    }

    /// Détache le média `cidata` (et avec lui le hachage du mot de passe) d'une VM **arrêtée**
    /// dont la première configuration est terminée (marqueur posé par le relais d'agent quand
    /// l'invité l'annonce : cloud-init, bureau et redémarrage compris). `force` : sans cette
    /// preuve (VM créée avant l'étape 16e, agent ancien). Renvoie `true` si le média a été retiré.
    pub fn finish_cidata(&self, name: &str, force: bool) -> Result<bool, CoreError> {
        let b = self.existing_bundle(name)?;
        if self.backend.status(&b) != VmState::Stopped {
            return Err(CoreError::Running(name.to_string()));
        }
        Ok(self.detach_cidata(&b, force))
    }

    fn detach_cidata(&self, b: &VmBundle, force: bool) -> bool {
        let iso = b.cidata_iso();
        if !iso.is_file() || !(force || b.provisioned_marker().exists()) {
            return false;
        }
        // Le fichier contient un hachage salé : on l'écrase avant de le supprimer (au mieux : APFS
        // peut garder d'anciens blocs ; le hachage `$6$` n'est de toute façon pas un mot de passe).
        if !wipe_and_remove(&iso) {
            return false;
        }
        let _ = fs::remove_file(b.provisioned_marker());
        info!(vm = %b.root().display(), "média cidata détaché (première configuration terminée)");
        true
    }

    fn finish_cidata_quiet(&self, b: &VmBundle) {
        if b.cidata_iso().is_file() && b.provisioned_marker().exists() {
            self.detach_cidata(b, false);
        }
    }

    /// Arrêt propre d'une VM en marche : par l'agent invité s'il répond (le système s'éteint
    /// lui-même, `systemctl poweroff` sous Linux), sinon (agent absent, muet, ou VM encore en
    /// marche après `agent_timeout`) par l'extinction ACPI de [`Manager::stop`]. Renvoie la
    /// méthode qui a abouti.
    pub fn stop_via_agent(
        &self,
        name: &str,
        agent_timeout: Duration,
    ) -> Result<StopMethod, CoreError> {
        let bundle = self.existing_bundle(name)?;
        self.unpause_bundle(&bundle)?;
        if self.backend.status(&bundle) == VmState::Running && bundle.agent_socket().exists() {
            let link = agent::AgentLink::connect(&bundle, |_| {});
            // Le relais rejoue le dernier `Hello` à tout nouveau lien : l'agent est là ou non.
            let end = Instant::now() + Duration::from_millis(2500);
            while link.agent_info().is_none() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(50));
            }
            if link.agent_info().is_some() && link.shutdown(false).is_ok() {
                let end = Instant::now() + agent_timeout;
                while Instant::now() < end {
                    if self.backend.status(&bundle) != VmState::Running {
                        link.close();
                        self.finish_cidata_quiet(&bundle);
                        return Ok(StopMethod::Agent);
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
                tracing::warn!(vm = name, "arrêt par l'agent sans effet : repli ACPI");
            }
            link.close();
        }
        self.stop(name, true)?;
        Ok(StopMethod::Acpi)
    }

    /// Faut-il appuyer automatiquement sur une touche au démarrage de l'installateur ?
    /// Vrai si un ISO d'installation est attaché et que le disque est quasi vierge (< 1 Gio), ou
    /// si l'installation est automatique : tant que l'ISO est là, l'installation n'est pas finie,
    /// et après une interruption (arrêt forcé) le disque, déjà écrit mais pas amorçable, ne doit
    /// pas empêcher de relancer Setup (qui efface le disque 0 : réinstallation propre).
    pub fn needs_autokey(&self, name: &str) -> Result<bool, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let config = bundle.load()?;
        // Linux : GRUB démarre seul ; une touche dans son menu arrêterait le compte à rebours.
        if config.install_iso.is_none() || config.is_linux() {
            return Ok(false);
        }
        if config.unattended {
            return Ok(true);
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

    /// Envoie une combinaison de touches (noms de touches du protocole de contrôle) à une VM en cours.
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
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        config.install_iso = None;
        bundle.save(&config)?;
        remove_unattend(&bundle)?;
        // Média de réponses d'une installation Linux : il contient le hachage du mot de passe.
        if config.is_linux() {
            wipe_and_remove(&bundle.answers_iso());
            let _ = fs::remove_file(bundle.linux_install_state());
        }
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
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        if config.is_linux() {
            // Média FVTOOLS-LINUX (agent, unité systemd, mode d'emploi), écrit en Rust. Pas de
            // branchement à chaud sous le moteur natif : lecteur ajouté au prochain démarrage.
            let agent = tools_media::find_linux_agent().ok_or_else(|| {
                BackendError::MissingTools(
                    "agent Linux introuvable (FV_AGENT_LINUX, ou scripts/build-guest-linux.sh)"
                        .into(),
                )
            })?;
            tools_media::build_linux_tools_iso(&self.data_root().join("tools"), &agent)?;
            if !config.tools_media {
                config.tools_media = true;
                bundle.save(&config)?;
            }
            return self.info(bundle);
        }
        if !config.is_windows() {
            return Err(BackendError::Unsupported(
                "le média des outils ne concerne que Windows 11 ARM et Linux".into(),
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
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        // Linux : le lecteur est ajouté au démarrage seulement (rien à débrancher à chaud).
        if self.backend.status(&bundle) == VmState::Running && !config.is_linux() {
            self.backend.hotunplug_tools_media(&bundle)?;
        }
        if config.tools_media {
            config.tools_media = false;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Ajoute ou retire la carte son (persisté ; VM arrêtée, prise au prochain démarrage). Le micro
    /// en fait partie : il disparaît avec elle.
    pub fn set_audio(&self, name: &str, on: bool) -> Result<VmInfo, CoreError> {
        self.set_sound(name, |c| (on, on && c.mic))
    }

    /// Donne ou retire à la VM le micro du Mac (mêmes règles ; ajoute la carte son au besoin).
    pub fn set_mic(&self, name: &str, on: bool) -> Result<VmInfo, CoreError> {
        self.set_sound(name, |c| (on || c.audio, on))
    }

    /// Ajoute ou retire les prises USB (persisté ; VM arrêtée).
    pub fn set_usb_ports(&self, name: &str, on: bool) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        if config.usb_ports != on {
            if !matches!(self.info(bundle.clone())?.state, VmState::Stopped) {
                return Err(CoreError::Running(name.to_string()));
            }
            config.usb_ports = on;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Nombre d'écrans en plus du principal (persisté ; VM arrêtée).
    pub fn set_extra_screens(&self, name: &str, extra: u32) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        let extra = extra.min(fv_config::MAX_EXTRA_SCREENS);
        if config.extra_screens != extra {
            if !matches!(self.info(bundle.clone())?.state, VmState::Stopped) {
                return Err(CoreError::Running(name.to_string()));
            }
            config.extra_screens = extra;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Appareils du Mac branchés à la VM en marche (identifiants de [`fv_usb::list`]).
    pub fn usb_attached(&self, name: &str) -> Result<Vec<String>, CoreError> {
        let bundle = self.existing_bundle(name)?;
        if !bundle.load()?.usb_ports || self.backend.status(&bundle) != VmState::Running {
            return Ok(Vec::new());
        }
        Ok(fv_backend::usb::attached(&bundle)?)
    }

    /// Branche un appareil du Mac à la VM en marche. Les volumes d'un disque sont d'abord démontés.
    pub fn usb_attach(&self, name: &str, id: &str) -> Result<(), CoreError> {
        let bundle = self.existing_bundle(name)?;
        let refuse = |m: &str| Err(CoreError::Usb(m.into()));
        if self.backend.status(&bundle) != VmState::Running {
            return refuse("démarrez la VM avant d'y brancher un appareil");
        }
        if !bundle.load()?.usb_ports {
            return refuse("les prises USB de cette VM sont coupées : activez-les, VM arrêtée");
        }
        if let Some(disk) = id.strip_prefix("disk:") {
            // Le nom vient de la liste des disques USB : jamais un texte libre.
            if !fv_usb::list().iter().any(|d| d.id == id) {
                return refuse("ce disque USB n'est plus branché");
            }
            let done = std::process::Command::new("/usr/sbin/diskutil")
                .args(["unmountDisk", disk])
                .output()
                .is_ok_and(|o| o.status.success());
            if !done {
                return refuse(
                    "le Mac utilise encore ce disque : fermez ses fichiers, puis réessayez",
                );
            }
        }
        let r = fv_backend::usb::attach(&bundle, id).map_err(CoreError::Usb);
        if r.is_err() {
            usb_give_back(id);
        }
        r
    }

    /// Rend au Mac un appareil branché à la VM.
    pub fn usb_detach(&self, name: &str, id: &str) -> Result<(), CoreError> {
        let bundle = self.existing_bundle(name)?;
        fv_backend::usb::detach(&bundle, id).map_err(CoreError::Usb)?;
        usb_give_back(id);
        Ok(())
    }

    /// Active ou coupe la virtualisation imbriquée (persisté ; VM arrêtée).
    pub fn set_nested(&self, name: &str, on: bool) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        if on && config.is_windows() {
            return Err(BackendError::Unsupported(
                "la virtualisation imbriquée ne marche pas encore avec Windows".into(),
            )
            .into());
        }
        if config.nested != on {
            if !matches!(self.info(bundle.clone())?.state, VmState::Stopped) {
                return Err(CoreError::Running(name.to_string()));
            }
            config.nested = on;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    fn set_sound(
        &self,
        name: &str,
        choice: impl FnOnce(&fv_config::VmConfig) -> (bool, bool),
    ) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        let want = choice(&config);
        if (config.audio, config.mic) != want {
            // Matériel PCI : pas de branchement à chaud.
            if !matches!(self.info(bundle.clone())?.state, VmState::Stopped) {
                return Err(CoreError::Running(name.to_string()));
            }
            (config.audio, config.mic) = want;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Transforme une VM arrêtée en modèle, ou un modèle en VM. Rien n'est copié ni effacé.
    pub fn set_template(&self, name: &str, on: bool) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        self.refuse_legacy(&bundle)?;
        // Refuse aussi une VM suspendue : sa mémoire ne pourrait plus être reprise.
        let _lock = snapshot::OpLock::acquire(&bundle, name)?;
        if self.backend.status(&bundle) != VmState::Stopped {
            return Err(CoreError::Running(name.to_string()));
        }
        if on && self.install_phase(name)? != InstallPhase::None {
            return Err(CoreError::Install(format!(
                "l'installation de « {name} » n'est pas terminée : un modèle doit être prêt à l'emploi"
            )));
        }
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        if config.template != on {
            config.template = on;
            config.start_at_login &= !on;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Démarrage de la VM par l'app à l'ouverture de session du Mac.
    pub fn set_start_at_login(&self, name: &str, on: bool) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        if config.start_at_login != on {
            config.start_at_login = on;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Change le mode clavier (pris en compte immédiatement par l'écran, VM en cours ou non).
    pub fn set_keyboard_mode(&self, name: &str, mode: KeyboardMode) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        if config.keyboard.mode != mode {
            config.keyboard.mode = mode;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Ouvre le lien avec l'agent invité d'une VM (voir [`agent::AgentLink`]). Un seul lien
    /// par VM : le moteur n'accepte qu'un client sur le socket.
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
        let _edit = bundle.edit_lock()?;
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
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        if config.display.resize != mode {
            config.display.resize = mode;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Réglages d'écran de l'étape 20a, validés puis persistés d'un seul bloc (VM en marche ou
    /// non : `None` laisse le champ inchangé). La résolution est ajustée (largeur multiple de 8,
    /// bornes du GPU virtio) ; l'échelle `Some(None)` revient à « automatique ».
    pub fn update_display(&self, name: &str, update: &DisplayUpdate) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        let d = &mut config.display;
        let mut next = d.clone();
        if let Some(mode) = update.mode {
            next.resize = mode;
        }
        if let Some((w, h)) = update.resolution {
            next.fixed_resolution =
                Some(fv_config::Resolution::normalize(w, h).map_err(CoreError::Display)?);
        }
        if let Some(scale) = update.scale_percent {
            next.scale_percent = match scale {
                Some(p) => Some(fv_config::Resolution::check_scale(p).map_err(CoreError::Display)?),
                None => None,
            };
        }
        if let Some(retina) = update.retina {
            next.retina = retina;
        }
        if update.require_resolution
            && next.resize == ResizeMode::Fixed
            && next.fixed_resolution.is_none()
        {
            return Err(CoreError::Display(
                "le mode « résolution fixe » demande une résolution (--resolution 1920x1080)"
                    .into(),
            ));
        }
        if next != *d {
            *d = next;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Applique à chaud la résolution imposée (mode fixe) d'une VM en marche : le GPU virtio
    /// annonce la nouvelle taille (`GET_DISPLAY_INFO`, EDID) et signale le changement de
    /// configuration. `Ok(None)` : rien à faire (VM arrêtée, ou mode « ajusté à la fenêtre » /
    /// résolution laissée libre : c'est l'app, avec la taille de sa fenêtre, qui décide).
    pub fn apply_display_live(
        &self,
        name: &str,
    ) -> Result<Option<fv_config::Resolution>, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let config = bundle.load()?;
        let d = &config.display;
        let (ResizeMode::Fixed, Some(res)) = (d.resize, d.fixed_resolution) else {
            return Ok(None);
        };
        if self.backend.status(&bundle) != VmState::Running {
            return Ok(None);
        }
        self.backend
            .set_display_size(&bundle, res.width, res.height)?;
        Ok(Some(res))
    }

    /// Choisit la carte graphique de l'invité (persisté, VM arrêtée ; effet au prochain
    /// démarrage). `Virgl` (accélération 3D, expérimental) exige la pile 3D et le pilote
    /// `viogpu3d` dans l'invité ; le retour à `Virtio` est refusé tant que Ferrovisor sait ce
    /// pilote installé (voir [`Manager::set_gpu_driver_installed`]).
    pub fn set_display_gpu(
        &self,
        name: &str,
        gpu: fv_config::GpuMode,
    ) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        if config.display.gpu != gpu {
            if !matches!(self.info(bundle.clone())?.state, VmState::Stopped) {
                return Err(CoreError::Running(name.to_string()));
            }
            if gpu == fv_config::GpuMode::Virtio && config.display.gpu_driver_installed {
                return Err(CoreError::GpuDriverInstalled(name.to_string()));
            }
            // Linux (étape 20c) : pas de pilote signé par un certificat de test, donc pas de contrainte
            // sur Secure Boot ; la 3D est le moteur OpenGL/Venus de `fv-vmm` (expérimental).
            if gpu == fv_config::GpuMode::Virgl
                && config.gpu3d_excludes_secure_boot()
                && config.firmware.secure_boot
            {
                // Le pilote 3D est signé par un certificat de test : Windows ne le charge qu'en
                // mode test, que Secure Boot interdit (voir docs/phase-8.md).
                return Err(CoreError::SecureBoot(format!(
                    "la 3D de « {name} » exige le mode test de Windows (pilote signé par un \
                     certificat de test), incompatible avec Secure Boot ; coupez-le d'abord : \
                     fvctl firmware {name} secure-boot off"
                )));
            }
            config.display.gpu = gpu;
            config.display.gpu3d_after_install = false;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Mémorise que le pilote 3D est (ou n'est plus) installé dans Windows (persisté).
    pub fn set_gpu_driver_installed(
        &self,
        name: &str,
        installed: bool,
    ) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        if config.display.gpu_driver_installed != installed {
            config.display.gpu_driver_installed = installed;
            if !installed {
                config.display.gpu_driver_signed = false;
            }
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Le pilote 3D est chargé dans Windows (constaté par `fvctl agent … gpu-driver`, ailleurs que
    /// par l'opération automatique) : l'échec mémorisé d'une tentative précédente n'a plus lieu
    /// d'être affiché. Sans effet pendant une désinstallation armée.
    pub fn confirm_gpu_driver_loaded(&self, name: &str) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        if config.display.gpu_driver_task != fv_config::GpuDriverTask::Uninstall
            && (!config.display.gpu_driver_installed
                || config.display.gpu_driver_error.is_some()
                || config.display.gpu_driver_task != fv_config::GpuDriverTask::None)
        {
            config.display.gpu_driver_installed = true;
            config.display.gpu_driver_error = None;
            config.display.gpu_driver_task = fv_config::GpuDriverTask::None;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Active ou coupe la haute résolution Retina (persisté).
    pub fn set_display_retina(&self, name: &str, retina: bool) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        if config.display.retina != retina {
            config.display.retina = retina;
            bundle.save(&config)?;
        }
        self.info(bundle)
    }

    /// Partage un dossier du Mac avec l'invité, à la place de tous les autres.
    pub fn set_share(
        &self,
        name: &str,
        path: &Path,
        read_only: bool,
    ) -> Result<ShareChange, CoreError> {
        fv_backend::sharing::validate_folder(path)?;
        self.edit_shares(name, |s| {
            s.folders.clear();
            s.add_folder(path.to_path_buf(), read_only);
            Ok(())
        })
    }

    /// Partage un dossier de plus.
    pub fn add_share(
        &self,
        name: &str,
        path: &Path,
        read_only: bool,
    ) -> Result<ShareChange, CoreError> {
        fv_backend::sharing::validate_folder(path)?;
        self.edit_shares(name, |s| {
            if s.folders.iter().any(|f| f.path == path) {
                return Err(CoreError::Share("ce dossier est déjà partagé".into()));
            }
            match s.add_folder(path.to_path_buf(), read_only) {
                Some(_) => Ok(()),
                None => Err(CoreError::Share(format!(
                    "{} dossiers partagés au plus par VM",
                    fv_config::MAX_SHARED_FOLDERS
                ))),
            }
        })
    }

    /// Retire le dossier `share` (son nom de partage).
    pub fn remove_share(&self, name: &str, share: &str) -> Result<ShareChange, CoreError> {
        self.edit_shares(name, |s| {
            let i = share_index(s, share)?;
            s.folders.remove(i);
            Ok(())
        })
    }

    pub fn set_share_read_only(
        &self,
        name: &str,
        share: &str,
        read_only: bool,
    ) -> Result<ShareChange, CoreError> {
        self.edit_shares(name, |s| {
            let i = share_index(s, share)?;
            s.folders[i].read_only = read_only;
            Ok(())
        })
    }

    /// Retire tous les dossiers partagés.
    pub fn clear_share(&self, name: &str) -> Result<ShareChange, CoreError> {
        self.edit_shares(name, |s| {
            s.folders.clear();
            Ok(())
        })
    }

    /// Change les dossiers partagés. Persisté, et la configuration du serveur SMB, relue à chaque
    /// connexion, est régénérée tout de suite ; mais la redirection SMB du moteur n'existe qu'au
    /// démarrage de la VM.
    fn edit_shares(
        &self,
        name: &str,
        edit: impl FnOnce(&mut fv_config::SharingConfig) -> Result<(), CoreError>,
    ) -> Result<ShareChange, CoreError> {
        use fv_backend::sharing as sh;
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        let before = config.sharing.clone();
        edit(&mut config.sharing)?;
        // VM Linux en virtio-fs : aucun serveur SMB, les dossiers sont servis par `fv-vmm`.
        let virtiofs = sh::linux_uses_virtiofs(&bundle, &config);
        let rust = sh::windows_uses_rust(&config);
        let folders = sh::usable_folders(&config);
        // Avant d'enregistrer : un chemin refusé par le serveur l'est ici.
        let written = if rust {
            sh::current_user().and_then(|u| sh::write_rust_conf(&bundle, &folders, &u))
        } else if !virtiofs && sh::SambaTools::locate().is_some() {
            sh::current_user().and_then(|u| sh::write_conf(&bundle, &folders, &u))
        } else {
            Ok(sh::ShareLayout::new(&bundle))
        };
        if let Err(e) = written {
            // Retirer un dossier aboutit toujours.
            if config.sharing.folders.len() >= before.folders.len() {
                return Err(e.into());
            }
            warn!("configuration du serveur de fichiers non régénérée : {e}");
        }
        if config.sharing != before {
            bundle.save(&config)?;
        }
        let missing =
            !config.sharing.folders.is_empty() && !virtiofs && !sh::server_available(&config);
        self.share_change(bundle, missing)
    }

    /// Windows : choisit le serveur SMB des dossiers partagés (`rust` ou `samba`). Effectif au
    /// prochain démarrage de la VM (la redirection du moteur est figée au démarrage).
    pub fn set_windows_share_backend(
        &self,
        name: &str,
        backend: fv_config::WindowsShareBackend,
    ) -> Result<ShareChange, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        if config.is_linux() {
            return Err(CoreError::BackendChoice(
                "le serveur SMB de Windows ne concerne pas les VM Linux (voir « share backend »)"
                    .into(),
            ));
        }
        if config.sharing.windows_backend != backend {
            config.sharing.windows_backend = backend;
            bundle.save(&config)?;
        }
        // Prépare la configuration du serveur choisi pour la prochaine connexion.
        if let Ok(user) = fv_backend::sharing::current_user() {
            let folders = fv_backend::sharing::usable_folders(&config);
            match backend {
                fv_config::WindowsShareBackend::Rust => {
                    let _ = fv_backend::sharing::write_rust_conf(&bundle, &folders, &user);
                }
                fv_config::WindowsShareBackend::Samba => {
                    if fv_backend::sharing::SambaTools::locate().is_some() {
                        let _ = fv_backend::sharing::write_conf(&bundle, &folders, &user);
                    }
                }
            }
        }
        // La redirection SMB du moteur en marche reste celle du démarrage : redémarrage nécessaire.
        let running = matches!(
            self.backend.status(&bundle),
            VmState::Running | VmState::Starting
        );
        let missing = !fv_backend::sharing::server_available(&config);
        let mut ch = self.share_change(bundle, missing)?;
        ch.restart_needed = running;
        Ok(ch)
    }

    /// Linux : choisit la pile des dossiers partagés (`auto`, `virtiofs`, `cifs`) et, au besoin, le
    /// propriétaire présenté par virtio-fs. Effectif au prochain démarrage de la VM.
    pub fn set_linux_share_backend(
        &self,
        name: &str,
        backend: fv_config::LinuxShareBackend,
        guest_uid: Option<u32>,
        guest_gid: Option<u32>,
    ) -> Result<ShareChange, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        if !config.is_linux() {
            return Err(CoreError::BackendChoice(
                "la pile des dossiers partagés ne concerne que les VM Linux".into(),
            ));
        }
        let before = (
            config.sharing.linux_backend,
            config.sharing.guest_uid,
            config.sharing.guest_gid,
        );
        config.sharing.linux_backend = backend;
        if let Some(u) = guest_uid {
            config.sharing.guest_uid = u;
        }
        if let Some(g) = guest_gid {
            config.sharing.guest_gid = g;
        }
        if before
            != (
                config.sharing.linux_backend,
                config.sharing.guest_uid,
                config.sharing.guest_gid,
            )
        {
            bundle.save(&config)?;
        }
        self.share_change(bundle, false)
    }

    fn share_change(
        &self,
        bundle: VmBundle,
        samba_missing: bool,
    ) -> Result<ShareChange, CoreError> {
        let config = bundle.load()?;
        let running = matches!(
            self.backend.status(&bundle),
            VmState::Running | VmState::Starting
        );
        // virtio-fs : le chemin et le mode du dossier sont figés au démarrage du moteur.
        let restart_needed = running
            && if bundle.virtiofs_active_marker().exists() {
                !fv_backend::sharing::virtiofs_folders_current(&bundle, &config)
            } else {
                !config.sharing.folders.is_empty() && !bundle.share_active_marker().exists()
            };
        Ok(ShareChange {
            info: self.info(bundle)?,
            restart_needed,
            samba_missing,
        })
    }

    /// État du partage d'une VM.
    pub fn share_state(&self, name: &str) -> Result<ShareState, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let config = bundle.load()?;
        let st = fv_backend::sharing::status(&bundle, &config);
        Ok(ShareState {
            samba_installed: st.samba_installed,
            server: st.server.to_string(),
            folders: st.folders,
            drive_letter: st.drive_letter,
            forwarded: st.forwarded,
            virtiofs: st.virtiofs,
            running: matches!(
                self.backend.status(&bundle),
                VmState::Running | VmState::Starting
            ),
        })
    }

    /// Supprime une VM et son bundle (refusé si elle tourne).
    pub fn delete(&self, name: &str) -> Result<(), CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _lock = snapshot::OpLock::acquire_suspended(&bundle, name)?;
        if self.backend.status(&bundle) != VmState::Stopped {
            return Err(CoreError::Running(name.to_string()));
        }
        // Cartes de la VM, pour libérer leurs baux DHCP une fois la VM supprimée.
        let cards: Vec<(String, String)> = bundle
            .load()
            .map(|c| {
                c.network
                    .adapters
                    .iter()
                    .map(|a| (a.network.clone(), a.mac.clone()))
                    .collect()
            })
            .unwrap_or_default();
        fv_backend::sharing::stop_share_processes(&bundle);
        fv_backend::sharing::remove_sock_dirs(&bundle);
        fs::remove_dir_all(bundle.root()).map_err(|e| CoreError::Io {
            context: format!("suppression de {}", bundle.root().display()),
            source: e,
        })?;
        for (net, mac) in &cards {
            self.release_leases(std::slice::from_ref(mac), Some(net));
            // Mot de passe de proxy éventuel (étape 15d) : il ne survit pas à la carte.
            let _ = fv_net::secret::delete(&fv_net::secret::proxy_account(mac));
        }
        // Tunnels de la VM (étape 15f) : arrêtés, redirections et jetons retirés.
        self.tunnels_purge_vm(name);
        info!(name, "VM supprimée");
        Ok(())
    }
}

impl Default for Manager {
    fn default() -> Self {
        Self::new()
    }
}

/// Remonte sur le Mac les volumes d'un disque rendu par une VM (sans effet pour un autre appareil).
fn usb_give_back(id: &str) {
    if let Some(disk) = id.strip_prefix("disk:") {
        if fv_usb::list().iter().any(|d| d.id == id) {
            let _ = std::process::Command::new("/usr/sbin/diskutil")
                .args(["mountDisk", disk])
                .output();
        }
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
                engine_pid: 1,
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
    fn deux_reglages_changes_en_meme_temps_sont_gardes() {
        let d = tempfile::tempdir().unwrap();
        manager(d.path()).create(req("vm")).unwrap();
        // Deux gestionnaires, comme l'app et `fvctl` : à chaque tour, le changement du tour d'avant doit
        // avoir survécu à ceux de l'autre.
        let config =
            || VmBundle::at(manager(d.path()).existing_bundle("vm").unwrap().root()).load();
        std::thread::scope(|s| {
            s.spawn(|| {
                let m = manager(d.path());
                for i in 0..60 {
                    let on = i % 2 == 0;
                    m.set_start_at_login("vm", on).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(i % 7));
                    assert_eq!(config().unwrap().start_at_login, on, "réglage perdu ({i})");
                }
            });
            s.spawn(|| {
                let m = manager(d.path());
                for i in 0..60 {
                    let mode = if i % 2 == 0 {
                        KeyboardMode::Physical
                    } else {
                        KeyboardMode::Translate
                    };
                    m.set_keyboard_mode("vm", mode).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(i % 5));
                    assert_eq!(config().unwrap().keyboard.mode, mode, "réglage perdu ({i})");
                }
            });
        });
    }

    #[test]
    fn dossier_au_nom_d_une_autre_vm_ignore() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        let a = m.create(req("ete")).unwrap().path;
        let noms = || -> Vec<String> {
            m.list()
                .unwrap()
                .into_iter()
                .map(|v| v.config.name)
                .collect()
        };
        assert_eq!(noms(), ["ete"]);
        let copie = a.with_file_name("copie.fvm");
        fs::create_dir_all(&copie).unwrap();
        fs::copy(a.join("config.json"), copie.join("config.json")).unwrap();
        assert_eq!(noms(), ["ete"]);
        assert_eq!(m.list().unwrap()[0].path, a);
    }

    #[test]
    fn effacement_ne_suit_pas_un_lien() {
        let d = tempfile::tempdir().unwrap();
        let (cible, lien, vrai) = (d.path().join("c"), d.path().join("l"), d.path().join("v"));
        fs::write(&cible, "garde").unwrap();
        fs::write(&vrai, "secret").unwrap();
        std::os::unix::fs::symlink(&cible, &lien).unwrap();
        assert!(wipe_and_remove(&lien) && wipe_and_remove(&vrai));
        assert_eq!(fs::read_to_string(&cible).unwrap(), "garde");
        assert!(fs::symlink_metadata(&lien).is_err() && !vrai.exists());
    }

    #[test]
    fn moteur_des_nouvelles_vm_natif_par_defaut_avec_disque_brut() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        let info = m.create(req("neuve")).unwrap();
        assert_eq!(info.config.backend, fv_config::BackendKind::Native);
        let b = VmBundle::at(&info.path);
        // Disque brut creux de la taille demandée (jamais de qcow2 pour le natif).
        let disk = fs::metadata(b.raw_disk_path()).unwrap();
        assert_eq!(disk.len(), 1024 * 1024 * 1024);
        {
            use std::os::unix::fs::MetadataExt;
            assert!(disk.blocks() * 512 < 1024 * 1024, "fichier creux");
        }
        // Sans Secure Boot demandé : le natif démarre le firmware Ferrovisor tel quel.
        assert!(!info.config.firmware.secure_boot);
        // `secure-boot auto` (valeur par défaut de la CLI et de l'app) n'a pas d'effet sur le moteur ; le
        // firmware factice de l'environnement de test (sans lecture du disque du Mac) est enrôlé.
        let m = m.with_secure_boot_env(crate::secureboot::tests::env(d.path()));
        let mut r = req("auto-sb");
        r.secure_boot = SecureBootChoice::Auto;
        let info = m.create(r).unwrap();
        assert_eq!(info.config.backend, fv_config::BackendKind::Native);
        assert!(info.config.firmware.secure_boot);
    }

    #[test]
    fn image_iso_exige_le_lecteur_de_cd_du_firmware() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        let iso = d.path().join("w.iso");
        fs::write(&iso, b"iso").unwrap();
        let mut r = req("avec-iso");
        r.iso = Some(iso.clone());
        // Firmware avec lecteur de CD-ROM : rien à signaler.
        assert!(native_blockers_with(&r, true).is_empty());
        // Sans lecteur : création refusée avec la raison, jamais de repli sur un autre moteur.
        let e = check_native_blockers(&r, false).unwrap_err();
        assert!(matches!(e, CoreError::BackendChoice(_)), "{e}");
        assert!(e.to_string().contains("CD-ROM"), "{e}");
        assert!(!e.to_string().to_lowercase().contains("--backend"), "{e}");
        let info = m.create(r).unwrap();
        assert_eq!(info.config.backend, fv_config::BackendKind::Native);
        assert!(VmBundle::at(&info.path).raw_disk_path().exists());
        assert!(info.config.install_iso.is_some() && !info.config.unattended);
        // Installation automatique : exige une ISO, et l'enregistre dans la configuration.
        let mut r = req("sans-iso");
        r.unattended = true;
        assert!(matches!(m.create(r), Err(CoreError::InvalidIso { .. })));
        let mut r = req("auto");
        r.iso = Some(iso.clone());
        r.unattended = true;
        assert!(m.create(r).unwrap().config.unattended);
    }

    #[test]
    fn toute_nouvelle_vm_est_native() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        // Secure Boot exigé : sans effet sur le moteur (phase 13).
        let mut r = req("sb");
        r.secure_boot = SecureBootChoice::On;
        assert!(native_blockers_with(&r, true).is_empty());
        // Sans disque (VM jetable du test d'amorçage) : pas de disque brut.
        let mut r = req("smoke");
        r.no_disk = true;
        let info = m.create(r).unwrap();
        assert_eq!(info.config.backend, fv_config::BackendKind::Native);
        assert!(!VmBundle::at(&info.path).raw_disk_path().exists());
        // Défaut : natif, avec un disque brut creux.
        let r = req("neuve");
        let info = m.create(r).unwrap();
        assert_eq!(info.config.backend, fv_config::BackendKind::Native);
        assert!(VmBundle::at(&info.path).raw_disk_path().exists());
    }

    #[test]
    fn vm_de_l_ancien_moteur_refusee_sans_rien_modifier_mais_supprimable() {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let m = Manager::with_backend(d.path().join("VMs"), Box::new(fake.clone()));
        // VM de l'ancien moteur, avec son disque qcow2.
        m.create(req("ancienne VM")).unwrap();
        let b = m.bundle("ancienne VM").unwrap();
        let mut c = b.load().unwrap();
        c.backend = fv_config::BackendKind::Qemu;
        b.save(&c).unwrap();
        fs::remove_file(b.raw_disk_path()).unwrap();
        fs::write(b.disk_path(), b"qcow2").unwrap();
        let avant = fs::read(b.config_path()).unwrap();
        let e = m.start("ancienne VM").unwrap_err();
        assert!(matches!(e, CoreError::LegacyEngine(_)), "{e:?}");
        let msg = e.to_string();
        assert!(msg.contains("ancien moteur"), "{msg}");
        assert!(msg.contains("1.0.0-alpha.1"), "{msg}");
        assert!(
            msg.contains("fvctl convert-backend 'ancienne VM' --to native"),
            "{msg}"
        );
        assert!(m
            .start_dry_run("ancienne VM", &StartOptions::default())
            .is_err());
        // Aucun instantané non plus : il faudrait écrire dans la VM.
        let noop = |_: Progress| {};
        for e in [
            m.take_snapshot("ancienne VM", "s", "", &noop).unwrap_err(),
            m.restore_snapshot("ancienne VM", "s", Default::default(), &noop)
                .unwrap_err(),
            m.delete_snapshot("ancienne VM", "s").unwrap_err(),
        ] {
            assert!(matches!(e, CoreError::LegacyEngine(_)), "{e:?}");
        }
        assert!(!b.snapshots_dir().join("s").exists());
        assert!(!*fake.running.lock().unwrap(), "rien n'a été démarré");
        assert_eq!(fs::read(b.config_path()).unwrap(), avant, "config intacte");
        assert_eq!(fs::read(b.disk_path()).unwrap(), b"qcow2", "disque intact");
        assert!(!b.raw_disk_path().exists());
        assert_eq!(
            m.get("ancienne VM").unwrap().config.backend,
            fv_config::BackendKind::Qemu,
            "toujours l'ancien moteur, pas de repli silencieux"
        );
        // Une VM native démarre normalement.
        m.create(req("neuve")).unwrap();
        m.start("neuve").unwrap();
        assert!(*fake.running.lock().unwrap());
        // `doctor` compte les VM de l'ancien moteur.
        let n = m
            .doctor()
            .iter()
            .find(|c| c.name.starts_with("VM de l'ancien moteur"))
            .map(|c| c.name.clone());
        assert_eq!(n.as_deref(), Some("VM de l'ancien moteur : 1"));
        // La suppression reste possible.
        *fake.running.lock().unwrap() = false;
        m.delete("ancienne VM").unwrap();
        assert!(!b.root().exists());
    }

    /// Étape 17h (D5) : une ancienne configuration au format réel de l'ancien moteur (`usb`,
    /// `qemu_window`, aucun champ `backend`) est listée « ancien moteur » et refusée au démarrage.
    #[test]
    fn ancienne_config_reelle_listee_et_refusee() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        let b = VmBundle::at(m.root().join("ancienne-win.fvm"));
        fs::create_dir_all(b.root()).unwrap();
        fs::write(
            b.config_path(),
            include_str!("../../fv-config/tests/fixtures/qemu-windows-usb-fenetre.json"),
        )
        .unwrap();
        let vms = m.list().unwrap();
        assert_eq!(vms.len(), 1);
        assert_eq!(vms[0].config.backend, fv_config::BackendKind::Qemu);
        assert_eq!(vms[0].config.backend.label(), "ancien moteur");
        assert_eq!(vms[0].config.usb.rules.len(), 1);
        assert!(matches!(
            m.start("ancienne-win"),
            Err(CoreError::LegacyEngine(_))
        ));
        let info = m
            .doctor()
            .into_iter()
            .find(|c| c.name.starts_with("VM de l'ancien moteur"))
            .unwrap();
        assert!(
            info.ok,
            "une VM de l'ancien moteur n'est pas un outil manquant"
        );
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
    fn dossier_partage_definir_et_retirer() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        m.create(req("s")).unwrap();
        let share = d.path().join("a partager, test");
        fs::create_dir_all(&share).unwrap();
        // Dossier invalide : rien n'est persisté.
        assert!(m.set_share("s", &d.path().join("absent"), false).is_err());
        assert!(m.set_share("s", Path::new("relatif"), false).is_err());
        assert!(m.get("s").unwrap().config.sharing.folders.is_empty());

        let ch = m.set_share("s", &share, true).unwrap();
        let f = ch.info.config.sharing.folders[0].clone();
        assert_eq!((f.name.as_str(), f.read_only), ("Mac", true));
        assert_eq!(f.path, share);
        assert!(!ch.restart_needed, "VM arrêtée");
        // Une seule entrée gérée : un nouvel appel remplace.
        let ch = m.set_share("s", &share, false).unwrap();
        assert_eq!(ch.info.config.sharing.folders.len(), 1);
        assert!(!ch.info.config.sharing.folders[0].read_only);

        // VM en marche sans redirection SMB : redémarrage nécessaire.
        m.start("s").unwrap();
        assert!(m.set_share("s", &share, false).unwrap().restart_needed);
        let b = VmBundle::named(m.root(), "s").unwrap();
        fs::create_dir_all(b.run_dir()).unwrap();
        fs::write(b.share_active_marker(), "").unwrap();
        assert!(!m.set_share("s", &share, false).unwrap().restart_needed);
        let st = m.share_state("s").unwrap();
        assert!(st.forwarded && st.running && !st.folders.is_empty());
        m.stop("s", true).unwrap();

        let ch = m.clear_share("s").unwrap();
        assert!(ch.info.config.sharing.folders.is_empty() && !ch.restart_needed);
        assert_eq!(m.share_state("s").unwrap().drive_letter, 'Z');
        // Dossiers d'exécution courts de Samba (chemin de test long) : retirés avec la VM.
        fv_backend::sharing::remove_sock_dirs(&m.existing_bundle("s").unwrap());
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
    fn arret_inattendu_signale_seulement_apres_un_plantage() {
        use std::io::Write;
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        let info = m.create(req("w")).unwrap();
        let b = VmBundle::at(&info.path);
        fs::create_dir_all(b.logs_dir()).unwrap();
        // Séance propre : Windows s'est éteint seul, aucune erreur dans le journal.
        let log = b.vmm_log();
        fv_backend::crash::begin_log_session(&log);
        writeln!(
            fs::OpenOptions::new().append(true).open(&log).unwrap(),
            "fv-vmm : redémarrage de la machine"
        )
        .unwrap();
        assert!(m.get("w").unwrap().unexpected_stop.is_none());
        // Plantage du moteur.
        {
            let mut f = fs::OpenOptions::new().append(true).open(&log).unwrap();
            writeln!(f, "fv-vmm : erreur fatale : vCPU 0 : boum").unwrap();
        }
        let u = m
            .get("w")
            .unwrap()
            .unexpected_stop
            .expect("plantage détecté");
        assert!(u.detail.contains("boum"));
        assert!(u.log.ends_with("vmm.log"));
        // En marche : jamais signalé ; arrêt demandé par l'hôte : jamais signalé.
        m.start("w").unwrap();
        assert!(m.get("w").unwrap().unexpected_stop.is_none());
        m.stop("w", true).unwrap();
        fs::create_dir_all(b.run_dir()).unwrap();
        fs::write(b.stop_requested_marker(), "").unwrap();
        assert!(m.get("w").unwrap().unexpected_stop.is_none());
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
        assert!(m.get("k").unwrap().config.audio);
        assert!(
            !m.get("k").unwrap().config.mic,
            "micro jamais activé d'office"
        );
        assert!(!m.set_audio("k", false).unwrap().config.audio);
        // Le micro a besoin de la carte son, et part avec elle.
        let c = m.set_mic("k", true).unwrap().config;
        assert!(c.audio && c.mic);
        let c = m.set_audio("k", false).unwrap().config;
        assert!(!c.audio && !c.mic);
        // Virtualisation imbriquée : jamais d'office, et pas encore pour Windows.
        assert!(!m.get("k").unwrap().config.nested);
        if m.get("k").unwrap().config.is_windows() {
            assert!(m.set_nested("k", true).is_err());
            assert!(!m.get("k").unwrap().config.nested);
        } else {
            assert!(m.set_nested("k", true).unwrap().config.nested);
            assert!(!m.set_nested("k", false).unwrap().config.nested);
        }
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
    fn gpu_3d_refuse_le_retour_au_2d_avec_le_pilote() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        m.create(req("g")).unwrap();
        m.set_display_gpu("g", fv_config::GpuMode::Virgl).unwrap();
        m.set_gpu_driver_installed("g", true).unwrap();
        assert!(matches!(
            m.set_display_gpu("g", fv_config::GpuMode::Virtio),
            Err(CoreError::GpuDriverInstalled(_))
        ));
        m.set_gpu_driver_installed("g", false).unwrap();
        m.set_display_gpu("g", fv_config::GpuMode::Virtio).unwrap();
        assert_eq!(
            m.get("g").unwrap().config.display.gpu,
            fv_config::GpuMode::Virtio
        );
    }

    #[test]
    fn affichage_20a_validation_et_persistance() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        m.create(req("d")).unwrap();
        let fixed = DisplayUpdate {
            mode: Some(ResizeMode::Fixed),
            resolution: Some((1366, 768)),
            scale_percent: Some(Some(150)),
            ..Default::default()
        };
        let c = m.update_display("d", &fixed).unwrap().config.display;
        assert_eq!(c.resize, ResizeMode::Fixed);
        assert_eq!(c.fixed_resolution.unwrap().to_string(), "1360x768");
        assert_eq!(c.scale_percent, Some(150));
        // Refus : rien n'est modifié.
        for bad in [
            DisplayUpdate {
                resolution: Some((320, 200)),
                ..Default::default()
            },
            DisplayUpdate {
                resolution: Some((7000, 4000)),
                ..Default::default()
            },
            DisplayUpdate {
                scale_percent: Some(Some(110)),
                ..Default::default()
            },
        ] {
            assert!(matches!(
                m.update_display("d", &bad),
                Err(CoreError::Display(_))
            ));
        }
        assert_eq!(m.get("d").unwrap().config.display, c);
        // Retour à « ajusté à la fenêtre » : la résolution mémorisée reste, l'échelle redevient auto.
        let fit = DisplayUpdate {
            mode: Some(ResizeMode::Auto),
            scale_percent: Some(None),
            ..Default::default()
        };
        let c = m.update_display("d", &fit).unwrap().config.display;
        assert_eq!((c.resize, c.scale_percent), (ResizeMode::Auto, None));
        assert!(c.fixed_resolution.is_some());
        // CLI : le mode fixe exige une résolution connue.
        m.create(req("e")).unwrap();
        let sans = DisplayUpdate {
            mode: Some(ResizeMode::Fixed),
            require_resolution: true,
            ..Default::default()
        };
        assert!(matches!(
            m.update_display("e", &sans),
            Err(CoreError::Display(_))
        ));
        // Mode ajusté ou VM arrêtée : rien à appliquer à chaud.
        assert_eq!(m.apply_display_live("d").unwrap(), None);
        assert_eq!(m.apply_display_live("e").unwrap(), None);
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
    fn outils_linux_sans_agent_embarque_refuses_clairement() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        let info = m.create(req("l")).unwrap();
        let b = VmBundle::at(&info.path);
        let mut c = b.load().unwrap();
        c.os = GuestOs::Linux;
        b.save(&c).unwrap();
        // Média FVTOOLS-LINUX : exige l'agent Linux (absent des dossiers de test).
        if tools_media::find_linux_agent().is_none() {
            assert!(matches!(
                m.attach_tools("l", None),
                Err(CoreError::Backend(BackendError::MissingTools(_)))
            ));
            assert!(!b.load().unwrap().tools_media);
        }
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
