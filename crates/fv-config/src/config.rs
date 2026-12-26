use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{ConfigError, HostInfo};

/// Valeurs par défaut adaptées à un hôte 16 Go / 10 cœurs.
pub const DEFAULT_CPUS: u32 = 4;
pub const DEFAULT_MEMORY_MIB: u64 = 6144;
pub const DEFAULT_DISK_GIB: u64 = 64;

/// Système invité.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestOs {
    Windows11Arm,
    Linux,
}

/// Distribution Linux de l'invité (étape 16a). Informatif : choisit les recettes (utilisateur
/// par défaut, paquets) des étapes suivantes ; le matériel est le même pour toutes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinuxDistro {
    Ubuntu,
    Debian,
    Fedora,
    Kali,
    Alpine,
    /// Autre distribution ARM64 (UEFI).
    #[default]
    Other,
}

impl LinuxDistro {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "ubuntu" => Some(Self::Ubuntu),
            "debian" => Some(Self::Debian),
            "fedora" => Some(Self::Fedora),
            "kali" => Some(Self::Kali),
            "alpine" => Some(Self::Alpine),
            "other" | "autre" => Some(Self::Other),
            _ => None,
        }
    }

    /// Bureau par défaut de la distribution : GNOME (Ubuntu, Fedora, Debian), Xfce (Kali) ;
    /// aucun pour les autres.
    pub fn default_desktop(self) -> LinuxDesktop {
        match self {
            Self::Ubuntu | Self::Debian | Self::Fedora => LinuxDesktop::Gnome,
            Self::Kali => LinuxDesktop::Xfce,
            Self::Alpine | Self::Other => LinuxDesktop::None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ubuntu => "Ubuntu",
            Self::Debian => "Debian",
            Self::Fedora => "Fedora",
            Self::Kali => "Kali Linux",
            Self::Alpine => "Alpine",
            Self::Other => "Linux",
        }
    }
}

/// Bureau graphique installé au premier démarrage d'une VM Linux (étape 16d). Aucun par défaut.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinuxDesktop {
    #[default]
    None,
    Gnome,
    Xfce,
}

impl LinuxDesktop {
    /// Nom court passé à `fv-agent desktop setup` (`gnome`, `xfce`).
    pub fn key(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Gnome => Some("gnome"),
            Self::Xfce => Some("xfce"),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "aucun",
            Self::Gnome => "GNOME",
            Self::Xfce => "Xfce",
        }
    }
}

/// Espace disque minimal (Gio) d'une VM avec bureau : le bureau seul occupe 4 à 7 Gio, les mises
/// à jour et les applications le double.
pub const DESKTOP_MIN_DISK_GIB: u64 = 20;
/// Mémoire minimale (Mio) d'un bureau ; 4096 conseillés.
pub const DESKTOP_MIN_MEMORY_MIB: u64 = 2048;

/// D'où vient le système d'une VM Linux.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinuxSource {
    /// Installateur d'une ISO (amorçage par le lecteur de CD).
    #[default]
    Iso,
    /// Image disque cloud préinstallée, configurée au premier démarrage par cloud-init (NoCloud,
    /// média `cidata`).
    CloudImage,
}

/// Réglages propres à une VM Linux (`VmConfig::linux`). Jamais de mot de passe ici : le hachage
/// n'existe que dans le média `cidata` du bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinuxConfig {
    #[serde(default)]
    pub distro: LinuxDistro,
    #[serde(default)]
    pub source: LinuxSource,
    /// Compte créé par cloud-init au premier démarrage (images cloud).
    #[serde(default)]
    pub username: Option<String>,
    /// Bureau graphique installé au premier démarrage (aucun par défaut).
    #[serde(default)]
    pub desktop: LinuxDesktop,
}

impl Default for LinuxConfig {
    fn default() -> Self {
        Self {
            distro: LinuxDistro::Other,
            source: LinuxSource::Iso,
            username: None,
            desktop: LinuxDesktop::None,
        }
    }
}

/// Moteur d'exécution de la VM (phase 10, bascule du défaut en phase 11).
///
/// **Deux défauts distincts, volontairement** :
/// - [`Default`] (donc `#[serde(default)]` du champ `VmConfig::backend`) reste la valeur héritée
///   `Qemu` : une configuration écrite avant la phase 10 n'a pas de champ `backend` et ne doit
///   jamais passer au natif toute seule (disque qcow2 : seule la version 1.0.0-alpha.1 sait le convertir) ;
/// - [`BackendKind::NEW_VM_DEFAULT`] (natif) est le moteur des **nouvelles** VM, choisi à la
///   création (`fv_core::Manager::create`), pas au chargement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    /// VM de l'ancien moteur (étape 17h) : lue pour qu'elle reste listée et supprimable, jamais
    /// démarrée (défaut au chargement : toutes les anciennes configurations).
    #[default]
    Qemu,
    /// VMM maison `fv-vmm` sur Hypervisor.framework (défaut des nouvelles VM depuis la phase 11).
    Native,
}

impl BackendKind {
    /// Moteur des nouvelles VM quand l'utilisateur n'en choisit pas (phase 11).
    pub const NEW_VM_DEFAULT: Self = Self::Native;

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "qemu" => Some(Self::Qemu),
            "native" | "natif" => Some(Self::Native),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Qemu => "qemu",
            Self::Native => "native",
        }
    }

    /// Nom lisible (fiche VM, `fvctl list`).
    pub fn label(self) -> &'static str {
        match self {
            Self::Qemu => "ancien moteur",
            Self::Native => "natif (fv-vmm)",
        }
    }
}

/// Commande qui convertit une VM de l'ancien moteur, à lancer avec la version 1.0.0-alpha.1 (le
/// nom est protégé s'il a des espaces ou des caractères spéciaux).
pub fn convert_command(name: &str) -> String {
    let simple = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'));
    let n = if simple {
        name.to_string()
    } else {
        format!("'{}'", name.replace('\'', "'\\''"))
    };
    format!("fvctl convert-backend {n} --to native")
}

/// Message de refus quand on démarre une VM de l'ancien moteur : jamais de repli silencieux sur
/// un autre moteur. La conversion n'existe plus que dans la version 1.0.0-alpha.1.
pub fn legacy_start_refusal(name: &str) -> String {
    format!(
        "la VM « {name} » vient de l'ancien moteur (QEMU), que Ferrovisor ne démarre plus. \
         Convertissez-la avec la version 1.0.0-alpha.1 de Ferrovisor : \
         {}",
        convert_command(name)
    )
}

/// Où s'affiche l'écran de la VM.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayFrontend {
    /// Fenêtre de l'app Ferrovisor (VNC sur socket Unix). L'ancienne valeur `qemu_window`
    /// (fenêtre propre d'un moteur retiré, étape 17h) est lue comme `App` et réécrite `app`.
    #[default]
    #[serde(alias = "qemu_window")]
    App,
}

/// Carte graphique de l'invité (phase 7a).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuMode {
    /// `virtio-gpu-pci` 2D (pilote viogpudo) : mode par défaut.
    #[default]
    Virtio,
    /// `virtio-gpu-gl-pci` 3D (essai, phase 7a) avec la pile 3D (virglrenderer + ANGLE,
    /// Venus/MoltenVK) : exige le pilote `viogpu3d` dans l'invité. Voir `docs/phase-7a.md`.
    Virgl,
}

