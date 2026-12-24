//! Tunnels Cloudflare et Tailscale (étape 15f) : Ferrovisor ne fait que **piloter** des outils
//! installés par l'utilisateur (`cloudflared`, `tailscale`), jamais téléchargés ni embarqués.
//!
//! - Définitions : `FV_HOME/tunnels.json` (aucun secret ; le jeton d'un tunnel nommé est au
//!   Trousseau, compte `tunnel:<id>`).
//! - Exécution : [`TunnelHub`], dans `fv-netd` (processus utilisateur, jamais l'assistant root). Les
//!   processus doivent survivre aux commandes `fvctl` éphémères et vivre exactement aussi longtemps
//!   que la carte réseau de la VM, ce que fait `fv-netd`.
//! - Un tunnel vise `127.0.0.1:<redirection auto>` (réseaux Partagé et Interne) ou directement
//!   l'adresse IPv4 de la VM (Pont, Hôte seul), apprise par le démon.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Ipv4Addr;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub const CLOUDFLARED: &str = "cloudflared";
pub const TAILSCALE: &str = "tailscale";

/// Compte du Trousseau pour le jeton d'un tunnel nommé.
pub fn token_account(id: &str) -> String {
    format!("tunnel:{id}")
}

// ---- Définitions ---------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TsMode {
    /// TCP brut (`tailscale serve --tcp`).
    Tcp,
    /// HTTPS terminé par Tailscale (certificat du tailnet).
    Https,
    /// HTTP en clair sur le tailnet.
    Http,
}

impl TsMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "tcp" => Some(Self::Tcp),
            "https" => Some(Self::Https),
            "http" => Some(Self::Http),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Https => "https",
            Self::Http => "http",
        }
    }
    fn flag(self) -> &'static str {
        match self {
            Self::Tcp => "--tcp",
            Self::Https => "--https",
            Self::Http => "--http",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TunnelKind {
    /// Tunnel rapide Cloudflare, sans compte : URL `https://….trycloudflare.com` aléatoire.
    CloudflareQuick,
    /// Tunnel nommé Cloudflare (jeton) : `hostname` est celui configuré dans le tableau de bord.
    CloudflareNamed { hostname: String },
    /// `tailscale serve` (ou `funnel`, public) vers le service de la VM.
    TailscaleServe {
        mode: TsMode,
        /// Port côté tailnet (défaut : le port de la VM en TCP, 443 en HTTPS, 80 en HTTP).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        listen_port: Option<u16>,
        /// Tailscale Funnel : **public sur Internet**.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        funnel: bool,
    },
}

impl TunnelKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::CloudflareQuick => "cloudflare-quick",
            Self::CloudflareNamed { .. } => "cloudflare-named",
            Self::TailscaleServe { funnel: true, .. } => "tailscale-funnel",
            Self::TailscaleServe { .. } => "tailscale-serve",
        }
    }
    pub fn is_cloudflare(&self) -> bool {
        matches!(self, Self::CloudflareQuick | Self::CloudflareNamed { .. })
    }
    /// Le service devient-il joignable de tout Internet ?
    pub fn is_public(&self) -> bool {
        match self {
            Self::TailscaleServe { funnel, .. } => *funnel,
            _ => true,
        }
    }
    /// Outil nécessaire.
    pub fn tool(&self) -> &'static str {
        if self.is_cloudflare() {
            CLOUDFLARED
        } else {
            TAILSCALE
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelDef {
    /// Identifiant court (6 caractères hexadécimaux).
    pub id: String,
    pub vm: String,
    /// Carte de la VM visée (0 = la première).
    #[serde(default)]
    pub nic: u32,
    #[serde(flatten)]
    pub kind: TunnelKind,
    /// Port TCP dans la VM.
    pub port: u16,
    /// Le service de la VM parle HTTPS (certificat non vérifié : la liaison est locale).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub https_backend: bool,
    /// Lancé avec la VM (« toujours ») ; sinon « à la demande ».
    #[serde(default)]
    pub autostart: bool,
    /// Port 127.0.0.1 de la redirection créée automatiquement (réseaux Partagé et Interne).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_port: Option<u16>,
}

/// Étiquette portée par la redirection de port créée pour un tunnel.
pub fn forward_label(id: &str) -> String {
    format!("tunnel:{id}")
}

pub fn valid_hostname(h: &str) -> bool {
    h.len() <= 253
        && h.contains('.')
        && h.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        })
}

