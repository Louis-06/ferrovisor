//! Logique de l'agent indépendante de Windows (testée sur l'hôte).

use std::sync::mpsc;
use std::time::{Duration, Instant};

use fv_agent_core::absent::session_unavailable;
#[cfg(test)]
use fv_agent_proto::LogLevel;
use fv_agent_proto::{GuestMessage, HostMessage, Margins, Rect, Size, WindowInfo, WindowKind};

/// Nom du service Windows.
pub const SERVICE_NAME: &str = "FerrovisorAgent";
/// Tube nommé entre le service et l'assistant de session (une ligne JSON par message).
pub const PIPE_NAME: &str = r"\\.\pipe\FerrovisorAgent";
/// ACL du tube : contrôle total pour SYSTEM, lecture/écriture pour les utilisateurs interactifs,
/// **sans** `FILE_CREATE_PIPE_INSTANCE` (0x4, compris dans `GW`) : ils ne peuvent pas créer leur
/// propre instance du tube.
pub const PIPE_SDDL: &str = "O:SYD:(A;;GA;;;SY)(A;;0x12019b;;;IU)";
/// Droits demandés par l'assistant à l'ouverture du tube (`GENERIC_WRITE` demanderait 0x4).
pub const PIPE_CLIENT_ACCESS: u32 = 0x0012_019B;

/// L'assistant tourne sous le compte de l'utilisateur : ce que seul le service produit (résultat de commande, de mise à jour, d'identité, de pilote) n'a pas à venir de lui.
pub fn allowed_from_assistant(msg: &GuestMessage) -> bool {
    !matches!(
        msg,
        GuestMessage::Info(_)
            | GuestMessage::IdentityResult { .. }
            | GuestMessage::UpdateResult { .. }
            | GuestMessage::ExecResult { .. }
            | GuestMessage::GpuDriverResult { .. }
    )
}

/// Deux chemins Windows complets désignent-ils des fichiers du même dossier ?
pub fn same_folder(a: &str, b: &str) -> bool {
    let dir = |p: &str| {
        let p = p.strip_prefix(r"\\?\").unwrap_or(p);
        p.rfind('\\').map(|i| p[..i].to_lowercase())
    };
    dir(a).is_some() && dir(a) == dir(b)
}

/// Dossier privé : SYSTEM et Administrateurs seuls, sans héritage du parent.
pub const DOSSIER_PRIVE_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
/// `%ProgramData%\Ferrovisor` : en plus, lecture pour les utilisateurs (le diagnostic de
/// l'assistant lit `service.log`).
pub const DOSSIER_RACINE_SDDL: &str =
    "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)";

/// Ce qu'on exige d'un objet avant que SYSTEM s'y fie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Regle {
    /// ACL protégée, aucun droit pour d'autres que SYSTEM et les Administrateurs.
    DossierPrive,
    /// ACL protégée ; les utilisateurs peuvent seulement lire.
    Racine,
    /// Personne d'autre que SYSTEM et les Administrateurs ne peut le modifier.
    Fichier,
}

fn sid_de_confiance(sid: &str) -> bool {
    matches!(sid, "SY" | "BA" | "S-1-5-18" | "S-1-5-32-544")
}

/// Propriétaire (`O:…`) SYSTEM ou Administrateurs.
pub fn proprietaire_sur(sddl: &str) -> bool {
    let Some(reste) = sddl.strip_prefix("O:") else {
        return false;
    };
    let fin = ["G:", "D:", "S:"]
        .iter()
        .filter_map(|m| reste.find(m))
        .min()
        .unwrap_or(reste.len());
    sid_de_confiance(&reste[..fin])
}

/// Droits SDDL (hexadécimal ou suite de codes à deux lettres) ; `None` si illisible.
fn droits_sddl(texte: &str) -> Option<u32> {
    if let Some(hexa) = texte.strip_prefix("0x") {
        return u32::from_str_radix(hexa, 16).ok();
    }
    if !texte.is_ascii() || texte.len() % 2 != 0 {
        return None;
    }
    texte.as_bytes().chunks(2).try_fold(0u32, |acc, code| {
        let v = match code {
            b"GA" => 0x1000_0000,
            b"GR" => 0x8000_0000,
            b"GW" => 0x4000_0000,
            b"GX" => 0x2000_0000,
            b"RC" => 0x2_0000,
            b"SD" => 0x1_0000,
            b"WD" => 0x4_0000,
            b"WO" => 0x8_0000,
            b"FA" => 0x1F_01FF,
            b"FR" => 0x12_0089,
            b"FW" => 0x12_0116,
            b"FX" => 0x12_00A0,
            b"CC" => 0x1,
            b"DC" => 0x2,
            b"LC" => 0x4,
            b"SW" => 0x8,
            b"RP" => 0x10,
            b"WP" => 0x20,
            b"DT" => 0x40,
            b"LO" => 0x80,
            b"CR" => 0x100,
            _ => return None,
        };
        Some(acc | v)
    })
}

/// Vérifie un descripteur de sécurité (SDDL, propriétaire et DACL). Tout ce qui n'est pas compris
/// est refusé.
pub fn sddl_sur(sddl: &str, regle: Regle) -> bool {
    /// Écrire, ajouter, attributs, supprimer, changer l'ACL ou le propriétaire.
    const MODIFIE: u32 = 0x500D_0156;
    if !proprietaire_sur(sddl) {
        return false;
    }
    let Some((_, dacl)) = sddl.split_once("D:") else {
        return false;
    };
    let (drapeaux, aces) = dacl.split_at(dacl.find('(').unwrap_or(dacl.len()));
    if drapeaux.contains("NO_ACCESS_CONTROL")
        || (regle != Regle::Fichier && !drapeaux.contains('P'))
    {
        return false;
    }
    aces.split_terminator(')').all(|ace| {
        let champs: Vec<&str> = ace.trim_start_matches('(').split(';').collect();
        let &[genre, _, droits, _, _, sid] = champs.as_slice() else {
            return false;
        };
        match genre {
            "D" => true,
            "A" if sid_de_confiance(sid) => true,
            "A" => {
                let lecture = droits_sddl(droits).is_some_and(|d| d & MODIFIE == 0);
                match regle {
                    Regle::DossierPrive => false,
                    Regle::Racine => sid == "BU" && lecture,
                    Regle::Fichier => lecture,
                }
            }
            _ => false,
        }
    })
}
/// Délai par section du diagnostic.
pub const DIAG_SECTION_TIMEOUT: Duration = Duration::from_secs(3);
/// Délai laissé à l'assistant pour répondre au `Diagnose` relayé par le service.
pub const DIAG_ASSISTANT_TIMEOUT: Duration = Duration::from_secs(8);
/// Intervalle minimal entre deux lancements de l'assistant par le service.
pub const LAUNCH_MIN_INTERVAL: Duration = Duration::from_secs(15);

/// Ce que fait le service d'un message de l'hôte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Répondre à l'hôte immédiatement.
    Reply(GuestMessage),
    /// Transmettre la ligne à l'assistant.
    Forward,
    /// `Hello` du service lui-même (aucun assistant pour le compléter).
    ServiceHello,
    Shutdown {
        reboot: bool,
    },
    /// Diagnostic : partie système par le service, partie session par l'assistant s'il est là.
    Diagnose,
    /// Mise à jour de l'agent (`UpdateAgentChunk` / `UpdateAgentCommit`) : toujours traitée par
    /// le service lui-même, avec ou sans assistant ; jamais relayée.
    Update,
    /// Exécution de test (`Exec`, phase 7a) : toujours traitée par le service lui-même.
    Exec,
    /// Horloge (`SyncClock`) : seul le service a le droit de la régler.
    SyncClock {
        unix_ms: u64,
    },
    /// Nom d'ordinateur d'un clone.
    Identity,
    /// Pilote 3D (`GpuDriverFile` / `GpuDriver`) : traité par le service lui-même.
    GpuDriver,
}

/// Nom d'ordinateur accepté : 1 à 15 lettres, chiffres ou tirets (pas aux bouts), pas seulement des chiffres.
pub fn valid_computer_name(n: &str) -> bool {
    (1..=15).contains(&n.len())
        && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        && !n.starts_with('-')
        && !n.ends_with('-')
        && !n.bytes().all(|c| c.is_ascii_digit())
}

/// Décision du service pour un message de l'hôte. Tout ce qui exige la session de l'utilisateur
/// part vers l'assistant ; sans assistant, l'hôte reçoit un échec explicite (jamais le silence).
pub fn route_host_message(msg: &HostMessage, assistant: bool) -> Vec<Action> {
    const ABSENT: &str = "assistant de session absent (aucun utilisateur connecté dans Windows ?)";
    match msg {
        HostMessage::Ping { id } => vec![Action::Reply(GuestMessage::Pong { id: *id })],
        HostMessage::Hello { .. } if assistant => vec![Action::Forward],
        HostMessage::Hello { .. } => vec![Action::ServiceHello],
        HostMessage::Shutdown { reboot } => vec![Action::Shutdown { reboot: *reboot }],
        HostMessage::Diagnose => vec![Action::Diagnose],
        HostMessage::UpdateAgentChunk { .. } | HostMessage::UpdateAgentCommit { .. } => {
            vec![Action::Update]
        }
        HostMessage::Exec { .. } => vec![Action::Exec],
        HostMessage::SyncClock { unix_ms } => vec![Action::SyncClock { unix_ms: *unix_ms }],
        HostMessage::SetIdentity { .. } => vec![Action::Identity],
        HostMessage::GpuDriverFile { .. } | HostMessage::GpuDriver { .. } => {
            vec![Action::GpuDriver]
        }
        // `Info` (étape 16c) : réservé à l'agent Linux ; l'hôte se rabat sur le `Hello`.
        HostMessage::Info => Vec::new(),
        _ if assistant => vec![Action::Forward],
        _ => session_unavailable(msg, ABSENT)
            .unwrap_or_default()
            .into_iter()
            .map(Action::Reply)
            .collect(),
    }
}

/// Assemble le diagnostic du service et la réponse de l'assistant (ou la raison de son absence).
pub fn merge_diagnostics(service: &str, assistant: Result<&str, &str>) -> String {
    let mut out = String::new();
    out.push_str("##### Service FerrovisorAgent (LocalSystem, session 0) #####\n");
    out.push_str(service.trim_end());
    out.push_str("\n\n##### Assistant de session (session de l'utilisateur) #####\n");
    match assistant {
        Ok(t) => out.push_str(t.trim_end()),
        Err(why) => {
            out.push_str("Pas de rapport de l'assistant : ");
            out.push_str(why);
        }
    }
    out.push('\n');
    out
}

/// Une section de diagnostic : titre et travail à exécuter sur son fil.
pub type DiagSection = (&'static str, Box<dyn FnOnce() -> String + Send>);

/// Lance `sections` en parallèle, chacune dans son fil, et attend chaque résultat au plus
/// `timeout` (à partir du lancement). Une section trop lente est marquée « délai dépassé » et son
/// fil est abandonné (il peut rester bloqué dans un appel système) ; une section qui panique est
/// signalée. Le rapport garde l'ordre des sections.
pub fn run_sections(sections: Vec<DiagSection>, timeout: Duration) -> String {
    let start = Instant::now();
    let mut pending = Vec::new();
    for (title, job) in sections {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name(format!("fv-diag-{title}"))
            .spawn(move || {
                let _ = tx.send(job());
            });
        pending.push((title, spawned.ok().map(|_| rx)));
    }
    let mut out = String::new();
    for (title, rx) in pending {
        out.push_str(&format!("\n--- {title} ---\n"));
        let Some(rx) = rx else {
            out.push_str("(fil de diagnostic impossible à créer)\n");
            continue;
        };
        let left = timeout.saturating_sub(start.elapsed());
        match rx.recv_timeout(left) {
            Ok(text) => {
                out.push_str(text.trim_end_matches('\n'));
                out.push('\n');
            }
            Err(mpsc::RecvTimeoutError::Timeout) => out.push_str(&format!(
                "délai dépassé ({} s) : un appel système de cette section ne rend pas la main\n",
                timeout.as_secs()
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                out.push_str("(la section a échoué : panique)\n")
            }
        }
    }
    out
}

/// Quand appliquer la taille que l'hôte demande au pilote 3D (`viogpu::follow_driver_size`).
///
/// Une fois en vigueur, elle n'est plus imposée : si Windows en change ensuite de lui-même, c'est un jeu qui passe
/// en plein écran ou l'utilisateur dans les Paramètres. La remettre reprendrait l'écran au jeu, qui perdrait sa
/// carte graphique. Une nouvelle demande de l'hôte s'applique, mais jamais pendant un plein écran.
#[derive(Default)]
pub struct SizeFollow {
    /// Dernière demande vue en vigueur.
    settled: Option<(u32, u32)>,
    /// Dernière demande essayée, et quand.
    tried: Option<((u32, u32), Duration)>,
}

/// Délai avant de réessayer la même taille (pas de boucle de changements de mode).
const SIZE_RETRY: Duration = Duration::from_secs(15);

impl SizeFollow {
    /// `want` : taille demandée au pilote ; `mode` : taille de Windows ; `busy` : un programme occupe tout
    /// l'écran ; `now` : temps écoulé depuis le départ. Vrai s'il faut appliquer `want` maintenant.
    pub fn apply(&mut self, want: (u32, u32), mode: (u32, u32), busy: bool, now: Duration) -> bool {
        if want.0 == 0 || want.1 == 0 {
            return false;
        }
        if want == mode {
            self.settled = Some(want);
            self.tried = None;
            return false;
        }
        if busy || self.settled == Some(want) {
            return false;
        }
        if matches!(self.tried, Some((w, t)) if w == want && now.saturating_sub(t) < SIZE_RETRY) {
            return false;
        }
        self.tried = Some((want, now));
        true
    }
}

/// Numéro de l'écran d'une carte virtio-gpu d'après son identifiant matériel : les cartes des écrans supplémentaires ont le
/// sous-système 1102, 1103… (`fv_vmm::screens`), la principale 1100.
pub fn screen_of_device(device_id: &str) -> u32 {
    let id = device_id.to_ascii_uppercase();
    (1..=8)
        .find(|n| id.contains(&format!("SUBSYS_{:04X}1AF4", 0x1101 + n)))
        .unwrap_or(0)
}

/// Point du bureau Windows pour le point `at` d'un écran placé en `origin`, de taille `size`, vu à la taille `view`.
pub fn point_on_screen(
    origin: (i32, i32),
    size: (u32, u32),
    at: (u32, u32),
    view: (u32, u32),
) -> (i32, i32) {
    let axis = |start: i32, len: u32, at: u32, view: u32| {
        let last = u64::from(len.max(1) - 1);
        let v = u64::from(at) * last / u64::from(view.max(2) - 1);
        start.saturating_add(v.min(last) as i32)
    };
    (
        axis(origin.0, size.0, at.0, view.0),
        axis(origin.1, size.1, at.1, view.1),
    )
}

/// Argument du rôle « taille de l'écran de connexion » (voir `viogpu::login_size_once`).
pub const LOGIN_SIZE_ARG: &str = "--taille-connexion";
/// Codes de sortie de ce rôle.
pub const LOGIN_SIZE_APPLIED: i32 = 0;
pub const LOGIN_SIZE_ALREADY: i32 = 10;
pub const LOGIN_SIZE_NO_3D: i32 = 11;
pub const LOGIN_SIZE_FAILED: i32 = 12;
/// Essais par passage sur l'écran de connexion (le pilote peut ne pas être prêt au premier).
pub const LOGIN_SIZE_TRIES: u32 = 20;

/// Le rôle a-t-il fini son travail (`true`), ou faut-il réessayer ?
pub fn login_size_verdict(exit_code: i32) -> bool {
    matches!(
        exit_code,
        LOGIN_SIZE_APPLIED | LOGIN_SIZE_ALREADY | LOGIN_SIZE_NO_3D
    )
}

/// Faut-il (re)lancer l'assistant ? Jamais s'il est connecté ou si le processus lancé tourne
/// encore ; sinon pas plus d'une fois par [`LAUNCH_MIN_INTERVAL`] sauf sur demande explicite
/// (`forced` : ouverture de session, changement de console).
pub fn launch_due(
    connected: bool,
    child_alive: bool,
    since_last: Option<Duration>,
    forced: bool,
) -> bool {
    if connected || child_alive {
        return false;
    }
    forced || since_last.map_or(true, |d| d >= LAUNCH_MIN_INTERVAL)
}

/// Notifications `WTS_*` de `SERVICE_CONTROL_SESSIONCHANGE` qui justifient de vérifier l'assistant :
/// connexion console (1), connexion à distance (3), ouverture de session (5), déverrouillage (8).
pub fn session_event_wants_launch(event_type: u32) -> bool {
    matches!(event_type, 1 | 3 | 5 | 8)
}

/// Texte Windows (CRLF) → protocole (LF).
/// Commandes `powercfg` qui rendent l'écran de Windows permanent, comme Parallels pour une VM :
/// jamais d'extinction de l'écran, jamais de mise en veille, ni sur secteur ni sur batterie, ni
/// écran de verrouillage (VIDEOCONLOCK). Un écran éteint ne prend plus les changements de
/// résolution (image noire jusqu'au prochain mouvement de souris).
pub fn power_commands() -> Vec<Vec<&'static str>> {
    let mut v: Vec<Vec<&'static str>> = Vec::new();
    for t in [
        "monitor-timeout-ac",
        "monitor-timeout-dc",
        "standby-timeout-ac",
        "standby-timeout-dc",
        "hibernate-timeout-ac",
        "hibernate-timeout-dc",
    ] {
        v.push(vec!["/change", t, "0"]);
    }
    for kind in ["/setacvalueindex", "/setdcvalueindex"] {
        v.push(vec![
            kind,
            "SCHEME_CURRENT",
            "SUB_VIDEO",
            "VIDEOCONLOCK",
            "0",
        ]);
    }
    v.push(vec!["/setactive", "SCHEME_CURRENT"]);
    v
}

pub fn to_lf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Protocole (LF) → texte Windows (CRLF). Les `\r\n` déjà présents ne sont pas doublés.
pub fn to_crlf(text: &str) -> String {
    to_lf(text).replace('\n', "\r\n")
}

/// Anti-boucle du presse-papiers : mémorise le numéro de séquence produit par notre propre
/// écriture pour ignorer la notification `WM_CLIPBOARDUPDATE` qui en découle.
#[derive(Debug, Default)]
pub struct EchoGuard {
    own: Option<u32>,
}

impl EchoGuard {
    pub const fn new() -> Self {
        Self { own: None }
    }

    /// À appeler après notre écriture, avec `GetClipboardSequenceNumber()`.
    pub fn record_own_write(&mut self, seq: u32) {
        self.own = Some(seq);
    }

    /// Faut-il transmettre le changement de numéro `seq` à l'hôte ? Faux si c'est notre
    /// propre écriture ; toute autre séquence efface la mémoire.
    pub fn should_forward(&mut self, seq: u32) -> bool {
        match self.own {
            Some(own) if own == seq => false,
            _ => {
                self.own = None;
                true
            }
        }
    }
}

/// Faut-il faire tourner le journal (`size` octets) avant d'écrire `incoming` octets ?
pub fn needs_rotation(size: u64, incoming: usize, limit: u64) -> bool {
    size + incoming as u64 > limit
}

/// Crans de mise à l'échelle de Windows, en pourcentage (même table que les Paramètres).
pub const DPI_STEPS: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

/// Indice du cran de [`DPI_STEPS`] le plus proche de `percent` (le plus bas en cas d'égalité).
pub fn dpi_index(percent: u32) -> usize {
    let mut best = 0;
    for (i, s) in DPI_STEPS.iter().enumerate() {
        if s.abs_diff(percent) < DPI_STEPS[best].abs_diff(percent) {
            best = i;
        }
    }
    best
}

/// Valeur relative à envoyer à `DisplayConfigSetDeviceInfo` (type -4) pour viser le cran `target`
/// quand l'échelle recommandée est au cran `recommended` ; bornée par les limites relatives
/// `[min_rel, max_rel]` rapportées par le type -3.
pub fn dpi_relative(target: usize, recommended: i32, min_rel: i32, max_rel: i32) -> i32 {
    (target as i32 - recommended).clamp(min_rel, max_rel.max(min_rel))
}

/// Pourcentage correspondant à l'échelle relative `rel` (recommandée au cran `recommended`).
pub fn dpi_percent(recommended: i32, rel: i32) -> u32 {
    let i = (recommended + rel).clamp(0, DPI_STEPS.len() as i32 - 1);
    DPI_STEPS[i as usize]
}

/// Échelle en vigueur lue par le type -3 : `(recommandée, courante, maximale)` en pourcentage,
/// à partir des valeurs relatives `(min_rel, cur_rel, max_rel)`. `min_rel` vaut l'opposé de
/// l'indice de l'échelle recommandée. `None` si les valeurs sont incohérentes (hors table).
pub fn dpi_triplet(min_rel: i32, cur_rel: i32, max_rel: i32) -> Option<(u32, u32, u32)> {
    let rec = -min_rel;
    let at = |rel: i32| {
        let i = rec.checked_add(rel)?;
        usize::try_from(i)
            .ok()
            .and_then(|i| DPI_STEPS.get(i))
            .copied()
    };
    Some((at(0)?, at(cur_rel)?, at(max_rel)?))
}

/// Les `n` dernières lignes non vides de `text` (ordre d'origine, sans fins de ligne).
pub fn tail_lines(text: &str, n: usize) -> Vec<&str> {
    let mut v: Vec<&str> = text
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty())
        .rev()
        .take(n)
        .collect();
    v.reverse();
    v
}

