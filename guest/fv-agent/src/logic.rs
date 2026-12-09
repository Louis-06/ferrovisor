//! Logique de l'agent indépendante de Windows (testée sur l'hôte).

use std::sync::mpsc;
use std::time::{Duration, Instant};

use fv_agent_proto::{GuestMessage, HostMessage, LogLevel};

/// Nom du service Windows.
pub const SERVICE_NAME: &str = "FerrovisorAgent";
/// Tube nommé entre le service et l'assistant de session (une ligne JSON par message).
pub const PIPE_NAME: &str = r"\\.\pipe\FerrovisorAgent";
/// ACL du tube : contrôle total pour SYSTEM, lecture/écriture pour les utilisateurs interactifs.
pub const PIPE_SDDL: &str = "D:(A;;GA;;;SY)(A;;GRGW;;;IU)";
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
}

fn warn_log(text: &str) -> GuestMessage {
    GuestMessage::Log {
        level: LogLevel::Warn,
        text: text.to_string(),
    }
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
        _ if assistant => vec![Action::Forward],
        HostMessage::ClipboardSet { .. } => {
            vec![Action::Reply(warn_log(&format!(
                "presse-papiers : {ABSENT}"
            )))]
        }
        HostMessage::SetResolution { width, height } => vec![
            Action::Reply(GuestMessage::ResolutionResult {
                ok: false,
                width: 0,
                height: 0,
                message: ABSENT.into(),
            }),
            Action::Reply(warn_log(&format!(
                "résolution {width}x{height} refusée : {ABSENT}"
            ))),
        ],
        HostMessage::SetDisplayScale { percent } => vec![
            Action::Reply(GuestMessage::ScaleResult {
                ok: false,
                percent: 0,
            }),
            Action::Reply(warn_log(&format!("échelle {percent} % : {ABSENT}"))),
        ],
        HostMessage::MountShare { letter, .. } | HostMessage::UnmountShare { letter } => {
            vec![Action::Reply(GuestMessage::MountResult {
                ok: false,
                letter: letter.clone(),
                message: ABSENT.into(),
            })]
        }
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

#[cfg(test)]
mod tests {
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
        assert_eq!(PIPE_SDDL, "D:(A;;GA;;;SY)(A;;GRGW;;;IU)");
        // DACL seule : SYSTEM en accès générique total, utilisateurs interactifs en lecture/écriture.
        let aces: Vec<&str> = PIPE_SDDL
            .strip_prefix("D:")
            .unwrap()
            .split(')')
            .filter(|a| !a.is_empty())
            .collect();
        assert_eq!(aces, ["(A;;GA;;;SY", "(A;;GRGW;;;IU"]);
        assert_eq!(PIPE_NAME, r"\\.\pipe\FerrovisorAgent");
        assert_eq!(SERVICE_NAME, "FerrovisorAgent");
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
}
