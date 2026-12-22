//! Textes et règles de la section « Tunnels » d'une VM (étape 15f). Descendu de Swift
//! (`TunnelLogic`, étape 19h lot 1). Le nom d'hôte public suit la règle de `fv-net` (celle du
//! cœur à l'ajout du tunnel).

use super::text::{parse_u16, trim_blank};

/// Type de tunnel du formulaire d'ajout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormKind {
    CloudflareQuick,
    CloudflareNamed,
    TailscaleServe,
}

impl FormKind {
    /// Identifiant du cœur (`TunnelSpec.kind`).
    pub fn key(self) -> &'static str {
        match self {
            Self::CloudflareQuick => "cloudflare-quick",
            Self::CloudflareNamed => "cloudflare-named",
            Self::TailscaleServe => "tailscale-serve",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::CloudflareQuick => "Cloudflare, tunnel rapide (sans compte)",
            Self::CloudflareNamed => "Cloudflare, tunnel nommé (jeton)",
            Self::TailscaleServe => "Tailscale (tailnet)",
        }
    }

    /// Outil nécessaire à un type de tunnel.
    pub fn tool_name(self) -> &'static str {
        if self == Self::TailscaleServe {
            "tailscale"
        } else {
            "cloudflared"
        }
    }
}

/// Mode d'un service Tailscale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormMode {
    Tcp,
    Https,
    Http,
}

impl FormMode {
    pub fn key(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Https => "https",
            Self::Http => "http",
        }
    }
}

/// Valeurs du formulaire d'ajout, saisies telles quelles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    pub kind: FormKind,
    pub port: String,
    pub hostname: String,
    pub token: String,
    pub mode: FormMode,
    pub listen_port: String,
    pub funnel: bool,
    pub confirm_public: bool,
}

/// Ce que la validation sait de l'outil du tunnel (`None` : état inconnu).
#[derive(Debug, Clone, Copy)]
pub struct ToolFacts<'a> {
    pub path_present: bool,
    pub problem: Option<&'a str>,
}

/// Titre d'un tunnel de la liste : « Cloudflare rapide », « Cloudflare nommé · app.exemple.fr »…
pub fn title(kind: &str, hostname: Option<&str>, mode: Option<&str>) -> String {
    match kind {
        "cloudflare-quick" => "Cloudflare rapide".into(),
        "cloudflare-named" => format!(
            "Cloudflare nommé{}",
            hostname.map(|h| format!(" · {h}")).unwrap_or_default()
        ),
        "tailscale-funnel" => "Tailscale Funnel (public)".into(),
        _ => format!("Tailscale {}", mode.unwrap_or("tcp")),
    }
}

/// « port 80 de la carte 1 » (la carte n'est dite que s'il y en a plusieurs).
pub fn target_text(port: u16, nic: u32, multiple_nics: bool) -> String {
    let mut s = format!("port {port}");
    if multiple_nics {
        s.push_str(&format!(" de la carte {}", nic + 1));
    }
    s
}

pub fn state_title(state: &str) -> &'static str {
    match state {
        "connected" => "Connecté",
        "starting" => "Démarrage…",
        "waiting" => "En attente",
        "error" => "Erreur",
        _ => "Arrêté",
    }
}

pub fn state_icon(state: &str) -> &'static str {
    match state {
        "connected" => "checkmark.circle.fill",
        "starting" | "waiting" => "hourglass",
        "error" => "exclamationmark.triangle.fill",
        _ => "stop.circle",
    }
}

/// Ligne d'état : état, puis le détail (cause d'une erreur, attente, relances).
pub fn state_line(state: &str, detail: &str, restarts: u32, vm_running: bool) -> String {
    let mut s = state_title(state).to_string();
    if state == "stopped" && !vm_running {
        return "Arrêté (VM arrêtée)".into();
    }
    if !detail.is_empty() {
        s.push_str(&format!(" : {detail}"));
    }
    if restarts > 0 && state != "error" {
        s.push_str(&format!(
            " ({restarts} relance{})",
            if restarts > 1 { "s" } else { "" }
        ));
    }
    s
}

pub fn mode_title(autostart: bool) -> &'static str {
    if autostart {
        "Toujours (avec la VM)"
    } else {
        "À la demande"
    }
}