/// Modes `(largeur, hauteur)` dédupliqués, triés par largeur puis hauteur.
pub fn unique_modes(modes: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut v = modes.to_vec();
    v.sort_unstable();
    v.dedup();
    v
}

/// « 640×480, 800×600, … » (ou « aucun »).
pub fn format_modes(modes: &[(u32, u32)]) -> String {
    if modes.is_empty() {
        return "aucun".into();
    }
    modes
        .iter()
        .map(|(w, h)| format!("{w}×{h}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Nom lisible d'un type de démarrage de service (`dwStartType`).
pub fn start_type_name(t: u32) -> &'static str {
    match t {
        0 => "démarrage (pilote)",
        1 => "système (pilote)",
        2 => "automatique",
        3 => "manuel",
        4 => "désactivé",
        _ => "inconnu",
    }
}

/// Nom lisible d'un état de service (`dwCurrentState`).
pub fn service_state_name(s: u32) -> &'static str {
    match s {
        1 => "arrêté",
        2 => "démarrage en cours",
        3 => "arrêt en cours",
        4 => "en marche",
        5 => "reprise en cours",
        6 => "pause en cours",
        7 => "en pause",
        _ => "inconnu",
    }
}

/// Fichiers acceptés dans le paquet du pilote 3D (`GpuDriverFile`) : liste fermée, jamais de
/// chemin.
pub const GPU_DRIVER_FILES: [&str; 14] = [
    "viogpu3d.sys",
    "viogpu3d.inf",
    "viogpu3d.cat",
    "fv-test-signing.cer",
    "neptune_umd.dll",
    "vulkan_virtio.dll",
    "virtio_icd.json",
    "vgpusrv.exe",
    "viogpuap.exe",
    "neptune_umd_arm64.dll",
    "neptune_umd_ec.dll",
    "neptune_umd_x86.dll",
    "vulkan_virtio_arm64.dll",
    "vulkan_virtio_ec.dll",
];

/// Nom de fichier du paquet 3D autorisé ?
pub fn gpu_driver_file_allowed(name: &str) -> bool {
    GPU_DRIVER_FILES.contains(&name)
}

/// Sortie de `bcdedit /enum {current}` : le mode test est-il actif ? (valeur « Yes » ou
/// traduite : la ligne `testsigning` ne figure que s'il a été réglé).
pub fn parse_testsigning(bcdedit: &str) -> bool {
    bcdedit.lines().any(|l| {
        let mut it = l.split_whitespace();
        it.next()
            .is_some_and(|k| k.eq_ignore_ascii_case("testsigning"))
            && it.next().is_some_and(|v| {
                ["yes", "oui", "ja", "si", "sí", "sim", "true", "on"]
                    .contains(&v.to_lowercase().as_str())
            })
    })
}

/// Sortie de `reg query …\SecureBoot\State /v UEFISecureBootEnabled` : `Some(actif)`.
pub fn parse_secure_boot(reg: &str) -> Option<bool> {
    let l = reg.lines().find(|l| l.contains("UEFISecureBootEnabled"))?;
    Some(l.split_whitespace().last()?.eq_ignore_ascii_case("0x1"))
}

/// Sortie de `pnputil /enum-drivers` : nom publié (`oemNN.inf`) du bloc dont le nom d'origine est
/// `original` (libellés traduits : seule la présence du nom d'origine et d'un `oemNN.inf` compte).
pub fn parse_published_name(pnputil: &str, original: &str) -> Option<String> {
    let text = pnputil.replace("\r\n", "\n");
    text.split("\n\n").find_map(|block| {
        if !block.to_lowercase().contains(&original.to_lowercase()) {
            return None;
        }
        block
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '.'))
            .find(|w| {
                let w = w.to_ascii_lowercase();
                w.starts_with("oem")
                    && w.ends_with(".inf")
                    && w[3..w.len() - 4].chars().all(|c| c.is_ascii_digit())
                    && w.len() > 7
            })
            .map(str::to_ascii_lowercase)
    })
}

/// Résolution `(x, y)` portée par le champ de données d'un `VIOGPU_ESCAPE` (deux `USHORT`
/// consécutifs, little-endian dans un `ULONG`).
pub fn escape_pack_resolution(x: u16, y: u16) -> u32 {
    u32::from(x) | (u32::from(y) << 16)
}

/// Inverse de [`escape_pack_resolution`].
pub fn escape_unpack_resolution(data: u32) -> (u16, u16) {
    ((data & 0xFFFF) as u16, (data >> 16) as u16)
}

/// Résolution qu'un `USHORT` du pilote peut porter (les escapes viogpu sont en 16 bits).
pub fn fits_escape(width: u32, height: u32) -> Option<(u16, u16)> {
    Some((u16::try_from(width).ok()?, u16::try_from(height).ok()?))
}

/// Lettre de lecteur demandée par l'hôte (« Z », « z: ») : une lettre D–Z, en majuscule. A, B
/// (disquettes) et C (système) sont refusées.
pub fn normalize_drive_letter(s: &str) -> Option<char> {
    let t = s.trim().trim_end_matches(':');
    let mut chars = t.chars();
    let c = chars.next()?.to_ascii_uppercase();
    (chars.next().is_none() && ('D'..='Z').contains(&c)).then_some(c)
}

/// Nom du lecteur pour l'API (« Z: »).
pub fn drive_spec(letter: char) -> String {
    format!("{letter}:")
}

/// Un chemin UNC `\\hôte\partage` (sans caractère de contrôle, sans autre séparateur).
pub fn parse_unc(unc: &str) -> Option<(&str, &str)> {
    let rest = unc.strip_prefix(r"\\")?;
    let rest = rest.trim_end_matches('\\');
    let (host, share) = rest.split_once('\\')?;
    let bad = |p: &str| p.is_empty() || p.contains('\\') || p.chars().any(char::is_control);
    (!bad(host) && !bad(share)).then_some((host, share))
}

/// Deux chemins UNC désignent-ils le même partage (casse et `\` final ignorés) ?
pub fn same_unc(a: &str, b: &str) -> bool {
    a.trim_end_matches('\\')
        .eq_ignore_ascii_case(b.trim_end_matches('\\'))
}

/// Clé du registre (sous HKCU) où l'Explorateur mémorise l'étiquette d'un lecteur réseau :
/// `…\Explorer\MountPoints2\##hôte#partage`.
pub fn mount_points_key(unc: &str) -> Option<String> {
    let (host, share) = parse_unc(unc)?;
    Some(format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\MountPoints2\##{host}#{share}"
    ))
}

/// Message lisible pour un code d'erreur de `WNetAddConnection2W` / `WNetCancelConnection2W`.
pub fn wnet_error_text(code: u32) -> String {
    let text = match code {
        5 => "accès refusé",
        53 | 67 => "partage introuvable (la VM a-t-elle été redémarrée depuis le réglage ?)",
        54 | 55 => "réseau indisponible",
        85 => "la lettre de lecteur est déjà utilisée",
        86 | 1326 => "identifiants refusés par le serveur",
        1203 => "aucun fournisseur réseau n'accepte ce chemin",
        1219 => "connexion multiple au même serveur avec d'autres identifiants",
        1222 => "réseau absent",
        2250 => "connexion inexistante",
        _ => "erreur réseau",
    };
    format!("{text} (code {code})")
}

// ---------------------------------------------------------------------------------------------
// Glisser-déposer Mac → Windows (phase 4a).

/// Taille de l'en-tête `DROPFILES` (offset de la liste de fichiers).
pub const DROPFILES_HEADER_LEN: usize = 20;
/// Délai maximal d'un glisser-déposer simulé avant abandon.
pub const DRAG_TIMEOUT: Duration = Duration::from_secs(12);

/// Liste « multi-chaînes » UTF-16 : chaque chemin terminé par NUL, puis un NUL final (format de
/// `CF_HDROP` après l'en-tête et du paramètre `pFrom` de `SHFileOperationW`).
pub fn utf16_multi_sz(paths: &[String]) -> Vec<u16> {
    let mut out = Vec::new();
    for p in paths {
        out.extend(p.encode_utf16());
        out.push(0);
    }
    out.push(0);
    out
}

/// Contenu d'un `CF_HDROP` : structure `DROPFILES` (20 octets : `pFiles` = 20, `pt` = (0, 0),
/// `fNC` = 0, `fWide` = 1) suivie de la liste UTF-16 de [`utf16_multi_sz`].
pub fn build_dropfiles(paths: &[String]) -> Vec<u8> {
    let list = utf16_multi_sz(paths);
    let mut out = Vec::with_capacity(DROPFILES_HEADER_LEN + list.len() * 2);
    out.extend_from_slice(&(DROPFILES_HEADER_LEN as u32).to_le_bytes()); // pFiles
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0u32.to_le_bytes()); // fNC
    out.extend_from_slice(&1u32.to_le_bytes()); // fWide
    for c in list {
        out.extend_from_slice(&c.to_le_bytes());
    }
    out
}

/// Vérifie qu'un `DropFiles` ne désigne que des éléments du dépôt `id` du partage de transfert
/// `unc` (`\\10.0.2.4\FerrovisorTransfer`) : jamais un chemin hors de ce dossier.
pub fn validate_drop_paths(unc: &str, id: &str, paths: &[String]) -> Result<(), String> {
    if id.is_empty() || id.len() > 64 || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(format!("identifiant de dépôt invalide : « {id} »"));
    }
    if paths.is_empty() {
        return Err("aucun fichier à déposer".into());
    }
    let prefix = format!(r"{}\{id}\", unc.trim_end_matches('\\'));
    for p in paths {
        let Some(head) = p.get(..prefix.len()) else {
            return Err(format!("chemin hors du dépôt : « {p} »"));
        };
        if !head.eq_ignore_ascii_case(&prefix) {
            return Err(format!("chemin hors du dépôt : « {p} »"));
        }
        let rest = &p[prefix.len()..];
        let bad = rest.is_empty()
            || rest.contains('/')
            || rest.chars().any(char::is_control)
            || rest
                .split('\\')
                .any(|c| c.is_empty() || c == "." || c == "..");
        if bad {
            return Err(format!("chemin refusé : « {p} »"));
        }
    }
    Ok(())
}

/// Coordonnées « absolues » de `SendInput` (0..=65535) du pixel `(x, y)` pour un bureau virtuel
/// d'origine `(vx, vy)` et de taille `vw`×`vh` ; l'arrondi par excès garantit que Windows
/// retombe sur le pixel demandé.
pub fn absolute_mouse_coords(x: i32, y: i32, vx: i32, vy: i32, vw: i32, vh: i32) -> (i32, i32) {
    let conv = |p: i32, origin: i32, size: i32| -> i32 {
        let size = i64::from(size.max(1));
        let rel = i64::from(p - origin).clamp(0, size - 1);
        ((rel * 65536 + size - 1) / size).clamp(0, 65535) as i32
    };
    (conv(x, vx, vw), conv(y, vy, vh))
}

/// Étape du glisser simulé.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragStep {
    /// Masquer la fenêtre de départ (asynchrone) et attendre qu'elle ne soit plus visible : elle
    /// ne doit pas rester entre le pointeur et la cible.
    Hide,
    /// Déplacer le pointeur (pixels de l'écran).
    MoveTo(i32, i32),
    /// Relâcher le bouton gauche.
    ButtonUp,
}

/// Côté (en pixels) de la petite fenêtre sur laquelle tombe l'appui du bouton.
pub const DROP_WINDOW_SIZE: i32 = 8;

/// Ramène `(x, y)` dans le bureau virtuel (origine `(vx, vy)`, taille `vw`×`vh`) : le pointeur
/// ne peut pas en sortir, la fenêtre de départ doit donc être centrée sur le point réel.
pub fn clamp_to_screen(x: i32, y: i32, vx: i32, vy: i32, vw: i32, vh: i32) -> (i32, i32) {
    let c = |p: i32, o: i32, n: i32| p.clamp(o, o + n.max(1) - 1);
    (c(x, vx, vw), c(y, vy, vh))
}

/// Coin supérieur gauche de la fenêtre de départ, centrée sur `(x, y)`.
pub fn drop_window_origin(x: i32, y: i32) -> (i32, i32) {
    (x - DROP_WINDOW_SIZE / 2, y - DROP_WINDOW_SIZE / 2)
}

/// Décalage horizontal (en pixels) du premier déplacement, juste hors de la fenêtre de départ :
/// vers la droite, sauf au bord droit du bureau (vers la gauche).
pub fn outside_dx(x: i32, vx: i32, vw: i32) -> i32 {
    let d = DROP_WINDOW_SIZE / 2 + 2;
    if i64::from(x) + i64::from(d) >= i64::from(vx) + i64::from(vw) {
        -d
    } else {
        d
    }
}

/// Scénario injecté une fois `DoDragDrop` lancé (le bouton est déjà enfoncé sur la fenêtre de
/// départ) : `(attente avant l'étape en ms, étape)`. La fenêtre est masquée tout de suite ;
/// le pointeur sort de son emplacement (`dx` pixels, `DragEnter` sur la cible voisine), revient
/// par petits pas (`DragOver`), puis le bouton est relâché **au point exact** du dépôt.
pub fn drag_script(x: i32, y: i32, dx: i32) -> [(u64, DragStep); 5] {
    [
        (0, DragStep::Hide),
        (40, DragStep::MoveTo(x + dx, y)),
        (60, DragStep::MoveTo(x + dx / 3, y)),
        (60, DragStep::MoveTo(x, y)),
        (120, DragStep::ButtonUp),
    ]
}

/// Étape d'un dépôt, mémorisée dans une variable atomique pour que le chien de garde puisse dire
/// où ça bloque.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DropStep {
    Idle = 0,
    Validate,
    Transfer,
    Window,
    Pointer,
    Button,
    DoDragDrop,
    Moving,
    Releasing,
    Delivered,
    Fallback,
    Done,
}

impl DropStep {
    pub fn name(self) -> &'static str {
        match self {
            DropStep::Idle => "inactif",
            DropStep::Validate => "validation des chemins",
            DropStep::Transfer => "connexion au partage de transfert",
            DropStep::Window => "création de la fenêtre de départ",
            DropStep::Pointer => "placement du pointeur sur la fenêtre",
            DropStep::Button => "appui du bouton (attente de WM_LBUTTONDOWN)",
            DropStep::DoDragDrop => "DoDragDrop (glisser en cours)",
            DropStep::Moving => "déplacement du pointeur vers le point de dépôt",
            DropStep::Releasing => "relâchement du bouton",
            DropStep::Delivered => "dépôt livré à la cible (Drop en cours côté cible)",
            DropStep::Fallback => "repli : copie sur le Bureau",
            DropStep::Done => "terminé",
        }
    }

    pub fn from_u8(v: u8) -> DropStep {
        const ALL: [DropStep; 12] = [
            DropStep::Idle,
            DropStep::Validate,
            DropStep::Transfer,
            DropStep::Window,
            DropStep::Pointer,
            DropStep::Button,
            DropStep::DoDragDrop,
            DropStep::Moving,
            DropStep::Releasing,
            DropStep::Delivered,
            DropStep::Fallback,
            DropStep::Done,
        ];
        ALL.get(v as usize).copied().unwrap_or(DropStep::Idle)
    }
}

/// Durée maximale d'un dépôt (`perform`) avant que le chien de garde ne réponde à l'hôte et
/// n'abandonne le fil STA.
pub const DROP_WATCHDOG: Duration = Duration::from_secs(20);
/// Le repli (copie réseau, éventuellement volumineuse) a sa propre limite, comptée depuis son début.
pub const FALLBACK_WATCHDOG: Duration = Duration::from_secs(300);
/// Délai au-delà duquel le glisser est forcé à sa fin, indépendamment de toute entrée.
pub const DRAG_FORCE_END_MARGIN: Duration = Duration::from_millis(1500);
/// Délai maximal de la connexion au partage de transfert (`ensure_transfer`).
pub const TRANSFER_TIMEOUT: Duration = Duration::from_secs(8);

/// Le chien de garde doit-il abandonner le dépôt ? `since_job` : temps écoulé depuis le début du
/// dépôt, `since_step` : depuis le début de l'étape courante.
pub fn watchdog_expired(step: DropStep, since_job: Duration, since_step: Duration) -> bool {
    match step {
        DropStep::Fallback => since_step > FALLBACK_WATCHDOG,
        _ => since_job > DROP_WATCHDOG,
    }
}

// ---------------------------------------------------------------------------------------------
// Mise à jour de l'agent depuis l'hôte (traitée par le service).

/// Nom du fichier reçu (à côté de l'exécutable) et de l'ancien exécutable renommé.
pub const UPDATE_NEW_NAME: &str = "fv-agent.new";
pub const UPDATE_OLD_NAME: &str = "fv-agent.old";

/// Chemins `fv-agent.new` et `fv-agent.old` à côté de `exe`.
pub fn update_paths(exe: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    (
        exe.with_file_name(UPDATE_NEW_NAME),
        exe.with_file_name(UPDATE_OLD_NAME),
    )
}

/// Commande (pour `cmd /c`) qui relance le service après l'arrêt de celui-ci : `ping` sert de
/// temporisation (~3 s), `sc start` échoue sans conséquence si le service est déjà reparti
/// (par l'action de reprise `sc failure`).
pub fn restart_command() -> String {
    format!("ping -n 4 127.0.0.1 >nul & sc start {SERVICE_NAME}")
}

/// Vérifie l'en-tête d'un exécutable PE ARM64 (`MZ`, `PE\0\0`, machine `0xAA64`) : un fichier
/// tronqué ou d'une autre architecture ne doit jamais remplacer l'agent.
pub fn check_arm64_pe(head: &[u8]) -> Result<(), String> {
    if head.len() < 0x40 || &head[..2] != b"MZ" {
        return Err("pas un exécutable Windows (en-tête MZ absent)".into());
    }
    let pe = u32::from_le_bytes([head[0x3C], head[0x3D], head[0x3E], head[0x3F]]) as usize;
    let Some(sig) = head.get(pe..pe + 6) else {
        return Err("en-tête PE tronqué".into());
    };
    if &sig[..4] != b"PE\0\0" {
        return Err("signature PE absente".into());
    }
    let machine = u16::from_le_bytes([sig[4], sig[5]]);
    if machine != 0xAA64 {
        return Err(format!(
            "architecture 0x{machine:04X} au lieu d'ARM64 (0xAA64)"
        ));
    }
    Ok(())
}

// Utilisés par les modules Windows (le module reste compilé sur l'hôte pour ses tests).
#[allow(unused_imports)]
pub use fv_agent_core::hex;
#[allow(unused_imports)]
pub use fv_agent_core::update::{UpdateAssembly, MAX_UPDATE_BYTES};

/// Issue d'un `DoDragDrop`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragOutcome {
    /// La cible a accepté le dépôt avec cet effet.
    Accepted(u32),
    /// La cible a refusé (effet nul) : repli sur le Bureau.
    Refused,
    /// Glisser annulé (Échap, délai dépassé) : repli sur le Bureau.
    Cancelled,
    /// Échec de l'appel : code `HRESULT`.
    Failed(i32),
}

/// `HRESULT` de `DRAGDROP_S_DROP` et `DRAGDROP_S_CANCEL`.
pub const DRAGDROP_S_DROP: i32 = 0x0004_0100;
pub const DRAGDROP_S_CANCEL: i32 = 0x0004_0101;

/// Interprète le `HRESULT` et l'effet rendus par `DoDragDrop`.
pub fn classify_drag(hresult: i32, effect: u32) -> DragOutcome {
    match hresult {
        DRAGDROP_S_DROP if effect != 0 => DragOutcome::Accepted(effect),
        DRAGDROP_S_DROP => DragOutcome::Refused,
        DRAGDROP_S_CANCEL => DragOutcome::Cancelled,
        h => DragOutcome::Failed(h),
    }
}

// ---------------------------------------------------------------------------------------------
// COM du glisser-déposer : formats, `SetData`, copie asynchrone, `Shell IDList Array`.

/// Nom d'un format du presse-papiers prédéfini (`CF_*`).
pub fn known_format_name(cf: u16) -> Option<&'static str> {
    Some(match cf {
        1 => "CF_TEXT",
        2 => "CF_BITMAP",
        3 => "CF_METAFILEPICT",
        4 => "CF_SYLK",
        5 => "CF_DIF",
        6 => "CF_TIFF",
        7 => "CF_OEMTEXT",
        8 => "CF_DIB",
        9 => "CF_PALETTE",
        10 => "CF_PENDATA",
        11 => "CF_RIFF",
        12 => "CF_WAVE",
        13 => "CF_UNICODETEXT",
        14 => "CF_ENHMETAFILE",
        15 => "CF_HDROP",
        16 => "CF_LOCALE",
        17 => "CF_DIBV5",
        _ => return None,
    })
}

