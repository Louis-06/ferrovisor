//! Protocole hôte ↔ agent invité : messages JSON, un par ligne, enveloppe
//! `{"v":1,"type":"…",…}`. Aucune dépendance système (compilé pour macOS et Windows).

use serde::{Deserialize, Serialize};

pub mod regional;

/// Version du protocole.
pub const PROTOCOL_VERSION: u32 = 1;
/// Longueur maximale d'une ligne (octets, hors saut de ligne) : 8 Mio.
pub const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
/// Nom du port virtio-série côté invité (`\\.\Global\<nom>`).
/// Fonction `Hello.features` : l'agent Linux sait monter virtio-fs et son noyau le gère (19e).
pub const FEATURE_VIRTIOFS: &str = "virtiofs";
/// Linux : plusieurs dossiers partagés à la fois (champ `others` de `MountFolder` et `MountVirtiofs`).
pub const FEATURE_FOLDERS: &str = "folders";
/// L'agent Windows place le curseur sur les écrans supplémentaires (`PointerAt`).
pub const FEATURE_SCREENS: &str = "screens";

pub const PORT_NAME: &str = "io.github.ferrovisor.agent.0";

/// Chaîne secrète (mot de passe) : sérialisée comme une chaîne ordinaire, mais jamais affichée
/// par `Debug` (ni dans les journaux de l'hôte ni dans ceux de l'invité).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Valeur en clair : à n'utiliser que pour l'authentification.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// Message envoyé par l'hôte à l'agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMessage {
    Hello {
        host_version: String,
    },
    Ping {
        id: u64,
    },
    ClipboardSet {
        text: String,
    },
    /// Repli de la phase 2c : taille arbitraire via `ChangeDisplaySettingsExW`.
    SetResolution {
        width: u32,
        height: u32,
    },
    /// Mise à l'échelle de l'affichage de Windows, en pourcentage (100, 125, 150, 175, 200…) ;
    /// l'agent arrondit au cran le plus proche.
    SetDisplayScale {
        percent: u32,
    },
    Shutdown {
        reboot: bool,
    },
    /// Réglage « presse-papiers partagé » de la VM (étape 16d) : envoyé à la connexion puis à
    /// chaque changement. Désactivé, l'assistant Linux ne lit ni ne transmet plus rien. Un agent
    /// qui ne le connaît pas l'ignore (le réglage reste appliqué par l'hôte).
    ClipboardSharing {
        enabled: bool,
    },
    /// Demande un rapport de diagnostic de l'affichage (réponse : `GuestMessage::Diagnostics`).
    Diagnose,
    /// Monte (ou remonte) le dossier partagé : connexion SMB `unc` avec `user`/`password`,
    /// lecteur `letter` (« Z »), étiquette `label` (« Mac »). Réponse : `MountResult`.
    MountShare {
        unc: String,
        user: String,
        password: Secret,
        letter: String,
        label: String,
    },
    /// Linux (étape 16e) : monte le dossier partagé en CIFS sous `/media/ferrovisor-<name>`
    /// (`unc` = `\\10.0.2.4\<partage>`). `read_only` : monté en lecture seule. Le mot de passe est
    /// gardé par l'agent (fichier root 0600) pour remonter le dossier après un redémarrage, sans
    /// attendre l'hôte. Réponse : `MountResult` (`letter` = nom, `message` = point de montage).
    MountFolder {
        unc: String,
        user: String,
        password: Secret,
        name: String,
        #[serde(default)]
        read_only: bool,
        /// Autres dossiers partagés, à garder montés ; les dossiers absents d'ici sont démontés.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        others: Vec<String>,
    },
    /// Linux (étape 19e) : monte le dossier partagé par virtio-fs (`mount -t virtiofs <tag>`) sous
    /// `/media/ferrovisor-<name>`, sans réseau ni mot de passe. N'est envoyé qu'à un agent qui
    /// annonce la fonction `virtiofs` dans son `Hello`. Même réponse que `MountFolder`.
    MountVirtiofs {
        tag: String,
        name: String,
        #[serde(default)]
        read_only: bool,
        /// Autres dossiers partagés, à garder montés ; les dossiers absents d'ici sont démontés.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        others: Vec<String>,
    },
    /// Linux (étape 19e) : les transferts (glisser-déposer, presse-papiers de fichiers, fichiers de
    /// l'invité vers le Mac) passent par virtio-fs : `transfer_tag` (lecture) et `outbox_tag`
    /// (écriture) sont montés le temps d'un transfert. Réponse : `TransferResult`.
    MountTransferVirtiofs {
        transfer_tag: String,
        outbox_tag: String,
    },
    /// Linux : démonte `name` et l'oublie (`name` vide : tout dossier monté par Ferrovisor).
    /// Réponse : `MountResult`.
    UnmountFolder {
        #[serde(default)]
        name: String,
    },
    /// Linux : copie les chemins `paths` de l'invité (absolus) dans la boîte d'envoi de l'hôte
    /// (`\\10.0.2.4\FerrovisorOutbox\<id>\`), avec les droits de l'utilisateur principal de
    /// l'invité. Réponses : `ExportProgress` puis `ExportResult` (comme `ExportFiles`).
    FetchFiles {
        id: String,
        paths: Vec<String>,
    },
    /// Démonte le lecteur `letter` (partage retiré). Réponse : `MountResult`.
    UnmountShare {
        letter: String,
    },
    /// Connecte (sans lettre de lecteur) le partage « transfert » de l'hôte : `unc` est
    /// `\\10.0.2.4\FerrovisorTransfer`. Idempotent, renvoyé à chaque `Hello`. Réponse :
    /// `TransferResult`.
    MountTransfer {
        unc: String,
        user: String,
        password: Secret,
    },
    /// Glisser-déposer Mac → Windows (phase 4a) : dépose les éléments `paths` (chemins UNC
    /// complets `\\10.0.2.4\FerrovisorTransfer\<id>\<nom>`) à l'endroit `(x, y)` de l'écran
    /// Windows (pixels), comme un vrai glisser-déposer. Réponse : `DropResult` portant le même `id`.
    DropFiles {
        id: String,
        x: i32,
        y: i32,
        paths: Vec<String>,
    },
    /// Fichiers de Windows vers le Mac (phase 4b) : copie les éléments de `source` dans la
    /// « boîte d'envoi » (`\\10.0.2.4\FerrovisorOutbox\<id>\`). Réponses : `ExportProgress`
    /// (au plus 4/s) puis `ExportResult` portant le même `id`.
    ExportFiles {
        id: String,
        source: ExportSource,
    },
    /// Annule l'export `id` en cours (réponse : `ExportResult { ok: false }`).
    ExportCancel {
        id: String,
    },
    /// Glisser Windows → Mac : l'utilisateur sort de la vue en tenant le bouton. L'agent place en
    /// `(x, y)` (pixels de l'écran Windows) une fenêtre cible de glisser-déposer ; si un glisser
    /// OLE est en cours, il reçoit ses fichiers. Réponse : `DragFiles` (vide si aucun glisser).
    DragProbe {
        seq: u64,
        x: i32,
        y: i32,
    },
    /// Fin de la session de glisser côté Mac : `dropped` = les fichiers ont été déposés. L'agent
    /// répond au glisser OLE de Windows par copie (`dropped`) ou par aucun effet, puis retire sa
    /// fenêtre cible.
    DragFinish {
        seq: u64,
        dropped: bool,
    },
    /// Copier-coller Mac → Windows : place les éléments `paths` (UNC du partage de transfert,
    /// comme `DropFiles`) dans le presse-papiers de Windows (`CF_HDROP`, copie). Réponse :
    /// `ClipboardPutResult`.
    ClipboardPutFiles {
        id: String,
        paths: Vec<String>,
    },
    /// Test (débogage, `fvctl agent … make-test-file`) : l'assistant crée dans le dossier
    /// temporaire de l'utilisateur un fichier `name` de `size` octets (contenu `test_file_byte`)
    /// portant un flux NTFS alternatif `:Zone.Identifier`, puis l'annonce comme fichier du
    /// presse-papiers (`ClipboardFiles`) pour pouvoir l'exporter.
    TestStreamFile {
        name: String,
        size: u64,
    },
    /// Mise à jour de l'agent (traitée par le **service**, jamais relayée à l'assistant) : un
    /// morceau de la nouvelle `fv-agent.exe`, à `offset` octets du début. Le morceau d'offset 0
    /// repart de zéro ; un offset qui ne suit pas le précédent fait échouer la mise à jour
    /// (`UpdateResult { ok: false }`). Les morceaux réussis ne reçoivent aucune réponse.
    UpdateAgentChunk {
        offset: u64,
        data_b64: String,
    },
    /// Fin de la mise à jour : le service vérifie `size` et `sha256` (hexadécimal) du fichier
    /// reçu, le remplace, répond `UpdateResult` puis redémarre.
    UpdateAgentCommit {
        sha256: String,
        size: u64,
    },
    /// Remet l'horloge murale de l'invité (CLOCK_REALTIME sous Linux) à `unix_ms` (millisecondes
    /// depuis 1970). Envoyé par l'hôte après la restauration d'un instantané à chaud : l'horloge
    /// monotone de l'invité n'avance pas pendant l'absence (sinon `systemd` croit ses services
    /// bloqués et les tue, étape 18a), donc l'heure murale retarde de la durée écoulée. L'agent
    /// n'applique l'heure que si l'écart dépasse une seconde. Sans réponse.
    SyncClock {
        unix_ms: u64,
    },
    /// Mode Cohérence (phase 6a) : `enabled` masque la barre des tâches de Windows et règle la
    /// zone de travail sur `work_area` (pixels de l'écran Windows) ; la liste des fenêtres est
    /// alors suivie et envoyée (`WindowsUpdate`). **Bail** : l'hôte renvoie ce message à
    /// intervalle régulier (battement) ; si `lease_ms` (0 : 8 000 ms) s'écoule sans nouveau
    /// message, l'agent considère l'hôte perdu et restaure tout (barre des tâches, zone de
    /// travail, et `restore_size` s'il est donné et que la résolution a changé). `enabled: false`
    /// restaure tout de suite. Réponse : `CoherenceResult` (au premier message d'une série et à
    /// chaque changement d'état ; pas à chaque battement).
    Coherence {
        enabled: bool,
        #[serde(default)]
        work_area: Option<Rect>,
        #[serde(default)]
        lease_ms: u32,
        #[serde(default)]
        restore_size: Option<Size>,
    },
    /// Met la fenêtre `id` (HWND annoncé par `WindowsUpdate`) au premier plan.
    WindowActivate {
        id: u64,
    },
    /// Demande la fermeture de la fenêtre `id` (`WM_CLOSE`).
    WindowClose {
        id: u64,
    },
    /// Minimise la fenêtre `id`.
    WindowMinimize {
        id: u64,
    },
    /// Restaure la fenêtre `id` (minimisée ou maximisée).
    WindowRestore {
        id: u64,
    },
    /// Windows à plusieurs écrans : met le curseur en (`x`, `y`) sur l'écran supplémentaire `screen` (1 pour le premier), vu par
    /// l'hôte à la taille `width` × `height`. Les clics suivent par la souris virtuelle.
    PointerAt {
        screen: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    /// Demande une liste des fenêtres tout de suite (réponse : `WindowsUpdate`), cohérence ou non.
    ListWindows,
    /// Ouvre le menu Démarrer (touche Windows).
    StartMenu,
    /// Test (débogage, `fvctl agent … launch`) : lance `target` (exécutable, document, URL)
    /// dans la session de l'utilisateur, par `ShellExecute`. Réponse : `LaunchResult`.
    LaunchApp {
        target: String,
    },
    /// Test (phase 7a, `fvctl agent … exec`) : exécute `command` dans le **service** (Windows :
    /// `cmd.exe /C` en LocalSystem, session 0, sans bureau ; Linux : `sh -c` en root), sortie
    /// standard et erreur réunies, au plus `timeout_ms` ms. Réponse : `ExecResult`. Équivalent,
    /// pour l'hôte, de la mise à jour de l'agent (qui remplace déjà un exécutable exécuté avec
    /// les droits maximaux) : réservé au débogage.
    Exec {
        id: u64,
        command: String,
        timeout_ms: u64,
    },
    /// Demande les informations de l'invité (réponse : `GuestMessage::Info`). Étape 16c : traité
    /// par l'agent Linux ; l'agent Windows l'ignore (l'hôte se rabat sur le `Hello`).
    Info,
    /// Linux (étape 16h) : identité d'un **clone** : nom d'hôte `hostname` (nom DNS déjà assaini
    /// par l'hôte ; l'agent le revalide), `/etc/hosts` mis à jour si l'ancien nom y figure, et,
    /// selon les indicateurs, nouveau `/etc/machine-id` et nouvelles clés SSH de l'hôte. Idempotent
    /// (rejoué sans mal). Réponse : `IdentityResult`. Aucun mot de passe : le compte ne change pas.
    SetIdentity {
        hostname: String,
        #[serde(default)]
        machine_id: bool,
        #[serde(default)]
        ssh_keys: bool,
    },
    /// Pilote 3D (traité par le **service**) : un morceau du fichier `name` du paquet viogpu3d, à
    /// `offset` octets du début (le morceau d'offset 0 repart de zéro ; un offset qui ne suit pas
    /// le précédent, ou un nom hors de la liste autorisée, fait échouer avec `GpuDriverResult`).
    /// Les morceaux réussis ne reçoivent aucune réponse.
    GpuDriverFile {
        name: String,
        offset: u64,
        data_b64: String,
    },
    /// Pilote 3D (traité par le service) : `action` sur le paquet déposé par `GpuDriverFile`
    /// (`files` : tailles et SHA-256 attendus, revérifiés sur disque). `testsigning` : à
    /// l'installation, active le mode test de Windows (`bcdedit`) ; à la désinstallation, le
    /// désactive. Réponse : `GpuDriverResult` (l'installation peut durer plusieurs minutes).
    GpuDriver {
        id: u64,
        action: GpuDriverAction,
        #[serde(default)]
        files: Vec<GpuDriverFileInfo>,
        #[serde(default)]
        testsigning: bool,
        /// Retire explicitement les politiques Code Integrity actives (hors politiques du
        /// système) qui empêcheraient le chargement du pilote. Sans cet indicateur, une telle
        /// politique fait échouer l'installation (étape `politique-ci`) sans rien modifier :
        /// l'agent ne retire jamais une politique de lui-même.
        #[serde(default)]
        remove_ci_policy: bool,
    },
}