/// Le tunnel peut-il être lancé maintenant ? Sinon la raison.
pub fn start_block(
    kind: &str,
    tool_ok: bool,
    tool_problem: Option<&str>,
    vm_running: bool,
    has_token: bool,
) -> Option<String> {
    if !tool_ok {
        return Some(tool_problem.unwrap_or("Outil manquant.").to_string());
    }
    if !vm_running {
        return Some("Démarrez la VM : un tunnel ne tourne que pendant que la VM tourne.".into());
    }
    if kind == "cloudflare-named" && !has_token {
        return Some("Jeton absent du Trousseau.".into());
    }
    None
}

pub fn can_stop(state: &str) -> bool {
    state != "stopped"
}

/// L'URL ou l'adresse à copier.
pub fn copy_text(state: &str, url: Option<&str>) -> Option<String> {
    if state == "connected" || state == "starting" {
        url.map(String::from)
    } else {
        None
    }
}

/// Avertissement permanent d'un tunnel public.
pub const PUBLIC_WARNING: &str = "Ce service est PUBLIC sur Internet : toute personne qui connaît l'URL peut l'atteindre, sans authentification de Ferrovisor. Seuls HTTP et HTTPS sont relayés. Protégez le service (mot de passe, Cloudflare Access).";

pub const TAILNET_NOTE: &str = "Visible seulement des appareils de votre tailnet Tailscale.";

/// Message quand un outil manque : la commande d'installation suggérée, rien n'est installé par
/// Ferrovisor.
pub fn tool_missing_text(name: &str, path: Option<&str>, problem: Option<&str>) -> Option<String> {
    if path.is_some() {
        return problem.map(String::from);
    }
    Some(
        problem
            .map(String::from)
            .unwrap_or_else(|| format!("{name} introuvable.")),
    )
}

pub fn tool_summary(name: &str, path: Option<&str>, version: Option<&str>) -> String {
    let Some(p) = path else {
        return format!("{name} : non installé");
    };
    let mut s = format!("{name} : {p}");
    if let Some(v) = version {
        s.push_str(&format!(" ({v})"));
    }
    s
}

/// Origine du chemin affiché : « chemin choisi » ou « détecté automatiquement ».
pub fn tool_source_text(path: Option<&str>, configured: bool) -> &'static str {
    if path.is_none() {
        "introuvable"
    } else if configured {
        "chemin choisi"
    } else {
        "détecté automatiquement"
    }
}

/// Titre du bouton de choix d'un chemin.
pub fn tool_choose_title(name: &str, path: Option<&str>) -> String {
    if path.is_none() {
        format!("Choisir {name}…")
    } else {
        "Changer…".into()
    }
}

/// Dernier composant d'un chemin (comme `lastPathComponent` de Foundation).
fn last_component(path: &str) -> &str {
    let t = path.trim_end_matches('/');
    if t.is_empty() {
        return path;
    }
    t.rsplit('/').next().unwrap_or(t)
}

/// Vérification légère d'un chemin choisi dans le sélecteur de fichiers (le cœur revérifie :
/// fichier exécutable, nom attendu, `--version`). Renvoie la raison du refus.
pub fn tool_path_problem(tool: &str, path: &str) -> Option<String> {
    if !path.starts_with('/') {
        return Some("Choisissez un fichier (chemin complet attendu).".into());
    }
    let name = last_component(path);
    if name.to_lowercase().contains(&tool.to_lowercase()) {
        None
    } else {
        Some(format!(
            "Le fichier « {name} » ne ressemble pas à {tool} : choisissez l'exécutable {tool}."
        ))
    }
}

pub const TOOL_PATH_NOTE: &str = "Ferrovisor ne télécharge ni n'installe rien : si l'outil est installé ailleurs que dans les dossiers habituels, indiquez son chemin.";

/// Le tunnel du formulaire rend-il le service public ?
pub fn is_public(kind: FormKind, funnel: bool) -> bool {
    kind != FormKind::TailscaleServe || funnel
}

/// Nom d'hôte public valide (règle du cœur, `fv-net`).
pub fn valid_hostname(h: &str) -> bool {
    fv_net::tunnel::valid_hostname(h)
}