/// Libellé d'un format pour le journal : `CF_HDROP(15)`, `«Preferred DropEffect»(49161)` (nom
/// enregistré, fourni par l'appelant) ou `?(cf)`.
pub fn format_label(cf: u16, registered: Option<&str>) -> String {
    match (known_format_name(cf), registered) {
        (Some(n), _) => format!("{n}({cf})"),
        (None, Some(r)) if !r.is_empty() => format!("«{r}»({cf})"),
        _ => format!("?({cf})"),
    }
}

/// Valeurs de `TYMED` (`TYMED_HGLOBAL` = 1, …) sous forme lisible : `HGLOBAL|ISTREAM`.
pub fn tymed_name(tymed: u32) -> String {
    if tymed == 0 {
        return "NULL".into();
    }
    const NAMES: [(u32, &str); 7] = [
        (1, "HGLOBAL"),
        (2, "FILE"),
        (4, "ISTREAM"),
        (8, "ISTORAGE"),
        (16, "GDI"),
        (32, "MFPICT"),
        (64, "ENHMF"),
    ];
    let mut parts: Vec<String> = NAMES
        .iter()
        .filter(|(bit, _)| tymed & bit != 0)
        .map(|(_, n)| (*n).to_string())
        .collect();
    let known: u32 = NAMES.iter().map(|(b, _)| b).sum();
    if tymed & !known != 0 {
        parts.push(format!("0x{:X}", tymed & !known));
    }
    parts.join("|")
}

/// `DVASPECT_*` lisible.
pub fn aspect_name(aspect: u32) -> String {
    match aspect {
        1 => "CONTENT".into(),
        2 => "THUMBNAIL".into(),
        4 => "ICON".into(),
        8 => "DOCPRINT".into(),
        n => format!("0x{n:X}"),
    }
}

/// `HRESULT` lisible (noms usuels de COM/OLE), sinon `0xXXXXXXXX`.
pub fn hresult_name(hr: i32) -> String {
    let name = match hr as u32 {
        0 => "S_OK",
        1 => "S_FALSE",
        0x0004_0130 => "DATA_S_SAMEFORMATETC",
        0x0004_0100 => "DRAGDROP_S_DROP",
        0x0004_0101 => "DRAGDROP_S_CANCEL",
        0x0004_0102 => "DRAGDROP_S_USEDEFAULTCURSORS",
        0x8000_4001 => "E_NOTIMPL",
        0x8000_4002 => "E_NOINTERFACE",
        0x8000_4003 => "E_POINTER",
        0x8000_4005 => "E_FAIL",
        0x8004_0003 => "OLE_E_ADVISENOTSUPPORTED",
        0x8004_0064 => "DV_E_FORMATETC",
        0x8004_0068 => "DV_E_LINDEX",
        0x8004_0069 => "DV_E_TYMED",
        0x8004_006A => "DV_E_CLIPFORMAT",
        0x8004_006B => "DV_E_DVASPECT",
        0x8007_0005 => "E_ACCESSDENIED",
        0x8007_000E => "E_OUTOFMEMORY",
        0x8007_0057 => "E_INVALIDARG",
        _ => return format!("0x{:08X}", hr as u32),
    };
    name.to_string()
}

/// `DROPEFFECT_*` lisible : `COPY(1)`, `COPY|MOVE(3)`, `NONE(0)`.
pub fn drop_effect_name(effect: u32) -> String {
    if effect == 0 {
        return "NONE(0)".into();
    }
    let mut parts = Vec::new();
    for (bit, n) in [(1u32, "COPY"), (2, "MOVE"), (4, "LINK")] {
        if effect & bit != 0 {
            parts.push(n.to_string());
        }
    }
    if effect & 0x8000_0000 != 0 {
        parts.push("SCROLL".into());
    }
    let known = 1 | 2 | 4 | 0x8000_0000u32;
    if effect & !known != 0 {
        parts.push(format!("0x{:X}", effect & !known));
    }
    format!("{}({effect})", parts.join("|"))
}

/// Description d'un `FORMATETC` pour le journal.
pub fn describe_formatetc(label: &str, aspect: u32, lindex: i32, tymed: u32) -> String {
    format!(
        "format={label} aspect={} lindex={lindex} tymed={}",
        aspect_name(aspect),
        tymed_name(tymed)
    )
}

/// Formats que l'Explorateur dépose par `SetData` et dont la valeur est un `DWORD` d'effet.
const EFFECT_FORMATS: [&str; 4] = [
    "Preferred DropEffect",
    "Performed DropEffect",
    "Logical Performed DropEffect",
    "Paste Succeeded",
];

/// Description de la valeur reçue par `SetData` : pour un format d'effet, le `DWORD` lu avec son
/// nom ; pour tout autre `DWORD`, sa valeur ; sinon la taille.
pub fn describe_setdata_value(registered: Option<&str>, bytes: &[u8]) -> String {
    let dword = bytes
        .get(..4)
        .filter(|_| bytes.len() == 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    match dword {
        Some(v) if registered.is_some_and(|n| EFFECT_FORMATS.contains(&n)) => {
            format!("DWORD effet = {}", drop_effect_name(v))
        }
        Some(v) => format!("DWORD = {v} (0x{v:X})"),
        None => format!("{} octet(s)", bytes.len()),
    }
}

/// Taille maximale acceptée pour un format reçu par `SetData`.
pub const SETDATA_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Formats mémorisés de l'`IDataObject` : ceux que nous proposons et ceux que la cible dépose
/// par `SetData` (« Performed DropEffect », « DropDescription », …), restitués tels quels.
#[derive(Debug, Default, Clone)]
pub struct FormatStore {
    entries: Vec<(u16, Vec<u8>)>,
}

impl FormatStore {
    /// Mémorise (ou remplace) le contenu du format `cf`. L'ordre d'insertion est conservé.
    pub fn set(&mut self, cf: u16, bytes: Vec<u8>) {
        if let Some(e) = self.entries.iter_mut().find(|(c, _)| *c == cf) {
            e.1 = bytes;
        } else {
            self.entries.push((cf, bytes));
        }
    }

    pub fn get(&self, cf: u16) -> Option<&[u8]> {
        self.entries
            .iter()
            .find(|(c, _)| *c == cf)
            .map(|(_, b)| b.as_slice())
    }

    /// Formats mémorisés, dans l'ordre d'insertion.
    pub fn formats(&self) -> Vec<u16> {
        self.entries.iter().map(|(c, _)| *c).collect()
    }
}

/// Copie asynchrone (`IDataObjectAsyncCapability`) : état partagé entre l'objet COM (appelé par la
/// cible, éventuellement depuis un autre fil) et le fil STA qui attend la fin.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AsyncOp {
    /// Dernière valeur reçue par `SetAsyncMode`.
    pub requested_mode: Option<bool>,
    started: bool,
    ended: Option<(i32, u32)>,
}

/// Où en est la copie asynchrone une fois `DoDragDrop` revenu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsyncPhase {
    /// La cible n'a jamais appelé `StartOperation` : le dépôt est synchrone.
    NotAsync,
    /// `StartOperation` reçu, `EndOperation` pas encore : la copie se poursuit.
    Running,
    /// `EndOperation(hresult, effet)` reçu.
    Ended(i32, u32),
}

impl AsyncOp {
    pub fn set_mode(&mut self, on: bool) {
        self.requested_mode = Some(on);
    }

    pub fn start(&mut self) {
        self.started = true;
        self.ended = None;
    }

    /// `InOperation` : vrai entre `StartOperation` et `EndOperation`.
    pub fn in_operation(&self) -> bool {
        self.started && self.ended.is_none()
    }

    pub fn end(&mut self, hresult: i32, effects: u32) {
        self.ended = Some((hresult, effects));
    }

    pub fn phase(&self) -> AsyncPhase {
        match (self.started, self.ended) {
            (_, Some((hr, e))) => AsyncPhase::Ended(hr, e),
            (true, None) => AsyncPhase::Running,
            (false, None) => AsyncPhase::NotAsync,
        }
    }
}

/// Durée de conservation de l'objet de données après l'accusé, en attendant `EndOperation` (la
/// copie de la vue de dossier peut être longue). Passé ce délai l'objet est libéré, sans rien
/// envoyer à l'hôte.
pub const ASYNC_MAX_WAIT: Duration = Duration::from_secs(600);

pub fn async_timed_out(waited: Duration) -> bool {
    waited > ASYNC_MAX_WAIT
}

/// Issue finale d'un dépôt asynchrone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsyncFinal {
    /// Copie réussie avec cet effet (jamais 0 : `ok && effect == 0` signifie « repli » pour l'hôte).
    Accepted(u32),
    /// Copie échouée : repli sur le Bureau, avec la raison.
    Fallback(String),
}

/// Interprète `EndOperation(hresult, effets)` ; `drag_effect` est l'effet rendu par `DoDragDrop`.
pub fn async_final(hresult: i32, effects: u32, drag_effect: u32) -> AsyncFinal {
    if hresult < 0 {
        AsyncFinal::Fallback(format!(
            "la copie de la cible a échoué (EndOperation {})",
            hresult_name(hresult)
        ))
    } else if effects != 0 {
        AsyncFinal::Accepted(effects)
    } else if drag_effect != 0 {
        AsyncFinal::Accepted(drag_effect)
    } else {
        AsyncFinal::Fallback("EndOperation sans effet".into())
    }
}

/// Message du `DropResult` envoyé dès le retour de `DoDragDrop` quand la cible a appelé
/// `StartOperation` (la copie se poursuit de son côté).
pub const ASYNC_ACK_MESSAGE: &str = "déposé (copie en cours côté cible)";

/// Texte du `Log` (niveau warn) envoyé à l'hôte quand la copie asynchrone échoue après l'accusé :
/// `reason` vient de [`async_final`], `fallback` est le résultat du repli Bureau.
pub fn late_failure_text(id: &str, reason: &str, fallback: &str) -> String {
    format!("la copie du dépôt {id} a échoué côté Windows : {reason} ; {fallback}")
}

/// Dossier parent commun (texte) de chemins UNC, `None` s'ils n'ont pas tous le même parent.
pub fn common_parent(paths: &[String]) -> Option<String> {
    let mut parent: Option<&str> = None;
    for p in paths {
        let (dir, name) = p.rsplit_once('\\')?;
        if dir.is_empty() || name.is_empty() {
            return None;
        }
        match parent {
            None => parent = Some(dir),
            Some(d) if d.eq_ignore_ascii_case(dir) => {}
            Some(_) => return None,
        }
    }
    parent.map(str::to_string)
}

/// Contenu du format `Shell IDList Array` (`CIDA`) : `cidl`, `aoffset[cidl + 1]` (décalage du PIDL
/// du dossier parent puis de chaque PIDL relatif, depuis le début de la structure), puis les
/// PIDL, chacun terminé par son `SHITEMID` nul (`parent` et `children` les contiennent déjà).
pub fn build_cida(parent: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let header = 4 * (2 + children.len());
    let mut out =
        Vec::with_capacity(header + parent.len() + children.iter().map(Vec::len).sum::<usize>());
    out.extend_from_slice(&(children.len() as u32).to_le_bytes());
    let mut offset = header;
    out.extend_from_slice(&(offset as u32).to_le_bytes());
    offset += parent.len();
    for c in children {
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += c.len();
    }
    out.extend_from_slice(parent);
    for c in children {
        out.extend_from_slice(c);
    }
    out
}

/// Faut-il journaliser cet appel répété (`QueryContinueDrag`, `GiveFeedback`) ? Seulement quand
/// son contenu change (sinon des milliers de lignes).
pub fn changed<T: PartialEq>(last: &mut Option<T>, now: T) -> bool {
    if last.as_ref() == Some(&now) {
        false
    } else {
        *last = Some(now);
        true
    }
}

// ---------------------------------------------------------------------------------------------
// Fichiers de Windows vers le Mac (phase 4b) : presse-papiers, export, glisser.

/// Nom du partage « boîte d'envoi » (même serveur SMB que le transfert).
pub const OUTBOX_SHARE: &str = "FerrovisorOutbox";
/// Au plus 4 `ExportProgress` par seconde.
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// Délai maximal de la somme des tailles annoncée avec `ClipboardFiles` / `DragFiles`.
pub const SIZE_SCAN_TIMEOUT: Duration = Duration::from_millis(1500);
/// Nombre maximal d'éléments (fichiers et dossiers) d'un export.
pub const MAX_EXPORT_ENTRIES: usize = 200_000;
/// Après `DragProbe`, délai d'attente d'un glisser OLE (`DragEnter`) avant de répondre « aucun ».
pub const DRAG_PROBE_WAIT: Duration = Duration::from_millis(1500);
/// Un glisser Windows → Mac plus long que cela est abandonné (bouton relâché côté Windows).
pub const DRAG_TARGET_MAX: Duration = Duration::from_secs(120);
/// Attente du verdict de l'hôte (`DragFinish`) quand Windows livre le `Drop`.
pub const DRAG_VERDICT_WAIT: Duration = Duration::from_millis(1500);
/// Après `DragFinish`, délai accordé au `Drop` avant de relâcher soi-même le bouton.
pub const DRAG_DROP_GRACE: Duration = Duration::from_secs(3);
/// Taille (côté) de la fenêtre cible d'un glisser Windows → Mac.
pub const DRAG_TARGET_SIZE: i32 = 32;
/// Nombre de glissers Windows → Mac dont on garde les chemins (l'export peut venir après la fin).
pub const DRAG_HISTORY: usize = 8;

/// UNC de la boîte d'envoi d'après celui du transfert (même serveur, autre partage).
pub fn outbox_unc(transfer_unc: &str) -> Option<String> {
    let (server, _) = parse_unc(transfer_unc)?;
    Some(format!(r"\\{server}\{OUTBOX_SHARE}"))
}

/// Chemin préfixé `\\?\` (longueurs > 260 caractères) : `C:\a` devient `\\?\C:\a`, un chemin
/// réseau `\\srv\partage\x` devient `\\?\UNC\srv\partage\x`. Déjà préfixé : inchangé.
pub fn extended_path(path: &str) -> String {
    if path.starts_with(r"\\?\") || path.starts_with(r"\\.\") {
        path.to_string()
    } else if let Some(unc) = path.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{unc}")
    } else if path.len() >= 3 && path.as_bytes()[1] == b':' {
        format!(r"\\?\{path}")
    } else {
        path.to_string()
    }
}

/// Dernier composant d'un chemin Windows (sans séparateur final).
pub fn file_name_of(path: &str) -> &str {
    let p = path.trim_end_matches(['\\', '/']);
    p.rsplit(['\\', '/']).next().unwrap_or(p)
}

/// Noms uniques pour des éléments qui seront placés dans un même dossier : un doublon (sans
/// distinguer la casse, comme Windows et macOS) devient « nom (2).ext », « nom (3).ext »…
pub fn unique_names(names: &[String]) -> Vec<String> {
    // Un `Vec` et non un `HashSet` : `RandomState` ferait importer bcryptprimitives.dll.
    let mut taken: Vec<String> = Vec::new();
    let mut claim = |candidate: &str| -> bool {
        let key = candidate.to_lowercase();
        if taken.contains(&key) {
            false
        } else {
            taken.push(key);
            true
        }
    };
    names
        .iter()
        .map(|name| {
            if claim(name) {
                return name.clone();
            }
            let (stem, ext) = match name.rfind('.') {
                Some(i) if i > 0 => (&name[..i], &name[i..]),
                _ => (name.as_str(), ""),
            };
            (2..)
                .map(|n| format!("{stem} ({n}){ext}"))
                .find(|c| claim(c))
                .expect("suite infinie")
        })
        .collect()
}

/// Chemins d'un `CF_HDROP` (structure `DROPFILES` suivie de la liste) : l'inverse de
/// [`build_dropfiles`], qui accepte aussi la variante ANSI (`fWide` = 0).
pub fn parse_dropfiles(data: &[u8]) -> Result<Vec<String>, String> {
    if data.len() < DROPFILES_HEADER_LEN {
        return Err("DROPFILES tronqué".into());
    }
    let u32_at = |o: usize| u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
    let start = u32_at(0) as usize;
    let wide = u32_at(16) != 0;
    if start < DROPFILES_HEADER_LEN || start > data.len() {
        return Err("décalage DROPFILES invalide".into());
    }
    let list = &data[start..];
    let mut out = Vec::new();
    if wide {
        let units: Vec<u16> = list
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        for s in units.split(|&u| u == 0) {
            if s.is_empty() {
                break; // double NUL : fin de la liste
            }
            out.push(String::from_utf16_lossy(s));
        }
    } else {
        for s in list.split(|&b| b == 0) {
            if s.is_empty() {
                break;
            }
            out.push(String::from_utf8_lossy(s).into_owned());
        }
    }
    Ok(out)
}

/// Que faire d'un changement du presse-papiers au regard des fichiers ?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilesAnnounce {
    /// Annoncer ces fichiers (`ClipboardFiles` avec éléments).
    Send,
    /// Les fichiers annoncés ont disparu : `ClipboardFiles` vide.
    SendEmpty,
    Nothing,
}

/// `had` : des fichiers étaient annoncés ; `has` : le presse-papiers en contient maintenant.
pub fn files_announcement(had: bool, has: bool) -> FilesAnnounce {
    match (had, has) {
        (_, true) => FilesAnnounce::Send,
        (true, false) => FilesAnnounce::SendEmpty,
        (false, false) => FilesAnnounce::Nothing,
    }
}

/// Limiteur de progression : au plus un message par `PROGRESS_INTERVAL`, plus le message final.
#[derive(Debug)]
pub struct ProgressThrottle {
    last: Option<Instant>,
}

impl ProgressThrottle {
    pub const fn new() -> Self {
        Self { last: None }
    }

    /// `true` si ce point de progression doit être envoyé maintenant.
    pub fn due(&mut self, now: Instant) -> bool {
        match self.last {
            Some(t) if now.duration_since(t) < PROGRESS_INTERVAL => false,
            _ => {
                self.last = Some(now);
                true
            }
        }
    }
}

impl Default for ProgressThrottle {
    fn default() -> Self {
        Self::new()
    }
}

/// Phase de la cible d'un glisser Windows → Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPhase {
    /// Fenêtre posée, aucun glisser OLE vu pour l'instant.
    Probing,
    /// `DragEnter` avec des fichiers reçu : le glisser est en cours.
    Active,
    /// `DragFinish` reçu de l'hôte : le verdict est connu, on attend le `Drop` de Windows.
    Finishing,
    /// Terminé (déposé, annulé, abandonné) : la fenêtre doit disparaître.
    Done,
}

/// Que doit faire la cible à ce tick ?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetTick {
    Wait,
    /// Aucun glisser de fichiers : répondre `DragFiles` vide et retirer la fenêtre.
    GiveUpEmpty,
    /// Glisser trop long ou `Drop` jamais arrivé : relâcher le bouton (s'il l'est) et retirer.
    ForceEnd,
}

/// Décision périodique de la cible. `since_probe` : depuis `DragProbe` ; `since_finish` :
/// depuis `DragFinish` (si reçu).
pub fn target_tick(
    phase: TargetPhase,
    since_probe: Duration,
    since_finish: Option<Duration>,
) -> TargetTick {
    match phase {
        TargetPhase::Probing if since_probe >= DRAG_PROBE_WAIT => TargetTick::GiveUpEmpty,
        TargetPhase::Active if since_probe >= DRAG_TARGET_MAX => TargetTick::ForceEnd,
        TargetPhase::Finishing if since_finish.is_some_and(|d| d >= DRAG_DROP_GRACE) => {
            TargetTick::ForceEnd
        }
        _ => TargetTick::Wait,
    }
}

/// Effet rendu à Windows : copie si l'hôte a confirmé le dépôt, aucun sinon (la source Windows ne
/// déplace ni ne supprime jamais ses fichiers : jamais autre chose que COPY ou NONE).
pub fn target_effect(verdict: Option<bool>) -> u32 {
    if verdict == Some(true) {
        1 // DROPEFFECT_COPY
    } else {
        0 // DROPEFFECT_NONE
    }
}

/// Fenêtre cible de `DRAG_TARGET_SIZE` px centrée sur `(x, y)` ramené dans le bureau virtuel :
/// `(gauche, haut)`.
pub fn target_window_origin(x: i32, y: i32, vx: i32, vy: i32, vw: i32, vh: i32) -> (i32, i32) {
    let (cx, cy) = clamp_to_screen(x, y, vx, vy, vw, vh);
    (cx - DRAG_TARGET_SIZE / 2, cy - DRAG_TARGET_SIZE / 2)
}

// ---------------------------------------------------------------------------------------------
// Mode Cohérence (phase 6a) : filtre des fenêtres, bail de l'hôte, restauration, icônes.

pub const WS_POPUP: u32 = 0x8000_0000;
pub const WS_CAPTION: u32 = 0x00C0_0000;
pub const WS_EX_TOPMOST: u32 = 0x0000_0008;
pub const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
pub const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
pub const WS_EX_LAYERED: u32 = 0x0008_0000;

/// Durée de bail par défaut de l'hôte (`lease_ms == 0`).
pub const DEFAULT_LEASE_MS: u32 = 8000;
/// Plus petit bail accepté (un battement de 2 s doit pouvoir le renouveler).
pub const MIN_LEASE_MS: u32 = 3000;
/// Intervalle minimal entre deux `WindowsUpdate` (30 Hz).
pub const WINDOWS_UPDATE_MIN_MS: u64 = 33;
/// Côté des icônes envoyées à l'hôte.
pub const ICON_SIZE: u32 = 64;