impl GpuMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "virtio" | "2d" => Some(Self::Virtio),
            "virgl" | "3d" => Some(Self::Virgl),
            _ => None,
        }
    }
}

/// Comportement de la résolution de l'invité par rapport à la fenêtre Écran.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResizeMode {
    /// La résolution suit la taille de la fenêtre (et le plein écran).
    #[default]
    Auto,
    /// La résolution de l'invité n'est pas modifiée par l'app.
    Fixed,
}

/// Résolution de l'écran de l'invité, en pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolution {
    pub width: u32,
    pub height: u32,
}

/// Résolutions courantes proposées dans les réglages (l'app y ajoute les tailles de l'écran du
/// Mac). 1366×768 est ramenée à 1360×768 (largeur multiple de 8, voir [`Resolution::normalize`]).
pub const COMMON_RESOLUTIONS: [(u32, u32); 11] = [
    (1280, 720),
    (1280, 800),
    (1366, 768),
    (1440, 900),
    (1600, 900),
    (1680, 1050),
    (1920, 1080),
    (1920, 1200),
    (2560, 1440),
    (2560, 1600),
    (3840, 2160),
];

/// Échelles de l'invité (en %) acceptées par les réglages.
pub const GUEST_SCALES: [u32; 4] = [100, 125, 150, 200];

/// Taille minimale d'un écran invité (comme la borne des demandes de l'app).
pub const MIN_RESOLUTION: (u32, u32) = (640, 480);
/// Côtés maximaux d'un écran invité.
pub const MAX_RESOLUTION: (u32, u32) = (5120, 2880);
/// Surface maximale (pixels) : celle de la taille de démarrage du virtio-gpu de `fv-vmm`
/// (3840×2400 ; BAR0 de 64 Mio, voir `docs/phase-2c.md`).
pub const MAX_RESOLUTION_PIXELS: u64 = 3840 * 2400;

impl Resolution {
    /// Lit `LARGEURxHAUTEUR` (`x`, `X` ou `×`), sans validation de bornes.
    pub fn parse(s: &str) -> Option<Self> {
        let (w, h) = s.trim().split_once(['x', 'X', '×'])?;
        Some(Self {
            width: w.trim().parse().ok()?,
            height: h.trim().parse().ok()?,
        })
    }

    /// Valide une résolution : bornes [640×480, 5120×2880], surface ≤ 3840×2400 (mémoire du
    /// GPU virtio du moteur), largeur arrondie vers le bas à un multiple de 8 (exigence du
    /// pilote Windows et du protocole de redimensionnement). Renvoie la résolution retenue
    /// (éventuellement ajustée) ou la raison du refus.
    pub fn normalize(width: u32, height: u32) -> Result<Self, String> {
        let w = width / 8 * 8;
        if w < MIN_RESOLUTION.0 || height < MIN_RESOLUTION.1 {
            return Err(format!(
                "résolution {width}x{height} trop petite (minimum {}x{})",
                MIN_RESOLUTION.0, MIN_RESOLUTION.1
            ));
        }
        if w > MAX_RESOLUTION.0 || height > MAX_RESOLUTION.1 {
            return Err(format!(
                "résolution {width}x{height} trop grande (maximum {}x{})",
                MAX_RESOLUTION.0, MAX_RESOLUTION.1
            ));
        }
        if u64::from(w) * u64::from(height) > MAX_RESOLUTION_PIXELS {
            return Err(format!(
                "résolution {width}x{height} au-delà de la mémoire du GPU virtuel \
                 (maximum {MAX_RESOLUTION_PIXELS} pixels, soit 3840x2400)"
            ));
        }
        Ok(Self { width: w, height })
    }

    /// Valide une échelle (en %) : 100, 125, 150 ou 200.
    pub fn check_scale(percent: u32) -> Result<u32, String> {
        if GUEST_SCALES.contains(&percent) {
            Ok(percent)
        } else {
            Err(format!(
                "échelle {percent} % non prise en charge (100, 125, 150 ou 200)"
            ))
        }
    }
}

impl std::fmt::Display for Resolution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

/// Opération sur le pilote 3D (viogpu3d) que Ferrovisor doit mener dans Windows dès que l'agent
/// est connecté (phase 14). Persistée dans la configuration : n'importe quel processus (app,
/// `fvctl`) peut la reprendre, même après un redémarrage du Mac.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuDriverTask {
    /// Rien à faire.
    #[default]
    None,
    /// Installer le pilote (certificat, mode test, `pnputil`) puis redémarrer Windows.
    Install,
    /// Pilote installé, Windows redémarré (ou en cours) : vérifier qu'il est chargé.
    Verify,
    /// Désinstaller le pilote (et le mode test), arrêter Windows et repasser la VM en 2D.
    Uninstall,
}

/// Configuration d'affichage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayConfig {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub frontend: DisplayFrontend,
    /// Suivi de la taille de la fenêtre (modifiable VM en marche).
    #[serde(default)]
    pub resize: ResizeMode,
    /// Résolution imposée en mode `Fixed` (étape 20a) : annoncée au démarrage (EDID,
    /// `display_info` du GPU virtio) et appliquée à chaud. `None` en mode `Fixed` : la
    /// résolution de l'invité n'est pas touchée (comportement d'avant 20a).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_resolution: Option<Resolution>,
    /// Échelle de l'invité en % (100, 125, 150, 200) ; `None` : automatique (200 % en haute
    /// résolution ajustée à la fenêtre, 100 % sinon).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_percent: Option<u32>,
    /// Haute résolution : un pixel invité par pixel physique du Mac (Retina).
    #[serde(default = "default_true")]
    pub retina: bool,
    /// Carte graphique (défaut : virtio-gpu 2D).
    #[serde(default)]
    pub gpu: GpuMode,
    /// Pilote 3D (viogpu3d) installé dans Windows d'après Ferrovisor (renseigné par
    /// l'installation/la désinstallation depuis l'hôte). Tant qu'il l'est, repasser la VM en 2D
    /// sans le désinstaller donnerait l'erreur 43 (même périphérique PCI).
    #[serde(default)]
    pub gpu_driver_installed: bool,
    /// Le pilote 3D installé, ou à installer, est signé par Microsoft : ni mode test ni certificat, et compatible
    /// avec Secure Boot. Absent (`false`) : pilote signé par notre certificat de test.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gpu_driver_signed: bool,
    /// Opération à mener sur le pilote 3D dès que l'agent est connecté (phase 14).
    #[serde(default)]
    pub gpu_driver_task: GpuDriverTask,
    /// Dernier échec de l'opération automatique (message lisible), effacé au prochain essai.
    #[serde(default)]
    pub gpu_driver_error: Option<String>,
    /// Secure Boot était actif avant que l'activation de la 3D le coupe : l'app propose de le
    /// réactiver quand la 3D est désactivée.
    #[serde(default)]
    pub restore_secure_boot: bool,
    /// Nouvelle VM Windows : passer en 3D toute seule une fois Windows et l'agent installés (l'installation
    /// se fait en 2D). Effacé dès que c'est fait, impossible, ou que l'utilisateur règle la 3D lui-même.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gpu3d_after_install: bool,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            frontend: DisplayFrontend::default(),
            resize: ResizeMode::default(),
            fixed_resolution: None,
            scale_percent: None,
            retina: true,
            gpu: GpuMode::default(),
            gpu_driver_installed: false,
            gpu_driver_signed: false,
            gpu_driver_task: GpuDriverTask::None,
            gpu_driver_error: None,
            restore_secure_boot: false,
            gpu3d_after_install: false,
        }
    }
}