/// Validation du formulaire ; renvoie la raison du refus, `None` si tout va bien.
pub fn form_problem(f: &Form, tool: Option<ToolFacts>) -> Option<String> {
    let name = f.kind.tool_name();
    if let Some(t) = tool {
        if !t.path_present {
            return Some(
                t.problem
                    .map(String::from)
                    .unwrap_or_else(|| format!("{name} n'est pas installé.")),
            );
        }
    }
    if !parse_u16(trim_blank(&f.port)).is_some_and(|p| p > 0) {
        return Some("Port de la VM : un nombre de 1 à 65535.".into());
    }
    match f.kind {
        FormKind::CloudflareQuick => {}
        FormKind::CloudflareNamed => {
            if !valid_hostname(trim_blank(&f.hostname)) {
                return Some("Nom d'hôte public : minuscules, chiffres, tirets et points (ex. app.exemple.fr), tel que configuré dans Cloudflare.".into());
            }
            if f.token.trim().is_empty() {
                return Some("Collez le jeton du tunnel (Cloudflare Zero Trust, Réseaux, Tunnels). Il est rangé dans le Trousseau.".into());
            }
        }
        FormKind::TailscaleServe => {
            let lp = trim_blank(&f.listen_port);
            if !lp.is_empty() && !parse_u16(lp).is_some_and(|p| p > 0) {
                return Some("Port côté tailnet : un nombre de 1 à 65535.".into());
            }
            if f.funnel {
                if f.mode != FormMode::Https {
                    return Some("Funnel ne sert que le web en HTTPS.".into());
                }
                let l = parse_u16(lp).unwrap_or(443);
                if ![443, 8443, 10000].contains(&l) {
                    return Some("Funnel n'accepte que les ports 443, 8443 et 10000.".into());
                }
            }
        }
    }
    if is_public(f.kind, f.funnel) && !f.confirm_public {
        return Some("Cochez la confirmation : ce service deviendra public sur Internet.".into());
    }
    None
}

/// Faut-il relire les tunnels à ce tick (1 par seconde) ? Chaque seconde tant qu'un tunnel est en
/// démarrage ou en attente, toutes les 3 s ensuite.
pub fn should_reload(tick: i64, any_starting_or_waiting: bool) -> bool {
    any_starting_or_waiting || tick % 3 == 0
}