/// Opération demandée par `HostMessage::GpuDriver`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuDriverAction {
    /// Ne modifie rien : renvoie l'état (mode test, certificat, pilote, adaptateur).
    Status,
    /// Certificat (Root + TrustedPublisher), mode test si demandé, `pnputil /add-driver /install`.
    Install,
    /// Retire le pilote 3D (retour au pilote 2D), certificat, et mode test si demandé.
    Uninstall,
}

/// Fichier du paquet viogpu3d : nom, taille et empreinte SHA-256 (hexadécimal).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuDriverFileInfo {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

/// État du pilote 3D dans Windows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuDriverStatus {
    /// Mode test de Windows (`testsigning`) actif dans la configuration de démarrage.
    pub testsigning: bool,
    /// Démarrage sécurisé (Secure Boot) actif : interdit le mode test.
    #[serde(default)]
    pub secure_boot: Option<bool>,
    /// Certificat de signature de test présent dans le magasin Root.
    pub certificate: bool,
    /// Nom publié (`oemNN.inf`) du pilote viogpu3d s'il est dans le magasin de pilotes.
    #[serde(default)]
    pub published_name: Option<String>,
    /// Adaptateur graphique virtio vu par Windows (« nom | état | code d'erreur »), s'il est lu.
    #[serde(default)]
    pub adapter: String,
    /// Politiques Code Integrity actives hors politiques du système (`citool --list-policies`).
    /// Une politique appliquée peut empêcher Windows de charger `viogpu3d.sys` (erreur 39,
    /// événements 3077 / 3004).
    #[serde(default)]
    pub ci_policies: Vec<CiPolicy>,
    /// `citool` a répondu et sa sortie a été comprise : `ci_policies` vide veut alors dire
    /// « aucune politique ». Faux : sortie illisible (outil absent, version inconnue) **ou agent
    /// plus ancien que ce champ** (le champ manque dans son compte rendu) : l'absence de politique
    /// n'est pas établie. C'était la cause de « politique Code Integrity : aucune » affiché pour
    /// une image dont l'agent était antérieur à la détection (étape 18a).
    #[serde(default)]
    pub ci_read: bool,
    /// Fichiers `*.cip` du dossier `CodeIntegrity\CiPolicies\Active` (indépendant de la langue),
    /// lus quand `citool` est illisible, pour le diagnostic seulement.
    #[serde(default)]
    pub ci_files: Vec<String>,
}