/// Instantanés automatiques d'une VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoSnapshots {
    /// Heures entre deux instantanés ; 0 : désactivés.
    pub every_hours: u32,
    /// Nombre gardé, les plus anciens s'effacent.
    pub keep: u32,
}

impl Default for AutoSnapshots {
    fn default() -> Self {
        Self {
            every_hours: 0,
            keep: 5,
        }
    }
}

/// Traitement du clavier du Mac.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyboardMode {
    /// Envoie les touches qui produisent le même caractère sous la disposition de l'invité.
    #[default]
    Translate,
    /// Envoie les positions physiques des touches (jeux, raccourcis).
    Physical,
}

/// Disposition clavier de l'invité utilisée en mode « Traduire ».
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestLayout {
    /// Windows « Français (France) » (KBDFR).
    #[default]
    WindowsFrench,
}

/// Configuration du clavier.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardConfig {
    #[serde(default)]
    pub mode: KeyboardMode,
    #[serde(default)]
    pub guest_layout: GuestLayout,
}

/// Mode réseau.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkMode {
    /// Réseau utilisateur (NAT sans privilège).
    #[default]
    User,
}

/// Une carte réseau reliée à un réseau virtuel de `fv-netd` (étape 15a).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetAdapter {
    /// Nom du réseau (`partage` par défaut ; voir `fvctl network list`).
    pub network: String,
    /// Adresse MAC stable (`52:54:00:xx:xx:xx`), générée à la création de la carte.
    pub mac: String,
    /// Câble débranché (coupure réseau en un clic, étape 15b) : la VM démarre débranchée.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub link_down: bool,
    /// Pare-feu de la carte (absent : tout autoriser).
    #[serde(default, skip_serializing_if = "firewall_is_default")]
    pub firewall: fv_net::firewall::FirewallConfig,
    /// Qualité du lien (latence, perte, débit…, étape 15d ; absent : aucune dégradation).
    #[serde(default, skip_serializing_if = "shaping_is_default")]
    pub shaping: fv_net::shaping::ShapeConfig,
    /// Sortie imposée (interface, proxy ; étape 15d). Le mot de passe d'un proxy n'est jamais
    /// ici : il vit dans le Trousseau macOS.
    #[serde(default, skip_serializing_if = "egress_is_default")]
    pub egress: fv_net::egress::EgressConfig,
}

fn shaping_is_default(s: &fv_net::shaping::ShapeConfig) -> bool {
    s.is_none() && s.profile.is_none()
}

fn egress_is_default(e: &fv_net::egress::EgressConfig) -> bool {
    e.is_default()
}

fn firewall_is_default(f: &fv_net::firewall::FirewallConfig) -> bool {
    *f == fv_net::firewall::FirewallConfig::default()
}

/// Nom du réseau par défaut des nouvelles VM.
pub const DEFAULT_NETWORK: &str = "partage";

impl NetAdapter {
    /// Nouvelle carte sur `network`, avec une MAC aléatoire de l'OUI `52:54:00` (adresse locale).
    pub fn new(network: &str) -> Self {
        let u = Uuid::new_v4();
        let b = u.as_bytes();
        Self {
            network: network.into(),
            mac: format!("52:54:00:{:02x}:{:02x}:{:02x}", b[0], b[1], b[2]),
            link_down: false,
            firewall: Default::default(),
            shaping: Default::default(),
            egress: Default::default(),
        }
    }
}

/// Configuration réseau.
///
/// Sans `adapters` (VM créées avant l'étape 15a), le mode historique `user` s'applique, inchangé :
/// une carte sur le NAT du moteur (10.0.2.15). Avec `adapters`, chaque carte est reliée à un
/// réseau de `fv-netd`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkConfig {
    #[serde(default)]
    pub mode: NetworkMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adapters: Vec<NetAdapter>,
}

impl NetworkConfig {
    /// La VM utilise `fv-netd` (au moins une carte) ?
    pub fn uses_netd(&self) -> bool {
        !self.adapters.is_empty()
    }
}

/// Un dossier du Mac partagé avec l'invité (Samba).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedFolder {
    /// Nom du partage (`Mac`) : `\\10.0.2.4\<nom>`.
    pub name: String,
    /// Dossier du Mac (chemin absolu).
    pub path: PathBuf,
    #[serde(default)]
    pub read_only: bool,
    /// Lecteur dans Windows ; absent : [`SharingConfig::drive_letter`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub letter: Option<char>,
}

/// Dossiers partagés au plus par VM.
pub const MAX_SHARED_FOLDERS: usize = 8;

/// Nom du premier dossier partagé.
pub const DEFAULT_SHARE_NAME: &str = "Mac";

/// Lettre de lecteur par défaut dans l'invité.
pub const DEFAULT_DRIVE_LETTER: char = 'Z';

fn default_drive_letter() -> char {
    DEFAULT_DRIVE_LETTER
}

/// Partages entre le Mac et l'invité (via l'agent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharingConfig {
    /// Presse-papiers texte partagé dans les deux sens.
    #[serde(default = "default_true")]
    pub clipboard: bool,
    /// Dossiers partagés, [`MAX_SHARED_FOLDERS`] au plus.
    #[serde(default)]
    pub folders: Vec<SharedFolder>,
    /// Lettre du lecteur monté dans l'invité.
    #[serde(default = "default_drive_letter")]
    pub drive_letter: char,
    /// Invité Linux : pile des dossiers partagés (étape 19e). Absent : `auto`.
    #[serde(default, skip_serializing_if = "LinuxShareBackend::is_auto")]
    pub linux_backend: LinuxShareBackend,
    /// Invité Windows : serveur SMB des dossiers partagés (étape 19k). Absent : le défaut
    /// ([`WindowsShareBackend::default`]).
    #[serde(default, skip_serializing_if = "WindowsShareBackend::is_default")]
    pub windows_backend: WindowsShareBackend,
    /// Propriétaire présenté à l'invité Linux par virtio-fs (l'utilisateur principal de l'invité
    /// est 1000 sur Ubuntu, Debian, Fedora et Kali).
    #[serde(default = "default_guest_id")]
    pub guest_uid: u32,
    #[serde(default = "default_guest_id")]
    pub guest_gid: u32,
}

fn default_guest_id() -> u32 {
    1000
}

/// Pile des dossiers partagés d'une VM Linux native.
///
/// - `auto` (défaut, VM existantes comprises) : virtio-fs si l'agent de l'invité a annoncé qu'il le
///   gère (et son noyau aussi), sinon CIFS par Samba comme avant : aucune VM n'est cassée par la
///   mise à jour, et le passage à virtio-fs se fait tout seul après la mise à jour de l'agent.
/// - `virtiofs` : toujours virtio-fs (pas de Samba pour cette VM).
/// - `cifs` : toujours CIFS par Samba (repli, ou noyau sans virtiofs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinuxShareBackend {
    #[default]
    Auto,
    Virtiofs,
    Cifs,
}

impl LinuxShareBackend {
    pub fn is_auto(&self) -> bool {
        *self == Self::Auto
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Virtiofs => "virtiofs",
            Self::Cifs => "cifs",
        }
    }
}