/// Classes de fenêtres du shell qui ne sont jamais des fenêtres d'application (bureau, barres
/// des tâches) ou qui n'ont pas d'existence visuelle (méthodes de saisie).
const SHELL_CLASSES: [&str; 7] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "IME",
    "MSCTFIME UI",
    "FerrovisorDragTarget",
];

/// Ce que l'agent sait d'une fenêtre de premier niveau (rempli par les API Windows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowFacts {
    pub id: u64,
    pub pid: u32,
    pub class: String,
    pub title: String,
    pub style: u32,
    pub ex_style: u32,
    pub visible: bool,
    pub cloaked: bool,
    pub minimized: bool,
    pub rect: Rect,
    /// Rectangle de `GetWindowRect` (bordures de redimensionnement invisibles comprises).
    pub outer: Rect,
    pub owner: u64,
    /// Application (phase 6b) : exécutable, FileDescription et AppUserModelID, remplis après
    /// coup (`coherence::Co::fill_apps`) pour les seules fenêtres ordinaires.
    pub exe_path: String,
    pub app_name: String,
    pub app_id: String,
    /// Nom d'affichage du shell pour l'AppUserModelID (« Bloc-notes », dans la langue de
    /// l'utilisateur) ; vide s'il n'y en a pas.
    pub app_localized: String,
}

/// Plus grande bordure invisible reconnue (pixels) : au-delà, la mesure est jugée aberrante.
pub const MAX_GRAB_MARGIN: u32 = 48;

/// Bordures de redimensionnement invisibles : écart entre `GetWindowRect` (`outer`) et le cadre
/// visible DWM (`visible`), côté par côté, jamais négatif ni supérieur à `MAX_GRAB_MARGIN`.
pub fn grab_margins(outer: &Rect, visible: &Rect) -> Margins {
    let side = |d: i64| d.clamp(0, i64::from(MAX_GRAB_MARGIN)) as u32;
    let (ox, oy) = (i64::from(outer.x), i64::from(outer.y));
    let (vx, vy) = (i64::from(visible.x), i64::from(visible.y));
    let (oright, obottom) = (ox + i64::from(outer.width), oy + i64::from(outer.height));
    let (vright, vbottom) = (
        vx + i64::from(visible.width),
        vy + i64::from(visible.height),
    );
    Margins {
        left: side(vx - ox),
        top: side(vy - oy),
        right: side(oright - vright),
        bottom: side(obottom - vbottom),
    }
}

/// Bordures de saisie à offrir au Mac pour cette fenêtre : seulement une fenêtre ordinaire ou une
/// boîte de dialogue redimensionnable (`WS_THICKFRAME`) et non maximisée.
pub fn grab_for(f: &WindowFacts, kind: WindowKind) -> Margins {
    let resizable = f.style & WS_THICKFRAME != 0 && f.style & WS_MAXIMIZE_STYLE == 0;
    if resizable && matches!(kind, WindowKind::Normal | WindowKind::Dialog) {
        grab_margins(&f.outer, &f.rect)
    } else {
        Margins::default()
    }
}

/// Nature d'une fenêtre retenue, ou `None` si elle ne doit pas apparaître sur le Mac.
pub fn classify_window(f: &WindowFacts) -> Option<WindowKind> {
    if !f.visible || f.cloaked || f.minimized || f.rect.width == 0 || f.rect.height == 0 {
        return None;
    }
    if SHELL_CLASSES
        .iter()
        .any(|c| c.eq_ignore_ascii_case(&f.class))
    {
        return None;
    }
    let lower = f.class.to_ascii_lowercase();
    let tooltip = lower.starts_with("tooltips_class32") || lower == "tooltip";
    // Calque transparent aux clics (surcouche) : rien à montrer ni à cliquer.
    if !tooltip && f.ex_style & WS_EX_LAYERED != 0 && f.ex_style & WS_EX_TRANSPARENT != 0 {
        return None;
    }
    let caption = f.style & WS_CAPTION == WS_CAPTION;
    Some(if f.class == "#32768" {
        WindowKind::Menu
    } else if tooltip {
        WindowKind::Tooltip
    } else if f.class == "#32770" || (f.owner != 0 && caption) {
        WindowKind::Dialog
    } else if f.style & WS_POPUP != 0 && !caption {
        WindowKind::Popup
    } else {
        WindowKind::Normal
    })
}

/// Fenêtre réduite dans la barre des tâches qui compte pour une application (phase 6b) : elle
/// ne devient pas une NSWindow, mais reste dans la liste (`minimized`) pour que l'application
/// garde son icône et que le menu du Dock la propose. Fenêtre visible, non masquée, avec barre de
/// titre et titre, ni fenêtre d'outil ni classe du shell ; nature `Normal` ou `Dialog`.
pub fn classify_minimized(f: &WindowFacts) -> Option<WindowKind> {
    if !f.minimized || !f.visible || f.cloaked || f.title.is_empty() {
        return None;
    }
    if f.style & WS_CAPTION != WS_CAPTION || f.ex_style & WS_EX_TOOLWINDOW != 0 {
        return None;
    }
    if SHELL_CLASSES
        .iter()
        .any(|c| c.eq_ignore_ascii_case(&f.class))
        || f.class == "#32768"
    {
        return None;
    }
    Some(if f.class == "#32770" || f.owner != 0 {
        WindowKind::Dialog
    } else {
        WindowKind::Normal
    })
}

/// Cette fenêtre (visible ou réduite) peut-elle appartenir à une application du Dock ?
pub fn wants_app(f: &WindowFacts) -> bool {
    matches!(
        classify_window(f).or_else(|| classify_minimized(f)),
        Some(WindowKind::Normal | WindowKind::Dialog)
    )
}

/// Classes de fenêtres de dossier de l'Explorateur : les autres fenêtres d'`explorer.exe` (shell,
/// notifications, débordement de la zone de notification) n'ont pas d'application.
const EXPLORER_CLASSES: [&str; 2] = ["CabinetWClass", "ExploreWClass"];

/// Nom affiché pour l'Explorateur de fichiers.
pub const EXPLORER_APP_NAME: &str = "Explorateur de fichiers";

/// Nom de fichier (sans dossier ni extension) d'un chemin Windows.
pub fn file_stem(path: &str) -> String {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_string(),
        _ => name.to_string(),
    }
}

/// Nom lisible tiré d'un AppUserModelID d'application empaquetée
/// (`Microsoft.WindowsCalculator_8wekyb3d8bbwe!App` → `Microsoft.WindowsCalculator`), pour les
/// fenêtres hébergées par `ApplicationFrameHost.exe` dont l'exécutable ne dit rien.
pub fn name_from_aumid(aumid: &str) -> String {
    let family = aumid.split('!').next().unwrap_or(aumid);
    family.split('_').next().unwrap_or(family).to_string()
}

/// Ordre dans lequel lire les traductions d'un bloc de version : la langue de l'interface de
/// l'utilisateur (`ui_lang`, identifiant de langue Windows) d'abord, puis la même langue
/// primaire (fr-CA pour fr-FR), puis les traductions du fichier dans leur ordre, enfin l'anglais
/// américain et le neutre (sans doublon).
pub fn translation_order(found: &[(u16, u16)], ui_lang: u16) -> Vec<(u16, u16)> {
    let primary = |l: u16| l & 0x03FF;
    let mut out: Vec<(u16, u16)> = Vec::new();
    let mut push = |t: (u16, u16)| {
        if !out.contains(&t) {
            out.push(t);
        }
    };
    for t in found.iter().filter(|t| t.0 == ui_lang) {
        push(*t);
    }
    for t in found.iter().filter(|t| primary(t.0) == primary(ui_lang)) {
        push(*t);
    }
    for t in found {
        push(*t);
    }
    for t in [(0x0409, 0x04B0), (0x0000, 0x04B0)] {
        push(t);
    }
    out
}

/// Identité d'application d'une fenêtre : `(exe_path, app_name, app_id)`, ou `None` si la fenêtre
/// ne doit pas créer d'icône (pas d'exécutable connu, fenêtre du shell hors dossiers).
/// `description` : FileDescription de l'exécutable, dans la langue de l'utilisateur si le fichier
/// la fournit (vide : inconnue) ; `localized` : nom d'affichage du shell pour l'AppUserModelID
/// (vide : inconnu). Le nom du shell passe avant tout (sauf l'Explorateur).
pub fn app_identity(
    exe_path: &str,
    class: &str,
    description: &str,
    localized: &str,
    aumid: &str,
) -> Option<(String, String, String)> {
    if exe_path.is_empty() {
        return None;
    }
    let stem = file_stem(exe_path);
    let lower = stem.to_ascii_lowercase();
    if lower == "explorer" {
        if !EXPLORER_CLASSES
            .iter()
            .any(|c| c.eq_ignore_ascii_case(class))
        {
            return None;
        }
        // Tous les dossiers : une seule application, quel que soit l'AppUserModelID.
        return Some((
            exe_path.to_string(),
            EXPLORER_APP_NAME.to_string(),
            String::new(),
        ));
    }
    // « Notepad.exe » (description d'applications empaquetées) : sans l'extension.
    let description = description.trim();
    let description = description
        .strip_suffix(".exe")
        .or_else(|| description.strip_suffix(".EXE"))
        .unwrap_or(description);
    let localized = localized.trim();
    let name = if !localized.is_empty() {
        localized.to_string()
    } else if lower == "applicationframehost" && !aumid.is_empty() {
        name_from_aumid(aumid)
    } else if !description.is_empty() {
        description.to_string()
    } else {
        stem
    };
    Some((exe_path.to_string(), name, aumid.to_string()))
}

/// Liste des fenêtres retenues, dans l'ordre Z reçu (dessus d'abord) : `z` est le rang parmi les
/// fenêtres retenues. Une fenêtre au premier plan de Windows porte `foreground`. Les fenêtres
/// réduites d'une application y figurent aussi (`minimized`, rectangle vide).
pub fn build_windows(facts: &[WindowFacts], foreground: u64) -> Vec<WindowInfo> {
    let mut out = Vec::new();
    for f in facts {
        let Some(kind) = classify_window(f) else {
            if let Some(kind) = classify_minimized(f) {
                let (exe_path, app_name, app_id) = app_fields(f);
                out.push(WindowInfo {
                    id: f.id,
                    pid: f.pid,
                    title: f.title.clone(),
                    rect: Rect::default(),
                    z: out.len() as u32,
                    kind,
                    owner: f.owner,
                    topmost: false,
                    foreground: false,
                    minimized: true,
                    grab: Margins::default(),
                    exe_path,
                    app_name,
                    app_id,
                });
            }
            continue;
        };
        let (exe_path, app_name, app_id) =
            if matches!(kind, WindowKind::Normal | WindowKind::Dialog) {
                app_fields(f)
            } else {
                Default::default()
            };
        out.push(WindowInfo {
            id: f.id,
            pid: f.pid,
            title: f.title.clone(),
            rect: f.rect,
            z: out.len() as u32,
            kind,
            owner: f.owner,
            topmost: f.ex_style & WS_EX_TOPMOST != 0,
            foreground: f.id == foreground,
            minimized: false,
            grab: grab_for(f, kind),
            exe_path,
            app_name,
            app_id,
        });
    }
    out
}

/// Champs d'application de la liste (`exe_path`, `app_name`, `app_id`), vides sans application.
fn app_fields(f: &WindowFacts) -> (String, String, String) {
    app_identity(
        &f.exe_path,
        &f.class,
        &f.app_name,
        &f.app_localized,
        &f.app_id,
    )
    .unwrap_or_default()
}

/// Regroupement des envois : au plus un toutes les `WINDOWS_UPDATE_MIN_MS`, et seulement si la
/// liste a changé depuis le dernier envoi.
#[derive(Debug, Default)]
pub struct UpdateGate {
    last: Option<Vec<WindowInfo>>,
    last_sent_ms: u64,
}

impl UpdateGate {
    /// `force` : envoyer même sans changement (réponse à `ListWindows`, première liste).
    pub fn should_send(&mut self, now_ms: u64, list: &[WindowInfo], force: bool) -> bool {
        let changed = self.last.as_deref() != Some(list);
        let due = self.last.is_none()
            || now_ms.saturating_sub(self.last_sent_ms) >= WINDOWS_UPDATE_MIN_MS;
        if (changed && due) || force {
            self.last = Some(list.to_vec());
            self.last_sent_ms = now_ms;
            true
        } else {
            false
        }
    }

    /// Oublie la dernière liste (nouvelle session de cohérence : tout renvoyer).
    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// Journalise un échec une seule fois par contexte (ici : taille d'écran). Tant que l'écran ne
/// change pas, l'échec répété (zone de travail refusée une fois par seconde) reste silencieux ;
/// un nouvel écran, ou un succès entre-temps, ré-arme l'avertissement.
#[derive(Debug, Default)]
pub struct WarnOnce<K: PartialEq + Copy> {
    last: Option<K>,
}

impl<K: PartialEq + Copy> WarnOnce<K> {
    /// `true` si l'échec dans le contexte `key` doit être journalisé maintenant.
    pub fn failed(&mut self, key: K) -> bool {
        if self.last == Some(key) {
            return false;
        }
        self.last = Some(key);
        true
    }

    /// Succès : rend `true` si un échec avait été signalé (pour le dire une fois).
    pub fn succeeded(&mut self) -> bool {
        self.last.take().is_some()
    }
}

/// Bail de l'hôte en mode Cohérence : l'hôte le renouvelle par ses battements.
#[derive(Debug, Default)]
pub struct Lease {
    until_ms: Option<u64>,
}

pub fn effective_lease_ms(requested: u32) -> u32 {
    if requested == 0 {
        DEFAULT_LEASE_MS
    } else {
        requested.max(MIN_LEASE_MS)
    }
}

impl Lease {
    pub fn renew(&mut self, now_ms: u64, requested_ms: u32) {
        self.until_ms = Some(now_ms + u64::from(effective_lease_ms(requested_ms)));
    }

    pub fn clear(&mut self) {
        self.until_ms = None;
    }

    #[cfg(test)]
    pub fn active(&self) -> bool {
        self.until_ms.is_some()
    }

    pub fn expired(&self, now_ms: u64) -> bool {
        self.until_ms.is_some_and(|t| now_ms >= t)
    }
}

pub const ABS_AUTOHIDE: u32 = 1;
#[cfg(test)]
pub const ABS_ALWAYSONTOP: u32 = 2;

/// État de la barre des tâches pendant la Cohérence : masquage automatique ajouté.
pub fn coherence_taskbar_state(saved: u32) -> u32 {
    saved | ABS_AUTOHIDE
}

/// Bord de l'écran occupé par la barre des tâches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarEdge {
    Left,
    Top,
    Right,
    Bottom,
}

/// Position de la barre des tâches (rectangle à l'écran, bord, masquage automatique).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskbarPos {
    pub edge: TaskbarEdge,
    pub rect: Rect,
    pub autohide: bool,
}

/// Ce qu'il faut pour tout remettre comme avant la Cohérence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SavedDesktop {
    /// `ABM_GETSTATE` avant la Cohérence.
    pub taskbar_state: u32,
    pub work_area: Rect,
    pub screen: Size,
    /// Taille à rétablir si l'hôte disparaît (`restore_size` du message).
    pub restore_size: Option<Size>,
}

impl SavedDesktop {
    /// Forme texte du fichier d'état (survit à un redémarrage de l'agent ou de Windows).
    pub fn to_text(self) -> String {
        let w = self.work_area;
        let mut t = format!(
            "taskbar_state={}\nwork_area={},{},{},{}\nscreen={}x{}\n",
            self.taskbar_state, w.x, w.y, w.width, w.height, self.screen.width, self.screen.height
        );
        if let Some(r) = self.restore_size {
            t.push_str(&format!("restore_size={}x{}\n", r.width, r.height));
        }
        t
    }

    pub fn from_text(text: &str) -> Option<Self> {
        let mut state = None;
        let mut work = None;
        let mut screen = None;
        let mut restore = None;
        for line in text.lines() {
            let (k, v) = line.split_once('=')?;
            let nums = |sep: char| -> Option<Vec<i64>> {
                v.split(sep).map(|p| p.trim().parse().ok()).collect()
            };
            match k.trim() {
                "taskbar_state" => state = v.trim().parse().ok(),
                "work_area" => {
                    if let [x, y, w, h] = nums(',')?[..] {
                        work = Some(Rect {
                            x: i32::try_from(x).ok()?,
                            y: i32::try_from(y).ok()?,
                            width: u32::try_from(w).ok()?,
                            height: u32::try_from(h).ok()?,
                        });
                    }
                }
                "screen" | "restore_size" => {
                    if let [w, h] = nums('x')?[..] {
                        let s = Size {
                            width: u32::try_from(w).ok()?,
                            height: u32::try_from(h).ok()?,
                        };
                        if k.trim() == "screen" {
                            screen = Some(s);
                        } else {
                            restore = Some(s);
                        }
                    }
                }
                _ => {}
            }
        }
        Some(Self {
            taskbar_state: state?,
            work_area: work?,
            screen: screen?,
            restore_size: restore,
        })
    }
}

/// Zone de travail à rétablir à la sortie. Même taille d'écran qu'à l'entrée : la zone
/// mémorisée. Sinon (résolution changée entre-temps) : l'écran entier moins la barre des tâches
/// visible (rien si elle se masque automatiquement ou est inconnue).
pub fn restore_work_area(saved: &SavedDesktop, current: Size, taskbar: Option<TaskbarPos>) -> Rect {
    if saved.screen == current {
        return saved.work_area;
    }
    let full = Rect {
        x: 0,
        y: 0,
        width: current.width,
        height: current.height,
    };
    let Some(t) = taskbar.filter(|t| !t.autohide) else {
        return full;
    };
    match t.edge {
        TaskbarEdge::Bottom => Rect {
            height: current.height.saturating_sub(t.rect.height),
            ..full
        },
        TaskbarEdge::Top => Rect {
            y: t.rect.height as i32,
            height: current.height.saturating_sub(t.rect.height),
            ..full
        },
        TaskbarEdge::Left => Rect {
            x: t.rect.width as i32,
            width: current.width.saturating_sub(t.rect.width),
            ..full
        },
        TaskbarEdge::Right => Rect {
            width: current.width.saturating_sub(t.rect.width),
            ..full
        },
    }
}

/// Fenêtre de coalescence des demandes de montage identiques (voir [`Coalesce`]).
pub const MOUNT_COALESCE: Duration = Duration::from_secs(5);

/// Ce qu'il faut faire d'une demande reçue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dedup {
    /// Exécuter.
    Run,
    /// Une demande identique est en cours : son résultat sera diffusé, ne rien faire.
    InFlight,
    /// Une demande identique vient d'aboutir : renvoyer son résultat sans rien refaire.
    Replay(bool, String),
}

/// Coalesce les demandes identiques en rafale (un `MountShare` par client de l'hôte qui se
/// connecte au relais) : la clé (sans mot de passe en clair dans le journal) change dès qu'un
/// paramètre change, la fenêtre court depuis le début de la demande exécutée.
#[derive(Debug, Default)]
pub struct Coalesce {
    key: Option<String>,
    started: Option<Instant>,
    result: Option<(bool, String)>,
}

impl Coalesce {
    pub const fn new() -> Self {
        Self {
            key: None,
            started: None,
            result: None,
        }
    }

    pub fn begin(&mut self, key: &str, now: Instant, window: Duration) -> Dedup {
        let recent = self
            .started
            .is_some_and(|t| now.saturating_duration_since(t) < window);
        if recent && self.key.as_deref() == Some(key) {
            return match &self.result {
                Some((ok, m)) => Dedup::Replay(*ok, m.clone()),
                None => Dedup::InFlight,
            };
        }
        self.key = Some(key.to_string());
        self.started = Some(now);
        self.result = None;
        Dedup::Run
    }

    /// Mémorise le résultat de la demande de clé `key`. Un échec n'est pas rejoué (il faut
    /// pouvoir réessayer) : la mémoire est oubliée.
    pub fn finish(&mut self, key: &str, ok: bool, message: &str) {
        if self.key.as_deref() != Some(key) {
            return;
        }
        if ok {
            self.result = Some((true, message.to_string()));
        } else {
            *self = Self::new();
        }
    }
}

/// Style `WS_MAXIMIZE`.
pub const WS_MAXIMIZE_STYLE: u32 = 0x0100_0000;
/// Style `WS_THICKFRAME` (fenêtre redimensionnable).
pub const WS_THICKFRAME: u32 = 0x0004_0000;