impl TunnelDef {
    pub fn validate(&self) -> Result<(), String> {
        if self.port == 0 {
            return Err("les ports vont de 1 à 65535".into());
        }
        if self.vm.trim().is_empty() {
            return Err("VM manquante".into());
        }
        match &self.kind {
            TunnelKind::CloudflareQuick => {}
            TunnelKind::CloudflareNamed { hostname } => {
                if !valid_hostname(hostname) {
                    return Err(format!(
                        "nom d'hôte « {hostname} » invalide (minuscules, chiffres, tirets et points ; ex. app.exemple.fr)"
                    ));
                }
            }
            TunnelKind::TailscaleServe {
                mode,
                listen_port,
                funnel,
            } => {
                if *listen_port == Some(0) {
                    return Err("le port d'écoute va de 1 à 65535".into());
                }
                if *funnel {
                    if *mode != TsMode::Https {
                        return Err(
                            "Tailscale Funnel ne sert que le web en HTTPS (--mode https)".into(),
                        );
                    }
                    let lp = self.ts_listen_port().unwrap_or(443);
                    if ![443, 8443, 10000].contains(&lp) {
                        return Err(format!(
                            "Funnel n'accepte que les ports 443, 8443 et 10000 (reçu {lp})"
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Port d'écoute côté tailnet (Tailscale seulement).
    pub fn ts_listen_port(&self) -> Option<u16> {
        match &self.kind {
            TunnelKind::TailscaleServe {
                mode, listen_port, ..
            } => Some(listen_port.unwrap_or(match mode {
                TsMode::Tcp => self.port,
                TsMode::Https => 443,
                TsMode::Http => 80,
            })),
            _ => None,
        }
    }

    /// Texte d'avertissement affiché avant et après l'ajout (`None` : rien à signaler).
    pub fn warning(&self) -> Option<String> {
        match &self.kind {
            TunnelKind::CloudflareQuick | TunnelKind::CloudflareNamed { .. } => Some(format!(
                "ATTENTION : le service de la VM « {} » (port {}) devient PUBLIC sur Internet, sans \
                 authentification de Ferrovisor : toute personne qui connaît l'URL peut l'atteindre. \
                 Seuls HTTP et HTTPS sont relayés.",
                self.vm, self.port
            )),
            TunnelKind::TailscaleServe { funnel: true, .. } => Some(format!(
                "ATTENTION : Tailscale Funnel rend le service de la VM « {} » (port {}) PUBLIC sur \
                 Internet, pas seulement sur votre tailnet.",
                self.vm, self.port
            )),
            TunnelKind::TailscaleServe { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolPaths {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloudflared: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelStore {
    /// Chemins d'outils choisis par l'utilisateur (prioritaires sur la détection).
    #[serde(default)]
    pub tools: ToolPaths,
    #[serde(default)]
    pub tunnels: Vec<TunnelDef>,
}

impl TunnelStore {
    pub fn path(home: &Path) -> PathBuf {
        home.join("tunnels.json")
    }

    pub fn load(home: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(Self::path(home)) {
            Ok(t) => serde_json::from_str(&t).map_err(|e| format!("tunnels.json : {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("tunnels.json : {e}")),
        }
    }

    pub fn save(&self, home: &Path) -> Result<(), String> {
        std::fs::create_dir_all(home).map_err(|e| e.to_string())?;
        let tmp = home.join("tunnels.json.tmp");
        std::fs::write(
            &tmp,
            serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, Self::path(home)).map_err(|e| e.to_string())
    }

    pub fn get(&self, id: &str) -> Option<&TunnelDef> {
        self.tunnels.iter().find(|t| t.id == id)
    }

    pub fn of_vm<'a>(&'a self, vm: &'a str) -> impl Iterator<Item = &'a TunnelDef> + 'a {
        self.tunnels.iter().filter(move |t| t.vm == vm)
    }

    /// Identifiant libre : 6 caractères hexadécimaux tirés de l'horloge, du pid et d'un compteur.
    pub fn new_id(&self) -> String {
        use std::hash::{BuildHasher, Hasher};
        loop {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u128(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos()),
            );
            h.write_u32(std::process::id());
            let id = format!("{:06x}", h.finish() & 0xff_ffff);
            if self.get(&id).is_none() {
                return id;
            }
        }
    }

    pub fn add(&mut self, def: TunnelDef) -> Result<(), String> {
        def.validate()?;
        if let Some(o) = self.tunnels.iter().find(|t| {
            t.vm == def.vm
                && t.nic == def.nic
                && t.port == def.port
                && t.kind.label() == def.kind.label()
                && match (&t.kind, &def.kind) {
                    (
                        TunnelKind::CloudflareNamed { hostname: a },
                        TunnelKind::CloudflareNamed { hostname: b },
                    ) => a == b,
                    (TunnelKind::TailscaleServe { .. }, TunnelKind::TailscaleServe { .. }) => {
                        t.ts_listen_port() == def.ts_listen_port()
                    }
                    (TunnelKind::CloudflareQuick, TunnelKind::CloudflareQuick) => true,
                    _ => false,
                }
        }) {
            return Err(format!(
                "un tunnel identique existe déjà ({}, identifiant {})",
                o.kind.label(),
                o.id
            ));
        }
        // Un même port côté tailnet ne peut servir deux tunnels Tailscale.
        if let (Some(lp), TunnelKind::TailscaleServe { mode, .. }) =
            (def.ts_listen_port(), &def.kind)
        {
            if let Some(o) = self.tunnels.iter().find(|t| {
                matches!(&t.kind, TunnelKind::TailscaleServe { mode: m, .. } if m == mode)
                    && t.ts_listen_port() == Some(lp)
            }) {
                return Err(format!(
                    "le port {lp} ({}) du tailnet est déjà utilisé par le tunnel {} (VM {})",
                    mode.label(),
                    o.id,
                    o.vm
                ));
            }
        }
        self.tunnels.push(def);
        Ok(())
    }

    pub fn remove(&mut self, id: &str) -> Result<TunnelDef, String> {
        let i = self
            .tunnels
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| format!("tunnel « {id} » inconnu (voir `fvctl tunnel list`)"))?;
        Ok(self.tunnels.remove(i))
    }
}

// ---- Outils installés par l'utilisateur ----------------------------------------------------------

/// Dossiers fixes où chercher (le `PATH` d'une app lancée depuis le Finder est minimal).
pub const TOOL_DIRS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];
/// Binaire de l'app Tailscale (il sert aussi de ligne de commande).
pub const TAILSCALE_APP: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";

pub fn install_hint(tool: &str) -> &'static str {
    match tool {
        CLOUDFLARED => "cloudflared n'est pas installé. Installation (Homebrew) : brew install cloudflared",
        _ => "Tailscale n'est pas installé. Installez l'app Tailscale depuis https://tailscale.com/download (la commande tailscale est alors fournie par l'app) ou, avec Homebrew : brew install tailscale",
    }
}

fn is_exe(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Cherche un outil : chemin configuré, variable d'environnement (`FV_CLOUDFLARED`,
/// `FV_TAILSCALE`), `PATH`, dossiers fixes, app Tailscale. Un chemin configuré ou imposé qui n'est
/// pas exécutable est une erreur (pas de repli silencieux sur un autre binaire).
pub fn find_tool(tool: &str, configured: Option<&str>) -> Result<PathBuf, String> {
    if let Some(c) = configured.filter(|c| !c.is_empty()) {
        let p = PathBuf::from(c);
        return if is_exe(&p) {
            Ok(p)
        } else {
            Err(format!("chemin configuré pour {tool} inutilisable : {c}"))
        };
    }
    let env = if tool == CLOUDFLARED {
        "FV_CLOUDFLARED"
    } else {
        "FV_TAILSCALE"
    };
    if let Some(c) = std::env::var_os(env).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(c);
        return if is_exe(&p) {
            Ok(p)
        } else {
            Err(format!(
                "{env} pointe vers un fichier inutilisable : {}",
                p.display()
            ))
        };
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    dirs.extend(TOOL_DIRS.iter().map(PathBuf::from));
    for d in dirs {
        let p = d.join(tool);
        if is_exe(&p) {
            return Ok(p);
        }
    }
    if tool == TAILSCALE && is_exe(Path::new(TAILSCALE_APP)) {
        return Ok(PathBuf::from(TAILSCALE_APP));
    }
    Err(install_hint(tool).to_string())
}

/// Chemin de l'outil d'après les réglages enregistrés.
pub fn find_tool_in(store: &TunnelStore, tool: &str) -> Result<PathBuf, String> {
    let c = if tool == CLOUDFLARED {
        store.tools.cloudflared.as_deref()
    } else {
        store.tools.tailscale.as_deref()
    };
    find_tool(tool, c)
}

/// Lance une commande avec délai ; renvoie (code, sortie standard, sortie d'erreur). Le processus
/// est tué passé le délai.
pub fn run_capture(
    program: &Path,
    args: &[String],
    timeout: Duration,
) -> Result<(i32, String, String), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("{} : {e}", program.display()))?;
    let drain = |s: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            if let Some(mut s) = s {
                let _ = s.by_ref().take(1 << 20).read_to_end(&mut b);
            }
            String::from_utf8_lossy(&b).into_owned()
        })
    };
    let o = drain(child.stdout.take().map(|s| Box::new(s) as _));
    let e = drain(child.stderr.take().map(|s| Box::new(s) as _));
    let t = Instant::now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(-1),
            Ok(None) if t.elapsed() > timeout => {
                kill_group(&child, libc::SIGKILL);
                let _ = child.wait();
                return Err(format!(
                    "{} : pas de réponse en {} s",
                    program.display(),
                    timeout.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(e.to_string()),
        }
    };
    Ok((
        code,
        o.join().unwrap_or_default(),
        e.join().unwrap_or_default(),
    ))
}

fn kill_group(child: &Child, sig: i32) {
    // SAFETY: le processus a été lancé en tête de son propre groupe (`process_group(0)`).
    unsafe {
        libc::kill(-(child.id() as i32), sig);
    }
}

/// Première ligne non vide, sans espaces de bord (pour les messages courts).
pub fn first_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(300)
        .collect()
}

/// Version affichable (`cloudflared --version`, `tailscale version`), meilleur effort.
pub fn tool_version(tool: &str, path: &Path) -> Option<String> {
    let args: Vec<String> = if tool == CLOUDFLARED {
        vec!["--version".into()]
    } else {
        vec!["version".into()]
    };
    let (code, out, _) = run_capture(path, &args, Duration::from_secs(5)).ok()?;
    (code == 0)
        .then(|| first_line(&out))
        .filter(|s| !s.is_empty())
}

// ---- Tailscale : état et interface ---------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleState {
    /// `Running`, `Stopped`, `NeedsLogin`…
    pub backend: String,
    /// Nom DNS du Mac sur le tailnet, sans point final (`mac.tail1234.ts.net`).
    pub dns_name: String,
    pub ips: Vec<String>,
}

impl TailscaleState {
    pub fn running(&self) -> bool {
        self.backend == "Running"
    }
}

/// Analyse la sortie de `tailscale status --json`.
pub fn parse_tailscale_status(json: &str) -> Result<TailscaleState, String> {
    let v: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| format!("tailscale status --json invalide : {e}"))?;
    let s = |p: &serde_json::Value| p.as_str().unwrap_or("").to_string();
    let me = &v["Self"];
    Ok(TailscaleState {
        backend: s(&v["BackendState"]),
        dns_name: s(&me["DNSName"]).trim_end_matches('.').to_string(),
        ips: me["TailscaleIPs"]
            .as_array()
            .map(|a| a.iter().map(s).filter(|x| !x.is_empty()).collect())
            .unwrap_or_default(),
    })
}

pub fn tailscale_state(tool: &Path) -> Result<TailscaleState, String> {
    let (code, out, err) = run_capture(
        tool,
        &["status".into(), "--json".into()],
        Duration::from_secs(10),
    )?;
    // `status --json` répond même quand le démon est arrêté (BackendState) ; un code non nul avec
    // une sortie vide est une vraie panne (démon injoignable).
    if out.trim().is_empty() {
        return Err(format!(
            "tailscale status a échoué (code {code}) : {}",
            first_line(&err)
        ));
    }
    parse_tailscale_status(&out)
}

/// Adresses IPv4 Tailscale de ce Mac (`tailscale ip -4`), si l'outil est installé et répond. Sert
/// à reconnaître l'interface Tailscale sans ambiguïté avec Cloudflare WARP.
pub fn tailscale_ips() -> Vec<Ipv4Addr> {
    let Ok(tool) = find_tool(TAILSCALE, None) else {
        return vec![];
    };
    let Ok((0, out, _)) = run_capture(&tool, &["ip".into(), "-4".into()], Duration::from_secs(3))
    else {
        return vec![];
    };
    out.lines().filter_map(|l| l.trim().parse().ok()).collect()
}

/// Plage de Cloudflare WARP (`100.96.0.0/12`), à l'intérieur du CGNAT (`100.64.0.0/10`).
pub fn in_warp_range(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (96..112).contains(&o[1])
}

pub fn in_cgnat(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (64..128).contains(&o[1])
}

// ---- Commandes -----------------------------------------------------------------------------------

/// Arguments de `cloudflared` pour un tunnel (le jeton n'y est jamais : variable d'environnement
/// `TUNNEL_TOKEN`). `target` : `hôte:port` du service.
pub fn cloudflared_args(def: &TunnelDef, target: &str) -> Vec<String> {
    let mut a: Vec<String> = vec!["tunnel".into(), "--no-autoupdate".into()];
    match &def.kind {
        TunnelKind::CloudflareQuick => {
            let scheme = if def.https_backend { "https" } else { "http" };
            a.push("--url".into());
            a.push(format!("{scheme}://{target}"));
            if def.https_backend {
                a.push("--no-tls-verify".into());
            }
        }
        _ => a.push("run".into()),
    }
    a
}

/// Arguments de `tailscale` pour publier (`off` faux) ou retirer (`off` vrai) le service.
pub fn tailscale_args(def: &TunnelDef, target: &str, off: bool) -> Vec<String> {
    let TunnelKind::TailscaleServe { mode, funnel, .. } = &def.kind else {
        return vec![];
    };
    let sub = if *funnel { "funnel" } else { "serve" };
    let lp = def.ts_listen_port().unwrap_or(def.port);
    let flag = format!("{}={lp}", mode.flag());
    if off {
        return vec![sub.into(), flag, "off".into()];
    }
    let backend = match mode {
        TsMode::Tcp => format!("tcp://{target}"),
        _ if def.https_backend => format!("https+insecure://{target}"),
        _ => format!("http://{target}"),
    };
    vec![sub.into(), "--bg".into(), flag, backend]
}

/// URL publique `https://….trycloudflare.com` dans une ligne de journal de `cloudflared` (pas le
/// `api.trycloudflare.com` des messages d'erreur).
pub fn parse_trycloudflare_url(line: &str) -> Option<String> {
    let mut rest = line;
    while let Some(i) = rest.find("https://") {
        let after = &rest[i + 8..];
        let end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))
            .unwrap_or(after.len());
        let host = &after[..end];
        if let Some(label) = host.strip_suffix(".trycloudflare.com") {
            if !label.is_empty() && label != "api" && !label.contains('.') {
                return Some(format!("https://{host}"));
            }
        }
        rest = &after[end..];
    }
    None
}

/// Ligne de `cloudflared` qui indique une connexion établie avec le réseau Cloudflare.
pub fn is_registered_line(line: &str) -> bool {
    line.contains("Registered tunnel connection")
}

/// Ligne qui rend inutile toute relance (jeton refusé ou illisible).
pub fn fatal_cloudflared_line(line: &str) -> Option<&'static str> {
    let l = line.to_ascii_lowercase();
    if l.contains("unauthorized") || l.contains("invalid tunnel secret") {
        Some("jeton refusé par Cloudflare (révoqué ou incorrect)")
    } else if l.contains("provided token is not valid")
        || l.contains("tunnel token")
            && (l.contains("invalid") || l.contains("malformed") || l.contains("decode"))
    {
        Some("jeton illisible (il doit être celui du tableau de bord Cloudflare Zero Trust)")
    } else {
        None
    }
}