impl std::str::FromStr for LinuxShareBackend {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "auto" => Ok(Self::Auto),
            "virtiofs" => Ok(Self::Virtiofs),
            "cifs" => Ok(Self::Cifs),
            other => Err(format!(
                "pile « {other} » inconnue : auto, virtiofs ou cifs attendu"
            )),
        }
    }
}

/// Serveur SMB des dossiers partagés d'une VM Windows (étape 19k).
///
/// - `rust` : `fv-smbd`, notre serveur SMB 3 écrit en Rust (aucun Samba à installer).
/// - `samba` : `smbd` de Samba (Homebrew), l'ancien comportement, gardé comme repli explicite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowsShareBackend {
    Rust,
    Samba,
}

impl Default for WindowsShareBackend {
    fn default() -> Self {
        DEFAULT_WINDOWS_BACKEND
    }
}

/// Serveur utilisé quand rien n'est précisé.
pub const DEFAULT_WINDOWS_BACKEND: WindowsShareBackend = WindowsShareBackend::Rust;

impl WindowsShareBackend {
    pub fn is_default(&self) -> bool {
        *self == DEFAULT_WINDOWS_BACKEND
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Samba => "samba",
        }
    }
}

impl std::str::FromStr for WindowsShareBackend {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "rust" => Ok(Self::Rust),
            "samba" => Ok(Self::Samba),
            other => Err(format!(
                "serveur « {other} » inconnu : rust ou samba attendu"
            )),
        }
    }
}

/// Nom de partage tiré du nom du dossier : lettres sans accent, chiffres, `-` et `_` seulement.
fn share_name(path: &std::path::Path) -> String {
    let mut out = String::new();
    for c in path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
    {
        let c = match c {
            'à' | 'â' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' => 'i',
            'ô' | 'ö' => 'o',
            'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'É' | 'È' | 'Ê' => 'E',
            c => c,
        };
        // Accent séparé de sa lettre, comme macOS peut les écrire.
        if ('\u{300}'..='\u{36f}').contains(&c) {
            continue;
        }
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.truncate(24);
    let out = out.trim_matches('-');
    // Noms des partages internes, et section réservée de Samba.
    if out.is_empty()
        || ["FerrovisorTransfer", "FerrovisorOutbox", "global"]
            .iter()
            .any(|r| r.eq_ignore_ascii_case(out))
    {
        return "Dossier".into();
    }
    out.to_string()
}

impl SharingConfig {
    /// Lecteur du dossier dans Windows.
    pub fn letter(&self, folder: &SharedFolder) -> char {
        folder.letter.unwrap_or(self.drive_letter)
    }

    /// Ajoute un dossier : nom tiré du sien, lecteur libre en descendant depuis le premier (Z:, Y:…).
    /// `None` : il y en a déjà [`MAX_SHARED_FOLDERS`].
    pub fn add_folder(&mut self, path: PathBuf, read_only: bool) -> Option<&SharedFolder> {
        if self.folders.len() >= MAX_SHARED_FOLDERS {
            return None;
        }
        let free = |n: &str| !self.folders.iter().any(|f| f.name.eq_ignore_ascii_case(n));
        let base = if self.folders.is_empty() {
            DEFAULT_SHARE_NAME.to_string()
        } else {
            share_name(&path)
        };
        let name = std::iter::once(base.clone())
            .chain((2..).map(|n| format!("{base}-{n}")))
            .find(|n| free(n))?;
        let used: Vec<char> = self.folders.iter().map(|f| self.letter(f)).collect();
        let first = self.drive_letter;
        let letter = std::iter::once(first)
            .chain(('E'..='Z').rev())
            .find(|l| !used.contains(l))?;
        self.folders.push(SharedFolder {
            name,
            path,
            read_only,
            letter: (letter != first).then_some(letter),
        });
        self.folders.last()
    }
}

fn default_true() -> bool {
    true
}

impl Default for SharingConfig {
    fn default() -> Self {
        Self {
            clipboard: true,
            folders: Vec::new(),
            drive_letter: DEFAULT_DRIVE_LETTER,
            linux_backend: LinuxShareBackend::Auto,
            windows_backend: WindowsShareBackend::default(),
            guest_uid: 1000,
            guest_gid: 1000,
        }
    }
}

/// Firmware UEFI de la VM (phase 8).
///
/// Par défaut (VM existantes, ancien `config.json`) : le firmware EDK2 de Homebrew, sans
/// Secure Boot. `ferrovisor` : le firmware construit par `scripts/build-firmware.sh`
/// (Secure Boot compilé) ; `secure_boot` : les clés Ferrovisor et Microsoft sont enrôlées dans
/// `efi-vars.fd` (le démarrage vérifie les signatures). Voir `docs/phase-8.md`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirmwareConfig {
    /// Utilise le firmware Ferrovisor au lieu de celui de Homebrew.
    #[serde(default)]
    pub ferrovisor: bool,
    /// Secure Boot actif (clés enrôlées). Suppose `ferrovisor`.
    #[serde(default)]
    pub secure_boot: bool,
}

/// Nombre de ports du contrôleur xHCI des VM historiques (`p2`/`p3`).
pub const DEFAULT_XHCI_PORTS: u8 = 4;
/// Maximum accepté pour `p2`/`p3`.
pub const MAX_XHCI_PORTS: u8 = 15;

fn default_xhci_ports() -> u8 {
    DEFAULT_XHCI_PORTS
}

/// Règle « toujours connecter cet appareil à cette VM » (phase 9).
///
/// L'appareil est désigné par `vendor_id:product_id`. Règle lue et conservée telle quelle, mais
/// sans effet depuis l'étape 17b (USB abandonné).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbRule {
    pub vendor_id: u16,
    pub product_id: u16,
    /// Nom lisible (pour l'affichage seulement).
    #[serde(default)]
    pub name: String,
}

/// USB (phase 9, abandonné à l'étape 17b) : ports du contrôleur xHCI (matériel des anciennes
/// VM) ; `rules` et `redir` sont lus et réécrits tels quels mais ne servent plus à rien.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbConfig {
    /// Ports USB 2 et 3 du xHCI des anciennes VM (4 par défaut). Lu et conservé, sans effet.
    #[serde(default = "default_xhci_ports")]
    pub ports: u8,
    #[serde(default)]
    pub rules: Vec<UsbRule>,
    /// Phase 9b (abandonnée) : capture d'appareils par l'assistant USB privilégié. Lu et
    /// conservé, sans effet.
    #[serde(default)]
    pub redir: bool,
}

impl Default for UsbConfig {
    fn default() -> Self {
        Self {
            ports: DEFAULT_XHCI_PORTS,
            rules: Vec::new(),
            redir: false,
        }
    }
}