/// Politique Code Integrity de l'invité, vue par `citool`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiPolicy {
    /// Identifiant (GUID, sans accolades).
    pub id: String,
    pub name: String,
    pub signed: bool,
    /// Le fichier de la politique est encore sur le disque (`IsOnDisk`). Faux alors que la
    /// politique reste appliquée : elle a déjà été retirée et ne disparaît qu'au redémarrage de
    /// Windows (`citool --remove-policy` répondrait 0x80070490 « introuvable »).
    #[serde(default = "vrai")]
    pub on_disk: bool,
}

fn vrai() -> bool {
    true
}

/// Lit la sortie de `citool.exe --list-policies --json` : les politiques **appliquées**
/// (`IsEnforced`), qui ne sont pas des politiques du système (`IsSystemPolicy`) et ne sont pas en
/// mode audit (une politique en audit journalise sans bloquer). Sortie illisible : liste vide
/// (utiliser [`parse_ci_policies_checked`] pour distinguer « aucune » de « illisible »).
pub fn parse_ci_policies(citool_json: &str) -> Vec<CiPolicy> {
    parse_ci_policies_checked(citool_json).unwrap_or_default()
}

/// Comme [`parse_ci_policies`], mais `None` si la sortie n'est pas un JSON de `citool` (le JSON
/// est indépendant de la langue de Windows : seul le texte sans `--json` est traduit). Du texte
/// avant le JSON (bannière) ou après (erreur sur stderr ajoutée à la sortie) est ignoré.
pub fn parse_ci_policies_checked(citool_json: &str) -> Option<Vec<CiPolicy>> {
    // Le JSON peut être précédé de texte (bannière) : on part de la première accolade.
    let start = citool_json.find('{')?;
    let v = serde_json::Deserializer::from_str(&citool_json[start..])
        .into_iter::<serde_json::Value>()
        .next()?
        .ok()?;
    let list = v.get("Policies")?.as_array()?;
    let flag = |p: &serde_json::Value, k: &str| p.get(k).and_then(|b| b.as_bool()).unwrap_or(false);
    let text = |p: &serde_json::Value, k: &str| {
        p.get(k)
            .and_then(|s| s.as_str())
            .unwrap_or_default()
            .trim_matches(|c| c == '{' || c == '}')
            .to_string()
    };
    Some(
        list.iter()
            .filter(|p| flag(p, "IsEnforced") && !flag(p, "IsSystemPolicy"))
            .filter(|p| {
                !p.get("PolicyOptions")
                    .and_then(|o| o.as_array())
                    .is_some_and(|o| {
                        o.iter()
                            .any(|x| x.as_str().is_some_and(|s| s == "Enabled:Audit Mode"))
                    })
            })
            .map(|p| CiPolicy {
                id: text(p, "PolicyID"),
                name: text(p, "FriendlyName"),
                signed: flag(p, "IsSignedPolicy"),
                on_disk: p.get("IsOnDisk").and_then(|b| b.as_bool()).unwrap_or(true),
            })
            .collect(),
    )
}

/// Rectangle en pixels de l'écran Windows (origine en haut à gauche).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Marges en pixels autour d'un rectangle (côté gauche, haut, droit, bas).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Margins {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl Margins {
    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }
}

/// Taille en pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

/// Nature d'une fenêtre de premier niveau (détermine son niveau côté Mac).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    Normal,
    /// Fenêtre sans barre de titre (menu Démarrer, panneaux, notifications).
    Popup,
    /// Menu (`#32768`, menu contextuel, liste déroulante).
    Menu,
    Tooltip,
    Dialog,
}

/// Une fenêtre de premier niveau de Windows, telle que vue par l'agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    /// `HWND`.
    pub id: u64,
    pub pid: u32,
    pub title: String,
    /// Rectangle visible (`DWMWA_EXTENDED_FRAME_BOUNDS`, sans les ombres).
    pub rect: Rect,
    /// Ordre Z : 0 = au-dessus de toutes les autres.
    pub z: u32,
    pub kind: WindowKind,
    /// `HWND` de la fenêtre propriétaire (0 : aucune).
    pub owner: u64,
    pub topmost: bool,
    pub foreground: bool,
    pub minimized: bool,
    /// Bordures de redimensionnement invisibles (écart `GetWindowRect` − cadre DWM) d'une fenêtre
    /// redimensionnable et non maximisée ; nul sinon. Absent chez un agent plus ancien.
    #[serde(default, skip_serializing_if = "Margins::is_zero")]
    pub grab: Margins,
    /// Chemin de l'exécutable du processus (phase 6b), tel que rendu par
    /// `QueryFullProcessImageNameW`. Vide : fenêtre sans application (menus, info-bulles, shell…)
    /// ou agent plus ancien.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub exe_path: String,
    /// Nom d'application affiché (FileDescription de l'exécutable, sinon nom de fichier).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub app_name: String,
    /// AppUserModelID de la fenêtre ou du processus s'il existe (regroupement de la barre des
    /// tâches : PWA d'Edge, applications empaquetées) ; vide sinon.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub app_id: String,
}

/// Liste de fenêtres produite par un relais de l'agent (extension GNOME Shell).
pub fn parse_windows(json: &str) -> Result<Vec<WindowInfo>, String> {
    serde_json::from_str(json).map_err(|e| e.to_string())
}

/// Clé de regroupement des fenêtres en applications (phase 6b) : l'`app_id` s'il existe, sinon le
/// chemin de l'exécutable en minuscules. `None` : fenêtre sans application. Même règle côté hôte
/// (`AppKey.key` en Swift).
pub fn app_key(app_id: &str, exe_path: &str) -> Option<String> {
    if !app_id.is_empty() {
        Some(format!("id:{app_id}"))
    } else if !exe_path.is_empty() {
        Some(format!("exe:{}", exe_path.to_lowercase()))
    } else {
        None
    }
}

/// Octet d'indice `i` du fichier de `HostMessage::TestStreamFile` (pseudo-aléatoire, déterministe).
pub fn test_file_byte(i: u64) -> u8 {
    (i.wrapping_mul(2_654_435_761) >> 13) as u8
}

/// D'où l'agent prend les fichiers à exporter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportSource {
    /// Le presse-papiers de Windows, tel qu'annoncé par `ClipboardFiles { seq }`.
    Clipboard(u64),
    /// Le glisser Windows → Mac annoncé par `DragFiles { seq }`.
    Drag(u64),
}

/// Un élément (fichier ou dossier) annoncé par l'agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileItem {
    /// Nom seul (sans dossier parent).
    pub name: String,
    pub is_dir: bool,
    /// Taille en octets (pour un dossier : somme de son contenu, éventuellement partielle).
    pub size: u64,
}

/// Niveau d'un message de journal de l'agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