// ---- Exécution -----------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// En attente d'une condition (adresse de la VM, VM démarrée).
    Waiting,
    /// Processus lancé, pas encore connecté.
    Starting,
    Connected,
    /// Échec ; le tunnel ne se relance plus seul.
    Error,
}

impl RunState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Waiting => "attente",
            Self::Starting => "démarrage",
            Self::Connected => "connecté",
            Self::Error => "erreur",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelRuntime {
    pub id: String,
    pub state: RunState,
    /// URL publique ou adresse du tailnet.
    pub url: Option<String>,
    /// Explication (cause d'une erreur, attente, relance…).
    pub detail: String,
    pub pid: Option<u32>,
    /// Relances faites depuis le lancement.
    pub restarts: u32,
    /// Cible effective (`127.0.0.1:50123` ou `192.168.1.30:80`).
    pub target: Option<String>,
    /// Début d'état (secondes Unix).
    pub since: u64,
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Vue d'une carte de VM par le démon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardView {
    Absent,
    Present {
        ip: Option<Ipv4Addr>,
        /// Réseau Pont ou Hôte seul : pas de redirection locale, on vise l'adresse de la VM.
        passive: bool,
    },
}

pub type CardLookup = Arc<dyn Fn(&str, u32) -> CardView + Send + Sync>;

#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Ready(String),
    Waiting(String),
    Fail(String),
}

/// Cible `hôte:port` du service d'un tunnel.
pub fn resolve_target(def: &TunnelDef, view: &CardView) -> Target {
    match view {
        CardView::Absent => Target::Fail(format!(
            "la VM « {} » n'est pas démarrée (carte {} non connectée)",
            def.vm,
            def.nic + 1
        )),
        CardView::Present { ip, passive: true } => match ip {
            Some(ip) => Target::Ready(format!("{ip}:{}", def.port)),
            None => Target::Waiting(
                "adresse de la VM inconnue (aucune trame IP/ARP vue encore ; ouvrez une connexion dans la VM)"
                    .into(),
            ),
        },
        CardView::Present { passive: false, .. } => match def.local_port {
            Some(p) => Target::Ready(format!("127.0.0.1:{p}")),
            None => Target::Fail(
                "pas de redirection locale pour ce tunnel (supprimez-le et recréez-le)".into(),
            ),
        },
    }
}

/// Délais de la supervision (réduits dans les tests).
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub backoff: Duration,
    pub poll: Duration,
    pub window: Duration,
    pub max_restarts: u32,
    pub kill_grace: Duration,
    /// Un tunnel rapide dont l'URL est connue mais sans « Registered » après ce délai est
    /// considéré connecté (les versions de `cloudflared` changent leurs messages).
    pub quick_settle: Duration,
    pub ts_recheck: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            backoff: Duration::from_secs(2),
            poll: Duration::from_millis(200),
            window: Duration::from_secs(600),
            max_restarts: 5,
            kill_grace: Duration::from_secs(3),
            quick_settle: Duration::from_secs(20),
            ts_recheck: Duration::from_secs(20),
        }
    }
}

impl Timing {
    pub fn fast() -> Self {
        Self {
            backoff: Duration::from_millis(40),
            poll: Duration::from_millis(15),
            window: Duration::from_secs(60),
            max_restarts: 3,
            kill_grace: Duration::from_millis(500),
            quick_settle: Duration::from_millis(400),
            ts_recheck: Duration::from_secs(3600),
        }
    }
}

pub fn log_path(home: &Path, vm: &str, id: &str) -> PathBuf {
    let safe: String = vm
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    home.join("logs")
        .join("tunnels")
        .join(format!("{safe}-{id}.log"))
}

fn pid_file(home: &Path, id: &str) -> PathBuf {
    home.join("run").join(format!("tunnel-{id}.pid"))
}
fn marker_file(home: &Path, id: &str) -> PathBuf {
    home.join("run").join(format!("tunnel-{id}.ts"))
}

/// Dernières `n` lignes d'un journal de tunnel.
pub fn tail_log(path: &Path, n: usize) -> Vec<String> {
    let Ok(t) = std::fs::read_to_string(path) else {
        return vec![];
    };
    let all: Vec<&str> = t.lines().collect();
    all[all.len().saturating_sub(n)..]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

struct LogFile {
    f: Mutex<std::fs::File>,
    secret: Option<String>,
    /// Taille au-delà de laquelle seule la seconde moitié est gardée.
    max: u64,
}

const MAX_LOG: u64 = 1 << 20;

impl LogFile {
    fn open(path: &Path, secret: Option<&str>) -> Option<Arc<Self>> {
        let _ = std::fs::create_dir_all(path.parent()?);
        // Journal borné : tronqué au-delà de 1 Mio au lancement.
        if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_LOG) {
            let _ = std::fs::remove_file(path);
        }
        let f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .open(path)
            .ok()?;
        Some(Arc::new(Self {
            max: MAX_LOG,
            f: Mutex::new(f),
            secret: secret.filter(|s| s.len() >= 6).map(String::from),
        }))
    }

    fn line(&self, tag: &str, text: &str) {
        let mut t: String = text
            .chars()
            .filter(|c| !c.is_control() || *c == '\t')
            .take(2000)
            .collect();
        if let Some(s) = &self.secret {
            t = t.replace(s.as_str(), "***");
        }
        let mut f = self.f.lock().unwrap();
        let _ = writeln!(f, "{} [{tag}] {t}", unix_now());
        // Un processus bavard tourne des semaines : la borne vaut aussi en cours d'exécution.
        let _ = trim_log(&mut f, self.max);
    }
}

/// Au-delà de `max` octets, ne garde que les dernières lignes (la moitié de `max`).
fn trim_log(f: &mut std::fs::File, max: u64) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let len = f.metadata()?.len();
    if len <= max {
        return Ok(());
    }
    f.seek(SeekFrom::Start(len - max / 2))?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail)?;
    let start = tail.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
    f.set_len(0)?;
    // Mode ajout : l'écriture repart du début du fichier vidé.
    f.write_all(&tail[start..])
}

struct Rt {
    state: RunState,
    url: Option<String>,
    detail: String,
    pid: Option<u32>,
    restarts: u32,
    target: Option<String>,
    since: u64,
    /// Cause d'un échec définitif repérée dans la sortie du processus.
    fatal: Option<String>,
    last_error: Option<String>,
    registered: bool,
}