/// Écrans supplémentaires d'une VM, au plus.
pub const MAX_EXTRA_SCREENS: u32 = 2;

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Configuration complète d'une VM (stockée dans `config.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmConfig {
    pub id: Uuid,
    pub name: String,
    pub os: GuestOs,
    pub cpus: u32,
    pub memory_mib: u64,
    pub disk_gib: u64,
    pub install_iso: Option<PathBuf>,
    #[serde(default)]
    pub display: DisplayConfig,
    #[serde(default)]
    pub network: NetworkConfig,
    #[serde(default)]
    pub keyboard: KeyboardConfig,
    /// Carte son (sortie sur les haut-parleurs du Mac). Active par défaut, y compris pour les VM
    /// créées avant son arrivée ; changée VM arrêtée.
    #[serde(default = "default_true")]
    pub audio: bool,
    /// Micro du Mac dans la VM. Jamais activé sans demande ; sans effet si `audio` est faux.
    #[serde(default)]
    pub mic: bool,
    /// Prises USB pour les appareils du Mac (matériel : fixé VM arrêtée).
    #[serde(default)]
    pub usb_ports: bool,
    /// Écrans en plus du principal, 0 à [`MAX_EXTRA_SCREENS`] (matériel : fixé VM arrêtée).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub extra_screens: u32,
    /// Virtualisation imbriquée : la VM peut lancer ses propres VM (KVM sous Linux).
    #[serde(default)]
    pub nested: bool,
    /// L'app démarre cette VM à l'ouverture de session du Mac.
    #[serde(default)]
    pub start_at_login: bool,
    /// Instantanés pris sans demander.
    #[serde(default)]
    pub auto_snapshots: AutoSnapshots,
    /// Modèle : ne démarre pas, sert à créer d'autres VM par clonage.
    #[serde(default)]
    pub template: bool,
    #[serde(default)]
    pub sharing: SharingConfig,
    /// Média « Outils Ferrovisor » attaché (pilotes invité) : pris en compte à chaque démarrage.
    #[serde(default)]
    pub tools_media: bool,
    /// Firmware et Secure Boot (phase 8).
    #[serde(default)]
    pub firmware: FirmwareConfig,
    /// Ports USB et règles de connexion automatique (phase 9).
    #[serde(default)]
    pub usb: UsbConfig,
    /// Moteur d'exécution : `native`, ou `qemu` (valeur héritée, VM de l'ancien moteur, défaut à la lecture).
    #[serde(default)]
    pub backend: BackendKind,
    /// Installation de Windows entièrement automatique (`fvctl create --unattended`, phase 12) :
    /// l'`autounattend.xml` partitionne le disque, installe, crée le compte local, puis installe
    /// les outils et l'agent. Sans effet une fois l'ISO éjectée.
    #[serde(default)]
    pub unattended: bool,
    /// Réglages propres à Linux (étape 16a). Absent : VM Windows ou ancienne VM Linux sans ces
    /// réglages (les anciens `config.json` restent lisibles).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linux: Option<LinuxConfig>,
    pub created_at: DateTime<Utc>,
}

impl VmConfig {
    /// Crée une configuration Windows 11 ARM avec les valeurs par défaut.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            os: GuestOs::Windows11Arm,
            cpus: DEFAULT_CPUS,
            memory_mib: DEFAULT_MEMORY_MIB,
            disk_gib: DEFAULT_DISK_GIB,
            install_iso: None,
            display: DisplayConfig::default(),
            network: NetworkConfig::default(),
            keyboard: KeyboardConfig::default(),
            audio: true,
            mic: false,
            nested: false,
            usb_ports: true,
            extra_screens: 0,
            start_at_login: false,
            auto_snapshots: AutoSnapshots::default(),
            template: false,
            sharing: SharingConfig::default(),
            tools_media: false,
            firmware: FirmwareConfig::default(),
            usb: UsbConfig::default(),
            backend: BackendKind::default(),
            unattended: false,
            linux: None,
            created_at: Utc::now(),
        }
    }

    /// La 3D de cette VM et Secure Boot s'excluent : Windows avec le pilote signé par un certificat
    /// de test (mode test, ignoré sous Secure Boot).
    pub fn gpu3d_excludes_secure_boot(&self) -> bool {
        self.is_windows() && !self.display.gpu_driver_signed
    }

    /// Invité Windows 11 ARM ?
    pub fn is_windows(&self) -> bool {
        self.os == GuestOs::Windows11Arm
    }

    /// Invité Linux ?
    pub fn is_linux(&self) -> bool {
        self.os == GuestOs::Linux
    }

    /// Nouvelle configuration Linux (UEFI, matériel virtio, sans TPM ni outils Windows).
    pub fn new_linux(name: impl Into<String>, linux: LinuxConfig) -> Self {
        let mut c = Self::new(name);
        c.os = GuestOs::Linux;
        c.linux = Some(linux);
        // Étape 19e : les VM Linux neuves partagent leurs dossiers par virtio-fs (pas de Samba).
        c.sharing.linux_backend = LinuxShareBackend::Virtiofs;
        c
    }

    /// Valide la configuration par rapport à l'hôte courant.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.validate_with(&HostInfo::detect())
    }

    /// Valide la configuration par rapport à un hôte donné.
    pub fn validate_with(&self, host: &HostInfo) -> Result<(), ConfigError> {
        validate_name(&self.name)?;
        if self.cpus < 1 || self.cpus > host.cpus {
            return Err(ConfigError::InvalidCpus {
                cpus: self.cpus,
                max: host.cpus,
            });
        }
        let max_mib = host.memory_mib.map_or(u64::MAX, |m| m / 4 * 3);
        if self.memory_mib < 1 || self.memory_mib > max_mib {
            return Err(ConfigError::InvalidMemory {
                memory_mib: self.memory_mib,
                max_mib,
            });
        }
        if self.disk_gib < 1 {
            return Err(ConfigError::InvalidDisk(self.disk_gib));
        }
        Ok(())
    }
}

/// Vérifie qu'un nom respecte `[A-Za-z0-9 _-]{1,64}`.
pub fn validate_name(name: &str) -> Result<(), ConfigError> {
    let ok = !name.is_empty()
        && name.chars().count() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '_' || c == '-');
    if ok {
        Ok(())
    } else {
        Err(ConfigError::InvalidName(name.to_string()))
    }
}