/// Rectangle de fenêtre (`SetWindowPos`, bordures invisibles comprises) à donner à une fenêtre
/// maximisée pour que sa partie visible (`visible`, bornes DWM) couvre exactement la zone de
/// travail `work`. `window` : `GetWindowRect`. `None` : elle y est déjà (à 1 px près).
pub fn maximized_target(work: Rect, visible: Rect, window: Rect) -> Option<Rect> {
    if work.width == 0 || work.height == 0 || visible.width == 0 || visible.height == 0 {
        return None;
    }
    let near = |a: i64, b: i64| (a - b).abs() <= 1;
    if near(visible.x as i64, work.x as i64)
        && near(visible.y as i64, work.y as i64)
        && near(visible.width as i64, work.width as i64)
        && near(visible.height as i64, work.height as i64)
    {
        return None;
    }
    // Épaisseur des bordures invisibles de chaque côté (négative impossible : bornes DWM
    // incluses dans le rectangle de la fenêtre ; on borne à 0 par prudence).
    let left = (visible.x as i64 - window.x as i64).max(0);
    let top = (visible.y as i64 - window.y as i64).max(0);
    let right = ((window.x as i64 + window.width as i64)
        - (visible.x as i64 + visible.width as i64))
        .max(0);
    let bottom = ((window.y as i64 + window.height as i64)
        - (visible.y as i64 + visible.height as i64))
        .max(0);
    Some(Rect {
        x: (work.x as i64 - left) as i32,
        y: (work.y as i64 - top) as i32,
        width: (work.width as i64 + left + right) as u32,
        height: (work.height as i64 + top + bottom) as u32,
    })
}

/// Hauteur de barre de titre à garder dans la zone de travail (pixels).
pub const TITLE_BAR_MIN: i64 = 40;
/// Hauteur minimale à laquelle une fenêtre est réduite pour tenir dans la zone.
pub const MIN_FIT_HEIGHT: i64 = 120;

/// Rectangle de fenêtre (`SetWindowPos`) à donner à une fenêtre ordinaire (ni maximisée ni
/// plein écran) pour que sa partie visible (`visible`, bornes DWM) reste dans la zone de travail
/// `work` : le haut jamais au-dessus de la zone (barre des menus du Mac), la barre de titre
/// jamais sous le bas, la hauteur réduite (si `resizable`) quand le bas dépasse. Largeur et
/// abscisse inchangées. `window` : `GetWindowRect`. `None` : rien à corriger (à 1 px près).
pub fn constrain_target(work: Rect, visible: Rect, window: Rect, resizable: bool) -> Option<Rect> {
    if work.width == 0 || work.height == 0 || visible.width == 0 || visible.height == 0 {
        return None;
    }
    let work_top = i64::from(work.y);
    let work_bottom = work_top + i64::from(work.height);
    let top = i64::from(visible.y);
    let height = i64::from(visible.height);
    let mut new_top = top;
    if new_top < work_top {
        new_top = work_top;
    }
    // Barre de titre sous le bas de la zone : remonter (au plus haut : le haut de la zone).
    if new_top + TITLE_BAR_MIN.min(height) > work_bottom {
        new_top = (work_bottom - height).max(work_top);
    }
    let mut new_height = height;
    if resizable && new_top + new_height > work_bottom + 1 {
        new_height = (work_bottom - new_top).max(MIN_FIT_HEIGHT.min(height));
    }
    if (new_top - top).abs() <= 1 && (new_height - height).abs() <= 1 {
        return None;
    }
    Some(Rect {
        x: window.x,
        y: (i64::from(window.y) + new_top - top) as i32,
        width: window.width,
        height: (i64::from(window.height) + new_height - height).max(1) as u32,
    })
}

/// Étendue réellement cliquable d'une fenêtre de shell à fond transparent (menu Démarrer,
/// Recherche : leur rectangle couvre toute la zone de travail alors que seul un panneau est
/// visible). `inside(x, y)` dit si le point appartient encore à la fenêtre (test de position de
/// Windows). Recherche dichotomique, du centre vers chaque bord ; le rectangle d'origine est
/// rendu tel quel si le centre n'appartient pas à la fenêtre.
pub fn refine_extent(rect: Rect, inside: impl Fn(i32, i32) -> bool) -> Rect {
    if rect.width == 0 || rect.height == 0 {
        return rect;
    }
    let cx = rect.x + (rect.width / 2) as i32;
    let cy = rect.y + (rect.height / 2) as i32;
    if !inside(cx, cy) {
        return rect;
    }
    // Plus éloigné point intérieur de `from` vers `to` (le segment est supposé convexe).
    let edge = |from: i32, to: i32, f: &dyn Fn(i32) -> bool| -> i32 {
        if f(to) {
            return to;
        }
        let (mut lo, mut hi) = (from, to);
        while (hi - lo).abs() > 1 {
            let mid = lo + (hi - lo) / 2;
            if f(mid) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    };
    let right = rect.x + rect.width as i32 - 1;
    let bottom = rect.y + rect.height as i32 - 1;
    let l = edge(cx, rect.x, &|x| inside(x, cy));
    let r = edge(cx, right, &|x| inside(x, cy));
    let t = edge(cy, rect.y, &|y| inside(cx, y));
    let b = edge(cy, bottom, &|y| inside(cx, y));
    Rect {
        x: l,
        y: t,
        width: (r - l + 1) as u32,
        height: (b - t + 1) as u32,
    }
}

/// Ajoute à la liste énumérée (ordre Z, dessus d'abord) les fenêtres que `EnumWindows` ne
/// montre pas aux processus sans UIAccess (menu Démarrer, Recherche : bandes supérieures du
/// shell), au-dessus de toutes les autres, celle du premier plan d'abord. Les doublons sont
/// ignorés.
pub fn merge_extras(
    mut enumerated: Vec<WindowFacts>,
    extras: Vec<WindowFacts>,
    foreground: u64,
) -> Vec<WindowFacts> {
    let mut extra: Vec<WindowFacts> = extras
        .into_iter()
        .filter(|e| !enumerated.iter().any(|f| f.id == e.id))
        .collect();
    extra.sort_by_key(|e| e.id != foreground);
    extra.dedup_by_key(|e| e.id);
    extra.append(&mut enumerated);
    extra
}

/// CRC-32 (IEEE) pour les blocs PNG.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + u32::from(x)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32(&body).to_be_bytes());
}