struct Runner {
    def: TunnelDef,
    rt: Mutex<Rt>,
    stop: AtomicBool,
    token: Option<String>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Runner {
    fn set(&self, state: RunState, detail: impl Into<String>) {
        let mut r = self.rt.lock().unwrap();
        if r.state != state {
            r.since = unix_now();
        }
        r.state = state;
        r.detail = detail.into();
    }

    fn snapshot(&self) -> TunnelRuntime {
        let r = self.rt.lock().unwrap();
        TunnelRuntime {
            id: self.def.id.clone(),
            state: r.state,
            url: r.url.clone(),
            detail: r.detail.clone(),
            pid: r.pid,
            restarts: r.restarts,
            target: r.target.clone(),
            since: r.since,
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Dort `d` par petits pas ; `false` si l'arrêt est demandé.
    fn nap(&self, d: Duration, step: Duration) -> bool {
        let t = Instant::now();
        while t.elapsed() < d {
            if self.stopped() {
                return false;
            }
            std::thread::sleep(step.min(d));
        }
        !self.stopped()
    }
}

/// Supervise les tunnels de toutes les VM. Vit dans `fv-netd`.
pub struct TunnelHub {
    home: PathBuf,
    runners: Mutex<HashMap<String, Arc<Runner>>>,
    lookup: Mutex<Option<CardLookup>>,
    timing: Timing,
    /// Tunnels nommés « toujours » dont le jeton manque (démon redémarré) : un client le renvoie.
    pending_tokens: Mutex<HashSet<String>>,
}

impl TunnelHub {
    pub fn new(home: &Path) -> Arc<Self> {
        Self::with_timing(home, Timing::default())
    }

    pub fn with_timing(home: &Path, timing: Timing) -> Arc<Self> {
        Arc::new(Self {
            home: home.to_path_buf(),
            runners: Mutex::new(HashMap::new()),
            lookup: Mutex::new(None),
            timing,
            pending_tokens: Mutex::new(HashSet::new()),
        })
    }

    pub fn set_lookup(&self, l: CardLookup) {
        *self.lookup.lock().unwrap() = Some(l);
    }

    fn view(&self, vm: &str, nic: u32) -> CardView {
        self.lookup
            .lock()
            .unwrap()
            .as_ref()
            .map_or(CardView::Absent, |l| l(vm, nic))
    }

    /// Tue les `cloudflared` d'un démon précédent mort sans les arrêter, et retire les publications
    /// `tailscale serve` qu'il avait faites (marqueurs `run/tunnel-<id>.ts`).
    pub fn reap_stale(&self) {
        let Ok(rd) = std::fs::read_dir(self.home.join("run")) else {
            return;
        };
        let store = TunnelStore::load(&self.home).unwrap_or_default();
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_prefix("tunnel-") else {
                continue;
            };
            if let Some(id) = id.strip_suffix(".pid") {
                let txt = std::fs::read_to_string(e.path()).unwrap_or_default();
                let mut it = txt.split_whitespace();
                if let (Some(pid), Some(exe)) =
                    (it.next().and_then(|p| p.parse::<i32>().ok()), it.next())
                {
                    if process_args(pid).is_some_and(|a| {
                        a.split_whitespace()
                            .any(|w| w.rsplit('/').next() == Some(exe))
                    }) {
                        // SAFETY: groupe créé par ce démon (process_group(0)), nom vérifié.
                        unsafe {
                            libc::kill(-pid, libc::SIGTERM);
                        }
                        crate::daemon::log_msg(&format!(
                            "tunnel {id} : processus {exe} {pid} orphelin arrêté"
                        ));
                    }
                }
                let _ = std::fs::remove_file(e.path());
            } else if let Some(id) = id.strip_suffix(".ts") {
                if let Some(def) = store.get(id) {
                    if let Ok(tool) = find_tool_in(&store, TAILSCALE) {
                        let args = tailscale_args(def, "", true);
                        let _ = run_capture(&tool, &args, Duration::from_secs(10));
                        crate::daemon::log_msg(&format!(
                            "tunnel {id} : publication Tailscale orpheline retirée"
                        ));
                    }
                }
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    /// La VM `vm` vient de démarrer : lance ses tunnels « toujours ». `tokens` : jetons des
    /// tunnels nommés (lus au Trousseau par l'appelant).
    pub fn vm_up(self: &Arc<Self>, vm: &str, tokens: &HashMap<String, String>) {
        let Ok(store) = TunnelStore::load(&self.home) else {
            return;
        };
        for def in store.of_vm(vm).filter(|d| d.autostart) {
            let tok = tokens.get(&def.id).cloned();
            let named = matches!(def.kind, TunnelKind::CloudflareNamed { .. });
            let missing = named && tok.is_none();
            match self.start_def(&store, def.clone(), tok) {
                Ok(()) => {
                    self.pending_tokens.lock().unwrap().remove(&def.id);
                }
                Err(e) => {
                    if missing {
                        self.pending_tokens.lock().unwrap().insert(def.id.clone());
                    }
                    crate::daemon::log_msg(&format!("tunnel {} : {e}", def.id));
                }
            }
        }
    }

    /// La VM s'est arrêtée : arrête tous ses tunnels.
    pub fn vm_down(&self, vm: &str) {
        if let Ok(store) = TunnelStore::load(&self.home) {
            let mut p = self.pending_tokens.lock().unwrap();
            for d in store.of_vm(vm) {
                p.remove(&d.id);
            }
        }
        let list: Vec<Arc<Runner>> = self
            .runners
            .lock()
            .unwrap()
            .values()
            .filter(|r| r.def.vm == vm)
            .cloned()
            .collect();
        for r in &list {
            r.stop.store(true, Ordering::Relaxed);
        }
        for r in &list {
            self.finish(r);
        }
    }

    pub fn start(self: &Arc<Self>, id: &str, token: Option<String>) -> Result<(), String> {
        let store = TunnelStore::load(&self.home)?;
        let def = store
            .get(id)
            .cloned()
            .ok_or_else(|| format!("tunnel « {id} » inconnu"))?;
        if let CardView::Absent = self.view(&def.vm, def.nic) {
            return Err(format!(
                "la VM « {} » n'est pas démarrée (un tunnel ne tourne que pendant que la VM tourne)",
                def.vm
            ));
        }
        let id = def.id.clone();
        let r = self.start_def(&store, def, token);
        if r.is_ok() {
            self.pending_tokens.lock().unwrap().remove(&id);
        }
        r
    }

    /// Tunnels nommés qui attendent leur jeton (VM en marche, tunnel défini et non lancé).
    pub fn pending_token_ids(&self) -> Vec<String> {
        let running: HashSet<String> = self.runners.lock().unwrap().keys().cloned().collect();
        let store = TunnelStore::load(&self.home).unwrap_or_default();
        let mut pending = self.pending_tokens.lock().unwrap();
        // Un tunnel supprimé de `tunnels.json` n'attend plus rien.
        pending.retain(|id| store.get(id).is_some());
        let mut v: Vec<String> = pending
            .iter()
            .filter(|id| !running.contains(*id))
            .cloned()
            .collect();
        v.sort();
        v
    }

    fn start_def(
        self: &Arc<Self>,
        store: &TunnelStore,
        def: TunnelDef,
        token: Option<String>,
    ) -> Result<(), String> {
        // Un tunnel déjà lancé (même en erreur) est d'abord arrêté.
        if let Some(old) = self.runners.lock().unwrap().get(&def.id).cloned() {
            if matches!(
                old.rt.lock().unwrap().state,
                RunState::Starting | RunState::Connected | RunState::Waiting
            ) {
                return Err("ce tunnel est déjà lancé".into());
            }
            old.stop.store(true, Ordering::Relaxed);
            self.finish(&old);
        }
        def.validate()?;
        if matches!(def.kind, TunnelKind::CloudflareNamed { .. }) && token.is_none() {
            return Err(
                "jeton du tunnel absent du Trousseau (fvctl tunnel set-token <id>, ou rajoutez le tunnel)"
                    .into(),
            );
        }
        let tool = find_tool_in(store, def.kind.tool())?;
        let r = Arc::new(Runner {
            def: def.clone(),
            rt: Mutex::new(Rt {
                state: RunState::Waiting,
                url: None,
                detail: "démarrage…".into(),
                pid: None,
                restarts: 0,
                target: None,
                since: unix_now(),
                fatal: None,
                last_error: None,
                registered: false,
            }),
            stop: AtomicBool::new(false),
            token,
            thread: Mutex::new(None),
        });
        let hub = self.clone();
        let r2 = r.clone();
        let h = std::thread::Builder::new()
            .name(format!("tunnel-{}", def.id))
            .spawn(move || {
                if r2.def.kind.is_cloudflare() {
                    hub.run_cloudflare(&r2, &tool);
                } else {
                    hub.run_tailscale(&r2, &tool);
                }
            })
            .map_err(|e| e.to_string())?;
        *r.thread.lock().unwrap() = Some(h);
        self.runners.lock().unwrap().insert(def.id.clone(), r);
        Ok(())
    }

    fn finish(&self, r: &Arc<Runner>) {
        if let Some(h) = r.thread.lock().unwrap().take() {
            let _ = h.join();
        }
        let mut m = self.runners.lock().unwrap();
        if m.get(&r.def.id).is_some_and(|x| Arc::ptr_eq(x, r)) {
            m.remove(&r.def.id);
        }
    }

    pub fn stop(&self, id: &str) -> Result<(), String> {
        self.pending_tokens.lock().unwrap().remove(id);
        let r = self.runners.lock().unwrap().get(id).cloned();
        match r {
            Some(r) => {
                r.stop.store(true, Ordering::Relaxed);
                self.finish(&r);
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Arrête les tunnels qui ne figurent plus dans `tunnels.json`.
    pub fn sync(&self) {
        let store = TunnelStore::load(&self.home).unwrap_or_default();
        let gone: Vec<String> = self
            .runners
            .lock()
            .unwrap()
            .keys()
            .filter(|id| store.get(id).is_none())
            .cloned()
            .collect();
        for id in gone {
            let _ = self.stop(&id);
        }
    }

    pub fn statuses(&self) -> Vec<TunnelRuntime> {
        let mut v: Vec<TunnelRuntime> = self
            .runners
            .lock()
            .unwrap()
            .values()
            .map(|r| r.snapshot())
            .collect();
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v
    }

    pub fn shutdown(&self) {
        let list: Vec<Arc<Runner>> = self.runners.lock().unwrap().values().cloned().collect();
        for r in &list {
            r.stop.store(true, Ordering::Relaxed);
        }
        for r in &list {
            self.finish(r);
        }
    }

    fn open_log(&self, r: &Runner) -> Option<Arc<LogFile>> {
        LogFile::open(
            &log_path(&self.home, &r.def.vm, &r.def.id),
            r.token.as_deref(),
        )
    }

    /// Attend que la cible soit connue (adresse de la VM) ; `None` : arrêt ou échec (état posé).
    fn wait_target(&self, r: &Runner, log: &Option<Arc<LogFile>>) -> Option<String> {
        loop {
            if r.stopped() {
                return None;
            }
            match resolve_target(&r.def, &self.view(&r.def.vm, r.def.nic)) {
                Target::Ready(t) => {
                    r.rt.lock().unwrap().target = Some(t.clone());
                    return Some(t);
                }
                Target::Waiting(why) => {
                    r.set(RunState::Waiting, why);
                    if !r.nap(self.timing.poll * 5, self.timing.poll) {
                        return None;
                    }
                }
                Target::Fail(why) => {
                    if let Some(l) = log {
                        l.line("ferrovisor", &why);
                    }
                    r.set(RunState::Error, why);
                    return None;
                }
            }
        }
    }

    fn run_cloudflare(&self, r: &Arc<Runner>, tool: &Path) {
        let log = self.open_log(r);
        let exe = tool
            .file_name()
            .map_or_else(|| CLOUDFLARED.into(), |n| n.to_string_lossy().into_owned());
        let mut starts: Vec<Instant> = Vec::new();
        let named_url = match &r.def.kind {
            TunnelKind::CloudflareNamed { hostname } => Some(format!("https://{hostname}")),
            _ => None,
        };
        loop {
            let Some(target) = self.wait_target(r, &log) else {
                return;
            };
            let args = cloudflared_args(&r.def, &target);
            let mut cmd = Command::new(tool);
            cmd.args(&args)
                .env_remove("TUNNEL_TOKEN")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .process_group(0);
            if let Some(t) = &r.token {
                // Jamais en argument (visible dans `ps`) : variable d'environnement du processus.
                cmd.env("TUNNEL_TOKEN", t);
            }
            if let Some(l) = &log {
                l.line(
                    "ferrovisor",
                    &format!("lancement : {} {}", tool.display(), args.join(" ")),
                );
            }
            {
                let mut rt = r.rt.lock().unwrap();
                rt.url = named_url.clone();
                rt.registered = false;
                rt.last_error = None;
            }
            r.set(RunState::Starting, "connexion à Cloudflare…");
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    r.set(RunState::Error, format!("{} : {e}", tool.display()));
                    return;
                }
            };
            let pid = child.id();
            r.rt.lock().unwrap().pid = Some(pid);
            let _ = std::fs::create_dir_all(self.home.join("run"));
            let _ = std::fs::write(pid_file(&self.home, &r.def.id), format!("{pid} {exe}\n"));
            let started = Instant::now();
            let mut readers = Vec::new();
            for s in [
                child
                    .stdout
                    .take()
                    .map(|s| Box::new(s) as Box<dyn Read + Send>),
                child
                    .stderr
                    .take()
                    .map(|s| Box::new(s) as Box<dyn Read + Send>),
            ]
            .into_iter()
            .flatten()
            {
                let r2 = r.clone();
                let l2 = log.clone();
                readers.push(std::thread::spawn(move || {
                    for line in BufReader::new(s).lines().map_while(Result::ok) {
                        handle_cloudflared_line(&r2, &l2, &line);
                    }
                }));
            }
            // Surveillance du processus.
            let exit = loop {
                if r.stopped() {
                    terminate(&mut child, self.timing.kill_grace);
                    break None;
                }
                if let Some(why) = r.rt.lock().unwrap().fatal.clone() {
                    if let Some(l) = &log {
                        l.line("ferrovisor", &format!("arrêt : {why}"));
                    }
                    terminate(&mut child, self.timing.kill_grace);
                    break Some(Err(why));
                }
                {
                    // Tunnel rapide : URL connue et processus stable = connecté.
                    let mut rt = r.rt.lock().unwrap();
                    if rt.state == RunState::Starting
                        && rt.url.is_some()
                        && named_url.is_none()
                        && (rt.registered || started.elapsed() > self.timing.quick_settle)
                    {
                        rt.state = RunState::Connected;
                        rt.since = unix_now();
                        rt.detail = String::new();
                    }
                }
                match child.try_wait() {
                    Ok(Some(st)) => break Some(Ok(st.code().unwrap_or(-1))),
                    Ok(None) => std::thread::sleep(self.timing.poll),
                    Err(e) => break Some(Err(e.to_string())),
                }
            };
            for h in readers {
                let _ = h.join();
            }
            let _ = std::fs::remove_file(pid_file(&self.home, &r.def.id));
            r.rt.lock().unwrap().pid = None;
            let Some(exit) = exit else {
                if let Some(l) = &log {
                    l.line("ferrovisor", "tunnel arrêté");
                }
                return;
            };
            let why = match exit {
                Err(w) => {
                    r.set(RunState::Error, w);
                    return;
                }
                Ok(code) => {
                    let last = r.rt.lock().unwrap().last_error.clone();
                    match last {
                        Some(e) => format!("cloudflared s'est arrêté (code {code}) : {e}"),
                        None => format!("cloudflared s'est arrêté (code {code})"),
                    }
                }
            };
            if let Some(l) = &log {
                l.line("ferrovisor", &why);
            }
            // Relance, avec une limite : MAX relances par fenêtre glissante.
            starts.push(Instant::now());
            starts.retain(|t| t.elapsed() < self.timing.window);
            if starts.len() as u32 > self.timing.max_restarts {
                r.set(
                    RunState::Error,
                    format!(
                        "{why} ; abandon après {} relances en {} min",
                        self.timing.max_restarts,
                        self.timing.window.as_secs().div_ceil(60)
                    ),
                );
                return;
            }
            let n = {
                let mut rt = r.rt.lock().unwrap();
                rt.restarts += 1;
                rt.url = named_url.clone();
                rt.restarts
            };
            let wait = self.timing.backoff * (1 << (starts.len() - 1).min(4) as u32);
            r.set(
                RunState::Starting,
                format!("{why} ; relance {n} dans {} s", wait.as_secs().max(1)),
            );
            if !r.nap(wait, self.timing.poll) {
                return;
            }
        }
    }

    fn run_tailscale(&self, r: &Arc<Runner>, tool: &Path) {
        let log = self.open_log(r);
        let say = |t: &str| {
            if let Some(l) = &log {
                l.line("ferrovisor", t);
            }
        };
        let Some(target) = self.wait_target(r, &log) else {
            return;
        };
        r.set(RunState::Starting, "vérification de Tailscale…");
        let state = match tailscale_state(tool) {
            Ok(s) if s.running() => s,
            Ok(s) => {
                let why = format!(
                    "Tailscale n'est pas connecté (état : {}) : ouvrez l'app Tailscale et connectez-vous",
                    if s.backend.is_empty() { "inconnu" } else { &s.backend }
                );
                say(&why);
                r.set(RunState::Error, why);
                return;
            }
            Err(e) => {
                say(&e);
                r.set(RunState::Error, e);
                return;
            }
        };
        let args = tailscale_args(&r.def, &target, false);
        say(&format!(
            "lancement : {} {}",
            tool.display(),
            args.join(" ")
        ));
        match run_capture(tool, &args, Duration::from_secs(20)) {
            Ok((0, out, err)) => {
                say(&format!("{}{}", first_line(&out), first_line(&err)));
            }
            Ok((code, out, err)) => {
                let why = format!(
                    "tailscale a refusé la publication (code {code}) : {}",
                    first_line(&format!("{err}\n{out}"))
                );
                say(&why);
                r.set(RunState::Error, why);
                return;
            }
            Err(e) => {
                say(&e);
                r.set(RunState::Error, e);
                return;
            }
        }
        let _ = std::fs::create_dir_all(self.home.join("run"));
        let _ = std::fs::write(marker_file(&self.home, &r.def.id), b"1\n");
        let url = tailscale_url(&r.def, &state);
        {
            let mut rt = r.rt.lock().unwrap();
            rt.url = Some(url);
        }
        r.set(RunState::Connected, String::new());
        // Surveillance légère : Tailscale reste-t-il connecté ?
        let mut last = Instant::now();
        while r.nap(self.timing.poll, self.timing.poll) {
            if last.elapsed() < self.timing.ts_recheck {
                continue;
            }
            last = Instant::now();
            match tailscale_state(tool) {
                Ok(s) if s.running() => {
                    if r.rt.lock().unwrap().state == RunState::Error {
                        r.set(RunState::Connected, String::new());
                    }
                }
                Ok(s) => r.set(
                    RunState::Error,
                    format!("Tailscale n'est plus connecté (état : {})", s.backend),
                ),
                Err(e) => r.set(RunState::Error, e),
            }
        }
        // Arrêt : retire la publication.
        let off = tailscale_args(&r.def, &target, true);
        say(&format!("retrait : {} {}", tool.display(), off.join(" ")));
        match run_capture(tool, &off, Duration::from_secs(20)) {
            Ok((0, ..)) => {
                let _ = std::fs::remove_file(marker_file(&self.home, &r.def.id));
            }
            Ok((c, o, e)) => say(&format!(
                "retrait en échec (code {c}) : {}",
                first_line(&format!("{e}\n{o}"))
            )),
            Err(e) => say(&format!("retrait en échec : {e}")),
        }
    }
}

/// Adresse sous laquelle le service est joignable sur le tailnet (ou Internet pour Funnel).
pub fn tailscale_url(def: &TunnelDef, st: &TailscaleState) -> String {
    let host = if st.dns_name.is_empty() {
        st.ips.first().cloned().unwrap_or_default()
    } else {
        st.dns_name.clone()
    };
    let lp = def.ts_listen_port().unwrap_or(def.port);
    match &def.kind {
        TunnelKind::TailscaleServe {
            mode: TsMode::Tcp, ..
        } => format!("{host}:{lp}"),
        TunnelKind::TailscaleServe {
            mode: TsMode::Https,
            ..
        } => {
            if lp == 443 {
                format!("https://{host}")
            } else {
                format!("https://{host}:{lp}")
            }
        }
        _ => {
            if lp == 80 {
                format!("http://{host}")
            } else {
                format!("http://{host}:{lp}")
            }
        }
    }
}

fn handle_cloudflared_line(r: &Runner, log: &Option<Arc<LogFile>>, line: &str) {
    if let Some(l) = log {
        l.line("cloudflared", line);
    }
    let mut rt = r.rt.lock().unwrap();
    if matches!(r.def.kind, TunnelKind::CloudflareQuick) && rt.url.is_none() {
        if let Some(u) = parse_trycloudflare_url(line) {
            rt.url = Some(u);
        }
    }
    if is_registered_line(line) {
        rt.registered = true;
        // Nommé : connecté dès la première connexion enregistrée. Rapide : dès que l'URL est
        // connue (la supervision fait le passage).
        if matches!(r.def.kind, TunnelKind::CloudflareNamed { .. })
            && rt.state == RunState::Starting
        {
            rt.state = RunState::Connected;
            rt.since = unix_now();
            rt.detail = String::new();
        }
    }
    if line.contains(" ERR ") || line.contains("ERROR") {
        rt.last_error = Some(first_line(line.split(" ERR ").last().unwrap_or(line)));
    }
    if let Some(f) = fatal_cloudflared_line(line) {
        rt.fatal = Some(f.to_string());
    }
}

/// Arrête proprement (TERM sur le groupe), puis tue après le délai de grâce.
fn terminate(child: &mut Child, grace: Duration) {
    kill_group(child, libc::SIGTERM);
    let t = Instant::now();
    while t.elapsed() < grace {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    kill_group(child, libc::SIGKILL);
    let _ = child.wait();
}

/// Ligne de commande d'un processus (`sysctl kern.procargs2`), pour ne tuer que ce qu'on a
/// lancé : l'outil (`cloudflared`) doit y figurer, que ce soit un binaire ou un script.
fn process_args(pid: i32) -> Option<String> {
    fv_macos::proc::process_args(pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn def(kind: TunnelKind) -> TunnelDef {
        TunnelDef {
            id: "a1b2c3".into(),
            vm: "web".into(),
            nic: 0,
            kind,
            port: 8080,
            https_backend: false,
            autostart: true,
            local_port: Some(51234),
        }
    }

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn wait(mut f: impl FnMut() -> bool) -> bool {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(8) {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn url_trycloudflare() {
        assert_eq!(
            parse_trycloudflare_url("2026 INF |  https://random-words-here.trycloudflare.com  |"),
            Some("https://random-words-here.trycloudflare.com".into())
        );
        assert_eq!(
            parse_trycloudflare_url("ERR failed https://api.trycloudflare.com/tunnel: EOF"),
            None
        );
        assert_eq!(parse_trycloudflare_url("https://exemple.fr x"), None);
        assert_eq!(
            parse_trycloudflare_url("https://a.b.trycloudflare.com"),
            None
        );
        // L'adresse d'API précède l'URL utile dans une même ligne.
        assert_eq!(
            parse_trycloudflare_url(
                "https://api.trycloudflare.com puis https://ab-cd.trycloudflare.com/"
            ),
            Some("https://ab-cd.trycloudflare.com".into())
        );
    }

    #[test]
    fn arguments_sans_jeton() {
        let q = def(TunnelKind::CloudflareQuick);
        assert_eq!(
            cloudflared_args(&q, "127.0.0.1:51234"),
            [
                "tunnel",
                "--no-autoupdate",
                "--url",
                "http://127.0.0.1:51234"
            ]
        );
        let mut s = q.clone();
        s.https_backend = true;
        assert_eq!(
            cloudflared_args(&s, "10.0.0.5:443"),
            [
                "tunnel",
                "--no-autoupdate",
                "--url",
                "https://10.0.0.5:443",
                "--no-tls-verify"
            ]
        );
        let n = def(TunnelKind::CloudflareNamed {
            hostname: "app.exemple.fr".into(),
        });
        let a = cloudflared_args(&n, "127.0.0.1:51234");
        assert_eq!(a, ["tunnel", "--no-autoupdate", "run"]);
        assert!(!a.iter().any(|x| x.contains("token")));
    }

    #[test]
    fn arguments_tailscale() {
        let tcp = def(TunnelKind::TailscaleServe {
            mode: TsMode::Tcp,
            listen_port: None,
            funnel: false,
        });
        assert_eq!(
            tailscale_args(&tcp, "127.0.0.1:51234", false),
            ["serve", "--bg", "--tcp=8080", "tcp://127.0.0.1:51234"]
        );
        assert_eq!(
            tailscale_args(&tcp, "", true),
            ["serve", "--tcp=8080", "off"]
        );
        let web = def(TunnelKind::TailscaleServe {
            mode: TsMode::Https,
            listen_port: Some(8443),
            funnel: false,
        });
        assert_eq!(
            tailscale_args(&web, "127.0.0.1:51234", false),
            ["serve", "--bg", "--https=8443", "http://127.0.0.1:51234"]
        );
        let fun = def(TunnelKind::TailscaleServe {
            mode: TsMode::Https,
            listen_port: None,
            funnel: true,
        });
        assert_eq!(
            tailscale_args(&fun, "127.0.0.1:51234", false),
            ["funnel", "--bg", "--https=443", "http://127.0.0.1:51234"]
        );
        assert_eq!(
            tailscale_args(&fun, "", true),
            ["funnel", "--https=443", "off"]
        );
        assert_eq!(
            tailscale_url(
                &fun,
                &TailscaleState {
                    backend: "Running".into(),
                    dns_name: "mac.tail1.ts.net".into(),
                    ips: vec![]
                }
            ),
            "https://mac.tail1.ts.net"
        );
        assert_eq!(
            tailscale_url(
                &tcp,
                &TailscaleState {
                    backend: "Running".into(),
                    dns_name: "mac.tail1.ts.net".into(),
                    ips: vec![]
                }
            ),
            "mac.tail1.ts.net:8080"
        );
    }

    #[test]
    fn validation() {
        let mut f = def(TunnelKind::TailscaleServe {
            mode: TsMode::Tcp,
            listen_port: None,
            funnel: true,
        });
        assert!(f.validate().unwrap_err().contains("HTTPS"));
        f.kind = TunnelKind::TailscaleServe {
            mode: TsMode::Https,
            listen_port: Some(8080),
            funnel: true,
        };
        assert!(f.validate().unwrap_err().contains("443"));
        assert!(def(TunnelKind::CloudflareNamed {
            hostname: "pas de point".into()
        })
        .validate()
        .is_err());
        assert!(def(TunnelKind::CloudflareNamed {
            hostname: "App.exemple.fr".into()
        })
        .validate()
        .is_err());
        assert!(def(TunnelKind::CloudflareNamed {
            hostname: "app.exemple.fr".into()
        })
        .validate()
        .is_ok());
        assert!(def(TunnelKind::CloudflareQuick)
            .warning()
            .unwrap()
            .contains("PUBLIC"));
        assert!(def(TunnelKind::TailscaleServe {
            mode: TsMode::Tcp,
            listen_port: None,
            funnel: false
        })
        .warning()
        .is_none());
    }

    #[test]
    fn magasin_json_et_doublons() {
        let d = tempfile::tempdir().unwrap();
        let mut s = TunnelStore::default();
        let q = def(TunnelKind::CloudflareQuick);
        s.add(q.clone()).unwrap();
        assert!(s.add(q.clone()).unwrap_err().contains("identique"));
        let mut t1 = def(TunnelKind::TailscaleServe {
            mode: TsMode::Tcp,
            listen_port: Some(5432),
            funnel: false,
        });
        t1.id = "000001".into();
        s.add(t1.clone()).unwrap();
        let mut t2 = t1.clone();
        t2.id = "000002".into();
        t2.vm = "autre".into();
        assert!(s.add(t2).unwrap_err().contains("5432"));
        s.tools.cloudflared = Some("/x/cloudflared".into());
        s.save(d.path()).unwrap();
        let l = TunnelStore::load(d.path()).unwrap();
        assert_eq!(l, s);
        let txt = std::fs::read_to_string(TunnelStore::path(d.path())).unwrap();
        assert!(txt.contains("\"kind\": \"cloudflare_quick\""), "{txt}");
        assert!(
            !txt.to_lowercase().contains("token"),
            "aucun secret dans le fichier"
        );
        assert!(l.get(&s.new_id()).is_none());
    }

    #[test]
    fn analyse_tailscale_status() {
        let st = parse_tailscale_status(
            r#"{"BackendState":"Running","Self":{"DNSName":"mac.tail1234.ts.net.","TailscaleIPs":["100.77.1.2","fd7a::1"]}}"#,
        )
        .unwrap();
        assert!(st.running());
        assert_eq!(st.dns_name, "mac.tail1234.ts.net");
        assert_eq!(st.ips[0], "100.77.1.2");
        let off = parse_tailscale_status(r#"{"BackendState":"NeedsLogin"}"#).unwrap();
        assert!(!off.running());
        assert!(parse_tailscale_status("pas du json").is_err());
    }

    #[test]
    fn plages_warp_et_cgnat() {
        assert!(in_warp_range("100.96.0.1".parse().unwrap()));
        assert!(in_warp_range("100.111.255.1".parse().unwrap()));
        assert!(!in_warp_range("100.112.0.1".parse().unwrap()));
        assert!(!in_warp_range("100.77.1.2".parse().unwrap()));
        assert!(in_cgnat("100.127.0.1".parse().unwrap()));
        assert!(!in_cgnat("100.128.0.1".parse().unwrap()));
    }

    #[test]
    fn detection_des_outils() {
        let d = tempfile::tempdir().unwrap();
        let bin = script(d.path(), "cloudflared", "exit 0");
        assert_eq!(
            find_tool(CLOUDFLARED, Some(bin.to_str().unwrap())).unwrap(),
            bin
        );
        let e = find_tool(CLOUDFLARED, Some("/nulle/part/cloudflared")).unwrap_err();
        assert!(e.contains("inutilisable"), "{e}");
        assert!(install_hint(CLOUDFLARED).contains("brew install cloudflared"));
        assert!(install_hint(TAILSCALE).contains("tailscale.com"));
        // Fichier non exécutable refusé.
        let p = d.path().join("mou");
        std::fs::write(&p, "x").unwrap();
        assert!(find_tool(TAILSCALE, Some(p.to_str().unwrap())).is_err());
    }

    #[test]
    fn cible_selon_le_reseau() {
        let d = def(TunnelKind::CloudflareQuick);
        assert_eq!(
            resolve_target(
                &d,
                &CardView::Present {
                    ip: None,
                    passive: false
                }
            ),
            Target::Ready("127.0.0.1:51234".into())
        );
        assert!(matches!(
            resolve_target(
                &d,
                &CardView::Present {
                    ip: None,
                    passive: true
                }
            ),
            Target::Waiting(_)
        ));
        assert_eq!(
            resolve_target(
                &d,
                &CardView::Present {
                    ip: Some("192.168.1.30".parse().unwrap()),
                    passive: true
                }
            ),
            Target::Ready("192.168.1.30:8080".into())
        );
        assert!(matches!(
            resolve_target(&d, &CardView::Absent),
            Target::Fail(_)
        ));
    }

    fn hub_with(dir: &Path, store: &TunnelStore, view: CardView) -> Arc<TunnelHub> {
        store.save(dir).unwrap();
        let h = TunnelHub::with_timing(dir, Timing::fast());
        h.set_lookup(Arc::new(move |_, _| view.clone()));
        h
    }

    const QUICK: &str = r#"d=$(dirname "$0")
echo "args: $*" >> "$d/calls.log"
echo "TOKEN=${TUNNEL_TOKEN:-absent}" >> "$d/calls.log"
echo "2026-12-17T10:00:00Z INF Requesting new quick Tunnel on trycloudflare.com..." >&2
echo "2026-12-17T10:00:01Z INF |  https://calm-fake-words.trycloudflare.com  |" >&2
echo "2026-12-17T10:00:02Z INF Registered tunnel connection connIndex=0" >&2
exec sleep 60"#;

    #[test]
    fn tunnel_rapide_url_arret_et_pid() {
        let d = tempfile::tempdir().unwrap();
        let bin = script(d.path(), "cloudflared", QUICK);
        let mut store = TunnelStore::default();
        store.tools.cloudflared = Some(bin.to_string_lossy().into());
        store.add(def(TunnelKind::CloudflareQuick)).unwrap();
        let hub = hub_with(
            d.path(),
            &store,
            CardView::Present {
                ip: None,
                passive: false,
            },
        );
        hub.start("a1b2c3", None).unwrap();
        assert!(
            wait(|| hub
                .statuses()
                .first()
                .is_some_and(|s| s.state == RunState::Connected)),
            "{:?}",
            hub.statuses()
        );
        let s = &hub.statuses()[0];
        assert_eq!(
            s.url.as_deref(),
            Some("https://calm-fake-words.trycloudflare.com")
        );
        assert_eq!(s.target.as_deref(), Some("127.0.0.1:51234"));
        let pid = s.pid.unwrap() as i32;
        let calls = std::fs::read_to_string(d.path().join("calls.log")).unwrap();
        assert!(
            calls.contains("args: tunnel --no-autoupdate --url http://127.0.0.1:51234"),
            "{calls}"
        );
        assert!(calls.contains("TOKEN=absent"));
        assert!(hub.start("a1b2c3", None).unwrap_err().contains("déjà"));
        let log = std::fs::read_to_string(log_path(d.path(), "web", "a1b2c3")).unwrap();
        assert!(log.contains("calm-fake-words"));
        hub.stop("a1b2c3").unwrap();
        assert!(hub.statuses().is_empty());
        // Le processus a bien disparu.
        assert!(
            wait(|| unsafe { libc::kill(pid, 0) } != 0),
            "processus encore vivant"
        );
        assert!(!pid_file(d.path(), "a1b2c3").exists());
    }

    #[test]
    fn tunnel_nomme_jeton_en_environnement_et_masque_au_journal() {
        let d = tempfile::tempdir().unwrap();
        let bin = script(
            d.path(),
            "cloudflared",
            r#"d=$(dirname "$0")
echo "args: $*" >> "$d/calls.log"
echo "TOKEN=${TUNNEL_TOKEN:-absent}" >> "$d/calls.log"
echo "INF Starting with token ${TUNNEL_TOKEN}" >&2
echo "INF Registered tunnel connection connIndex=0" >&2
exec sleep 60"#,
        );
        let mut store = TunnelStore::default();
        store.tools.cloudflared = Some(bin.to_string_lossy().into());
        let mut n = def(TunnelKind::CloudflareNamed {
            hostname: "app.exemple.fr".into(),
        });
        n.local_port = Some(40000);
        store.add(n).unwrap();
        let hub = hub_with(
            d.path(),
            &store,
            CardView::Present {
                ip: None,
                passive: false,
            },
        );
        assert!(hub.start("a1b2c3", None).unwrap_err().contains("jeton"));
        hub.start("a1b2c3", Some("eyJhIjoiU0VDUkVUSkVUT04ifQ==".into()))
            .unwrap();
        assert!(
            wait(|| hub
                .statuses()
                .first()
                .is_some_and(|s| s.state == RunState::Connected)),
            "{:?}",
            hub.statuses()
        );
        assert_eq!(
            hub.statuses()[0].url.as_deref(),
            Some("https://app.exemple.fr")
        );
        let calls = std::fs::read_to_string(d.path().join("calls.log")).unwrap();
        assert!(
            calls.contains("args: tunnel --no-autoupdate run\n"),
            "{calls}"
        );
        assert!(
            !calls.lines().next().unwrap().contains("eyJ"),
            "jamais en argument"
        );
        assert!(
            calls.contains("TOKEN=eyJhIjoiU0VDUkVUSkVUT04ifQ=="),
            "variable d'environnement"
        );
        let log = std::fs::read_to_string(log_path(d.path(), "web", "a1b2c3")).unwrap();
        assert!(
            !log.contains("eyJhIjoi"),
            "jeton masqué dans le journal : {log}"
        );
        assert!(log.contains("***"));
        hub.shutdown();
    }

    #[test]
    fn relance_limitee_puis_erreur() {
        let d = tempfile::tempdir().unwrap();
        let bin = script(
            d.path(),
            "cloudflared",
            r#"d=$(dirname "$0")
echo run >> "$d/runs.log"
echo "2026 ERR Failed to dial edge: boom" >&2
exit 1"#,
        );
        let mut store = TunnelStore::default();
        store.tools.cloudflared = Some(bin.to_string_lossy().into());
        store.add(def(TunnelKind::CloudflareQuick)).unwrap();
        let hub = hub_with(
            d.path(),
            &store,
            CardView::Present {
                ip: None,
                passive: false,
            },
        );
        hub.start("a1b2c3", None).unwrap();
        assert!(
            wait(|| hub
                .statuses()
                .first()
                .is_some_and(|s| s.state == RunState::Error)),
            "{:?}",
            hub.statuses()
        );
        let s = &hub.statuses()[0];
        assert!(s.detail.contains("abandon"), "{}", s.detail);
        assert!(s.detail.contains("boom"), "{}", s.detail);
        let runs = std::fs::read_to_string(d.path().join("runs.log"))
            .unwrap()
            .lines()
            .count();
        assert_eq!(runs, 4, "1 lancement + 3 relances");
        assert_eq!(s.restarts, 3);
        hub.shutdown();
    }

    #[test]
    fn processus_qui_meurt_est_relance() {
        let d = tempfile::tempdir().unwrap();
        let bin = script(
            d.path(),
            "cloudflared",
            r#"d=$(dirname "$0")
n=$(cat "$d/n" 2>/dev/null || echo 0)
echo $((n+1)) > "$d/n"
echo "INF https://run$n-aaa.trycloudflare.com" >&2
echo "INF Registered tunnel connection" >&2
if [ "$n" = 0 ]; then sleep 0.3; exit 2; fi
exec sleep 60"#,
        );
        let mut store = TunnelStore::default();
        store.tools.cloudflared = Some(bin.to_string_lossy().into());
        store.add(def(TunnelKind::CloudflareQuick)).unwrap();
        let hub = hub_with(
            d.path(),
            &store,
            CardView::Present {
                ip: None,
                passive: false,
            },
        );
        hub.start("a1b2c3", None).unwrap();
        assert!(
            wait(|| hub
                .statuses()
                .first()
                .is_some_and(|s| s.state == RunState::Connected
                    && s.restarts == 1
                    && s.url.as_deref() == Some("https://run1-aaa.trycloudflare.com"))),
            "{:?}",
            hub.statuses()
        );
        hub.shutdown();
    }

    #[test]
    fn jeton_refuse_ne_relance_pas() {
        let d = tempfile::tempdir().unwrap();
        let bin = script(
            d.path(),
            "cloudflared",
            r#"d=$(dirname "$0")
echo run >> "$d/runs.log"
echo "2026 ERR Unauthorized: Invalid tunnel secret" >&2
exec sleep 60"#,
        );
        let mut store = TunnelStore::default();
        store.tools.cloudflared = Some(bin.to_string_lossy().into());
        store
            .add(def(TunnelKind::CloudflareNamed {
                hostname: "app.exemple.fr".into(),
            }))
            .unwrap();
        let hub = hub_with(
            d.path(),
            &store,
            CardView::Present {
                ip: None,
                passive: false,
            },
        );
        hub.start("a1b2c3", Some("jeton-de-test-123".into()))
            .unwrap();
        assert!(wait(|| hub
            .statuses()
            .first()
            .is_some_and(|s| s.state == RunState::Error)));
        assert!(hub.statuses()[0].detail.contains("jeton refusé"));
        assert_eq!(
            std::fs::read_to_string(d.path().join("runs.log"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        hub.shutdown();
    }

    #[test]
    fn pont_attend_l_adresse_de_la_vm() {
        let d = tempfile::tempdir().unwrap();
        let bin = script(d.path(), "cloudflared", QUICK);
        let mut store = TunnelStore::default();
        store.tools.cloudflared = Some(bin.to_string_lossy().into());
        let mut q = def(TunnelKind::CloudflareQuick);
        q.local_port = None;
        store.add(q).unwrap();
        store.save(d.path()).unwrap();
        let ip: Arc<Mutex<Option<Ipv4Addr>>> = Arc::new(Mutex::new(None));
        let ip2 = ip.clone();
        let hub = TunnelHub::with_timing(d.path(), Timing::fast());
        hub.set_lookup(Arc::new(move |_, _| CardView::Present {
            ip: *ip2.lock().unwrap(),
            passive: true,
        }));
        hub.start("a1b2c3", None).unwrap();
        assert!(wait(|| hub.statuses().first().is_some_and(|s| s.state
            == RunState::Waiting
            && s.detail.contains("adresse"))));
        *ip.lock().unwrap() = Some("192.168.1.30".parse().unwrap());
        assert!(wait(|| hub
            .statuses()
            .first()
            .is_some_and(|s| s.state == RunState::Connected)));
        let calls = std::fs::read_to_string(d.path().join("calls.log")).unwrap();
        assert!(calls.contains("--url http://192.168.1.30:8080"), "{calls}");
        hub.shutdown();
    }

    #[test]
    fn vm_down_arrete_les_tunnels_et_vm_up_lance_les_toujours() {
        let d = tempfile::tempdir().unwrap();
        let bin = script(d.path(), "cloudflared", QUICK);
        let mut store = TunnelStore::default();
        store.tools.cloudflared = Some(bin.to_string_lossy().into());
        let mut a = def(TunnelKind::CloudflareQuick);
        a.id = "000001".into();
        let mut b = a.clone();
        b.id = "000002".into();
        b.port = 9090;
        b.autostart = false;
        store.add(a).unwrap();
        store.add(b).unwrap();
        let hub = hub_with(
            d.path(),
            &store,
            CardView::Present {
                ip: None,
                passive: false,
            },
        );
        hub.vm_up("web", &HashMap::new());
        assert!(wait(
            || hub.statuses().len() == 1 && hub.statuses()[0].state == RunState::Connected
        ));
        assert_eq!(
            hub.statuses()[0].id,
            "000001",
            "« à la demande » ne démarre pas seul"
        );
        hub.start("000002", None).unwrap();
        assert_eq!(hub.statuses().len(), 2);
        hub.vm_down("web");
        assert!(hub.statuses().is_empty());
    }

    #[test]
    fn outil_absent_message_clair() {
        let d = tempfile::tempdir().unwrap();
        let mut store = TunnelStore::default();
        store.tools.cloudflared = Some("/nulle/part/cloudflared".into());
        store.add(def(TunnelKind::CloudflareQuick)).unwrap();
        let hub = hub_with(
            d.path(),
            &store,
            CardView::Present {
                ip: None,
                passive: false,
            },
        );
        let e = hub.start("a1b2c3", None).unwrap_err();
        assert!(e.contains("inutilisable"), "{e}");
    }

    const TS: &str = r#"d=$(dirname "$0")
echo "args: $*" >> "$d/calls.log"
case "$1" in
  status) echo '{"BackendState":"Running","Self":{"DNSName":"mac.tail1234.ts.net.","TailscaleIPs":["100.77.1.2"]}}';;
  ip) echo 100.77.1.2;;
  serve|funnel) exit 0;;
esac"#;

    #[test]
    fn tailscale_serve_publie_puis_retire() {
        let d = tempfile::tempdir().unwrap();
        let bin = script(d.path(), "tailscale", TS);
        let mut store = TunnelStore::default();
        store.tools.tailscale = Some(bin.to_string_lossy().into());
        let t = def(TunnelKind::TailscaleServe {
            mode: TsMode::Tcp,
            listen_port: None,
            funnel: false,
        });
        store.add(t).unwrap();
        let hub = hub_with(
            d.path(),
            &store,
            CardView::Present {
                ip: None,
                passive: false,
            },
        );
        hub.start("a1b2c3", None).unwrap();
        assert!(
            wait(|| hub
                .statuses()
                .first()
                .is_some_and(|s| s.state == RunState::Connected)),
            "{:?}",
            hub.statuses()
        );
        assert_eq!(
            hub.statuses()[0].url.as_deref(),
            Some("mac.tail1234.ts.net:8080")
        );
        assert!(marker_file(d.path(), "a1b2c3").exists());
        hub.stop("a1b2c3").unwrap();
        let calls = std::fs::read_to_string(d.path().join("calls.log")).unwrap();
        assert!(
            calls.contains("args: serve --bg --tcp=8080 tcp://127.0.0.1:51234"),
            "{calls}"
        );
        assert!(calls.contains("args: serve --tcp=8080 off"), "{calls}");
        assert!(!marker_file(d.path(), "a1b2c3").exists());
    }

    #[test]
    fn tailscale_deconnecte_ou_refus() {
        let d = tempfile::tempdir().unwrap();
        let bin = script(
            d.path(),
            "tailscale",
            r#"echo '{"BackendState":"Stopped"}'"#,
        );
        let mut store = TunnelStore::default();
        store.tools.tailscale = Some(bin.to_string_lossy().into());
        store
            .add(def(TunnelKind::TailscaleServe {
                mode: TsMode::Http,
                listen_port: None,
                funnel: false,
            }))
            .unwrap();
        let hub = hub_with(
            d.path(),
            &store,
            CardView::Present {
                ip: None,
                passive: false,
            },
        );
        hub.start("a1b2c3", None).unwrap();
        assert!(wait(|| hub
            .statuses()
            .first()
            .is_some_and(|s| s.state == RunState::Error)));
        assert!(hub.statuses()[0].detail.contains("pas connecté"));
        hub.shutdown();
        // Refus de la commande serve.
        let bin = script(
            d.path(),
            "tailscale2",
            r#"case "$1" in status) echo '{"BackendState":"Running","Self":{"DNSName":"m.ts.net."}}';; *) echo "Funnel not enabled" >&2; exit 1;; esac"#,
        );
        store.tools.tailscale = Some(bin.to_string_lossy().into());
        store.save(d.path()).unwrap();
        hub.start("a1b2c3", None).unwrap();
        assert!(wait(|| hub
            .statuses()
            .first()
            .is_some_and(|s| s.state == RunState::Error)));
        assert!(
            hub.statuses()[0].detail.contains("Funnel not enabled"),
            "{}",
            hub.statuses()[0].detail
        );
        hub.shutdown();
    }

    #[test]
    fn reap_stale_retire_les_publications_orphelines() {
        let d = tempfile::tempdir().unwrap();
        let bin = script(d.path(), "tailscale", TS);
        let mut store = TunnelStore::default();
        store.tools.tailscale = Some(bin.to_string_lossy().into());
        store
            .add(def(TunnelKind::TailscaleServe {
                mode: TsMode::Tcp,
                listen_port: None,
                funnel: false,
            }))
            .unwrap();
        store.save(d.path()).unwrap();
        std::fs::create_dir_all(d.path().join("run")).unwrap();
        std::fs::write(marker_file(d.path(), "a1b2c3"), "1").unwrap();
        // Un pid d'un autre nom n'est jamais tué.
        std::fs::write(
            pid_file(d.path(), "zzzzzz"),
            format!("{} cloudflared\n", std::process::id()),
        )
        .unwrap();
        let hub = TunnelHub::with_timing(d.path(), Timing::fast());
        hub.reap_stale();
        let calls = std::fs::read_to_string(d.path().join("calls.log")).unwrap();
        assert!(calls.contains("args: serve --tcp=8080 off"), "{calls}");
        assert!(!marker_file(d.path(), "a1b2c3").exists());
        assert!(!pid_file(d.path(), "zzzzzz").exists());
    }

    #[test]
    fn reap_stale_tue_un_cloudflared_orphelin_et_pas_un_autre() {
        let d = tempfile::tempdir().unwrap();
        let bin = script(d.path(), "cloudflared", "sleep 30; echo fin");
        std::fs::create_dir_all(d.path().join("run")).unwrap();
        let mut orphan = Command::new(&bin).process_group(0).spawn().unwrap();
        let mut other = Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        std::fs::write(
            pid_file(d.path(), "aaaaaa"),
            format!("{} cloudflared\n", orphan.id()),
        )
        .unwrap();
        // Un pid réutilisé par un autre programme n'est jamais tué.
        std::fs::write(
            pid_file(d.path(), "bbbbbb"),
            format!("{} cloudflared\n", other.id()),
        )
        .unwrap();
        TunnelHub::with_timing(d.path(), Timing::fast()).reap_stale();
        assert!(
            wait(|| orphan.try_wait().unwrap().is_some()),
            "orphelin encore vivant"
        );
        assert!(
            other.try_wait().unwrap().is_none(),
            "un autre processus a été tué"
        );
        let _ = other.kill();
        let _ = other.wait();
        assert!(!pid_file(d.path(), "aaaaaa").exists() && !pid_file(d.path(), "bbbbbb").exists());
    }

    #[test]
    fn journal_borne_pendant_l_execution() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.log");
        let mut log = LogFile::open(&path, None).unwrap();
        Arc::get_mut(&mut log).unwrap().max = 2000;
        for i in 0..200 {
            log.line("x", &format!("ligne {i}"));
        }
        assert!(std::fs::metadata(&path).unwrap().len() <= 2000);
        let tail = tail_log(&path, 1000);
        assert!(tail.last().unwrap().ends_with("ligne 199"));
        assert!(tail[0].contains("[x] ligne"), "ligne entière : {}", tail[0]);
    }
}