/// Message envoyé par l'agent à l'hôte.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GuestMessage {
    Hello {
        agent_version: String,
        os_version: String,
        hostname: String,
        user: String,
        /// Empreinte SHA-256 (hexadécimal minuscule) de l'exécutable de l'agent en cours
        /// d'exécution. Absente (vide) chez un agent antérieur à la mise à jour par l'hôte :
        /// il ne sait alors pas se mettre à jour.
        #[serde(default)]
        agent_build: String,
        /// Famille du système de l'invité : `windows` ou `linux` (vide chez un agent antérieur à
        /// l'étape 16c : Windows).
        #[serde(default)]
        os: String,
        /// Fonctions de l'agent (étape 19e) : `virtiofs` si l'agent sait monter virtio-fs **et**
        /// que le noyau de l'invité le gère. Absent chez un agent plus ancien.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        features: Vec<String>,
    },
    Pong {
        id: u64,
    },
    /// Réponse à `SetIdentity` : `ok` seulement si tout ce qui était demandé est en place.
    IdentityResult {
        ok: bool,
        /// Nom d'hôte en vigueur après l'opération.
        hostname: String,
        /// Un nouvel identifiant de machine a été écrit.
        #[serde(default)]
        machine_id_changed: bool,
        /// De nouvelles clés d'hôte SSH ont été générées.
        #[serde(default)]
        ssh_keys_changed: bool,
        message: String,
    },
    ClipboardChanged {
        text: String,
    },
    ResolutionResult {
        ok: bool,
        width: u32,
        height: u32,
        message: String,
    },
    /// Réponse à `SetDisplayScale` : `percent` est l'échelle effectivement en vigueur.
    ScaleResult {
        ok: bool,
        percent: u32,
    },
    Log {
        level: LogLevel,
        text: String,
    },
    /// Réponse à `Diagnose` : rapport texte lisible (affichage, service de redimensionnement,
    /// échelle DPI, fin du journal de l'agent).
    Diagnostics {
        text: String,
    },
    /// Réponse à `MountShare` / `UnmountShare` : `letter` est le lecteur concerné.
    MountResult {
        ok: bool,
        letter: String,
        message: String,
    },
    /// Réponse à `MountTransfer`.
    TransferResult {
        ok: bool,
        message: String,
    },
    /// Réponse à `DropFiles`. `effect` : effet de dépôt rendu par la cible (1 = copie, 0 =
    /// aucun). `ok && effect == 0` : la cible a refusé et les éléments ont été copiés sur le
    /// Bureau de l'utilisateur (repli, voir `message`). `!ok` : rien n'a été déposé.
    DropResult {
        id: String,
        ok: bool,
        effect: u32,
        message: String,
    },
    /// Le presse-papiers de Windows contient des fichiers (`CF_HDROP`), ou plus aucun (`items`
    /// vide). `seq` identifie ce contenu (numéro de séquence du presse-papiers Windows) ; les
    /// chemins complets restent dans l'agent.
    ClipboardFiles {
        seq: u64,
        items: Vec<FileItem>,
        total_size: u64,
        /// Ré-annonce de l'état existant (nouveau lien de l'hôte, redémarrage de l'agent) et non
        /// d'une copie que l'utilisateur vient de faire : l'hôte ne doit pas s'en servir pour
        /// remplacer son propre presse-papiers.
        #[serde(default)]
        replay: bool,
    },
    /// Progression d'un export (au plus 4 messages par seconde).
    ExportProgress {
        id: String,
        done_bytes: u64,
        total_bytes: u64,
    },
    /// Fin d'un export. `items` : noms (dans la boîte d'envoi, `<id>/<nom>`) dans l'ordre des
    /// éléments annoncés, uniques même si deux éléments portaient le même nom.
    ExportResult {
        id: String,
        ok: bool,
        message: String,
        items: Vec<String>,
    },
    /// Réponse à `DragProbe` : les éléments du glisser OLE en cours dans Windows (vide : aucun
    /// glisser de fichiers sous le pointeur).
    DragFiles {
        seq: u64,
        items: Vec<FileItem>,
        total_size: u64,
    },
    /// Réponse à `ClipboardPutFiles`.
    ClipboardPutResult {
        id: String,
        ok: bool,
        message: String,
    },
    /// Réponse à `UpdateAgentCommit` (ou échec d'un `UpdateAgentChunk`). `ok` : le nouvel
    /// exécutable est en place et l'agent redémarre dans quelques secondes (un nouveau `Hello`
    /// suivra, avec la nouvelle empreinte).
    UpdateResult {
        ok: bool,
        message: String,
    },
    /// Liste complète des fenêtres de premier niveau utilisables (mode Cohérence, ou réponse à
    /// `ListWindows`). `seq` croît à chaque envoi. Envoyée à la demande et à chaque changement
    /// (regroupés, 30 Hz au plus).
    WindowsUpdate {
        seq: u64,
        windows: Vec<WindowInfo>,
    },
    /// Icône d'une fenêtre (PNG 64×64 en base64), une fois par fenêtre.
    WindowIcon {
        id: u64,
        png_b64: String,
    },
    /// Icône d'une application (phase 6b), PNG en base64 (jusqu'à 256 px), envoyée une fois par
    /// application et par session de Cohérence. L'application est désignée par les mêmes
    /// `app_id` / `exe_path` que dans `WindowInfo` (clé : [`app_key`]).
    AppIcon {
        app_id: String,
        exe_path: String,
        png_b64: String,
    },
    /// Réponse à `Coherence` : `enabled` est l'état en vigueur ; `!ok` : l'agent n'a pas pu
    /// l'établir (rien n'est resté modifié) ou l'a perdu (bail expiré : `enabled: false`).
    CoherenceResult {
        ok: bool,
        enabled: bool,
        message: String,
    },
    /// Réponse à `LaunchApp`.
    LaunchResult {
        ok: bool,
        message: String,
    },
    /// Réponse à `Exec` : `exit_code` vaut -1 si le processus n'a pas pu démarrer ou a dépassé le
    /// délai (`timed_out`) ; `output` est la fin de la sortie (256 Kio au plus).
    ExecResult {
        id: u64,
        ok: bool,
        exit_code: i64,
        timed_out: bool,
        output: String,
    },
    /// Réponse à `Info` : identité détaillée de l'invité.
    Info(GuestInfo),
    /// État de la session graphique de l'invité (assistant de session Linux, étape 16d) : envoyé à
    /// chaque changement (assistant relié ou perdu, bureau installé) et à chaque `Hello`.
    Session(Box<SessionInfo>),
    /// Réponse à `GpuDriver` (ou échec d'un `GpuDriverFile`, `id` = 0). `step` : étape en cause
    /// en cas d'échec (`fichiers`, `certificat`, `testsigning`, `secureboot`, `pnputil`…).
    /// `reboot_required` : Windows doit redémarrer pour que le changement prenne effet.
    GpuDriverResult {
        id: u64,
        ok: bool,
        step: String,
        message: String,
        reboot_required: bool,
        status: GpuDriverStatus,
    },
}

/// Une carte réseau de l'invité (`GuestMessage::Info`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetInterface {
    pub name: String,
    /// Adresse MAC `aa:bb:cc:dd:ee:ff` (vide : inconnue).
    #[serde(default)]
    pub mac: String,
    /// La carte est active (`UP`).
    #[serde(default)]
    pub up: bool,
    #[serde(default)]
    pub ipv4: Vec<String>,
    #[serde(default)]
    pub ipv6: Vec<String>,
}

/// État de la session graphique d'un invité Linux (étape 16d) : bureau, assistant de session et
/// ce qu'il sait faire. Aucun contenu du presse-papiers n'y figure.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    /// Un assistant de session est relié (session graphique de l'utilisateur ouverte).
    #[serde(default)]
    pub assistant: bool,
    /// Utilisateur de la session (vide : aucun).
    #[serde(default)]
    pub user: String,
    /// Bureau de la session (`gnome`, `xfce`…), vide si inconnu.
    #[serde(default)]
    pub desktop: String,
    /// Serveur d'affichage : `wayland` ou `x11`, vide si inconnu.
    #[serde(default)]
    pub server: String,
    /// Voie du presse-papiers (`x11`, `gnome-extension`…), vide : indisponible.
    #[serde(default)]
    pub clipboard: String,
    /// Le presse-papiers texte est utilisable.
    #[serde(default)]
    pub clipboard_ok: bool,
    /// L'assistant sait changer la résolution (repli de l'EDID).
    #[serde(default)]
    pub resize: bool,
    /// L'assistant sait régler l'échelle d'affichage.
    #[serde(default)]
    pub scale: bool,
    /// Résolution courante de l'écran vue par l'assistant (0 : inconnue) et échelle en %.
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub scale_percent: u32,
    /// VM à plusieurs écrans : place de chacun sur le bureau, écran principal d'abord (vide sinon).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screens: Vec<Rect>,
    /// Installation du bureau par cloud-init : `none`, `pending`, `installing`, `done`, `failed`.
    #[serde(default)]
    pub install_state: String,
    /// Détail lisible de l'installation (étape en cours, raison de l'échec).
    #[serde(default)]
    pub install_detail: String,
    /// Première configuration (étape 16e) : `none` (cloud-init n'a pas tourné), `running`, `done`
    /// ou `failed`. Seul `done` autorise l'hôte à détacher le média `cidata`.
    #[serde(default)]
    pub provision: String,
    #[serde(default)]
    pub provision_detail: String,
    /// Remarque lisible (raison d'une capacité absente).
    #[serde(default)]
    pub note: String,
}