/// PNG RGBA 8 bits (blocs deflate « stockés », sans compression : les icônes sont petites).
pub fn png_encode_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let stride = width as usize * 4;
    let mut raw = Vec::with_capacity((stride + 1) * height as usize);
    for row in rgba.chunks(stride).take(height as usize) {
        raw.push(0); // filtre « aucun »
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, block) in blocks.iter().enumerate() {
        z.push(u8::from(i + 1 == blocks.len()));
        z.extend_from_slice(&(block.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        z.extend_from_slice(block);
    }
    if blocks.is_empty() {
        z.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    png_chunk(&mut png, b"IHDR", &ihdr);
    png_chunk(&mut png, b"IDAT", &z);
    png_chunk(&mut png, b"IEND", &[]);
    png
}

/// Icône `w`×`h` en BGRA (comme rendue par GDI) vers un PNG de `ICON_SIZE` px : alpha reconstruit
/// d'après le masque 1 bit (`mask`, lignes de `ceil(w/32)*4` octets, 1 = transparent) quand la
/// couleur n'en porte aucun, puis agrandissement/réduction au plus proche voisin.
pub fn icon_to_png(bgra: &[u8], w: u32, h: u32, mask: Option<&[u8]>) -> Option<Vec<u8>> {
    icon_to_png_sized(bgra, w, h, mask, ICON_SIZE)
}

/// Faut-il préférer l'icône de la fenêtre à celle de l'exécutable pour cette application ? Oui
/// pour les applications web d'un navigateur (AppUserModelID `…_crx_…` : l'icône de l'exécutable
/// serait celle du navigateur) et pour les fenêtres hébergées par `ApplicationFrameHost`.
pub fn prefers_window_icon(exe_path: &str, app_id: &str) -> bool {
    app_id.contains("_crx_") || file_stem(exe_path).eq_ignore_ascii_case("applicationframehost")
}

/// Taille (carrée) du PNG d'une icône d'application : celle de la source, entre 16 et 256 px
/// (jamais d'agrandissement au-delà de la source, ni de plus de 256).
pub fn app_icon_size(w: u32, h: u32) -> u32 {
    w.max(h).clamp(16, MAX_APP_ICON_SIZE)
}

/// Plus grande icône d'application demandée (px).
pub const MAX_APP_ICON_SIZE: u32 = 256;

/// Comme [`icon_to_png`], vers un PNG de `size` × `size` px.
pub fn icon_to_png_sized(
    bgra: &[u8],
    w: u32,
    h: u32,
    mask: Option<&[u8]>,
    size: u32,
) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || size == 0 || bgra.len() < (w * h * 4) as usize {
        return None;
    }
    let has_alpha = bgra.chunks_exact(4).any(|p| p[3] != 0);
    let mask_stride = (w as usize).div_ceil(32) * 4;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for oy in 0..size {
        let sy = (oy * h / size) as usize;
        for ox in 0..size {
            let sx = (ox * w / size) as usize;
            let i = (sy * w as usize + sx) * 4;
            let a = if has_alpha {
                bgra[i + 3]
            } else {
                let opaque = mask
                    .and_then(|m| m.get(sy * mask_stride + sx / 8))
                    .map_or(true, |byte| byte & (0x80 >> (sx % 8)) == 0);
                if opaque {
                    255
                } else {
                    0
                }
            };
            rgba.extend_from_slice(&[bgra[i + 2], bgra[i + 1], bgra[i], a]);
        }
    }
    Some(png_encode_rgba(size, size, &rgba))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ecrans_supplementaires() {
        use super::{point_on_screen, screen_of_device};
        let id = |s: &str| screen_of_device(&format!("PCI\\VEN_1AF4&DEV_1050&SUBSYS_{s}&REV_01"));
        assert_eq!(
            [id("11001AF4"), id("11021AF4"), id("11031af4"), id("")],
            [0, 1, 2, 0]
        );
        assert_eq!(
            point_on_screen((3840, -100), (1600, 900), (0, 0), (800, 450)),
            (3840, -100)
        );
        assert_eq!(
            point_on_screen((-1600, 0), (1600, 900), (799, 449), (800, 450)),
            (-1, 899)
        );
        assert_eq!(point_on_screen((0, 0), (0, 1), (9, 9), (0, 0)), (0, 0));
    }
    #[test]
    fn taille_de_l_ecran_de_connexion() {
        for fini in [LOGIN_SIZE_APPLIED, LOGIN_SIZE_ALREADY, LOGIN_SIZE_NO_3D] {
            assert!(login_size_verdict(fini));
        }
        // Échec du rôle, processus tué ou planté : nouvel essai (borné par LOGIN_SIZE_TRIES).
        for essai in [LOGIN_SIZE_FAILED, 1, -1] {
            assert!(!login_size_verdict(essai));
        }
    }

    #[test]
    fn warn_once_par_ecran() {
        let mut w = WarnOnce::<(u32, u32)>::default();
        assert!(w.failed((1864, 1206)));
        assert!(!w.failed((1864, 1206)));
        assert!(!w.failed((1864, 1206)));
        // L'écran change : on réessaie, et un nouvel échec est signalé une fois.
        assert!(w.failed((3024, 1964)));
        assert!(!w.failed((3024, 1964)));
        assert!(w.succeeded());
        assert!(!w.succeeded());
        assert!(w.failed((3024, 1964)));
    }

    use super::*;

    #[test]
    fn lettres_de_lecteur() {
        assert_eq!(normalize_drive_letter("Z"), Some('Z'));
        assert_eq!(normalize_drive_letter(" z: "), Some('Z'));
        assert_eq!(normalize_drive_letter("D"), Some('D'));
        for bad in ["", "C", "a", "B:", "ZZ", "1", "é", "Z:Z", "::"] {
            assert_eq!(normalize_drive_letter(bad), None, "{bad:?}");
        }
        assert_eq!(drive_spec('Z'), "Z:");
    }

    #[test]
    fn chemins_unc() {
        assert_eq!(parse_unc(r"\\10.0.2.4\Mac"), Some(("10.0.2.4", "Mac")));
        assert_eq!(parse_unc(r"\\10.0.2.4\Mac\"), Some(("10.0.2.4", "Mac")));
        for bad in [
            "",
            r"\\h",
            r"\\h\",
            r"\\\s",
            r"\\h\s\x",
            "h\\s",
            "\\\\h\\s\n",
        ] {
            assert_eq!(parse_unc(bad), None, "{bad:?}");
        }
        assert!(same_unc(r"\\10.0.2.4\Mac", r"\\10.0.2.4\MAC\"));
        assert!(!same_unc(r"\\10.0.2.4\Mac", r"\\10.0.2.5\Mac"));
        assert_eq!(
            mount_points_key(r"\\10.0.2.4\Mac").as_deref(),
            Some(r"Software\Microsoft\Windows\CurrentVersion\Explorer\MountPoints2\##10.0.2.4#Mac")
        );
        assert_eq!(mount_points_key("n'importe quoi"), None);
    }

    #[test]
    fn textes_d_erreur_reseau() {
        assert!(wnet_error_text(1326).contains("identifiants"));
        assert!(wnet_error_text(85).contains("lettre"));
        assert!(wnet_error_text(9999).contains("9999"));
    }

    #[test]
    fn echelle_crans() {
        assert_eq!(dpi_index(100), 0);
        assert_eq!(dpi_index(200), 4);
        assert_eq!(dpi_index(0), 0);
        assert_eq!(dpi_index(9999), 11);
        assert_eq!(dpi_index(140), 2); // 150 plus proche que 125
        assert_eq!(dpi_index(137), 1); // 125 plus proche que 150
        assert_eq!(dpi_index(137 + 1), 2);
        assert_eq!(dpi_index(112), 0, "égalité : le cran le plus bas");
        // Recommandé = 100 % (cran 0) : bornes relatives 0..=11 ; 200 % -> +4.
        assert_eq!(dpi_relative(4, 0, 0, 11), 4);
        // Recommandé = 200 % (cran 4) : 100 % -> -4 ; 500 % -> +7.
        assert_eq!(dpi_relative(0, 4, -4, 7), -4);
        assert_eq!(dpi_relative(11, 4, -4, 7), 7);
        // Borné quand le pilote limite le maximum.
        assert_eq!(dpi_relative(11, 0, 0, 3), 3);
        assert_eq!(dpi_percent(4, -4), 100);
        assert_eq!(dpi_percent(4, 0), 200);
        assert_eq!(dpi_percent(0, 99), 500);
        assert_eq!(dpi_percent(0, -99), 100);
    }

    #[test]
    fn echelle_triplet() {
        // Recommandée 100 % (cran 0), courante +4 (200 %), maximale +7 (300 %).
        assert_eq!(dpi_triplet(0, 4, 7), Some((100, 200, 300)));
        // Recommandée 200 % (cran 4) : min -4, courante 0, max +3 (300 %).
        assert_eq!(dpi_triplet(-4, 0, 3), Some((200, 200, 300)));
        assert_eq!(dpi_triplet(-4, -4, 3), Some((200, 100, 300)));
        // Hors table : incohérent.
        assert_eq!(dpi_triplet(-20, 0, 0), None);
        assert_eq!(dpi_triplet(0, 12, 0), None);
        assert_eq!(
            dpi_triplet(3, 0, 0),
            None,
            "recommandée avant le premier cran"
        );
    }

    #[test]
    fn fin_de_journal() {
        assert_eq!(tail_lines("a\nb\r\n\n c \nd\n", 2), vec![" c ", "d"]);
        assert_eq!(tail_lines("a\nb", 10), vec!["a", "b"]);
        assert!(tail_lines("", 5).is_empty());
        assert!(tail_lines("a\n\n  \n", 0).is_empty());
    }

    #[test]
    fn modes_dedupliques() {
        let m = unique_modes(&[(800, 600), (640, 480), (800, 600), (640, 480), (1280, 800)]);
        assert_eq!(m, vec![(640, 480), (800, 600), (1280, 800)]);
        assert_eq!(format_modes(&m), "640×480, 800×600, 1280×800");
        assert_eq!(format_modes(&[]), "aucun");
    }

    #[test]
    fn noms_de_service() {
        assert_eq!(start_type_name(2), "automatique");
        assert_eq!(start_type_name(99), "inconnu");
        assert_eq!(service_state_name(4), "en marche");
        assert_eq!(service_state_name(1), "arrêté");
    }

    #[test]
    fn escape_resolution() {
        let d = escape_pack_resolution(1600, 1000);
        assert_eq!(d.to_le_bytes(), [0x40, 0x06, 0xE8, 0x03]);
        assert_eq!(escape_unpack_resolution(d), (1600, 1000));
        assert_eq!(fits_escape(2560, 1600), Some((2560, 1600)));
        assert_eq!(fits_escape(70000, 1), None);
    }

    #[test]
    fn fins_de_ligne() {
        assert_eq!(to_lf("a\r\nb\rc\nd"), "a\nb\nc\nd");
        assert_eq!(to_crlf("a\nb\r\nc\rd"), "a\r\nb\r\nc\r\nd");
        assert_eq!(to_crlf(&to_lf("x\r\ny\r\n")), "x\r\ny\r\n");
        assert_eq!(to_crlf(""), "");
        assert_eq!(to_crlf("é\n日"), "é\r\n日");
    }

    #[test]
    fn anti_boucle() {
        let mut g = EchoGuard::new();
        assert!(g.should_forward(10), "rien d'écrit : on transmet");
        g.record_own_write(11);
        assert!(!g.should_forward(11), "notre écriture est ignorée");
        assert!(!g.should_forward(11), "même notification répétée");
        assert!(g.should_forward(12), "changement de l'utilisateur");
        assert!(g.should_forward(11), "mémoire effacée");
        g.record_own_write(u32::MAX);
        assert!(!g.should_forward(u32::MAX));
        assert!(g.should_forward(0));
    }

    #[test]
    fn sddl_du_tube() {
        assert_eq!(PIPE_SDDL, "O:SYD:(A;;GA;;;SY)(A;;0x12019b;;;IU)");
        // Propriétaire SYSTEM (vérifié par l'assistant), SYSTEM en accès total, utilisateurs
        // interactifs en lecture/écriture sans création d'instance.
        let aces: Vec<&str> = PIPE_SDDL
            .strip_prefix("O:SYD:")
            .unwrap()
            .split(')')
            .filter(|a| !a.is_empty())
            .collect();
        assert_eq!(aces, ["(A;;GA;;;SY", "(A;;0x12019b;;;IU"]);
    }

    fn mount() -> HostMessage {
        HostMessage::MountShare {
            unc: r"\\10.0.2.4\Mac".into(),
            user: "u".into(),
            password: fv_agent_proto::Secret::new("p"),
            letter: "Z".into(),
            label: "Mac".into(),
        }
    }

    #[test]
    fn routage_avec_assistant() {
        for m in [
            HostMessage::ClipboardSet { text: "x".into() },
            HostMessage::SetResolution {
                width: 1,
                height: 2,
            },
            HostMessage::SetDisplayScale { percent: 200 },
            mount(),
            HostMessage::UnmountShare { letter: "Z".into() },
            HostMessage::Hello {
                host_version: "1".into(),
            },
        ] {
            assert_eq!(route_host_message(&m, true), vec![Action::Forward], "{m:?}");
        }
        assert_eq!(
            route_host_message(&HostMessage::Ping { id: 4 }, true),
            vec![Action::Reply(GuestMessage::Pong { id: 4 })]
        );
        assert_eq!(
            route_host_message(&HostMessage::Shutdown { reboot: true }, true),
            vec![Action::Shutdown { reboot: true }]
        );
        assert_eq!(
            route_host_message(&HostMessage::Diagnose, true),
            vec![Action::Diagnose]
        );
    }

    #[test]
    fn routage_sans_assistant_jamais_de_silence() {
        let none = |m: &HostMessage| route_host_message(m, false);
        // Le service répond seul : ping, hello, arrêt, diagnostic.
        assert_eq!(
            none(&HostMessage::Ping { id: 1 }),
            vec![Action::Reply(GuestMessage::Pong { id: 1 })]
        );
        assert_eq!(
            none(&HostMessage::Hello {
                host_version: "1".into()
            }),
            vec![Action::ServiceHello]
        );
        assert_eq!(
            none(&HostMessage::Shutdown { reboot: false }),
            vec![Action::Shutdown { reboot: false }]
        );
        assert_eq!(none(&HostMessage::Diagnose), vec![Action::Diagnose]);
        // Le reste : échec explicite.
        let r = none(&HostMessage::SetResolution {
            width: 800,
            height: 600,
        });
        assert!(matches!(
            &r[0],
            Action::Reply(GuestMessage::ResolutionResult { ok: false, .. })
        ));
        assert!(
            matches!(&r[1], Action::Reply(GuestMessage::Log { level: LogLevel::Warn, text }) if text.contains("assistant"))
        );
        assert!(matches!(
            none(&HostMessage::SetDisplayScale { percent: 150 })[0],
            Action::Reply(GuestMessage::ScaleResult {
                ok: false,
                percent: 0
            })
        ));
        match &none(&mount())[0] {
            Action::Reply(GuestMessage::MountResult {
                ok,
                letter,
                message,
            }) => {
                assert!(!ok && letter == "Z" && message.contains("assistant"));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            none(&HostMessage::ClipboardSet { text: "t".into() })[0],
            Action::Reply(GuestMessage::Log { .. })
        ));
        assert!(matches!(
            none(&HostMessage::UnmountShare { letter: "Y".into() })[0],
            Action::Reply(GuestMessage::MountResult { ok: false, .. })
        ));
        // Aucune réponse ne contient le mot de passe.
        assert!(!format!("{:?}", none(&mount())).contains("\"p\""));
    }

    #[test]
    fn fusion_des_diagnostics() {
        let m = merge_diagnostics("svc ok\n", Ok("assist ok\n"));
        assert!(m.contains("svc ok") && m.contains("assist ok") && m.contains("session 0"));
        let m = merge_diagnostics("svc", Err("assistant non connecté"));
        assert!(m.contains("Pas de rapport de l'assistant : assistant non connecté"));
    }

    #[test]
    fn sections_avec_delai() {
        let t = Instant::now();
        let r = run_sections(
            vec![
                ("rapide", Box::new(|| "ok\n".to_string())),
                (
                    "bloquee",
                    Box::new(|| {
                        std::thread::sleep(Duration::from_secs(3600));
                        "jamais".to_string()
                    }),
                ),
                ("panique", Box::new(|| panic!("boum"))),
                ("apres", Box::new(|| "suite".to_string())),
            ],
            Duration::from_millis(300),
        );
        assert!(
            t.elapsed() < Duration::from_secs(3),
            "ne bloque pas : {:?}",
            t.elapsed()
        );
        assert!(r.contains("--- rapide ---\nok"));
        assert!(r.contains("--- bloquee ---\ndélai dépassé"));
        assert!(r.contains("--- panique ---\n(la section a échoué"));
        assert!(
            r.contains("--- apres ---\nsuite"),
            "une section bloquée n'empêche pas les suivantes"
        );
        assert!(r.find("rapide") < r.find("bloquee") && r.find("bloquee") < r.find("apres"));
    }

    #[test]
    fn lancement_de_l_assistant() {
        let s = Duration::from_secs;
        assert!(!launch_due(true, false, None, true), "connecté : jamais");
        assert!(
            !launch_due(false, true, None, true),
            "processus lancé encore vivant"
        );
        assert!(launch_due(false, false, None, false), "premier lancement");
        assert!(
            !launch_due(false, false, Some(s(3)), false),
            "limité en fréquence"
        );
        assert!(
            launch_due(false, false, Some(s(3)), true),
            "ouverture de session : immédiat"
        );
        assert!(launch_due(false, false, Some(s(16)), false));
        assert!(session_event_wants_launch(5) && session_event_wants_launch(1));
        assert!(session_event_wants_launch(8) && session_event_wants_launch(3));
        assert!(!session_event_wants_launch(6), "fermeture de session");
        assert!(!session_event_wants_launch(2));
    }

    #[test]
    fn rotation() {
        assert!(!needs_rotation(100, 10, 1024));
        assert!(needs_rotation(1020, 10, 1024));
        assert!(!needs_rotation(1014, 10, 1024));
    }

    #[test]
    fn routage_transfert_et_depot_sans_assistant() {
        let t = HostMessage::MountTransfer {
            unc: r"\\10.0.2.4\FerrovisorTransfer".into(),
            user: "u".into(),
            password: fv_agent_proto::Secret::new("p"),
        };
        let d = HostMessage::DropFiles {
            id: "ab12".into(),
            x: 1,
            y: 2,
            paths: vec![r"\\h\s\ab12\f".into()],
        };
        assert_eq!(route_host_message(&t, true), vec![Action::Forward]);
        assert_eq!(route_host_message(&d, true), vec![Action::Forward]);
        match &route_host_message(&t, false)[..] {
            [Action::Reply(GuestMessage::TransferResult { ok: false, message })] => {
                assert!(message.contains("assistant"))
            }
            autre => panic!("{autre:?}"),
        }
        match &route_host_message(&d, false)[..] {
            [Action::Reply(GuestMessage::DropResult {
                id,
                ok: false,
                effect: 0,
                message,
            })] => assert!(id == "ab12" && message.contains("assistant")),
            autre => panic!("{autre:?}"),
        }
    }

    #[test]
    fn structure_dropfiles_octets_exacts() {
        let b = build_dropfiles(&["A".into(), "é\u{1F600}".into()]);
        // En-tête : pFiles = 20, pt = (0, 0), fNC = 0, fWide = 1.
        assert_eq!(
            &b[..20],
            &[20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]
        );
        // « A\0 », « é » (U+00E9), paire de substitution U+D83D U+DE00, NUL, NUL final.
        assert_eq!(
            &b[20..],
            &[0x41, 0, 0, 0, 0xE9, 0, 0x3D, 0xD8, 0x00, 0xDE, 0, 0, 0, 0]
        );
        // Liste vide : un seul NUL après l'en-tête... plus le NUL final.
        assert_eq!(build_dropfiles(&[]).len(), 22);
        assert_eq!(utf16_multi_sz(&["x".into()]), vec![0x78, 0, 0]);
    }

    #[test]
    fn chemins_de_depot_valides() {
        let unc = r"\\10.0.2.4\FerrovisorTransfer";
        let ok = |p: &str| validate_drop_paths(unc, "ab12", &[p.to_string()]).is_ok();
        assert!(ok(r"\\10.0.2.4\FerrovisorTransfer\ab12\photo.jpg"));
        assert!(ok(r"\\10.0.2.4\ferrovisortransfer\ab12\dossier é"));
        assert!(!ok(r"\\10.0.2.4\FerrovisorTransfer\autre\photo.jpg"));
        assert!(!ok(r"\\10.0.2.4\FerrovisorTransfer\ab12\"));
        assert!(!ok(r"\\10.0.2.4\FerrovisorTransfer\ab12\..\x"));
        assert!(!ok(r"\\10.0.2.4\FerrovisorTransfer\ab12\a\\b"));
        assert!(!ok(r"\\10.0.2.4\FerrovisorTransfer\ab12\a/b"));
        assert!(!ok(r"C:\Windows\system32"));
        assert!(!ok(r"\\evil\FerrovisorTransfer\ab12\x"));
        assert!(!ok("é"));
        assert!(
            validate_drop_paths(unc, "", &[r"\\10.0.2.4\FerrovisorTransfer\\x".into()]).is_err()
        );
        assert!(validate_drop_paths(unc, "a/b", &[]).is_err());
        assert!(validate_drop_paths(unc, "ab12", &[]).is_err());
    }

    #[test]
    fn coordonnees_absolues_de_sendinput() {
        // Écran 1920×1080 : le pixel (0,0) → 0 ; le dernier pixel retombe sur lui-même.
        assert_eq!(absolute_mouse_coords(0, 0, 0, 0, 1920, 1080), (0, 0));
        for (px, w) in [(0, 1920), (1, 1920), (959, 1920), (1919, 1920), (777, 3840)] {
            let (nx, _) = absolute_mouse_coords(px, 0, 0, 0, w, 1080);
            assert!((0..=65535).contains(&nx));
            assert_eq!(
                i64::from(nx) * i64::from(w) / 65536,
                i64::from(px),
                "{px}/{w}"
            );
        }
        // Bureau virtuel à origine négative (deuxième écran à gauche).
        let (nx, _) = absolute_mouse_coords(-1920, 0, -1920, 0, 3840, 1080);
        assert_eq!(nx, 0);
        // Hors écran : borné.
        let (nx, ny) = absolute_mouse_coords(99999, -5, 0, 0, 1920, 1080);
        assert!(nx <= 65535 && ny == 0);
    }

    #[test]
    fn scenario_de_glisser() {
        let dx = outside_dx(100, 0, 1920);
        let s = drag_script(100, 200, dx);
        // Fenêtre masquée d'abord, puis premier déplacement hors de son emplacement.
        assert_eq!(s[0], (0, DragStep::Hide));
        let half = DROP_WINDOW_SIZE / 2;
        match s[1].1 {
            DragStep::MoveTo(px, py) => {
                assert_eq!(py, 200);
                assert!(
                    (px - 100).abs() > half,
                    "premier pas dans la fenêtre : {px}"
                );
            }
            other => panic!("{other:?}"),
        }
        // Dernier déplacement au point exact, puis relâchement : la cible sous le point de
        // dépôt reçoit DragEnter/DragOver avant Drop.
        assert_eq!(s[3].1, DragStep::MoveTo(100, 200));
        assert_eq!(s[4].1, DragStep::ButtonUp);
        assert!(s.iter().map(|(d, _)| d).sum::<u64>() < 600);
    }

    #[test]
    fn geometrie_de_la_fenetre_de_depart() {
        // Point hors écran : ramené dans le bureau, la fenêtre reste sous le pointeur.
        assert_eq!(clamp_to_screen(-5, 99999, 0, 0, 1920, 1080), (0, 1079));
        assert_eq!(clamp_to_screen(5, 6, -1920, 0, 3840, 1080), (5, 6));
        let (l, t) = drop_window_origin(100, 200);
        assert!(l <= 100 && 100 < l + DROP_WINDOW_SIZE);
        assert!(t <= 200 && 200 < t + DROP_WINDOW_SIZE);
        // Au bord droit, le premier pas va vers la gauche et reste sur l'écran.
        assert!(outside_dx(1919, 0, 1920) < 0);
        assert!(outside_dx(10, 0, 1920) > 0);
        assert!(1919 + outside_dx(1919, 0, 1920) < 1920);
        assert!(outside_dx(10, 0, 1920).abs() > DROP_WINDOW_SIZE / 2);
    }

    #[test]
    fn etapes_de_depot() {
        for v in 0..12u8 {
            let s = DropStep::from_u8(v);
            assert_eq!(s as u8, v);
            assert!(!s.name().is_empty());
        }
        assert_eq!(DropStep::from_u8(200), DropStep::Idle);
    }

    #[test]
    fn chien_de_garde() {
        let s = Duration::from_secs;
        assert!(!watchdog_expired(DropStep::DoDragDrop, s(19), s(19)));
        assert!(watchdog_expired(DropStep::DoDragDrop, s(21), s(1)));
        assert!(watchdog_expired(DropStep::Transfer, s(21), s(21)));
        // Le repli (copie réseau) a sa propre limite.
        assert!(!watchdog_expired(DropStep::Fallback, s(100), s(80)));
        assert!(watchdog_expired(DropStep::Fallback, s(400), s(301)));
    }

    #[test]
    fn assemblage_de_la_mise_a_jour() {
        use sha2::Digest;
        let data: Vec<u8> = (0..=255u8).cycle().take(100_000).collect();
        let sha = hex(&sha2::Sha256::digest(&data));
        let mut a = UpdateAssembly::new();
        let mut off = 0u64;
        for c in data.chunks(32 * 1024) {
            let restart = a.push(off, c).unwrap();
            assert_eq!(restart, off == 0);
            off += c.len() as u64;
        }
        assert_eq!(a.received(), 100_000);
        assert_eq!(a.finish(&sha.to_uppercase(), 100_000).unwrap(), sha);

        // Morceau perdu : échec explicite.
        let mut a = UpdateAssembly::new();
        a.push(0, &data[..10]).unwrap();
        assert!(a
            .push(20, &data[20..30])
            .unwrap_err()
            .contains("hors séquence"));
        // Rejeu d'un morceau déjà reçu : refusé aussi.
        assert!(a.push(5, &data[5..10]).is_err());
        // Offset 0 : on repart de zéro.
        a.push(0, &data[..10]).unwrap();
        assert_eq!(a.received(), 10);
        // Taille ou empreinte fausses.
        let mut a = UpdateAssembly::new();
        a.push(0, &data).unwrap();
        assert!(a.finish(&sha, 99_999).unwrap_err().contains("octets reçus"));
        let mut a = UpdateAssembly::new();
        a.push(0, &data).unwrap();
        assert!(a
            .finish(&"0".repeat(64), 100_000)
            .unwrap_err()
            .contains("empreinte"));
        assert!(UpdateAssembly::new().finish(&sha, 0).is_err());
    }

    #[test]
    fn en_tete_pe_arm64() {
        let mut pe = vec![0u8; 0x100];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3C] = 0x80;
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0xAA64u16.to_le_bytes());
        assert_eq!(check_arm64_pe(&pe), Ok(()));
        pe[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        assert!(check_arm64_pe(&pe).unwrap_err().contains("8664"));
        assert!(check_arm64_pe(b"MZ").is_err());
        assert!(check_arm64_pe(&[0u8; 0x100]).is_err());
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3C] = 0xFF;
        assert!(check_arm64_pe(&pe).is_err());
    }

    #[test]
    fn fichiers_et_relance_de_la_mise_a_jour() {
        let (new, old) = update_paths(std::path::Path::new("/p/Ferrovisor/fv-agent.exe"));
        assert_eq!(new, std::path::Path::new("/p/Ferrovisor/fv-agent.new"));
        assert_eq!(old, std::path::Path::new("/p/Ferrovisor/fv-agent.old"));
        let c = restart_command();
        assert!(c.contains("sc start FerrovisorAgent") && c.starts_with("ping -n"));
    }

    #[test]
    fn mise_a_jour_toujours_au_service() {
        let chunk = HostMessage::UpdateAgentChunk {
            offset: 0,
            data_b64: String::new(),
        };
        let commit = HostMessage::UpdateAgentCommit {
            sha256: "0".repeat(64),
            size: 1,
        };
        for assistant in [true, false] {
            assert_eq!(route_host_message(&chunk, assistant), vec![Action::Update]);
            assert_eq!(route_host_message(&commit, assistant), vec![Action::Update]);
        }
    }

    #[test]
    fn issue_du_glisser() {
        assert_eq!(classify_drag(DRAGDROP_S_DROP, 1), DragOutcome::Accepted(1));
        assert_eq!(classify_drag(DRAGDROP_S_DROP, 0), DragOutcome::Refused);
        assert_eq!(classify_drag(DRAGDROP_S_CANCEL, 1), DragOutcome::Cancelled);
        assert_eq!(
            classify_drag(-2147467259, 0),
            DragOutcome::Failed(-2147467259)
        );
    }

    #[test]
    fn noms_de_formats_com() {
        assert_eq!(format_label(15, None), "CF_HDROP(15)");
        assert_eq!(
            format_label(49161, Some("Preferred DropEffect")),
            "«Preferred DropEffect»(49161)"
        );
        assert_eq!(format_label(49999, None), "?(49999)");
        assert_eq!(format_label(49999, Some("")), "?(49999)");
        assert_eq!(tymed_name(1), "HGLOBAL");
        assert_eq!(tymed_name(1 | 4), "HGLOBAL|ISTREAM");
        assert_eq!(tymed_name(0), "NULL");
        assert_eq!(tymed_name(0x100), "0x100");
        assert_eq!(aspect_name(1), "CONTENT");
        assert_eq!(hresult_name(0), "S_OK");
        assert_eq!(hresult_name(0x8004_0064u32 as i32), "DV_E_FORMATETC");
        assert_eq!(hresult_name(0x8123_4567u32 as i32), "0x81234567");
        assert_eq!(drop_effect_name(1), "COPY(1)");
        assert_eq!(drop_effect_name(3), "COPY|MOVE(3)");
        assert_eq!(drop_effect_name(0), "NONE(0)");
        assert_eq!(
            describe_formatetc("CF_HDROP(15)", 1, -1, 1),
            "format=CF_HDROP(15) aspect=CONTENT lindex=-1 tymed=HGLOBAL"
        );
    }

    #[test]
    fn valeur_de_setdata() {
        let four = 1u32.to_le_bytes();
        assert_eq!(
            describe_setdata_value(Some("Performed DropEffect"), &four),
            "DWORD effet = COPY(1)"
        );
        assert_eq!(
            describe_setdata_value(Some("IsShowingLayered"), &1u32.to_le_bytes()),
            "DWORD = 1 (0x1)"
        );
        assert_eq!(
            describe_setdata_value(Some("DropDescription"), &[0u8; 1044]),
            "1044 octet(s)"
        );
        assert_eq!(describe_setdata_value(None, &[]), "0 octet(s)");
    }

    #[test]
    fn stockage_setdata() {
        let mut s = FormatStore::default();
        assert!(s.get(15).is_none());
        s.set(15, vec![1, 2, 3]);
        s.set(49200, vec![9, 0, 0, 0]);
        assert_eq!(s.get(15), Some(&[1u8, 2, 3][..]));
        // Remplacement : même format, ordre conservé.
        s.set(15, vec![7]);
        assert_eq!(s.get(15), Some(&[7u8][..]));
        assert_eq!(s.formats(), vec![15, 49200]);
        assert_eq!(s.get(1), None);
        // Un format vide est un format présent.
        s.set(2, Vec::new());
        assert!(s.get(2).is_some());
    }

    #[test]
    fn fin_asynchrone() {
        let mut op = AsyncOp::default();
        assert_eq!(op.phase(), AsyncPhase::NotAsync);
        assert!(!op.in_operation());
        op.set_mode(true);
        assert_eq!(op.requested_mode, Some(true));
        assert_eq!(op.phase(), AsyncPhase::NotAsync);
        op.start();
        assert!(op.in_operation());
        assert_eq!(op.phase(), AsyncPhase::Running);
        op.end(0, 1);
        assert!(!op.in_operation());
        assert_eq!(op.phase(), AsyncPhase::Ended(0, 1));
        // EndOperation sans StartOperation (cible synchrone) : fin directe.
        let mut op = AsyncOp::default();
        op.end(-1, 0);
        assert_eq!(op.phase(), AsyncPhase::Ended(-1, 0));

        assert_eq!(async_final(0, 1, 1), AsyncFinal::Accepted(1));
        assert_eq!(async_final(0, 0, 1), AsyncFinal::Accepted(1));
        assert!(matches!(async_final(0, 0, 0), AsyncFinal::Fallback(_)));
        match async_final(0x8000_4005u32 as i32, 1, 1) {
            AsyncFinal::Fallback(m) => assert!(m.contains("E_FAIL"), "{m}"),
            other => panic!("{other:?}"),
        }
        // Échec tardif : message explicite pour l'hôte (le DropResult est déjà parti).
        match async_final(0x8000_4005u32 as i32, 0, 1) {
            AsyncFinal::Fallback(reason) => {
                let t = late_failure_text("abc", &reason, "éléments copiés sur le Bureau");
                assert!(
                    t.starts_with("la copie du dépôt abc a échoué côté Windows : "),
                    "{t}"
                );
                assert!(t.contains("E_FAIL") && t.ends_with("sur le Bureau"), "{t}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(ASYNC_ACK_MESSAGE, "déposé (copie en cours côté cible)");
        assert!(!async_timed_out(Duration::from_secs(600)));
        assert!(async_timed_out(Duration::from_secs(601)));
    }

    #[test]
    fn parent_commun() {
        let p = |s: &str| s.to_string();
        let a = p(r"\\10.0.2.4\FerrovisorTransfer\ab12\a.txt");
        let b = p(r"\\10.0.2.4\FERROVISORTRANSFER\ab12\b.txt");
        assert_eq!(
            common_parent(&[a.clone(), b]),
            Some(r"\\10.0.2.4\FerrovisorTransfer\ab12".into())
        );
        assert_eq!(
            common_parent(&[
                a.clone(),
                p(r"\\10.0.2.4\FerrovisorTransfer\ab12\sub\c.txt")
            ]),
            None
        );
        assert_eq!(common_parent(&[]), None);
        assert_eq!(common_parent(&[p("sans-separateur")]), None);
    }

    #[test]
    fn tableau_cida() {
        let parent = vec![5, 0, 1, 2, 3, 0, 0, 0]; // 2 octets de SHITEMID + 0 final
        let c1 = vec![4, 0, 9, 9, 0, 0]; // 6 octets
        let c2 = vec![3, 0, 7, 0, 0];
        let cida = build_cida(&parent, &[c1.clone(), c2.clone()]);
        let u32_at = |o: usize| u32::from_le_bytes(cida[o..o + 4].try_into().unwrap()) as usize;
        assert_eq!(u32_at(0), 2); // cidl
        assert_eq!(u32_at(4), 16); // 4 * (2 + 2)
        assert_eq!(u32_at(8), 16 + parent.len());
        assert_eq!(u32_at(12), 16 + parent.len() + c1.len());
        assert_eq!(&cida[u32_at(4)..u32_at(4) + parent.len()], &parent[..]);
        assert_eq!(&cida[u32_at(8)..u32_at(8) + c1.len()], &c1[..]);
        assert_eq!(&cida[u32_at(12)..], &c2[..]);
        assert_eq!(cida.len(), 16 + parent.len() + c1.len() + c2.len());
        // Aucun élément : en-tête de 8 octets + parent.
        let empty = build_cida(&parent, &[]);
        assert_eq!(&empty[..8], &[0, 0, 0, 0, 8, 0, 0, 0]);
    }

    #[test]
    fn journalisation_des_changements() {
        let mut last = None;
        assert!(changed(&mut last, (1, 2)));
        assert!(!changed(&mut last, (1, 2)));
        assert!(changed(&mut last, (1, 3)));
    }

    // ----- Fichiers de Windows vers le Mac (phase 4b) -----

    #[test]
    fn routage_fichiers_de_windows() {
        let export = HostMessage::ExportFiles {
            id: "ab".into(),
            source: fv_agent_proto::ExportSource::Clipboard(3),
        };
        let probe = HostMessage::DragProbe { seq: 5, x: 1, y: 2 };
        let put = HostMessage::ClipboardPutFiles {
            id: "cd".into(),
            paths: vec![r"\\h\s\cd\f".into()],
        };
        let cancel = HostMessage::ExportCancel { id: "ab".into() };
        let finish = HostMessage::DragFinish {
            seq: 5,
            dropped: false,
        };
        for m in [&export, &probe, &put, &cancel, &finish] {
            assert_eq!(route_host_message(m, true), vec![Action::Forward], "{m:?}");
        }
        // Sans assistant : échec explicite, jamais le silence (sauf annulation/fin sans objet).
        match &route_host_message(&export, false)[..] {
            [Action::Reply(GuestMessage::ExportResult {
                id,
                ok: false,
                message,
                items,
            })] => assert!(id == "ab" && message.contains("assistant") && items.is_empty()),
            autre => panic!("{autre:?}"),
        }
        match &route_host_message(&probe, false)[..] {
            [Action::Reply(GuestMessage::DragFiles { seq: 5, items, .. })] => {
                assert!(items.is_empty())
            }
            autre => panic!("{autre:?}"),
        }
        match &route_host_message(&put, false)[..] {
            [Action::Reply(GuestMessage::ClipboardPutResult { id, ok: false, .. })] => {
                assert_eq!(id, "cd")
            }
            autre => panic!("{autre:?}"),
        }
        assert!(route_host_message(&cancel, false).is_empty());
        assert!(route_host_message(&finish, false).is_empty());
    }

    #[test]
    fn boite_d_envoi_meme_serveur() {
        assert_eq!(
            outbox_unc(r"\\10.0.2.4\FerrovisorTransfer").as_deref(),
            Some(r"\\10.0.2.4\FerrovisorOutbox")
        );
        assert_eq!(outbox_unc("pas un unc"), None);
    }

    #[test]
    fn chemins_etendus() {
        assert_eq!(extended_path(r"C:\Users\a b"), r"\\?\C:\Users\a b");
        assert_eq!(
            extended_path(r"\\10.0.2.4\Mac\d\é.txt"),
            r"\\?\UNC\10.0.2.4\Mac\d\é.txt"
        );
        assert_eq!(extended_path(r"\\?\C:\x"), r"\\?\C:\x");
        assert_eq!(extended_path("relatif\\x"), "relatif\\x");
    }

    #[test]
    fn noms_de_fichiers() {
        assert_eq!(file_name_of(r"C:\Users\a\b.txt"), "b.txt");
        assert_eq!(file_name_of(r"C:\Users\a\Dossier\"), "Dossier");
        assert_eq!(file_name_of(r"\\h\s\é à"), "é à");
        assert_eq!(file_name_of("seul"), "seul");
        let n = |v: &[&str]| unique_names(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(n(&["a.txt", "b"]), ["a.txt", "b"]);
        assert_eq!(
            n(&["a.txt", "A.TXT", "a.txt", "b", "b"]),
            ["a.txt", "A (2).TXT", "a (3).txt", "b", "b (2)"]
        );
        assert_eq!(n(&[".git", ".git"]), [".git", ".git (2)"]);
    }

    #[test]
    fn lecture_de_dropfiles() {
        let paths = vec![
            r"C:\Users\Louis\é à.txt".to_string(),
            r"\\srv\partage\Dossier".to_string(),
        ];
        assert_eq!(parse_dropfiles(&build_dropfiles(&paths)).unwrap(), paths);
        // Variante ANSI (fWide = 0).
        let mut ansi = vec![0u8; DROPFILES_HEADER_LEN];
        ansi[0] = DROPFILES_HEADER_LEN as u8;
        ansi.extend_from_slice(b"C:\\a.txt\0D:\\b\0\0");
        assert_eq!(parse_dropfiles(&ansi).unwrap(), [r"C:\a.txt", r"D:\b"]);
        // Liste vide, tronqué, décalage hors tampon.
        assert!(parse_dropfiles(&build_dropfiles(&[])).unwrap().is_empty());
        assert!(parse_dropfiles(&[0u8; 10]).is_err());
        let mut bad = build_dropfiles(&paths);
        bad[0] = 0xFF;
        bad[1] = 0xFF;
        assert!(parse_dropfiles(&bad).is_err());
        // Pas de double NUL final : s'arrête proprement à la fin du tampon.
        let mut cut = build_dropfiles(&paths);
        cut.truncate(cut.len() - 4);
        assert_eq!(parse_dropfiles(&cut).unwrap().len(), 2);
    }

    #[test]
    fn annonce_des_fichiers_du_presse_papiers() {
        assert_eq!(files_announcement(false, true), FilesAnnounce::Send);
        assert_eq!(files_announcement(true, true), FilesAnnounce::Send);
        assert_eq!(files_announcement(true, false), FilesAnnounce::SendEmpty);
        assert_eq!(files_announcement(false, false), FilesAnnounce::Nothing);
    }

    #[test]
    fn progression_au_plus_4_par_seconde() {
        let mut t = ProgressThrottle::new();
        let t0 = Instant::now();
        assert!(t.due(t0));
        assert!(!t.due(t0 + Duration::from_millis(100)));
        assert!(!t.due(t0 + Duration::from_millis(249)));
        assert!(t.due(t0 + Duration::from_millis(250)));
        assert!(!t.due(t0 + Duration::from_millis(300)));
        let sent = (0..1000)
            .filter(|i| t.due(t0 + Duration::from_millis(250 + i * 5)))
            .count();
        assert!(sent <= 21, "{sent}");
    }

    #[test]
    fn cible_de_glisser_delais_et_effets() {
        let ms = Duration::from_millis;
        // Pas de glisser OLE : on abandonne au bout de DRAG_PROBE_WAIT.
        assert_eq!(
            target_tick(TargetPhase::Probing, ms(100), None),
            TargetTick::Wait
        );
        assert_eq!(
            target_tick(TargetPhase::Probing, DRAG_PROBE_WAIT, None),
            TargetTick::GiveUpEmpty
        );
        // Glisser actif : on attend l'hôte, mais pas indéfiniment.
        assert_eq!(
            target_tick(TargetPhase::Active, ms(60_000), None),
            TargetTick::Wait
        );
        assert_eq!(
            target_tick(TargetPhase::Active, DRAG_TARGET_MAX, None),
            TargetTick::ForceEnd
        );
        // Après DragFinish : délai pour le Drop, puis relâchement forcé.
        assert_eq!(
            target_tick(TargetPhase::Finishing, ms(5000), Some(ms(100))),
            TargetTick::Wait
        );
        assert_eq!(
            target_tick(TargetPhase::Finishing, ms(5000), Some(DRAG_DROP_GRACE)),
            TargetTick::ForceEnd
        );
        assert_eq!(
            target_tick(TargetPhase::Done, ms(999_999), Some(ms(999_999))),
            TargetTick::Wait
        );
        // Jamais de déplacement : uniquement COPY (1) ou NONE (0).
        assert_eq!(target_effect(Some(true)), 1);
        assert_eq!(target_effect(Some(false)), 0);
        assert_eq!(target_effect(None), 0);
    }

    #[test]
    fn fenetre_cible_dans_le_bureau() {
        // Au milieu : centrée.
        assert_eq!(target_window_origin(500, 300, 0, 0, 1920, 1080), (484, 284));
        // Aux bords : le centre est ramené dans l'écran (la fenêtre peut déborder dehors).
        assert_eq!(
            target_window_origin(5000, -40, 0, 0, 1920, 1080),
            (1903, -16)
        );
        assert_eq!(
            target_window_origin(-10, 2000, 0, 0, 1920, 1080),
            (-16, 1063)
        );
    }
    fn facts(class: &str) -> WindowFacts {
        WindowFacts {
            id: 100,
            pid: 7,
            class: class.into(),
            title: "t".into(),
            style: 0x10CF_0000, // WS_VISIBLE | WS_OVERLAPPEDWINDOW
            ex_style: 0,
            visible: true,
            cloaked: false,
            minimized: false,
            rect: Rect {
                x: 10,
                y: 20,
                width: 300,
                height: 200,
            },
            outer: Rect {
                x: 10,
                y: 20,
                width: 300,
                height: 200,
            },
            owner: 0,
            exe_path: String::new(),
            app_name: String::new(),
            app_id: String::new(),
            app_localized: String::new(),
        }
    }

    #[test]
    fn bordures_de_saisie() {
        let visible = Rect {
            x: 100,
            y: 50,
            width: 800,
            height: 600,
        };
        // Windows 11 : bordures invisibles à gauche, à droite et en bas, pas en haut.
        let outer = Rect {
            x: 92,
            y: 50,
            width: 816,
            height: 608,
        };
        assert_eq!(
            grab_margins(&outer, &visible),
            Margins {
                left: 8,
                top: 0,
                right: 8,
                bottom: 8
            }
        );
        // Jamais négatif, plafonné.
        let inside = Rect {
            x: 110,
            y: 60,
            width: 10,
            height: 10,
        };
        assert_eq!(grab_margins(&inside, &visible), Margins::default());
        let huge = Rect {
            x: 0,
            y: 0,
            width: 5000,
            height: 5000,
        };
        assert_eq!(grab_margins(&huge, &visible).left, MAX_GRAB_MARGIN);

        let mut f = facts("Notepad");
        f.rect = visible;
        f.outer = outer;
        assert_eq!(grab_for(&f, WindowKind::Normal).left, 8);
        assert_eq!(grab_for(&f, WindowKind::Dialog).bottom, 8);
        // Ni menu, ni maximisée, ni sans cadre épais : pas de bordure.
        assert!(grab_for(&f, WindowKind::Menu).is_zero());
        assert!(grab_for(&f, WindowKind::Popup).is_zero());
        let mut g = f.clone();
        g.style |= WS_MAXIMIZE_STYLE;
        assert!(grab_for(&g, WindowKind::Normal).is_zero());
        let mut g = f.clone();
        g.style &= !WS_THICKFRAME;
        assert!(grab_for(&g, WindowKind::Normal).is_zero());
        // Reportée dans la liste envoyée à l'hôte.
        let list = build_windows(&[f], 0);
        assert_eq!(list[0].grab.right, 8);
    }

    #[test]
    fn filtre_des_fenetres() {
        assert_eq!(classify_window(&facts("Notepad")), Some(WindowKind::Normal));
        // Invisible, cloquée, minimisée, vide : écartées.
        let mut f = facts("Notepad");
        f.visible = false;
        assert_eq!(classify_window(&f), None);
        let mut f = facts("Notepad");
        f.cloaked = true;
        assert_eq!(classify_window(&f), None);
        let mut f = facts("Notepad");
        f.minimized = true;
        assert_eq!(classify_window(&f), None);
        let mut f = facts("Notepad");
        f.rect.width = 0;
        assert_eq!(classify_window(&f), None);
        // Bureau et barres des tâches.
        for c in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "shell_traywnd",
            "FerrovisorDragTarget",
        ] {
            assert_eq!(classify_window(&facts(c)), None, "{c}");
        }
        // Les fenêtres du shell utiles (menu Démarrer) restent.
        let mut f = facts("Windows.UI.Core.CoreWindow");
        f.style = WS_POPUP | 0x1000_0000;
        assert_eq!(classify_window(&f), Some(WindowKind::Popup));
        // Surcouche transparente aux clics : écartée ; info-bulle identique : gardée.
        let mut f = facts("Overlay");
        f.ex_style = WS_EX_LAYERED | WS_EX_TRANSPARENT;
        assert_eq!(classify_window(&f), None);
        let mut f = facts("tooltips_class32");
        f.ex_style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST;
        assert_eq!(classify_window(&f), Some(WindowKind::Tooltip));
    }

    #[test]
    fn nature_des_fenetres() {
        assert_eq!(classify_window(&facts("#32768")), Some(WindowKind::Menu));
        assert_eq!(classify_window(&facts("#32770")), Some(WindowKind::Dialog));
        let mut f = facts("Foo");
        f.owner = 5; // propriétaire + barre de titre
        assert_eq!(classify_window(&f), Some(WindowKind::Dialog));
        f.style = WS_POPUP; // propriétaire sans barre de titre : panneau
        assert_eq!(classify_window(&f), Some(WindowKind::Popup));
        // Popup avec barre de titre : fenêtre ordinaire.
        let mut f = facts("Foo");
        f.style = WS_POPUP | WS_CAPTION;
        assert_eq!(classify_window(&f), Some(WindowKind::Normal));
    }

    #[test]
    fn liste_ordonnee_et_premier_plan() {
        let mut a = facts("A");
        a.id = 1;
        let mut hidden = facts("B");
        hidden.id = 2;
        hidden.visible = false;
        let mut c = facts("C");
        c.id = 3;
        c.ex_style = WS_EX_TOPMOST;
        let list = build_windows(&[a, hidden, c], 3);
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].id, list[0].z, list[0].foreground), (1, 0, false));
        assert_eq!((list[1].id, list[1].z, list[1].foreground), (3, 1, true));
        assert!(list[1].topmost && !list[0].topmost);
        assert_eq!(list[0].rect.x, 10);
    }

    #[test]
    fn noms_et_chemins_d_application() {
        assert_eq!(file_stem(r"C:\Windows\System32\notepad.exe"), "notepad");
        assert_eq!(file_stem("a/b/c.tar.gz"), "c.tar");
        assert_eq!(file_stem("sans_extension"), "sans_extension");
        assert_eq!(file_stem(r"C:\x\.hidden"), ".hidden");
        assert_eq!(
            name_from_aumid("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            "Microsoft.WindowsCalculator"
        );
        assert_eq!(name_from_aumid("Chrome._crx_abc"), "Chrome.");
    }

    #[test]
    fn identite_d_application() {
        let ident = |exe, class, desc, id| app_identity(exe, class, desc, "", id);
        // Nom = FileDescription, sinon nom de fichier.
        assert_eq!(
            ident(r"C:\Windows\notepad.exe", "Notepad", " Bloc-notes ", ""),
            Some((
                r"C:\Windows\notepad.exe".into(),
                "Bloc-notes".into(),
                String::new()
            ))
        );
        assert_eq!(
            ident(r"C:\x\Outil.exe", "X", "", "Id.Outil").unwrap().1,
            "Outil"
        );
        assert_eq!(
            ident(r"C:\x\Outil.exe", "X", "", "Id.Outil").unwrap().2,
            "Id.Outil"
        );
        // Sans exécutable : pas d'application.
        assert_eq!(ident("", "X", "d", "id"), None);
        // Explorateur : seulement les dossiers, tous dans la même application.
        let e = ident(
            r"C:\Windows\explorer.exe",
            "CabinetWClass",
            "Windows Explorer",
            "id1",
        );
        assert_eq!(e.as_ref().unwrap().1, EXPLORER_APP_NAME);
        assert_eq!(e.unwrap().2, "");
        assert_eq!(
            ident(
                r"C:\Windows\explorer.exe",
                "NotifyIconOverflowWindow",
                "",
                ""
            ),
            None
        );
        // Fenêtres UWP : le nom vient de l'AppUserModelID.
        assert_eq!(
            ident(
                r"C:\Windows\System32\ApplicationFrameHost.exe",
                "ApplicationFrameWindow",
                "Application Frame Host",
                "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
            )
            .unwrap()
            .1,
            "Microsoft.WindowsCalculator"
        );
    }

    #[test]
    fn fenetres_avec_application_et_reduites() {
        let mut a = facts("Notepad");
        a.id = 1;
        a.exe_path = r"C:\Windows\notepad.exe".into();
        a.app_name = "Bloc-notes".into();
        let mut menu = facts("#32768");
        menu.id = 2;
        menu.exe_path = a.exe_path.clone();
        let mut tip = facts("tooltips_class32");
        tip.id = 3;
        tip.exe_path = a.exe_path.clone();
        let mut red = facts("Notepad");
        red.id = 4;
        red.minimized = true;
        red.exe_path = a.exe_path.clone();
        // Réduite sans barre de titre, sans titre, fenêtre d'outil, shell : ignorées.
        let mut sans_titre = red.clone();
        sans_titre.id = 5;
        sans_titre.title = String::new();
        let mut outil = red.clone();
        outil.id = 6;
        outil.ex_style = WS_EX_TOOLWINDOW;
        let mut shell = red.clone();
        shell.id = 7;
        shell.class = "Shell_TrayWnd".into();
        let list = build_windows(&[a, menu, tip, red, sans_titre, outil, shell], 1);
        let ids: Vec<u64> = list.iter().map(|w| w.id).collect();
        assert_eq!(ids, [1, 2, 3, 4]);
        // Menu et info-bulle : jamais d'application.
        assert!(list[1].exe_path.is_empty() && list[2].exe_path.is_empty());
        assert_eq!(list[0].app_name, "Bloc-notes");
        // La fenêtre réduite : marquée, rectangle vide, jamais au premier plan.
        assert!(list[3].minimized && list[3].rect == Rect::default() && !list[3].foreground);
        assert_eq!(list[3].exe_path, list[0].exe_path);
        assert_eq!(list[3].app_name, "notepad");
    }

    #[test]
    fn icone_de_fenetre_ou_d_executable() {
        assert!(prefers_window_icon(
            r"C:\Edge\msedge.exe",
            "Chrome._crx_abcdef"
        ));
        assert!(prefers_window_icon(
            r"C:\Windows\System32\ApplicationFrameHost.exe",
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
        ));
        assert!(!prefers_window_icon(r"C:\Edge\msedge.exe", "MSEdge"));
        assert!(!prefers_window_icon(r"C:\Windows\notepad.exe", ""));
        assert_eq!(
            app_identity(r"C:\x\n.exe", "X", "Notepad.exe", "", "")
                .unwrap()
                .1,
            "Notepad"
        );
    }

    #[test]
    fn nom_localise_du_shell_prioritaire() {
        // « Notepad » (FileDescription anglaise) devient « Bloc-notes » (nom du shell).
        let n = app_identity(
            r"C:\Program Files\WindowsApps\n\Notepad.exe",
            "Notepad",
            "Notepad.exe",
            " Bloc-notes ",
            "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App",
        )
        .unwrap();
        assert_eq!(n.1, "Bloc-notes");
        // UWP : le nom du shell remplace celui tiré de l'AppUserModelID.
        let c = app_identity(
            r"C:\Windows\System32\ApplicationFrameHost.exe",
            "ApplicationFrameWindow",
            "Application Frame Host",
            "Calculatrice",
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
        )
        .unwrap();
        assert_eq!(c.1, "Calculatrice");
        // L'Explorateur garde son nom fixe, même avec un nom du shell.
        let e = app_identity(
            r"C:\Windows\explorer.exe",
            "CabinetWClass",
            "",
            "Explorateur",
            "",
        )
        .unwrap();
        assert_eq!(e.1, EXPLORER_APP_NAME);
        // Sans nom du shell : FileDescription, puis nom de fichier.
        let m = app_identity(
            r"C:\Edge\msedge.exe",
            "Chrome_WidgetWin_1",
            "Microsoft Edge",
            "",
            "MSEdge",
        )
        .unwrap();
        assert_eq!(m.1, "Microsoft Edge");
    }

    #[test]
    fn ordre_des_traductions_du_bloc_de_version() {
        const FR: u16 = 0x040C;
        const EN: u16 = 0x0409;
        // La langue de l'utilisateur d'abord, même si le fichier la déclare en second.
        assert_eq!(
            translation_order(&[(EN, 0x04B0), (FR, 0x04B0)], FR),
            vec![(FR, 0x04B0), (EN, 0x04B0), (0, 0x04B0)]
        );
        // Même langue primaire (français du Canada) avant les autres.
        assert_eq!(
            translation_order(&[(EN, 0x04B0), (0x0C0C, 0x04B0)], FR)[0],
            (0x0C0C, 0x04B0)
        );
        // Aucune traduction déclarée : anglais puis neutre.
        assert_eq!(translation_order(&[], FR), vec![(EN, 0x04B0), (0, 0x04B0)]);
        // Sans doublon.
        assert_eq!(
            translation_order(&[(EN, 0x04B0)], EN),
            vec![(EN, 0x04B0), (0, 0x04B0)]
        );
    }

    #[test]
    fn taille_des_icones_d_application() {
        assert_eq!(app_icon_size(256, 256), 256);
        assert_eq!(app_icon_size(32, 32), 32);
        assert_eq!(app_icon_size(8, 8), 16);
        assert_eq!(app_icon_size(512, 512), 256);
        let bgra = vec![255u8; 4 * 4 * 4];
        let png = icon_to_png_sized(&bgra, 4, 4, None, 16).unwrap();
        // IHDR : largeur et hauteur 16.
        assert_eq!(&png[16..24], &[0, 0, 0, 16, 0, 0, 0, 16]);
        assert!(icon_to_png_sized(&bgra, 4, 4, None, 0).is_none());
    }

    #[test]
    fn regroupement_des_envois() {
        let mut g = UpdateGate::default();
        let w = |id| WindowInfo {
            id,
            pid: 1,
            title: String::new(),
            rect: Rect::default(),
            z: 0,
            kind: WindowKind::Normal,
            owner: 0,
            topmost: false,
            foreground: false,
            minimized: false,
            grab: Margins::default(),
            exe_path: String::new(),
            app_name: String::new(),
            app_id: String::new(),
        };
        let l1 = vec![w(1)];
        assert!(g.should_send(1000, &l1, false)); // première liste
        assert!(!g.should_send(1100, &l1, false)); // inchangée
        assert!(g.should_send(1100, &l1, true)); // forcée
        let l2 = vec![w(1), w(2)];
        assert!(!g.should_send(1110, &l2, false)); // trop tôt (< 33 ms)
        assert!(g.should_send(1140, &l2, false)); // changée et due
        g.reset();
        assert!(g.should_send(1141, &l2, false)); // tout renvoyer après reset
    }

    #[test]
    fn bail_de_l_hote() {
        let mut l = Lease::default();
        assert!(!l.active() && !l.expired(1_000_000));
        l.renew(1000, 0);
        assert!(l.active() && !l.expired(1000 + 7999) && l.expired(1000 + 8000));
        // Un battement renouvelle.
        l.renew(5000, 0);
        assert!(!l.expired(12_000) && l.expired(13_000));
        // Bail explicite, borné par le bas.
        assert_eq!(effective_lease_ms(100), MIN_LEASE_MS);
        assert_eq!(effective_lease_ms(60_000), 60_000);
        l.clear();
        assert!(!l.active() && !l.expired(u64::MAX));
    }

    #[test]
    fn etat_de_la_coherence_persistant() {
        let saved = SavedDesktop {
            taskbar_state: ABS_ALWAYSONTOP,
            work_area: Rect {
                x: 0,
                y: 0,
                width: 2560,
                height: 1560,
            },
            screen: Size {
                width: 2560,
                height: 1600,
            },
            restore_size: Some(Size {
                width: 1280,
                height: 800,
            }),
        };
        assert_eq!(SavedDesktop::from_text(&saved.to_text()), Some(saved));
        let sans = SavedDesktop {
            restore_size: None,
            ..saved
        };
        assert_eq!(SavedDesktop::from_text(&sans.to_text()), Some(sans));
        assert_eq!(SavedDesktop::from_text("n'importe quoi"), None);
        assert_eq!(SavedDesktop::from_text(""), None);
        assert_eq!(coherence_taskbar_state(ABS_ALWAYSONTOP), 3);
        assert_eq!(coherence_taskbar_state(3), 3);
    }

    #[test]
    fn zone_de_travail_restauree() {
        let saved = SavedDesktop {
            taskbar_state: 0,
            work_area: Rect {
                x: 0,
                y: 0,
                width: 2560,
                height: 1560,
            },
            screen: Size {
                width: 2560,
                height: 1600,
            },
            restore_size: None,
        };
        // Même écran : la zone d'origine, quoi que dise la barre des tâches.
        assert_eq!(
            restore_work_area(&saved, saved.screen, None),
            saved.work_area
        );
        // Écran différent : écran entier moins la barre visible.
        let cur = Size {
            width: 1280,
            height: 800,
        };
        let bar = |edge, w, h, autohide| TaskbarPos {
            edge,
            rect: Rect {
                x: 0,
                y: 0,
                width: w,
                height: h,
            },
            autohide,
        };
        let full = Rect {
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
        };
        assert_eq!(restore_work_area(&saved, cur, None), full);
        assert_eq!(
            restore_work_area(&saved, cur, Some(bar(TaskbarEdge::Bottom, 1280, 48, true))),
            full
        );
        assert_eq!(
            restore_work_area(&saved, cur, Some(bar(TaskbarEdge::Bottom, 1280, 48, false))),
            Rect {
                height: 752,
                ..full
            }
        );
        assert_eq!(
            restore_work_area(&saved, cur, Some(bar(TaskbarEdge::Top, 1280, 40, false))),
            Rect {
                y: 40,
                height: 760,
                ..full
            }
        );
        assert_eq!(
            restore_work_area(&saved, cur, Some(bar(TaskbarEdge::Left, 60, 800, false))),
            Rect {
                x: 60,
                width: 1220,
                ..full
            }
        );
        assert_eq!(
            restore_work_area(&saved, cur, Some(bar(TaskbarEdge::Right, 60, 800, false))),
            Rect {
                width: 1220,
                ..full
            }
        );
    }

    #[test]
    fn fenetre_maximisee_recadree() {
        let r = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let work = r(0, 66, 3024, 1802);
        // Déjà ajustée (à 1 px près) : rien à faire.
        assert_eq!(
            maximized_target(work, r(0, 66, 3024, 1802), r(-8, 58, 3040, 1818)),
            None
        );
        assert_eq!(
            maximized_target(work, r(0, 67, 3024, 1801), r(-8, 58, 3040, 1818)),
            None
        );
        // Maximisée sur tout l'écran : bordures invisibles de 8 px à gauche, droite et bas.
        assert_eq!(
            maximized_target(work, r(0, 0, 3024, 1964), r(-8, 0, 3040, 1972)),
            Some(r(-8, 66, 3040, 1810))
        );
        // Sans bordures invisibles.
        assert_eq!(
            maximized_target(work, r(0, 0, 3024, 1964), r(0, 0, 3024, 1964)),
            Some(work)
        );
        // Zone vide ou fenêtre vide : ignoré.
        assert_eq!(
            maximized_target(r(0, 0, 0, 0), r(0, 0, 10, 10), r(0, 0, 10, 10)),
            None
        );
        assert_eq!(maximized_target(work, r(0, 0, 0, 0), r(0, 0, 0, 0)), None);
    }

    #[test]
    fn demandes_de_montage_coalescees() {
        let t0 = Instant::now();
        let w = Duration::from_secs(5);
        let mut c = Coalesce::new();
        assert_eq!(c.begin("a", t0, w), Dedup::Run);
        // En cours : ignorée.
        assert_eq!(
            c.begin("a", t0 + Duration::from_millis(10), w),
            Dedup::InFlight
        );
        c.finish("a", true, "monté");
        assert_eq!(
            c.begin("a", t0 + Duration::from_secs(1), w),
            Dedup::Replay(true, "monté".into())
        );
        // Autre paramètre : exécutée.
        assert_eq!(c.begin("b", t0 + Duration::from_secs(1), w), Dedup::Run);
        // Hors fenêtre : exécutée de nouveau.
        c.finish("b", true, "ok");
        assert_eq!(c.begin("b", t0 + Duration::from_secs(7), w), Dedup::Run);
        // Un échec n'est pas rejoué.
        c.finish("b", false, "refusé");
        assert_eq!(c.begin("b", t0 + Duration::from_secs(8), w), Dedup::Run);
    }

    #[test]
    fn fenetre_ordinaire_contrainte() {
        let r = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let work = r(0, 66, 3024, 1802);
        // Dans la zone : rien.
        assert_eq!(
            constrain_target(work, r(248, 66, 1578, 1099), r(240, 58, 1594, 1115), true),
            None
        );
        // Explorateur au-dessus de la zone (haut à 0) : descendu de 66 px, taille gardée.
        assert_eq!(
            constrain_target(work, r(248, 0, 1578, 1099), r(240, -8, 1594, 1115), true),
            Some(r(240, 58, 1594, 1115))
        );
        // Descendue et dépassant en bas : hauteur réduite à la zone.
        assert_eq!(
            constrain_target(work, r(0, 0, 800, 2000), r(-8, -8, 816, 2016), true),
            Some(r(-8, 58, 816, 1818))
        );
        // Non redimensionnable : seulement déplacée.
        assert_eq!(
            constrain_target(work, r(0, 0, 800, 2000), r(0, 0, 800, 2000), false),
            Some(r(0, 66, 800, 2000))
        );
        // Barre de titre sous le bas : remontée.
        assert_eq!(
            constrain_target(work, r(100, 1860, 600, 400), r(100, 1860, 600, 400), true),
            Some(r(100, 1468, 600, 400))
        );
        // Bas qui dépasse un peu : hauteur réduite.
        assert_eq!(
            constrain_target(work, r(0, 1000, 600, 1000), r(0, 1000, 600, 1000), true),
            Some(r(0, 1000, 600, 868))
        );
        // Zone ou fenêtre vide : ignoré.
        assert_eq!(
            constrain_target(r(0, 0, 0, 0), r(0, 0, 10, 10), r(0, 0, 10, 10), true),
            None
        );
    }

    #[test]
    fn png_valide() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        let png = png_encode_rgba(2, 1, &[255, 0, 0, 255, 0, 255, 0, 128]);
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        // IHDR : 13 octets, 2×1, 8 bits, RGBA.
        assert_eq!(&png[8..16], &[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
        assert_eq!(&png[16..24], &[0, 0, 0, 2, 0, 0, 0, 1]);
        assert_eq!(&png[24..29], &[8, 6, 0, 0, 0]);
        // Les CRC de chaque bloc sont justes ; le fichier se termine par IEND.
        let mut i = 8;
        let mut kinds = Vec::new();
        while i < png.len() {
            let n = u32::from_be_bytes(png[i..i + 4].try_into().unwrap()) as usize;
            let body = &png[i + 4..i + 8 + n];
            let crc = u32::from_be_bytes(png[i + 8 + n..i + 12 + n].try_into().unwrap());
            assert_eq!(crc32(body), crc);
            kinds.push(String::from_utf8_lossy(&body[..4]).to_string());
            i += 12 + n;
        }
        assert_eq!(kinds, ["IHDR", "IDAT", "IEND"]);
        // Données zlib : en-tête, un bloc stocké final de 1 filtre + 8 octets, Adler-32.
        let idat = &png[33..33 + 4 + 2 + 5 + 9 + 4 + 4];
        assert_eq!(&idat[8..10], &[0x78, 0x01]);
        assert_eq!(&idat[10..15], &[1, 9, 0, 0xF6, 0xFF]);
    }

    #[test]
    fn icone_vers_png() {
        // 2×2 BGRA sans alpha : le masque rend le coin (1,1) transparent.
        let px = [10u8, 20, 30, 0].repeat(4);
        // Lignes de 4 octets ; bit 0x40 = pixel 1 transparent (ligne 0 et ligne 1).
        let mask = [0x40u8, 0, 0, 0, 0x40, 0, 0, 0];
        let png = icon_to_png(&px, 2, 2, Some(&mask)).unwrap();
        assert_eq!(&png[..4], &[0x89, b'P', b'N', b'G']);
        assert!(icon_to_png(&px, 0, 2, None).is_none());
        assert!(icon_to_png(&px[..8], 2, 2, None).is_none());
        // Une icône avec alpha garde son alpha (pas de masque requis).
        let with_alpha = [1u8, 2, 3, 200].repeat(4);
        assert!(icon_to_png(&with_alpha, 2, 2, None).is_some());
    }

    #[test]
    fn routage_de_la_coherence() {
        let on = HostMessage::Coherence {
            enabled: true,
            work_area: None,
            lease_ms: 0,
            restore_size: None,
        };
        let off = HostMessage::Coherence {
            enabled: false,
            work_area: None,
            lease_ms: 0,
            restore_size: None,
        };
        for m in [
            on.clone(),
            off.clone(),
            HostMessage::WindowActivate { id: 1 },
            HostMessage::WindowClose { id: 1 },
            HostMessage::ListWindows,
            HostMessage::StartMenu,
            HostMessage::LaunchApp {
                target: "notepad.exe".into(),
            },
        ] {
            assert_eq!(route_host_message(&m, true), vec![Action::Forward], "{m:?}");
        }
        // Sans assistant : refus explicite de l'activation, rien à restaurer à la désactivation.
        assert!(matches!(
            &route_host_message(&on, false)[..],
            [Action::Reply(GuestMessage::CoherenceResult {
                ok: false,
                enabled: false,
                ..
            })]
        ));
        assert!(route_host_message(&off, false).is_empty());
        assert!(matches!(
            &route_host_message(&HostMessage::ListWindows, false)[..],
            [Action::Reply(GuestMessage::WindowsUpdate { .. })]
        ));
        assert!(matches!(
            &route_host_message(&HostMessage::LaunchApp { target: "x".into() }, false)[..],
            [Action::Reply(GuestMessage::LaunchResult { ok: false, .. })]
        ));
    }

    #[test]
    fn exec_traite_par_le_service_avec_ou_sans_assistant() {
        let m = HostMessage::Exec {
            id: 1,
            command: "whoami".into(),
            timeout_ms: 1000,
        };
        assert_eq!(route_host_message(&m, true), vec![Action::Exec]);
        assert_eq!(route_host_message(&m, false), vec![Action::Exec]);
        let h = HostMessage::SyncClock { unix_ms: 7 };
        for assistant in [true, false] {
            assert_eq!(
                route_host_message(&h, assistant),
                vec![Action::SyncClock { unix_ms: 7 }]
            );
        }
    }

    #[test]
    fn etendue_d_une_fenetre_transparente() {
        // Panneau 192..832 × 48..708 dans une fenêtre 0,0 1024×720.
        let panel = |x: i32, y: i32| (192..832).contains(&x) && (48..708).contains(&y);
        let win = Rect {
            x: 0,
            y: 0,
            width: 1024,
            height: 720,
        };
        assert_eq!(
            refine_extent(win, panel),
            Rect {
                x: 192,
                y: 48,
                width: 640,
                height: 660
            }
        );
        // Fenêtre pleine : inchangée ; centre extérieur : inchangée.
        assert_eq!(refine_extent(win, |_, _| true), win);
        assert_eq!(refine_extent(win, |_, _| false), win);
        // Origine négative (écran secondaire), petit panneau.
        let w2 = Rect {
            x: -500,
            y: -300,
            width: 1000,
            height: 600,
        };
        let small = |x: i32, y: i32| (-100..100).contains(&x) && (-50..70).contains(&y);
        assert_eq!(
            refine_extent(w2, small),
            Rect {
                x: -100,
                y: -50,
                width: 200,
                height: 120
            }
        );
        assert_eq!(refine_extent(Rect::default(), |_, _| true), Rect::default());
    }

    #[test]
    fn fenetres_hors_enumeration() {
        let mk = |id: u64| {
            let mut f = facts("Windows.UI.Core.CoreWindow");
            f.id = id;
            f
        };
        let merged = merge_extras(vec![mk(1), mk(2)], vec![mk(7), mk(2), mk(8), mk(8)], 8);
        let ids: Vec<u64> = merged.iter().map(|f| f.id).collect();
        // Le premier plan d'abord, les doublons (déjà énumérés ou répétés) écartés.
        assert_eq!(ids, [8, 7, 1, 2]);
        assert_eq!(
            merge_extras(vec![mk(1)], vec![], 0).len(),
            1,
            "sans supplément : inchangé"
        );
    }

    #[test]
    fn pilote_3d_analyse_des_sorties() {
        assert!(gpu_driver_file_allowed("viogpu3d.sys"));
        assert!(!gpu_driver_file_allowed("..\\evil.exe"));
        assert!(parse_testsigning("loader\r\ntestsigning         Yes\r\n"));
        assert!(parse_testsigning("testsigning   Oui"));
        assert!(!parse_testsigning("nx  OptIn\n"));
        assert!(!parse_testsigning("testsigning  No"));
        assert_eq!(
            parse_secure_boot("    UEFISecureBootEnabled    REG_DWORD    0x0\r\n"),
            Some(false)
        );
        assert_eq!(
            parse_secure_boot("UEFISecureBootEnabled REG_DWORD 0x1"),
            Some(true)
        );
        assert_eq!(parse_secure_boot("erreur"), None);
        let out = "Published Name:     oem3.inf\r\nOriginal Name:      viogpudo.inf\r\n\r\nPublished Name:     oem14.inf\r\nOriginal Name:      viogpu3d.inf\r\nProvider Name:      Red Hat\r\n\r\n";
        assert_eq!(
            parse_published_name(out, "viogpu3d.inf").as_deref(),
            Some("oem14.inf")
        );
        assert_eq!(parse_published_name(out, "absent.inf"), None);
    }

    #[test]
    fn commandes_d_alimentation() {
        let c = power_commands();
        assert!(c
            .iter()
            .any(|a| a == &["/change", "monitor-timeout-ac", "0"]));
        assert!(c
            .iter()
            .any(|a| a == &["/change", "monitor-timeout-dc", "0"]));
        assert!(c.iter().any(|a| a.contains(&"VIDEOCONLOCK")));
        // Les valeurs sont écrites avant d'activer le plan.
        assert_eq!(c.last().unwrap(), &["/setactive", "SCHEME_CURRENT"]);
    }
}

#[cfg(test)]
mod tests_droits {
    use super::*;

    #[test]
    fn dossiers_et_fichiers_de_confiance() {
        use Regle::{DossierPrive, Fichier, Racine};
        assert!(sddl_sur(DOSSIER_PRIVE_SDDL, DossierPrive));
        assert!(sddl_sur(DOSSIER_RACINE_SDDL, Racine));
        // La racine laisse lire : trop large pour un dossier privé.
        assert!(!sddl_sur(DOSSIER_RACINE_SDDL, DossierPrive));
        // Autre propriétaire, ACL héritée, droit d'écriture, ACL absente ou inconnue.
        let user = "O:S-1-5-21-1-2-3-1001D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
        assert!(!sddl_sur(user, DossierPrive) && !sddl_sur(user, Fichier));
        let herite = "O:BAD:AI(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)(A;OICIID;0x1200a9;;;BU)\
                      (A;CIID;DCLCRPCR;;;BU)";
        assert!(!sddl_sur(herite, Racine));
        let large = "O:SYD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BU)";
        assert!(!sddl_sur(large, Racine) && !sddl_sur(large, Fichier));
        assert!(!sddl_sur("O:BAD:NO_ACCESS_CONTROL", Fichier));
        assert!(!sddl_sur("O:BA", Fichier));
        assert!(!sddl_sur("O:BAD:(XA;;FA;;;BU;(x))", Fichier));
        assert!(!sddl_sur("O:BAD:(A;;ZZ;;;BU)", Fichier));
        // Sauvegarde 2D laissée par un ancien agent : reprise.
        let ancien = "O:BAD:AI(A;ID;FA;;;SY)(A;ID;FA;;;BA)(A;ID;0x1200a9;;;BU)";
        assert!(sddl_sur(ancien, Fichier));
        // La même, dans un dossier précréé par un utilisateur (il garde le contrôle total).
        let piege = "O:BAD:AI(A;ID;FA;;;SY)(A;ID;FA;;;S-1-5-21-1-2-3-1001)";
        assert!(!sddl_sur(piege, Fichier));
        assert!(proprietaire_sur("O:SY") && !proprietaire_sur("O:S-1-5-21-1-2-3-1001"));
    }

    #[test]
    fn tube_sans_creation_d_instance() {
        assert_eq!(PIPE_CLIENT_ACCESS & 0x4, 0);
        // FILE_GENERIC_READ | FILE_GENERIC_WRITE, moins FILE_CREATE_PIPE_INSTANCE.
        assert_eq!(PIPE_CLIENT_ACCESS, (0x12_0089 | 0x12_0116) & !0x4);
        assert!(PIPE_SDDL.contains(&format!("(A;;{PIPE_CLIENT_ACCESS:#x};;;IU)")));
        assert!(proprietaire_sur(PIPE_SDDL));
    }

    #[test]
    fn assistant_limite_a_ses_messages() {
        assert!(!allowed_from_assistant(&GuestMessage::UpdateResult {
            ok: true,
            message: String::new()
        }));
        assert!(allowed_from_assistant(&GuestMessage::WindowsUpdate {
            seq: 1,
            windows: vec![]
        }));
        let exe = r"C:\Program Files\Ferrovisor\fv-agent.exe";
        assert!(same_folder(
            r"\\?\c:\program files\ferrovisor\fv-agent.old",
            exe
        ));
        assert!(!same_folder(r"C:\Users\x\fv-agent.exe", exe));
        assert!(!same_folder("", ""));
    }

    #[test]
    fn taille_du_pilote_sans_ejecter_un_jeu() {
        let (a, b, jeu) = ((3840, 2400), (2560, 1600), (1600, 900));
        let s = Duration::from_secs;
        let mut f = SizeFollow::default();
        assert!(!f.apply((0, 0), a, false, s(0)));
        // Ouverture de session : la taille demandée est appliquée, puis réessayée sans insister.
        assert!(f.apply(a, b, false, s(1)));
        assert!(!f.apply(a, b, false, s(2)));
        assert!(f.apply(a, b, false, s(17)));
        assert!(!f.apply(a, a, false, s(18)));
        // Un jeu change la taille : elle est respectée, plein écran annoncé ou pas encore.
        assert!(!f.apply(a, jeu, false, s(19)));
        assert!(!f.apply(a, jeu, true, s(60)));
        // La fenêtre du Mac change pendant le jeu : appliqué à la fin seulement.
        assert!(!f.apply(b, jeu, true, s(61)));
        assert!(f.apply(b, a, false, s(62)));
    }

    #[test]
    fn noms_d_ordinateur() {
        for ok in ["PC-1", "WIN11-TEST", "a", "ABCDEFGHIJKLMNO"] {
            assert!(valid_computer_name(ok), "{ok}");
        }
        for ko in [
            "",
            "ABCDEFGHIJKLMNOP",
            "-A",
            "A-",
            "123",
            "a b",
            "é",
            "a.b",
            "x\"y",
        ] {
            assert!(!valid_computer_name(ko), "{ko}");
        }
        let m = HostMessage::SetIdentity {
            hostname: "A".into(),
            machine_id: false,
            ssh_keys: false,
        };
        // Sans utilisateur connecté aussi.
        for assistant in [true, false] {
            assert_eq!(route_host_message(&m, assistant), vec![Action::Identity]);
        }
    }
}