/// Règle des noms donnés à une nouvelle VM : celle de [`validate_name`], sans espace au début ni à la
/// fin (invisible dans une liste). Les VM déjà nommées ainsi restent utilisables.
pub fn validate_new_name(name: &str) -> Result<(), ConfigError> {
    validate_name(name)?;
    if name.trim() != name {
        return Err(ConfigError::NameSpaces(name.to_string()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: HostInfo = HostInfo {
        cpus: 10,
        memory_mib: Some(16384),
    };

    #[test]
    fn defaults_valides() {
        let c = VmConfig::new("win11");
        assert_eq!((c.cpus, c.memory_mib, c.disk_gib), (4, 6144, 64));
        assert!(c.validate_with(&HOST).is_ok());
    }

    #[test]
    fn noms() {
        for ok in ["a", "Win 11_test-2", &"x".repeat(64)] {
            assert!(validate_name(ok).is_ok(), "{ok}");
        }
        for bad in ["", &"x".repeat(65), "../etc", "a/b", "é", "a.b", "a,b"] {
            assert!(validate_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn cpus_bornes() {
        let mut c = VmConfig::new("v");
        c.cpus = 0;
        assert!(matches!(
            c.validate_with(&HOST),
            Err(ConfigError::InvalidCpus { .. })
        ));
        c.cpus = 11;
        assert!(c.validate_with(&HOST).is_err());
        c.cpus = 10;
        assert!(c.validate_with(&HOST).is_ok());
    }

    #[test]
    fn memoire_75_pourcent() {
        let mut c = VmConfig::new("v");
        c.memory_mib = 12288;
        assert!(c.validate_with(&HOST).is_ok());
        c.memory_mib = 12289;
        assert!(matches!(
            c.validate_with(&HOST),
            Err(ConfigError::InvalidMemory { .. })
        ));
        c.memory_mib = 0;
        assert!(c.validate_with(&HOST).is_err());
    }

    #[test]
    fn disque_non_nul() {
        let mut c = VmConfig::new("v");
        c.disk_gib = 0;
        assert!(matches!(
            c.validate_with(&HOST),
            Err(ConfigError::InvalidDisk(0))
        ));
    }

    #[test]
    fn serialisation_aller_retour() {
        let mut c = VmConfig::new("win11");
        c.install_iso = Some(PathBuf::from("/tmp/win.iso"));
        let json = serde_json::to_string_pretty(&c).unwrap();
        assert!(json.contains("\"windows11_arm\""));
        let back: VmConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(c, back);
    }

    #[test]
    fn champs_optionnels_absents() {
        let json = r#"{"id":"67e55044-10b1-426f-9247-bb680e5fe0c8","name":"x","os":"linux",
            "cpus":2,"memory_mib":2048,"disk_gib":8,"install_iso":null,
            "created_at":"2026-01-01T00:00:00Z"}"#;
        let c: VmConfig = serde_json::from_str(json).unwrap();
        assert_eq!(c.display, DisplayConfig::default());
        assert_eq!(c.os, GuestOs::Linux);
        assert!(!c.tools_media);
        assert!(c.sharing.clipboard, "presse-papiers partagé par défaut");
        assert_eq!(c.firmware, FirmwareConfig::default());
        assert!(!c.firmware.ferrovisor && !c.firmware.secure_boot);
    }

    #[test]
    fn ancien_fichier_sans_linux_et_aller_retour_linux() {
        // Un config.json d'avant l'étape 16a (Linux ou Windows) n'a pas de champ `linux`.
        let json = r#"{"id":"67e55044-10b1-426f-9247-bb680e5fe0c8","name":"x","os":"linux",
            "cpus":2,"memory_mib":2048,"disk_gib":8,"install_iso":null,
            "created_at":"2026-01-01T00:00:00Z"}"#;
        let c: VmConfig = serde_json::from_str(json).unwrap();
        assert!(c.is_linux() && !c.is_windows());
        assert_eq!(c.linux, None);
        // Une VM Windows ne sérialise pas le champ.
        let w = serde_json::to_string(&VmConfig::new("w")).unwrap();
        assert!(!w.contains("\"linux\""));
        // Aller-retour Linux, sans aucun secret.
        let l = VmConfig::new_linux(
            "u",
            LinuxConfig {
                distro: LinuxDistro::Ubuntu,
                source: LinuxSource::CloudImage,
                username: Some("louis".into()),
                desktop: LinuxDesktop::Gnome,
            },
        );
        let s = serde_json::to_string(&l).unwrap();
        assert!(s.contains("\"cloud_image\"") && !s.to_lowercase().contains("password"));
        assert!(s.contains("\"gnome\""));
        // Une config d'avant 16d n'a pas de bureau : aucun.
        let old = s.replace(",\"desktop\":\"gnome\"", "");
        assert!(!old.contains("desktop"));
        let back: VmConfig = serde_json::from_str(&old).unwrap();
        assert_eq!(back.linux.unwrap().desktop, LinuxDesktop::None);
        assert_eq!(LinuxDistro::Kali.default_desktop(), LinuxDesktop::Xfce);
        assert_eq!(LinuxDistro::Ubuntu.default_desktop(), LinuxDesktop::Gnome);
        assert_eq!(LinuxDistro::Alpine.default_desktop(), LinuxDesktop::None);
        assert_eq!(serde_json::from_str::<VmConfig>(&s).unwrap(), l);
    }

    #[test]
    fn firmware_aller_retour() {
        let mut c = VmConfig::new("x");
        c.firmware = FirmwareConfig {
            ferrovisor: true,
            secure_boot: true,
        };
        let back: VmConfig = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back.firmware, c.firmware);
    }

    #[test]
    fn partage_presse_papiers() {
        let mut c = VmConfig::new("p");
        assert!(c.sharing.clipboard);
        c.sharing.clipboard = false;
        let s = serde_json::to_string(&c).unwrap();
        assert!(s.contains("\"clipboard\":false"));
        assert!(
            !serde_json::from_str::<VmConfig>(&s)
                .unwrap()
                .sharing
                .clipboard
        );
        // `sharing` présent mais vide : valeur par défaut.
        let json = r#"{"id":"67e55044-10b1-426f-9247-bb680e5fe0c8","name":"x","os":"linux",
            "cpus":2,"memory_mib":2048,"disk_gib":8,"install_iso":null,"sharing":{},
            "created_at":"2026-01-01T00:00:00Z"}"#;
        assert!(
            serde_json::from_str::<VmConfig>(json)
                .unwrap()
                .sharing
                .clipboard
        );
    }

    #[test]
    fn dossiers_partages_par_defaut_et_aller_retour() {
        // Ancienne config : aucun partage, lecteur Z.
        let json = r#"{"id":"67e55044-10b1-426f-9247-bb680e5fe0c8","name":"x","os":"linux",
            "cpus":2,"memory_mib":2048,"disk_gib":8,"install_iso":null,
            "sharing":{"clipboard":false},"created_at":"2026-01-01T00:00:00Z"}"#;
        let mut c: VmConfig = serde_json::from_str(json).unwrap();
        assert!(c.sharing.folders.is_empty());
        assert_eq!(c.sharing.drive_letter, 'Z');
        c.sharing.folders.push(SharedFolder {
            name: "Mac".into(),
            path: PathBuf::from("/Users/x/Mon dossier, test"),
            read_only: true,
            letter: None,
        });
        let s = serde_json::to_string(&c).unwrap();
        assert!(s.contains("\"read_only\":true"));
        assert_eq!(serde_json::from_str::<VmConfig>(&s).unwrap(), c);
    }

    #[test]
    fn clavier_par_defaut_et_aller_retour() {
        let json = r#"{"id":"67e55044-10b1-426f-9247-bb680e5fe0c8","name":"x","os":"linux",
            "cpus":2,"memory_mib":2048,"disk_gib":8,"install_iso":null,
            "created_at":"2026-01-01T00:00:00Z"}"#;
        let mut c: VmConfig = serde_json::from_str(json).unwrap();
        assert_eq!(c.keyboard.mode, KeyboardMode::Translate);
        assert_eq!(c.keyboard.guest_layout, GuestLayout::WindowsFrench);
        c.keyboard.mode = KeyboardMode::Physical;
        let s = serde_json::to_string(&c).unwrap();
        assert!(s.contains("\"physical\""));
        assert_eq!(serde_json::from_str::<VmConfig>(&s).unwrap(), c);
    }

    #[test]
    fn affichage_gpu_par_defaut_virtio() {
        let json = r#"{"id":"67e55044-10b1-426f-9247-bb680e5fe0c8","name":"x","os":"windows11_arm",
            "cpus":2,"memory_mib":2048,"disk_gib":8,"install_iso":null,
            "display":{"width":1280,"height":720},
            "created_at":"2026-01-01T00:00:00Z"}"#;
        let mut c: VmConfig = serde_json::from_str(json).unwrap();
        assert_eq!(c.display.gpu, GpuMode::Virtio);
        c.display.gpu = GpuMode::Virgl;
        let s = serde_json::to_string(&c).unwrap();
        assert!(s.contains("\"gpu\":\"virgl\""));
        assert_eq!(serde_json::from_str::<VmConfig>(&s).unwrap(), c);
        assert_eq!(GpuMode::parse("3d"), Some(GpuMode::Virgl));
        assert_eq!(GpuMode::parse("x"), None);
    }

    #[test]
    fn resolution_validation() {
        assert_eq!(
            Resolution::parse("1920x1080").unwrap().to_string(),
            "1920x1080"
        );
        assert_eq!(Resolution::parse(" 1280 × 800 ").unwrap().height, 800);
        assert!(Resolution::parse("1920").is_none() && Resolution::parse("ax1").is_none());
        // Largeur ramenée à un multiple de 8.
        let r = Resolution::normalize(1366, 768).unwrap();
        assert_eq!((r.width, r.height), (1360, 768));
        assert!(Resolution::normalize(1920, 1080).is_ok());
        assert!(Resolution::normalize(3840, 2400).is_ok());
        assert!(Resolution::normalize(639, 480).is_err());
        assert!(Resolution::normalize(800, 479).is_err());
        assert!(Resolution::normalize(5128, 1000).is_err());
        assert!(Resolution::normalize(3840, 2401).is_err(), "surface");
        assert!(Resolution::normalize(5120, 2880).is_err(), "surface");
        for (w, h) in COMMON_RESOLUTIONS {
            assert!(Resolution::normalize(w, h).is_ok(), "{w}x{h}");
        }
        assert_eq!(Resolution::check_scale(150), Ok(150));
        assert!(Resolution::check_scale(110).is_err());
    }

    #[test]
    fn affichage_ancienne_config_et_aller_retour() {
        // Une config d'avant l'étape 20a : mode « fit » (auto), pas de résolution, échelle auto.
        let old = r#"{"width":1920,"height":1080,"frontend":"app","resize":"auto","retina":true}"#;
        let d: DisplayConfig = serde_json::from_str(old).unwrap();
        assert_eq!(d.resize, ResizeMode::Auto);
        assert_eq!((d.fixed_resolution, d.scale_percent), (None, None));
        // Ancien mode « fixe » sans résolution : inchangé (résolution de l'invité non touchée).
        let d: DisplayConfig = serde_json::from_str(&old.replace("auto", "fixed")).unwrap();
        assert_eq!((d.resize, d.fixed_resolution), (ResizeMode::Fixed, None));
        // Nouveaux champs : aller-retour, et rien d'écrit tant qu'ils sont vides.
        let mut d = DisplayConfig::default();
        assert!(!serde_json::to_string(&d)
            .unwrap()
            .contains("fixed_resolution"));
        d.resize = ResizeMode::Fixed;
        d.fixed_resolution = Some(Resolution {
            width: 1280,
            height: 800,
        });
        d.scale_percent = Some(150);
        let back: DisplayConfig =
            serde_json::from_str(&serde_json::to_string(&d).unwrap()).unwrap();
        assert_eq!(back, d);
    }

    #[test]
    fn affichage_resize_et_retina() {
        // Ancienne config : valeurs par défaut Auto + Retina.
        let json = r#"{"id":"67e55044-10b1-426f-9247-bb680e5fe0c8","name":"x","os":"linux",
            "cpus":2,"memory_mib":2048,"disk_gib":8,"install_iso":null,
            "display":{"width":1280,"height":720},
            "created_at":"2026-01-01T00:00:00Z"}"#;
        let mut c: VmConfig = serde_json::from_str(json).unwrap();
        assert_eq!(c.display.resize, ResizeMode::Auto);
        assert!(c.display.retina);
        c.display.resize = ResizeMode::Fixed;
        c.display.retina = false;
        let s = serde_json::to_string(&c).unwrap();
        assert!(s.contains("\"resize\":\"fixed\"") && s.contains("\"retina\":false"));
        assert_eq!(serde_json::from_str::<VmConfig>(&s).unwrap(), c);
    }

    #[test]
    fn frontend_par_defaut_et_ancienne_config() {
        // Config de phase 0b : `display` sans `frontend`.
        let json = r#"{"id":"67e55044-10b1-426f-9247-bb680e5fe0c8","name":"x","os":"linux",
            "cpus":2,"memory_mib":2048,"disk_gib":8,"install_iso":null,
            "display":{"width":1280,"height":720},
            "created_at":"2026-01-01T00:00:00Z"}"#;
        let c: VmConfig = serde_json::from_str(json).unwrap();
        assert_eq!(c.display.frontend, DisplayFrontend::App);
        assert_eq!(c.display.width, 1280);
        // Ancienne valeur `qemu_window` : lue comme `App`, réécrite `app`.
        let f: DisplayFrontend = serde_json::from_str("\"qemu_window\"").unwrap();
        assert_eq!(f, DisplayFrontend::App);
        assert_eq!(serde_json::to_string(&f).unwrap(), "\"app\"");
    }

    #[test]
    fn backend_par_defaut_qemu_et_aller_retour() {
        // Une ancienne configuration (sans champ `backend`) reste une VM QEMU.
        let json = r#"{"id":"67e55044-10b1-426f-9247-bb680e5fe0c8","name":"x","os":"linux",
            "cpus":2,"memory_mib":2048,"disk_gib":8,"install_iso":null,
            "created_at":"2026-01-01T00:00:00Z"}"#;
        let mut c: VmConfig = serde_json::from_str(json).unwrap();
        assert_eq!(c.backend, BackendKind::Qemu);
        c.backend = BackendKind::Native;
        let s = serde_json::to_string(&c).unwrap();
        assert!(s.contains(r#""backend":"native""#), "{s}");
        assert_eq!(serde_json::from_str::<VmConfig>(&s).unwrap(), c);
        assert_eq!(BackendKind::parse("natif"), Some(BackendKind::Native));
        assert_eq!(BackendKind::parse("kvm"), None);
        assert_eq!(BackendKind::Qemu.as_str(), "qemu");
    }

    /// Configuration écrite par la phase 9 (la dernière avant `backend`), telle qu'elle est sur le
    /// disque d'un utilisateur : le moteur ne doit jamais devenir natif au chargement.
    const CONFIG_PHASE_9: &str = r#"{
      "id": "67e55044-10b1-426f-9247-bb680e5fe0c8", "name": "win11", "os": "windows11_arm",
      "cpus": 4, "memory_mib": 6144, "disk_gib": 64, "install_iso": null,
      "display": {"width": 1920, "height": 1080, "frontend": "app", "resize": "auto",
                  "retina": true, "gpu": "virtio", "gpu_driver_installed": false},
      "network": {"mode": "user"},
      "keyboard": {"mode": "translate", "guest_layout": "windows_french"},
      "sharing": {"clipboard": true, "folders": [], "drive_letter": "Z"},
      "tools_media": true,
      "firmware": {"ferrovisor": true, "secure_boot": true},
      "usb": {"ports": 4, "rules": [], "redir": false},
      "created_at": "2026-12-01T10:00:00Z"
    }"#;

    #[test]
    fn ancienne_config_sans_backend_reste_qemu_apres_mise_a_jour() {
        let c: VmConfig = serde_json::from_str(CONFIG_PHASE_9).unwrap();
        assert_eq!(c.backend, BackendKind::Qemu);
        // Le défaut des nouvelles VM n'influence jamais le chargement.
        assert_eq!(BackendKind::NEW_VM_DEFAULT, BackendKind::Native);
        assert_eq!(BackendKind::default(), BackendKind::Qemu);
        // Réécrite par une version récente, elle déclare désormais son moteur explicitement et
        // le garde au rechargement.
        let out = serde_json::to_string(&c).unwrap();
        assert!(out.contains(r#""backend":"qemu""#), "{out}");
        assert_eq!(
            serde_json::from_str::<VmConfig>(&out).unwrap().backend,
            BackendKind::Qemu
        );
    }

    #[test]
    fn ancienne_config_dans_un_bundle_garde_son_moteur() {
        let d = std::env::temp_dir().join(format!("fv-cfg-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        let b = crate::VmBundle::at(d.join("win11.fvm"));
        std::fs::create_dir_all(b.root()).unwrap();
        std::fs::write(b.config_path(), CONFIG_PHASE_9).unwrap();
        assert_eq!(b.load().unwrap().backend, BackendKind::Qemu);
        // Un `save` sans autre changement ne change pas le moteur.
        let c = b.load().unwrap();
        b.save(&c).unwrap();
        assert_eq!(b.load().unwrap().backend, BackendKind::Qemu);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Étape 17b : l'USB est retiré, mais le champ `usb` du `config.json` (règles « toujours
    /// connecter », `redir`, ports du xHCI) reste lu, et réécrit tel quel (aucune perte de données
    /// à l'aller-retour : `UsbConfig` est conservé dans `VmConfig`, seule la fonction a disparu).
    #[test]
    fn champ_usb_avec_regles_lu_et_conserve_a_l_enregistrement() {
        let usb = r#"{"ports": 8,
          "rules": [{"vendor_id": 4660, "product_id": 43981, "name": "Clé de test"},
                    {"vendor_id": 1133, "product_id": 49948}],
          "redir": true}"#;
        let json = CONFIG_PHASE_9.replace(r#"{"ports": 4, "rules": [], "redir": false}"#, usb);
        assert_ne!(json, CONFIG_PHASE_9);
        let c: VmConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(c.usb.ports, 8);
        assert!(c.usb.redir);
        assert_eq!(c.usb.rules.len(), 2);
        assert_eq!(c.usb.rules[0].name, "Clé de test");
        assert_eq!(c.usb.rules[1].name, "");

        let d = std::env::temp_dir().join(format!("fv-cfg-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        let b = crate::VmBundle::at(d.join("win11.fvm"));
        std::fs::create_dir_all(b.root()).unwrap();
        std::fs::write(b.config_path(), &json).unwrap();
        let loaded = b.load().unwrap();
        assert_eq!(loaded, c);
        b.save(&loaded).unwrap();
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(b.config_path()).unwrap()).unwrap();
        let original: serde_json::Value = serde_json::from_str(&json).unwrap();
        // Les règles et `redir` sont identiques ; seul le nom absent est écrit vide.
        assert_eq!(written["usb"]["redir"], original["usb"]["redir"]);
        assert_eq!(written["usb"]["ports"], original["usb"]["ports"]);
        assert_eq!(written["usb"]["rules"][0], original["usb"]["rules"][0]);
        assert_eq!(written["usb"]["rules"][1]["vendor_id"], 1133);
        assert_eq!(b.load().unwrap(), c);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn libelles_des_moteurs() {
        assert_eq!(BackendKind::Qemu.label(), "ancien moteur");
        assert!(BackendKind::Native.label().contains("natif"));
    }
}

#[cfg(test)]
mod tests_reseau {
    use super::*;

    #[test]
    fn ancienne_config_reste_mode_user_sans_cartes() {
        let c: NetworkConfig = serde_json::from_str(r#"{"mode": "user"}"#).unwrap();
        assert!(!c.uses_netd());
        // Sérialisation inchangée pour une VM historique : pas de champ `adapters`.
        assert_eq!(serde_json::to_string(&c).unwrap(), r#"{"mode":"user"}"#);
        let v: NetworkConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(v, c);
    }

    #[test]
    fn cartes_aller_retour_et_mac_stable() {
        let a = NetAdapter::new("partage");
        assert!(a.mac.starts_with("52:54:00:") && a.mac.len() == 17);
        assert_ne!(a.mac, NetAdapter::new("partage").mac);
        let c = NetworkConfig {
            mode: NetworkMode::User,
            adapters: vec![a.clone()],
        };
        let s = serde_json::to_string(&c).unwrap();
        let back: NetworkConfig = serde_json::from_str(&s).unwrap();
        assert_eq!(back, c);
        assert!(back.uses_netd());
    }

    #[test]
    fn dossiers_partages_noms_et_lecteurs() {
        let mut s = SharingConfig::default();
        let mut add = |p: &str| {
            let f = s.add_folder(p.into(), false).cloned();
            f.map(|f| (f.name.clone(), s.letter(&f)))
        };
        assert_eq!(add("/Users/x/Documents").unwrap(), ("Mac".into(), 'Z'));
        assert_eq!(
            add("/Users/x/Été 2026 (été)").unwrap(),
            ("Ete-2026-ete".into(), 'Y')
        );
        assert_eq!(
            add("/Users/x/Documents").unwrap(),
            ("Documents".into(), 'X')
        );
        assert_eq!(
            add("/Volumes/documents").unwrap(),
            ("documents-2".into(), 'W')
        );
        assert_eq!(add("/Users/x/日本").unwrap(), ("Dossier".into(), 'V'));
        for _ in 5..MAX_SHARED_FOLDERS {
            assert!(add("/a/b").is_some());
        }
        assert!(add("/a/b").is_none());
        // Un dossier retiré libère son lecteur ; les autres gardent le leur.
        s.folders.remove(0);
        let f = s.add_folder("/a/zz".into(), true).cloned().unwrap();
        assert_eq!((f.name.as_str(), s.letter(&f), f.letter), ("zz", 'Z', None));
        assert_eq!(s.letter(&s.folders[0]), 'Y');
    }

    #[test]
    fn lien_degrade_et_sortie_absents_par_defaut_et_sans_mot_de_passe() {
        use fv_net::egress::EgressConfig;
        use fv_net::shaping::profile;
        let mut a = NetAdapter::new("partage");
        let j = serde_json::to_string(&a).unwrap();
        assert!(!j.contains("shaping") && !j.contains("egress"), "{j}");
        a.shaping = profile("3g").unwrap();
        a.egress = EgressConfig::Socks5 {
            host: "127.0.0.1".into(),
            port: 1080,
            user: Some("louis".into()),
            dns: None,
        };
        let j = serde_json::to_string(&a).unwrap();
        assert!(
            j.contains("\"shaping\"") && j.contains("socks5") && j.contains("louis"),
            "{j}"
        );
        assert!(!j.contains("password") && !j.contains("pass"), "{j}");
        let back: NetAdapter = serde_json::from_str(&j).unwrap();
        assert_eq!(back, a);
        // Ancienne configuration : sans ces champs.
        let old: NetAdapter =
            serde_json::from_str(r#"{"network":"partage","mac":"52:54:00:00:00:01"}"#).unwrap();
        assert!(old.shaping.is_none() && old.egress.is_default());
    }
}