/// Informations de l'invité : réponse à `HostMessage::Info`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestInfo {
    /// `linux` ou `windows`.
    pub os: String,
    /// Distribution lisible (« Debian GNU/Linux 13 (trixie) ») ; vide sous Windows.
    #[serde(default)]
    pub distro: String,
    /// Identifiant court de la distribution (`debian`, `ubuntu`, `fedora`, `kali`…).
    #[serde(default)]
    pub distro_id: String,
    #[serde(default)]
    pub kernel: String,
    #[serde(default)]
    pub arch: String,
    pub hostname: String,
    #[serde(default)]
    pub uptime_s: u64,
    /// Mémoire résidente de l'agent en Kio (0 : inconnue).
    #[serde(default)]
    pub agent_rss_kib: u64,
    /// Cartes réseau (hors bouclage).
    #[serde(default)]
    pub interfaces: Vec<NetInterface>,
    /// Session graphique (Linux, étape 16d) ; `None` sous Windows ou avec un agent antérieur.
    #[serde(default)]
    pub session: Option<Box<SessionInfo>>,
}

/// Erreur d'encodage ou de décodage d'une ligne.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProtoError {
    #[error("ligne trop longue ({0} octets)")]
    TooLong(usize),
    #[error("JSON invalide : {0}")]
    Invalid(String),
    #[error("version de protocole non gérée : {0}")]
    UnsupportedVersion(u64),
}

/// Encode un message en une ligne JSON terminée par `\n`, avec l'enveloppe `"v"`.
pub fn encode<T: Serialize>(msg: &T) -> Result<String, ProtoError> {
    let mut v = serde_json::to_value(msg).map_err(|e| ProtoError::Invalid(e.to_string()))?;
    let obj = v
        .as_object_mut()
        .ok_or_else(|| ProtoError::Invalid("le message n'est pas un objet".into()))?;
    obj.insert("v".into(), PROTOCOL_VERSION.into());
    let mut line = serde_json::to_string(&v).map_err(|e| ProtoError::Invalid(e.to_string()))?;
    if line.len() > MAX_LINE_BYTES {
        return Err(ProtoError::TooLong(line.len()));
    }
    line.push('\n');
    Ok(line)
}

/// Décode une ligne (avec ou sans saut de ligne final).
pub fn decode<T: for<'de> Deserialize<'de>>(line: &str) -> Result<T, ProtoError> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.len() > MAX_LINE_BYTES {
        return Err(ProtoError::TooLong(line.len()));
    }
    let mut v: serde_json::Value =
        serde_json::from_str(line).map_err(|e| ProtoError::Invalid(e.to_string()))?;
    let obj = v
        .as_object_mut()
        .ok_or_else(|| ProtoError::Invalid("le message n'est pas un objet".into()))?;
    match obj.remove("v").and_then(|v| v.as_u64()) {
        Some(1) => {}
        Some(other) => return Err(ProtoError::UnsupportedVersion(other)),
        None => return Err(ProtoError::Invalid("champ « v » absent".into())),
    }
    serde_json::from_value(v).map_err(|e| ProtoError::Invalid(e.to_string()))
}