/// Texte d'aide d'un tunnel nommé : service à indiquer dans le tableau de bord Cloudflare.
pub fn service_hint_text(service_hint: Option<&str>, hostname: Option<&str>) -> Option<String> {
    let (h, host) = (service_hint?, hostname?);
    Some(format!(
        "Dans Cloudflare Zero Trust, le nom d'hôte public « {host} » doit pointer vers le service {h} (type HTTP)."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(kind: FormKind) -> Form {
        Form {
            kind,
            port: String::new(),
            hostname: String::new(),
            token: String::new(),
            mode: FormMode::Tcp,
            listen_port: String::new(),
            funnel: false,
            confirm_public: false,
        }
    }

    const CF: ToolFacts = ToolFacts {
        path_present: true,
        problem: None,
    };

    #[test]
    fn titres_et_etats() {
        assert_eq!(title("cloudflare-quick", None, None), "Cloudflare rapide");
        assert_eq!(
            title("cloudflare-named", Some("app.exemple.fr"), None),
            "Cloudflare nommé · app.exemple.fr"
        );
        assert!(title("tailscale-funnel", None, Some("https")).contains("public"));
        assert_eq!(
            title("tailscale-serve", None, Some("https")),
            "Tailscale https"
        );
        assert_eq!(state_title("connected"), "Connecté");
        assert_eq!(state_title("zzz"), "Arrêté");
        assert_eq!(state_line("stopped", "", 0, false), "Arrêté (VM arrêtée)");
        assert_eq!(
            state_line("error", "jeton refusé", 0, true),
            "Erreur : jeton refusé"
        );
        assert!(state_line("starting", "relance 2 dans 4 s", 2, true).contains("2 relances"));
        assert_eq!(target_text(80, 0, false), "port 80");
        assert_eq!(target_text(80, 0, true), "port 80 de la carte 1");
        assert_eq!(mode_title(false), "À la demande");
    }

    #[test]
    fn lancement_et_copie() {
        let brew =
            "cloudflared n'est pas installé. Installation (Homebrew) : brew install cloudflared";
        assert_eq!(
            start_block("cloudflare-quick", true, None, true, false),
            None
        );
        assert!(start_block("cloudflare-quick", true, None, false, false)
            .unwrap()
            .contains("Démarrez la VM"));
        assert!(
            start_block("cloudflare-quick", false, Some(brew), true, false)
                .unwrap()
                .contains("brew install cloudflared")
        );
        assert!(start_block("cloudflare-named", true, None, true, false)
            .unwrap()
            .contains("Jeton"));
        assert_eq!(
            start_block("cloudflare-named", true, None, true, true),
            None
        );
        assert!(!can_stop("stopped"));
        assert!(can_stop("connected"));
        let url = Some("https://a.trycloudflare.com");
        assert_eq!(copy_text("connected", url).as_deref(), url);
        assert_eq!(copy_text("error", url), None);
        assert_eq!(copy_text("stopped", None), None);
    }

    #[test]
    fn formulaire() {
        let absent = ToolFacts {
            path_present: false,
            problem: Some("Tailscale n'est pas installé. Installez l'app depuis https://tailscale.com/download"),
        };
        let mut f = form(FormKind::CloudflareQuick);
        f.port = "80".into();
        // Public : confirmation obligatoire.
        assert!(form_problem(&f, Some(CF)).unwrap().contains("public"));
        f.confirm_public = true;
        assert_eq!(form_problem(&f, Some(CF)), None);
        f.port = "0".into();
        assert!(form_problem(&f, Some(CF)).unwrap().contains("Port"));
        f.port = "70000".into();
        assert!(form_problem(&f, Some(CF)).unwrap().contains("Port"));
        // Tunnel nommé : nom d'hôte et jeton.
        f.port = "80".into();
        f.kind = FormKind::CloudflareNamed;
        assert!(form_problem(&f, Some(CF)).unwrap().contains("Nom d'hôte"));
        f.hostname = "App.exemple.fr".into();
        assert!(form_problem(&f, Some(CF)).unwrap().contains("Nom d'hôte"));
        f.hostname = "app.exemple.fr".into();
        assert!(form_problem(&f, Some(CF)).unwrap().contains("jeton"));
        f.token = "eyJ...".into();
        assert_eq!(form_problem(&f, Some(CF)), None);
        // Tailscale absent : l'installation est suggérée, rien n'est fait.
        f.kind = FormKind::TailscaleServe;
        assert!(form_problem(&f, Some(absent))
            .unwrap()
            .contains("tailscale.com"));
        f.confirm_public = false;
        assert_eq!(
            form_problem(&f, Some(CF)),
            None,
            "tailnet seul : aucune confirmation"
        );
        f.funnel = true;
        assert!(form_problem(&f, Some(CF)).unwrap().contains("HTTPS"));
        f.mode = FormMode::Https;
        assert!(form_problem(&f, Some(CF)).unwrap().contains("public"));
        f.listen_port = "8080".into();
        assert!(form_problem(&f, Some(CF)).unwrap().contains("443"));
        f.listen_port = "8443".into();
        f.confirm_public = true;
        assert_eq!(form_problem(&f, Some(CF)), None);
        assert!(is_public(f.kind, f.funnel));
        f.funnel = false;
        assert!(!is_public(f.kind, f.funnel));
        assert_eq!(FormKind::CloudflareQuick.tool_name(), "cloudflared");
        assert_eq!(FormKind::TailscaleServe.tool_name(), "tailscale");
    }

    #[test]
    fn noms_et_relectures() {
        assert!(valid_hostname("app.exemple.fr"));
        assert!(!valid_hostname("exemple"));
        assert!(!valid_hostname("-a.fr"));
        assert!(!valid_hostname("a b.fr"));
        assert!(should_reload(1, true));
        assert!(!should_reload(1, false));
        assert!(should_reload(3, false));
        assert!(PUBLIC_WARNING.contains("PUBLIC"));
        assert_eq!(
            tool_summary("tailscale", None, None),
            "tailscale : non installé"
        );
        assert!(
            tool_missing_text("cloudflared", None, Some("brew install cloudflared"))
                .unwrap()
                .contains("brew install")
        );
    }

    #[test]
    fn chemin_des_outils() {
        let found = Some("/opt/homebrew/bin/cloudflared");
        assert_eq!(tool_source_text(found, false), "détecté automatiquement");
        assert_eq!(
            tool_source_text(Some("/x/cloudflared"), true),
            "chemin choisi"
        );
        assert_eq!(tool_source_text(None, false), "introuvable");
        assert_eq!(tool_choose_title("cloudflared", found), "Changer…");
        assert_eq!(tool_choose_title("tailscale", None), "Choisir tailscale…");
        assert_eq!(
            tool_path_problem("cloudflared", "/opt/homebrew/bin/cloudflared"),
            None
        );
        assert_eq!(
            tool_path_problem(
                "tailscale",
                "/Applications/Tailscale.app/Contents/MacOS/Tailscale"
            ),
            None
        );
        assert!(tool_path_problem("cloudflared", "cloudflared").is_some());
        assert!(tool_path_problem("cloudflared", "/bin/ls")
            .unwrap()
            .contains("ne ressemble pas"));
    }
}