/// Tronque `text` pour que le message qui le porte tienne dans [`MAX_LINE_BYTES`].
/// Renvoie `Some(texte tronqué)` si une troncature a eu lieu.
pub fn truncate_to_fit(text: &str) -> Option<String> {
    // Marge pour l'enveloppe JSON ; l'échappement peut multiplier la taille jusqu'à 6.
    let budget = MAX_LINE_BYTES - 1024;
    let encoded = |t: &str| serde_json::to_string(t).map_or(usize::MAX, |s| s.len());
    if encoded(text) <= budget {
        return None;
    }
    let mut end = text.len().min(budget);
    loop {
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        if encoded(&text[..end]) <= budget {
            return Some(text[..end].to_string());
        }
        end = end / 4 * 3;
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Base64 standard (alphabet `+/`, avec remplissage `=`).
pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Décode du base64 standard strict (remplissage obligatoire, aucun caractère étranger).
pub fn base64_decode(text: &str) -> Result<Vec<u8>, ProtoError> {
    let bad = || ProtoError::Invalid("base64 invalide".into());
    let bytes = text.as_bytes();
    if bytes.len() % 4 != 0 {
        return Err(bad());
    }
    let val = |c: u8| -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some(u32::from(c - b'A')),
            b'a'..=b'z' => Some(u32::from(c - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(c - b'0') + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let groups = bytes.len() / 4;
    for (i, g) in bytes.chunks(4).enumerate() {
        let last = i + 1 == groups;
        let pad = if last {
            g.iter().rev().take_while(|&&c| c == b'=').count()
        } else {
            0
        };
        if pad > 2 {
            return Err(bad());
        }
        let mut n = 0u32;
        for (j, &c) in g.iter().enumerate() {
            let v = if j >= 4 - pad {
                0
            } else {
                val(c).ok_or_else(bad)?
            };
            n = (n << 6) | v;
        }
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

/// Découpe un flux d'octets en lignes ; une ligne dépassant [`MAX_LINE_BYTES`] est ignorée
/// jusqu'à son saut de ligne et signalée par `Err(ProtoError::TooLong)`.
#[derive(Debug, Default)]
pub struct LineSplitter {
    buf: Vec<u8>,
    overflow: usize,
}

impl LineSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ajoute des octets et renvoie les lignes complètes (sans `\n` ni `\r` final), les lignes
    /// vides étant omises.
    pub fn push(&mut self, data: &[u8]) -> Vec<Result<String, ProtoError>> {
        let mut out = Vec::new();
        for chunk in data.split_inclusive(|&b| b == b'\n') {
            let complete = chunk.last() == Some(&b'\n');
            let body = if complete {
                &chunk[..chunk.len() - 1]
            } else {
                chunk
            };
            if self.overflow > 0 || self.buf.len() + body.len() > MAX_LINE_BYTES {
                self.overflow += self.buf.len() + body.len();
                self.buf.clear();
            } else {
                self.buf.extend_from_slice(body);
            }
            if complete {
                if self.overflow > 0 {
                    out.push(Err(ProtoError::TooLong(self.overflow)));
                    self.overflow = 0;
                } else {
                    let raw = std::mem::take(&mut self.buf);
                    let line = String::from_utf8_lossy(&raw);
                    let line = line.trim_end_matches('\r');
                    if !line.is_empty() {
                        out.push(Ok(line.to_string()));
                    }
                }
                self.buf.clear();
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aller_retour<T>(m: T)
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
    {
        let line = encode(&m).unwrap();
        assert!(line.ends_with('\n') && !line[..line.len() - 1].contains('\n'));
        assert!(line.contains("\"v\":1"));
        assert_eq!(decode::<T>(&line).unwrap(), m);
    }

    #[test]
    fn messages_hote() {
        aller_retour(HostMessage::Hello {
            host_version: "0.1.0".into(),
        });
        aller_retour(HostMessage::Ping { id: 7 });
        aller_retour(HostMessage::ClipboardSet {
            text: "a\nb \"é\" 日本".into(),
        });
        aller_retour(HostMessage::SetResolution {
            width: 1920,
            height: 1080,
        });
        aller_retour(HostMessage::SetDisplayScale { percent: 150 });
        aller_retour(HostMessage::Shutdown { reboot: true });
        aller_retour(HostMessage::Diagnose);
        aller_retour(HostMessage::MountShare {
            unc: r"\\10.0.2.4\Mac".into(),
            user: "louis".into(),
            password: Secret::new("Ab3\"é"),
            letter: "Z".into(),
            label: "Mac".into(),
        });
        aller_retour(HostMessage::UnmountShare { letter: "Z".into() });
        aller_retour(HostMessage::MountFolder {
            unc: r"\\10.0.2.4\Mac".into(),
            user: "louis".into(),
            password: Secret::new("Ab3"),
            name: "Mac".into(),
            read_only: true,
            others: vec!["Photos".into()],
        });
        aller_retour(HostMessage::UnmountFolder {
            name: String::new(),
        });
        aller_retour(HostMessage::FetchFiles {
            id: "x".into(),
            paths: vec!["/home/u/é.txt".into()],
        });
        aller_retour(HostMessage::MountTransfer {
            unc: r"\\10.0.2.4\FerrovisorTransfer".into(),
            user: "louis".into(),
            password: Secret::new("Ab3\"é"),
        });
        aller_retour(HostMessage::UpdateAgentChunk {
            offset: 1 << 33,
            data_b64: "AAEC".into(),
        });
        aller_retour(HostMessage::UpdateAgentCommit {
            sha256: "ab".repeat(32),
            size: 1_234_567,
        });
        aller_retour(HostMessage::SyncClock {
            unix_ms: 1_797_700_000_123,
        });
        aller_retour(HostMessage::ExportFiles {
            id: "0123456789abcdef".into(),
            source: ExportSource::Clipboard(42),
        });
        aller_retour(HostMessage::ExportFiles {
            id: "0123456789abcdef".into(),
            source: ExportSource::Drag(u64::MAX),
        });
        aller_retour(HostMessage::ExportCancel { id: "ab".into() });
        aller_retour(HostMessage::TestStreamFile {
            name: "t.bin".into(),
            size: 100 << 20,
        });
        aller_retour(HostMessage::DragProbe {
            seq: 3,
            x: -1,
            y: 1079,
        });
        aller_retour(HostMessage::DragFinish {
            seq: 3,
            dropped: true,
        });
        aller_retour(HostMessage::ClipboardPutFiles {
            id: "ab".into(),
            paths: vec![r"\\10.0.2.4\FerrovisorTransfer\ab\é.txt".into()],
        });
        aller_retour(HostMessage::DropFiles {
            id: "0123456789abcdef".into(),
            x: -5,
            y: 1080,
            paths: vec![
                r"\\10.0.2.4\FerrovisorTransfer\0123456789abcdef\é a.txt".into(),
                r"\\10.0.2.4\FerrovisorTransfer\0123456789abcdef\Dossier".into(),
            ],
        });
    }

    #[test]
    fn messages_de_la_coherence() {
        aller_retour(HostMessage::Coherence {
            enabled: true,
            work_area: Some(Rect {
                x: 0,
                y: 76,
                width: 3024,
                height: 1888,
            }),
            lease_ms: 8000,
            restore_size: Some(Size {
                width: 2560,
                height: 1600,
            }),
        });
        aller_retour(HostMessage::Coherence {
            enabled: false,
            work_area: None,
            lease_ms: 0,
            restore_size: None,
        });
        aller_retour(HostMessage::WindowActivate { id: 0x1234 });
        aller_retour(HostMessage::WindowClose { id: 1 });
        aller_retour(HostMessage::WindowMinimize { id: 2 });
        aller_retour(HostMessage::WindowRestore { id: 3 });
        aller_retour(HostMessage::PointerAt {
            screen: 1,
            x: 2,
            y: 3,
            width: 4,
            height: 5,
        });
        aller_retour(HostMessage::ListWindows);
        aller_retour(HostMessage::StartMenu);
        aller_retour(HostMessage::LaunchApp {
            target: "notepad.exe".into(),
        });
        // Format filaire stable et champs optionnels absents tolérés.
        let line = encode(&HostMessage::WindowActivate { id: 42 }).unwrap();
        assert_eq!(line, "{\"id\":42,\"type\":\"window_activate\",\"v\":1}\n");
        let m: HostMessage = decode(r#"{"v":1,"type":"coherence","enabled":true}"#).unwrap();
        assert_eq!(
            m,
            HostMessage::Coherence {
                enabled: true,
                work_area: None,
                lease_ms: 0,
                restore_size: None
            }
        );
        let w = WindowInfo {
            id: 0x30a2e,
            pid: 4242,
            title: "Sans titre - Bloc-notes".into(),
            rect: Rect {
                x: -8,
                y: 10,
                width: 800,
                height: 600,
            },
            z: 0,
            kind: WindowKind::Normal,
            owner: 0,
            topmost: false,
            foreground: true,
            minimized: false,
            grab: Margins {
                left: 7,
                top: 0,
                right: 7,
                bottom: 7,
            },
            exe_path: r"C:\Windows\notepad.exe".into(),
            app_name: "Bloc-notes".into(),
            app_id: String::new(),
        };
        aller_retour(GuestMessage::WindowsUpdate {
            seq: 5,
            windows: vec![
                w.clone(),
                WindowInfo {
                    kind: WindowKind::Menu,
                    owner: w.id,
                    z: 1,
                    foreground: false,
                    ..w
                },
            ],
        });
        aller_retour(GuestMessage::WindowIcon {
            id: 7,
            png_b64: base64_encode(b"\x89PNG"),
        });
        aller_retour(GuestMessage::AppIcon {
            app_id: "Edge.PWA".into(),
            exe_path: r"C:\Program Files\msedge.exe".into(),
            png_b64: base64_encode(b"\x89PNG"),
        });
        aller_retour(GuestMessage::CoherenceResult {
            ok: true,
            enabled: true,
            message: String::new(),
        });
        aller_retour(HostMessage::Exec {
            id: 7,
            command: "bcdedit /set testsigning on".into(),
            timeout_ms: 5000,
        });
        aller_retour(GuestMessage::ExecResult {
            id: 7,
            ok: false,
            exit_code: -1,
            timed_out: true,
            output: "sortie\r\n".into(),
        });
        aller_retour(HostMessage::GpuDriver {
            id: 3,
            action: GpuDriverAction::Install,
            files: vec![GpuDriverFileInfo {
                name: "viogpu3d.sys".into(),
                size: 10,
                sha256: "ab".repeat(32),
            }],
            testsigning: true,
            remove_ci_policy: true,
        });
        aller_retour(HostMessage::GpuDriverFile {
            name: "viogpu3d.inf".into(),
            offset: 0,
            data_b64: base64_encode(b"x"),
        });
        aller_retour(GuestMessage::GpuDriverResult {
            id: 3,
            ok: true,
            step: String::new(),
            message: "installé".into(),
            reboot_required: true,
            status: GpuDriverStatus {
                testsigning: true,
                secure_boot: Some(false),
                certificate: true,
                published_name: Some("oem14.inf".into()),
                adapter: "Red Hat VirtIO GPU 3D controller | OK | 0".into(),
                ci_policies: vec![CiPolicy {
                    id: "a0e4ef86-0000-0000-0000-000000000000".into(),
                    name: "Ferrovisor drivers (signée)".into(),
                    signed: true,
                    on_disk: false,
                }],
                ci_read: true,
                ci_files: vec!["{A0E4EF86-0000-0000-0000-000000000000}.cip".into()],
            },
        });
        // Un compte rendu d'agent ancien (sans `ci_read`) est lu comme « non établi ».
        let ancien: GpuDriverStatus =
            serde_json::from_str(r#"{"testsigning":true,"certificate":true}"#).unwrap();
        assert!(!ancien.ci_read && ancien.ci_policies.is_empty());
        aller_retour(GuestMessage::LaunchResult {
            ok: false,
            message: "introuvable".into(),
        });
        let line = encode(&GuestMessage::WindowsUpdate {
            seq: 1,
            windows: vec![],
        })
        .unwrap();
        assert!(line.contains("\"type\":\"windows_update\""));
        assert_eq!(
            serde_json::to_string(&WindowKind::Popup).unwrap(),
            "\"popup\""
        );
    }

    #[test]
    fn fenetre_ancien_agent_sans_champs_application() {
        // Un agent de la phase 6a n'envoie ni exe_path, ni app_name, ni app_id.
        let json = r#"{"v":1,"type":"windows_update","seq":1,"windows":[{"id":1,"pid":2,"title":"t","rect":{"x":0,"y":0,"width":10,"height":10},"z":0,"kind":"normal","owner":0,"topmost":false,"foreground":false,"minimized":false}]}"#;
        match decode::<GuestMessage>(json).unwrap() {
            GuestMessage::WindowsUpdate { windows, .. } => {
                assert!(windows[0].exe_path.is_empty() && windows[0].app_id.is_empty());
            }
            m => panic!("{m:?}"),
        }
        // Et un hôte ancien ne voit pas de champ superflu quand il n'y a pas d'application.
        let w = WindowInfo {
            id: 1,
            pid: 1,
            title: String::new(),
            rect: Rect::default(),
            z: 0,
            kind: WindowKind::Menu,
            owner: 0,
            topmost: false,
            foreground: false,
            minimized: false,
            grab: Margins::default(),
            exe_path: String::new(),
            app_name: String::new(),
            app_id: String::new(),
        };
        let line = serde_json::to_string(&w).unwrap();
        assert!(!line.contains("exe_path") && !line.contains("app_id"));
    }

    #[test]
    fn cle_d_application() {
        assert_eq!(app_key("A!B", r"C:\x.exe").as_deref(), Some("id:A!B"));
        assert_eq!(
            app_key("", r"C:\Windows\Notepad.EXE").as_deref(),
            Some(r"exe:c:\windows\notepad.exe")
        );
        assert_eq!(app_key("", ""), None);
    }

    #[test]
    fn transfert_masque_le_mot_de_passe() {
        let m = HostMessage::MountTransfer {
            unc: r"\\10.0.2.4\FerrovisorTransfer".into(),
            user: "louis".into(),
            password: Secret::new("SuperSecret123"),
        };
        let d = format!("{m:?} {:#?}", m);
        assert!(!d.contains("SuperSecret123"), "{d}");
        assert!(encode(&m).unwrap().contains("SuperSecret123"));
    }

    #[test]
    fn format_filaire_du_depot() {
        let m = HostMessage::DropFiles {
            id: "ab".into(),
            x: 10,
            y: 20,
            paths: vec![r"\\h\s\ab\f".into()],
        };
        assert_eq!(
            encode(&m).unwrap(),
            "{\"id\":\"ab\",\"paths\":[\"\\\\\\\\h\\\\s\\\\ab\\\\f\"],\"type\":\"drop_files\",\"v\":1,\"x\":10,\"y\":20}\n"
        );
        let r: GuestMessage =
            decode(r#"{"v":1,"type":"drop_result","id":"ab","ok":true,"effect":1,"message":""}"#)
                .unwrap();
        assert_eq!(
            r,
            GuestMessage::DropResult {
                id: "ab".into(),
                ok: true,
                effect: 1,
                message: String::new()
            }
        );
    }

    #[test]
    fn format_filaire_de_l_export() {
        let m = HostMessage::ExportFiles {
            id: "ab".into(),
            source: ExportSource::Clipboard(5),
        };
        assert_eq!(
            encode(&m).unwrap(),
            "{\"id\":\"ab\",\"source\":{\"clipboard\":5},\"type\":\"export_files\",\"v\":1}\n"
        );
        let m: HostMessage =
            decode(r#"{"v":1,"type":"export_files","id":"x","source":{"drag":9}}"#).unwrap();
        assert_eq!(
            m,
            HostMessage::ExportFiles {
                id: "x".into(),
                source: ExportSource::Drag(9)
            }
        );
        assert!(decode::<HostMessage>(
            r#"{"v":1,"type":"export_files","id":"x","source":{"autre":9}}"#
        )
        .is_err());
        let g: GuestMessage = decode(
            r#"{"v":1,"type":"clipboard_files","seq":2,"items":[{"name":"a","is_dir":false,"size":3}],"total_size":3}"#,
        )
        .unwrap();
        assert!(matches!(
            g,
            GuestMessage::ClipboardFiles {
                seq: 2,
                replay: false,
                ..
            }
        ));
    }

    #[test]
    fn mot_de_passe_masque_dans_debug() {
        let m = HostMessage::MountShare {
            unc: r"\\10.0.2.4\Mac".into(),
            user: "louis".into(),
            password: Secret::new("SuperSecret123"),
            letter: "Z".into(),
            label: "Mac".into(),
        };
        let d = format!("{m:?} {:#?}", m);
        assert!(!d.contains("SuperSecret123"), "{d}");
        assert!(d.contains("***"));
        // Le mot de passe reste présent sur le fil.
        assert!(encode(&m).unwrap().contains("SuperSecret123"));
    }

    #[test]
    fn messages_invite() {
        aller_retour(GuestMessage::Hello {
            agent_version: "0.1.0".into(),
            os_version: "10.0.26100".into(),
            hostname: "PC".into(),
            user: "louis".into(),
            agent_build: "cd".repeat(32),
            os: "windows".into(),
            features: Vec::new(),
        });
        aller_retour(GuestMessage::Hello {
            agent_version: "0.2.0".into(),
            os_version: "Ubuntu".into(),
            hostname: "vm".into(),
            user: "u".into(),
            agent_build: "ab".repeat(32),
            os: "linux".into(),
            features: vec![FEATURE_VIRTIOFS.into()],
        });
        aller_retour(HostMessage::MountVirtiofs {
            tag: "fvshare".into(),
            name: "Mac".into(),
            read_only: true,
            others: vec!["Photos".into()],
        });
        aller_retour(HostMessage::MountTransferVirtiofs {
            transfer_tag: "fvtransfer".into(),
            outbox_tag: "fvoutbox".into(),
        });
        aller_retour(HostMessage::Info);
        aller_retour(GuestMessage::Info(GuestInfo {
            os: "linux".into(),
            distro: "Debian GNU/Linux 13 (trixie)".into(),
            distro_id: "debian".into(),
            kernel: "6.12.74".into(),
            arch: "aarch64".into(),
            hostname: "debian".into(),
            uptime_s: 12,
            agent_rss_kib: 1500,
            interfaces: vec![NetInterface {
                name: "enp0s5".into(),
                mac: "52:54:00:12:34:56".into(),
                up: true,
                ipv4: vec!["10.0.2.100".into()],
                ipv6: vec!["fe80::1".into()],
            }],
            session: Some(Box::new(SessionInfo {
                assistant: true,
                user: "louis".into(),
                desktop: "gnome".into(),
                server: "wayland".into(),
                clipboard: "gnome-extension".into(),
                clipboard_ok: true,
                resize: true,
                scale: true,
                width: 2560,
                height: 1600,
                scale_percent: 200,
                screens: vec![
                    Rect {
                        x: 0,
                        y: 0,
                        width: 1280,
                        height: 800,
                    },
                    Rect::default(),
                ],
                install_state: "done".into(),
                install_detail: String::new(),
                provision: "done".into(),
                provision_detail: String::new(),
                note: String::new(),
            })),
        }));
        aller_retour(GuestMessage::Session(Box::default()));
        aller_retour(HostMessage::ClipboardSharing { enabled: false });
        aller_retour(GuestMessage::UpdateResult {
            ok: true,
            message: "en place".into(),
        });
        aller_retour(HostMessage::SetIdentity {
            hostname: "t16h-clone".into(),
            machine_id: true,
            ssh_keys: false,
        });
        aller_retour(GuestMessage::IdentityResult {
            ok: true,
            hostname: "t16h-clone".into(),
            machine_id_changed: true,
            ssh_keys_changed: false,
            message: "identité appliquée".into(),
        });
        // Un message d'un hôte plus ancien (indicateurs absents) reste lisible.
        let m: HostMessage =
            serde_json::from_str(r#"{"type":"set_identity","hostname":"x"}"#).unwrap();
        assert_eq!(
            m,
            HostMessage::SetIdentity {
                hostname: "x".into(),
                machine_id: false,
                ssh_keys: false
            }
        );
        aller_retour(GuestMessage::Pong { id: u64::MAX });
        aller_retour(GuestMessage::ClipboardChanged {
            text: "x\ty".into(),
        });
        aller_retour(GuestMessage::ResolutionResult {
            ok: false,
            width: 1,
            height: 2,
            message: "non".into(),
        });
        aller_retour(GuestMessage::ScaleResult {
            ok: true,
            percent: 200,
        });
        aller_retour(GuestMessage::Log {
            level: LogLevel::Warn,
            text: "t".into(),
        });
        aller_retour(GuestMessage::Diagnostics {
            text: "ligne 1\nligne 2 « é »".into(),
        });
        aller_retour(GuestMessage::MountResult {
            ok: true,
            letter: "Z".into(),
            message: "Monté".into(),
        });
        aller_retour(GuestMessage::TransferResult {
            ok: false,
            message: "refusé".into(),
        });
        let items = vec![
            FileItem {
                name: "é a.txt".into(),
                is_dir: false,
                size: 12,
            },
            FileItem {
                name: "Dossier".into(),
                is_dir: true,
                size: 1 << 40,
            },
        ];
        aller_retour(GuestMessage::ClipboardFiles {
            seq: 7,
            items: items.clone(),
            total_size: (1 << 40) + 12,
            replay: true,
        });
        aller_retour(GuestMessage::ClipboardFiles {
            seq: 8,
            items: vec![],
            total_size: 0,
            replay: false,
        });
        aller_retour(GuestMessage::ExportProgress {
            id: "ab".into(),
            done_bytes: 5,
            total_bytes: 10,
        });
        aller_retour(GuestMessage::ExportResult {
            id: "ab".into(),
            ok: true,
            message: String::new(),
            items: vec!["é a.txt".into(), "Dossier".into()],
        });
        aller_retour(GuestMessage::DragFiles {
            seq: 3,
            items,
            total_size: 1,
        });
        aller_retour(GuestMessage::ClipboardPutResult {
            id: "ab".into(),
            ok: false,
            message: "non".into(),
        });
        aller_retour(GuestMessage::DropResult {
            id: "0123456789abcdef".into(),
            ok: true,
            effect: 0,
            message: "repli : copié sur le Bureau".into(),
        });
    }

    #[test]
    fn hello_sans_empreinte_d_un_ancien_agent() {
        let h: GuestMessage = decode(
            r#"{"v":1,"type":"hello","agent_version":"0.1.0","os_version":"10","hostname":"PC","user":"u"}"#,
        )
        .unwrap();
        assert!(matches!(&h, GuestMessage::Hello { agent_build, .. } if agent_build.is_empty()));
        // Sans `os` (agent antérieur à 16c) : champ vide, lu comme Windows par l'hôte.
        assert!(matches!(&h, GuestMessage::Hello { os, .. } if os.is_empty()));
    }

    #[test]
    fn info_tolere_les_champs_absents() {
        let m: GuestMessage =
            decode(r#"{"v":1,"type":"info","os":"linux","hostname":"h"}"#).unwrap();
        let GuestMessage::Info(i) = m else {
            panic!("pas un Info")
        };
        assert!(i.interfaces.is_empty() && i.kernel.is_empty() && i.uptime_s == 0);
    }

    #[test]
    fn base64() {
        for (raw, enc) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(raw), enc);
            assert_eq!(base64_decode(enc).unwrap(), raw);
        }
        let all: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        assert_eq!(base64_decode(&base64_encode(&all)).unwrap(), all);
        for bad in ["Zg=", "Zg", "Z===", "Zm9v!A==", "=Zm9", "Zm=v"] {
            assert!(base64_decode(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn format_filaire() {
        assert_eq!(
            encode(&HostMessage::Ping { id: 3 }).unwrap(),
            "{\"id\":3,\"type\":\"ping\",\"v\":1}\n"
        );
        assert_eq!(
            encode(&HostMessage::Diagnose).unwrap(),
            "{\"type\":\"diagnose\",\"v\":1}\n"
        );
        let m: HostMessage = decode(r#"{"v":1,"type":"shutdown","reboot":false}"#).unwrap();
        assert_eq!(m, HostMessage::Shutdown { reboot: false });
    }

    #[test]
    fn rejets_propres() {
        for bad in [
            "",
            "pas du json",
            "[1]",
            "{}",
            r#"{"v":1}"#,
            r#"{"v":1,"type":"inconnu"}"#,
        ] {
            assert!(
                matches!(decode::<HostMessage>(bad), Err(ProtoError::Invalid(_))),
                "{bad}"
            );
        }
        assert_eq!(
            decode::<HostMessage>(r#"{"v":2,"type":"ping","id":1}"#),
            Err(ProtoError::UnsupportedVersion(2))
        );
        assert!(matches!(
            decode::<HostMessage>(r#"{"type":"ping","id":1}"#),
            Err(ProtoError::Invalid(_))
        ));
        // Mauvais sens : un message invité n'est pas un message hôte.
        assert!(decode::<HostMessage>(r#"{"v":1,"type":"pong","id":1}"#).is_err());
    }

    #[test]
    fn ligne_trop_longue() {
        let big = "a".repeat(MAX_LINE_BYTES + 1);
        assert!(matches!(
            encode(&HostMessage::ClipboardSet { text: big.clone() }),
            Err(ProtoError::TooLong(_))
        ));
        assert!(matches!(
            decode::<HostMessage>(&big),
            Err(ProtoError::TooLong(_))
        ));
    }

    #[test]
    fn troncature() {
        assert_eq!(truncate_to_fit("court"), None);
        let big = "é".repeat(MAX_LINE_BYTES);
        let t = truncate_to_fit(&big).unwrap();
        assert!(!t.is_empty() && big.starts_with(&t));
        assert!(encode(&HostMessage::ClipboardSet { text: t }).is_ok());
        // Caractères à échappement long (\u0001 = 6 octets).
        let ctl = "\u{1}".repeat(MAX_LINE_BYTES / 2);
        let t = truncate_to_fit(&ctl).unwrap();
        assert!(encode(&GuestMessage::ClipboardChanged { text: t }).is_ok());
    }

    #[test]
    fn decoupage_en_lignes() {
        let mut s = LineSplitter::new();
        assert!(s.push(b"abc").is_empty());
        let r = s.push(b"def\r\n\nghi\njk");
        assert_eq!(r, vec![Ok("abcdef".to_string()), Ok("ghi".to_string())]);
        assert_eq!(s.push(b"l\n"), vec![Ok("jkl".to_string())]);
        // UTF-8 coupé entre deux paquets.
        let e = "é".as_bytes();
        assert!(s.push(&[b'x', e[0]]).is_empty());
        assert_eq!(s.push(&[e[1], b'\n']), vec![Ok("xé".to_string())]);
    }

    #[test]
    fn decoupage_ligne_geante() {
        let mut s = LineSplitter::new();
        let chunk = vec![b'a'; 1 << 20];
        let mut res = Vec::new();
        for _ in 0..9 {
            res.extend(s.push(&chunk));
        }
        assert!(res.is_empty());
        let r = s.push(b"\n{\"v\":1}\n");
        assert!(matches!(r[0], Err(ProtoError::TooLong(_))));
        assert_eq!(r[1], Ok("{\"v\":1}".to_string()));
    }

    #[test]
    fn politiques_ci_actives_hors_systeme() {
        let json = r#"{"Policies":[
          {"PolicyID":"d2bda982-ccf6-4344-ac5b-0b44427b6816","FriendlyName":"Microsoft Windows Driver Policy","IsSystemPolicy":true,"IsSignedPolicy":true,"IsEnforced":true,"PolicyOptions":[]},
          {"PolicyID":"{A0E4EF86-1111-2222-3333-444444444444}","FriendlyName":"Ferrovisor drivers (signée)","IsSystemPolicy":false,"IsSignedPolicy":true,"IsEnforced":true,"PolicyOptions":["Enabled:UMCI"]},
          {"PolicyID":"b","FriendlyName":"En audit","IsSystemPolicy":false,"IsSignedPolicy":false,"IsEnforced":true,"PolicyOptions":["Enabled:Audit Mode"]},
          {"PolicyID":"c","FriendlyName":"Non appliquée","IsSystemPolicy":false,"IsEnforced":false}
        ],"OperationResult":0}"#;
        let l = parse_ci_policies(json);
        assert_eq!(
            l,
            vec![CiPolicy {
                id: "A0E4EF86-1111-2222-3333-444444444444".into(),
                name: "Ferrovisor drivers (signée)".into(),
                signed: true,
                on_disk: true
            }]
        );
        // Politique déjà retirée du disque mais encore appliquée (avant redémarrage).
        let retiree = r#"{"Policies":[{"PolicyID":"a0e4","FriendlyName":"X","IsSystemPolicy":false,"IsSignedPolicy":true,"IsOnDisk":false,"IsEnforced":true}]}"#;
        assert!(!parse_ci_policies(retiree)[0].on_disk);
        // Bannière avant le JSON, sortie vide ou illisible : jamais d'erreur.
        assert_eq!(parse_ci_policies(&format!("Microsoft CiTool\n{json}")), l);
        assert!(parse_ci_policies("").is_empty());
        assert!(parse_ci_policies("{ pas du json").is_empty());
        assert!(parse_ci_policies(r#"{"Policies":[]}"#).is_empty());
        // « aucune » (lue) et « illisible » se distinguent ; texte traduit (sans --json) : illisible.
        assert_eq!(
            parse_ci_policies_checked(r#"{"Policies":[]}"#),
            Some(vec![])
        );
        assert_eq!(parse_ci_policies_checked(""), None);
        assert_eq!(parse_ci_policies_checked("{ pas du json"), None);
        assert_eq!(
            parse_ci_policies_checked("Stratégie :\n    ID de stratégie : a0e4ef86"),
            None
        );
        // Une erreur de stderr ajoutée après le JSON ne le rend pas illisible.
        assert_eq!(
            parse_ci_policies(&format!("{json}\nAvertissement : {{x}}")),
            l
        );
    }
}
