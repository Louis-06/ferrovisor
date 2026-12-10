//! `fvctl` : CLI de pilotage de Ferrovisor.

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use fv_core::{CoreError, CreateRequest, DisplayFrontend, Manager, StartOptions, VmInfo};
use serde_json::json;

#[derive(Parser)]
#[command(
    name = "fvctl",
    version,
    about = "Pilotage des machines virtuelles Ferrovisor"
)]
struct Cli {
    /// Sortie au format JSON (pour les scripts)
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Liste les VM
    List,
    /// Crée une VM
    Create {
        /// Nom de la VM ([A-Za-z0-9 _-], 64 caractères max)
        name: String,
        /// Image ISO d'installation
        #[arg(long)]
        iso: Option<PathBuf>,
        /// Nombre de vCPU (défaut : 4)
        #[arg(long)]
        cpus: Option<u32>,
        /// Mémoire en Mio (défaut : 6144)
        #[arg(long)]
        memory: Option<u64>,
        /// Taille du disque en Gio (défaut : 64)
        #[arg(long)]
        disk: Option<u64>,
    },
    /// Démarre une VM
    Start {
        name: String,
        /// Affiche les commandes sans rien lancer
        #[arg(long)]
        dry_run: bool,
        /// N'appuie pas automatiquement sur une touche pour l'installateur
        #[arg(long)]
        no_autokey: bool,
        /// Ouvre la fenêtre QEMU au lieu de l'écran dans l'app (sans modifier la config)
        #[arg(long)]
        qemu_window: bool,
    },
    /// Retire l'ISO d'installation et le média unattend (VM arrêtée)
    Eject { name: String },
    /// Capture l'écran d'une VM en cours dans un fichier PNG
    Screenshot { name: String, file: PathBuf },
    /// Envoie une combinaison de touches (qcodes QEMU, ex. : shift f10)
    SendKey {
        name: String,
        #[arg(required = true, num_args = 1..)]
        keys: Vec<String>,
    },
    /// Arrête une VM (extinction ACPI par défaut)
    Stop {
        name: String,
        /// Arrêt immédiat, sans prévenir l'invité
        #[arg(long)]
        force: bool,
    },
    /// Affiche l'état d'une VM
    Status { name: String },
    /// Supprime une VM et son disque
    Delete {
        name: String,
        /// Ne demande pas de confirmation
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Média « Outils Ferrovisor » : pilotes invité (virtio) et script d'installation
    Tools {
        #[command(subcommand)]
        command: ToolsCommand,
    },
    /// Dossier du Mac partagé avec Windows (lecteur Z:, via Samba)
    Share {
        vm: String,
        #[command(subcommand)]
        command: ShareCommand,
    },
    /// Instantanés d'une VM (disque + UEFI + TPM, avec la mémoire si la VM tourne)
    Snapshot {
        vm: String,
        #[command(subcommand)]
        command: SnapshotCommand,
    },
    /// Clone une VM arrêtée (copie instantanée APFS) sous un nouveau nom
    Clone {
        vm: String,
        new_name: String,
        /// Garde les instantanés de la VM d'origine dans le clone
        #[arg(long)]
        keep_snapshots: bool,
        /// Réinitialise le TPM (par défaut il est copié). Avec BitLocker actif, Windows
        /// demandera la clé de récupération au premier démarrage du clone.
        #[arg(long)]
        fresh_tpm: bool,
    },
    /// Dialogue avec l'agent invité d'une VM en marche (débogage)
    Agent {
        vm: String,
        #[command(subcommand)]
        command: AgentCommand,
    },
    /// Vérifie que les outils nécessaires sont installés
    Doctor,
}

#[derive(Subcommand)]
enum SnapshotCommand {
    /// Liste les instantanés
    List,
    /// Prend un instantané : à froid (VM arrêtée) ou à chaud avec la mémoire (VM en marche)
    Take {
        name: String,
        #[arg(long, default_value = "")]
        description: String,
        /// Si l'instantané à chaud est impossible (ou pour l'éviter) : arrête Windows
        /// proprement, prend un instantané à froid
        #[arg(long)]
        shutdown: bool,
        /// Avec --shutdown : redémarre la VM ensuite
        #[arg(long, requires = "shutdown")]
        restart: bool,
    },
    /// Revient à un instantané (identifiant ou nom)
    Restore {
        snapshot: String,
        /// Restaure aussi la configuration (mémoire, vCPU…) de l'instantané
        #[arg(long)]
        restore_config: bool,
        /// Instantané à chaud : ne restaure QUE le disque (VM arrêtée requise) ; Windows
        /// redémarre comme après une coupure de courant. Sans cette option, un instantané avec
        /// mémoire n'est jamais restauré à moitié : si la mémoire ne peut pas être rechargée,
        /// la commande échoue sans rien modifier.
        #[arg(long, alias = "no-resume")]
        disk_only: bool,
        /// Ne demande pas de confirmation
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Supprime un instantané (identifiant ou nom)
    Delete {
        snapshot: String,
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum ShareCommand {
    /// Partage ce dossier (remplace le précédent ; actif au prochain démarrage de la VM)
    Set {
        folder: PathBuf,
        /// Accès en lecture seule pour Windows
        #[arg(long)]
        read_only: bool,
    },
    /// Retire le dossier partagé
    Clear,
    /// Affiche Samba, le dossier partagé et le montage signalé par l'agent
    Status,
}

#[derive(Subcommand)]
enum AgentCommand {
    /// Indique si l'agent répond et affiche son identité
    Status,
    /// Envoie un ping et mesure le délai de réponse
    Ping,
    /// Place un texte dans le presse-papiers de Windows
    ClipboardSet { text: String },
    /// Affiche les événements de l'agent jusqu'à Ctrl-C
    Watch,
    /// Rapport de diagnostic de l'affichage côté Windows (mode, adaptateur, service vgpusrv,
    /// DPI, journal de l'agent). L'app Ferrovisor peut rester ouverte (relais multi-clients).
    Diag,
    /// Demande une résolution à l'agent (repli SetResolution) et affiche le résultat
    Resolution { width: u32, height: u32 },
    /// Demande une échelle d'affichage Windows (100, 125, 150, 175, 200…) et affiche le résultat
    Scale { percent: u32 },
    /// Met l'agent invité à jour depuis l'hôte (envoi de fv-agent.exe au service, qui vérifie
    /// taille et SHA-256, remplace son exécutable et redémarre). Par défaut l'exécutable
    /// embarqué (même recherche que le média des outils : FV_AGENT_EXE, Resources/, guest/).
    Update {
        /// fv-agent.exe à installer
        #[arg(long)]
        exe: Option<PathBuf>,
    },
    /// Glisser-déposer Mac → Windows (test) : clone les fichiers dans le partage de transfert
    /// puis les dépose au point (x, y) de l'écran Windows, en pixels
    Drop {
        #[arg(allow_hyphen_values = true)]
        x: i32,
        #[arg(allow_hyphen_values = true)]
        y: i32,
        /// Fichiers ou dossiers du Mac (chemins ou URL file://)
        #[arg(required = true)]
        files: Vec<String>,
    },
}

#[derive(Subcommand)]
enum ToolsCommand {
    /// Met l'ISO virtio-win en cache (téléchargement ~880 Mo, ou copie avec --from)
    Fetch {
        /// ISO virtio-win locale (SHA-256 vérifié) à utiliser au lieu de télécharger
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Attache le média des outils à une VM (à chaud si elle tourne)
    Attach {
        vm: String,
        /// ISO virtio-win locale à utiliser au lieu de télécharger
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Retire le média des outils d'une VM (à chaud si elle tourne)
    Detach { vm: String },
    /// Affiche l'état du cache et du média
    Status,
}

fn vm_json(v: &VmInfo) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
}

fn print_json(value: &serde_json::Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_default()
    );
}

fn print_vm(v: &VmInfo) {
    let c = &v.config;
    println!("Nom      : {}", c.name);
    println!("Identité : {}", c.id);
    println!("État     : {}", v.state);
    println!("vCPU     : {}", c.cpus);
    println!("Mémoire  : {} Mio", c.memory_mib);
    println!("Disque   : {} Gio", c.disk_gib);
    println!(
        "Écran    : {}",
        match c.display.frontend {
            DisplayFrontend::App => "fenêtre Ferrovisor (VNC)",
            DisplayFrontend::QemuWindow => "fenêtre QEMU",
        }
    );
    println!(
        "Clavier  : {}",
        match c.keyboard.mode {
            fv_core::KeyboardMode::Translate => "traduction des caractères (Windows Français)",
            fv_core::KeyboardMode::Physical => "positions physiques",
        }
    );
    if let Some(iso) = &c.install_iso {
        println!("ISO      : {}", iso.display());
    }
    if let Some(f) = c.sharing.folder() {
        println!(
            "Partage  : {} → {}:{}",
            f.path.display(),
            c.sharing.drive_letter,
            if f.read_only { " (lecture seule)" } else { "" }
        );
    }
    if c.tools_media {
        println!("Outils   : média « Outils Ferrovisor » attaché (lecteur FV_TOOLS)");
    }
    println!("Bundle   : {}", v.path.display());
}

fn confirm(name: &str) -> Result<bool, String> {
    confirm_text(&format!(
        "Supprimer définitivement la VM « {name} » et son disque ?"
    ))
}

fn confirm_text(question: &str) -> Result<bool, String> {
    if !std::io::stdin().is_terminal() {
        return Err("confirmation impossible hors terminal : utilisez --yes".into());
    }
    print!("{question} [o/N] ");
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(matches!(
        line.trim().to_lowercase().as_str(),
        "o" | "oui" | "y" | "yes"
    ))
}

const AGENT_WAIT: Duration = Duration::from_secs(4);
/// Délai d'attente des commandes lentes de l'agent (diagnostic, changement de résolution).
const AGENT_SLOW_WAIT: Duration = Duration::from_secs(20);
/// Délai d'attente d'un glisser-déposer (le glisser simulé dure < 1 s, mais le repli copie).
const AGENT_DROP_WAIT: Duration = Duration::from_secs(60);

/// Attente du redémarrage de l'agent après une mise à jour (arrêt du service, relance, Hello).
const AGENT_RESTART_WAIT: Duration = Duration::from_secs(60);

/// Message affiché quand le relais de la VM est joignable mais que l'agent reste muet.
const AGENT_MUTE_HINT: &str = "L'agent ne répond pas. Le relais de la VM est joignable (plusieurs \
clients peuvent s'y connecter, l'app Ferrovisor n'est pas en cause) : l'agent n'est pas installé \
ou pas démarré dans Windows (service « FerrovisorAgent » : voir Installer.cmd du média des \
outils ; « fvctl agent <vm> diag » après démarrage), ou la VM a été lancée avant la mise à jour \
du canal (arrêtez puis redémarrez-la).";

/// Attend (au plus `timeout`) un événement pour lequel `pick` renvoie une valeur.
fn wait_event<T>(
    events: &std::sync::Mutex<Vec<fv_core::agent::AgentEvent>>,
    timeout: Duration,
    pick: impl Fn(&fv_core::agent::AgentEvent) -> Option<T>,
) -> Option<T> {
    let end = std::time::Instant::now() + timeout;
    loop {
        {
            let mut g = events.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(i) = g.iter().position(|e| pick(e).is_some()) {
                return pick(&g.remove(i));
            }
        }
        if std::time::Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn agent_info_json(i: &fv_core::agent::AgentInfo) -> serde_json::Value {
    json!({
        "agent_version": i.agent_version, "os_version": i.os_version,
        "hostname": i.hostname, "user": i.user, "agent_build": i.agent_build,
    })
}

/// Attend que `cond` devienne vraie (au plus `AGENT_WAIT`).
fn wait_for(cond: impl Fn() -> bool) -> bool {
    let end = std::time::Instant::now() + AGENT_WAIT;
    while std::time::Instant::now() < end {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    cond()
}

fn run_agent(
    manager: &Manager,
    vm: &str,
    command: AgentCommand,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    use fv_core::agent::AgentEvent;
    use std::sync::{Arc, Mutex};
    let events: Arc<Mutex<Vec<AgentEvent>>> = Arc::default();
    let watching = matches!(command, AgentCommand::Watch);
    let sink = events.clone();
    let link = manager.open_agent(vm, move |e| {
        if watching {
            println!("{e:?}");
        } else {
            sink.lock().unwrap_or_else(|p| p.into_inner()).push(e);
        }
    })?;
    let report = |ok: bool, detail: serde_json::Value, text: String| {
        if json_out {
            print_json(&detail);
        } else if ok {
            println!("{text}");
        } else {
            eprintln!("{text}");
        }
        Ok(ExitCode::from(u8::from(!ok)))
    };
    if !wait_for(|| link.is_socket_connected()) {
        return report(
            false,
            json!({ "connected": false, "reason": "canal absent" }),
            format!("Canal de l'agent indisponible : la VM « {vm} » est-elle en marche ?"),
        );
    }
    match command {
        AgentCommand::Status => {
            if wait_for(|| link.agent_info().is_some()) {
                let i = link.agent_info().expect("agent annoncé");
                report(
                    true,
                    json!({ "connected": true, "agent": agent_info_json(&i) }),
                    format!(
                        "Agent connecté : version {}, Windows {}, machine {}, utilisateur {}, \
                         empreinte {}",
                        i.agent_version,
                        i.os_version,
                        i.hostname,
                        i.user,
                        if i.agent_build.is_empty() {
                            "inconnue (agent antérieur à la mise à jour par l'hôte)"
                        } else {
                            &i.agent_build
                        }
                    ),
                )
            } else {
                report(
                    false,
                    json!({ "connected": false, "reason": "agent muet" }),
                    "Agent non connecté (absent de l'invité, ou service FerrovisorAgent non \
                     démarré)."
                        .to_string(),
                )
            }
        }
        AgentCommand::Ping => {
            let t = std::time::Instant::now();
            let id = match link.ping() {
                Ok(id) => id,
                Err(e) => {
                    return report(false, json!({ "error": e.to_string() }), e.to_string());
                }
            };
            let got = wait_for(|| {
                events
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .contains(&AgentEvent::Pong(id))
            });
            let ms = t.elapsed().as_millis() as u64;
            if got {
                report(
                    true,
                    json!({ "pong": id, "ms": ms }),
                    format!("Pong en {ms} ms"),
                )
            } else {
                report(
                    false,
                    json!({ "pong": null }),
                    "Pas de réponse de l'agent.".to_string(),
                )
            }
        }
        AgentCommand::ClipboardSet { text } => match link.set_clipboard(&text) {
            Ok(()) => report(
                true,
                json!({ "sent": true }),
                "Texte envoyé au presse-papiers de Windows.".to_string(),
            ),
            Err(e) => report(false, json!({ "error": e.to_string() }), e.to_string()),
        },
        AgentCommand::Diag
        | AgentCommand::Resolution { .. }
        | AgentCommand::Scale { .. }
        | AgentCommand::Drop { .. }
        | AgentCommand::Update { .. }
            if !wait_for(|| link.agent_info().is_some()) =>
        {
            report(
                false,
                json!({ "connected": false, "reason": "agent muet" }),
                AGENT_MUTE_HINT.to_string(),
            )
        }
        AgentCommand::Diag => {
            if let Err(e) = link.diagnose() {
                return report(false, json!({ "error": e.to_string() }), e.to_string());
            }
            let got = wait_event(&events, AGENT_SLOW_WAIT, |e| match e {
                AgentEvent::Diagnostics(t) => Some(t.clone()),
                _ => None,
            });
            match got {
                Some(text) => report(true, json!({ "diagnostics": text }), text),
                None => report(
                    false,
                    json!({ "diagnostics": null }),
                    "Pas de rapport de l'agent (agent trop ancien pour « Diagnose » ? \
                     Réinstallez-le depuis le média des outils)."
                        .to_string(),
                ),
            }
        }
        AgentCommand::Resolution { width, height } => {
            if let Err(e) = link.request_resolution(width, height) {
                return report(false, json!({ "error": e.to_string() }), e.to_string());
            }
            let got = wait_event(&events, AGENT_SLOW_WAIT, |e| match e {
                AgentEvent::ResolutionResult {
                    ok,
                    width,
                    height,
                    message,
                } => Some((*ok, *width, *height, message.clone())),
                _ => None,
            });
            match got {
                Some((ok, w, h, message)) => report(
                    ok,
                    json!({ "ok": ok, "width": w, "height": h, "message": message }),
                    if ok {
                        format!("Résolution appliquée : {w}×{h}")
                    } else {
                        format!(
                            "Résolution non appliquée (en vigueur : {w}×{h}) : {}",
                            if message.is_empty() {
                                "raison inconnue"
                            } else {
                                &message
                            }
                        )
                    },
                ),
                None => report(
                    false,
                    json!({ "ok": null }),
                    "Pas de ResolutionResult de l'agent dans les 20 s.".to_string(),
                ),
            }
        }
        AgentCommand::Scale { percent } => {
            if let Err(e) = link.set_display_scale(percent) {
                return report(false, json!({ "error": e.to_string() }), e.to_string());
            }
            let got = wait_event(&events, AGENT_SLOW_WAIT, |e| match e {
                AgentEvent::ScaleResult { ok, percent } => Some((*ok, *percent)),
                _ => None,
            });
            match got {
                Some((ok, p)) => report(
                    ok,
                    json!({ "ok": ok, "percent": p }),
                    if ok {
                        format!("Échelle en vigueur : {p} % (demandé : {percent} %)")
                    } else {
                        "Échelle non appliquée (voir « fvctl agent <vm> diag » et le journal \
                         de l'agent)."
                            .to_string()
                    },
                ),
                None => report(
                    false,
                    json!({ "ok": null }),
                    "Pas de ScaleResult de l'agent dans les 20 s.".to_string(),
                ),
            }
        }
        AgentCommand::Update { exe } => {
            let before = link.agent_info().map(|i| i.agent_build).unwrap_or_default();
            let target = exe
                .clone()
                .or_else(fv_backend::tools_media::find_agent_exe)
                .and_then(|p| fv_backend::tools_media::sha256_file(&p).ok());
            if !before.is_empty() && target.as_deref() == Some(before.as_str()) {
                return report(
                    true,
                    json!({ "ok": true, "up_to_date": true, "agent_build": before }),
                    format!("Agent déjà à jour (empreinte {before})."),
                );
            }
            match link.update_agent(exe.as_deref()) {
                Ok(message) => {
                    // L'agent redémarre : on attend sa nouvelle empreinte pour confirmer.
                    let end = std::time::Instant::now() + AGENT_RESTART_WAIT;
                    let mut after = None;
                    while std::time::Instant::now() < end {
                        if let Some(i) = link.agent_info() {
                            if i.agent_build != before {
                                after = Some(i);
                                break;
                            }
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                    match after {
                        Some(i) => report(
                            true,
                            json!({ "ok": true, "message": message, "restarted": true,
                                    "agent": agent_info_json(&i) }),
                            format!(
                                "Agent mis à jour et redémarré : empreinte {} ({message})",
                                i.agent_build
                            ),
                        ),
                        None => report(
                            false,
                            json!({ "ok": true, "message": message, "restarted": false }),
                            format!(
                                "Mise à jour installée ({message}) mais l'agent ne s'est pas \
                                 ré-annoncé dans les {} s : « fvctl agent {vm} status », puis \
                                 service.log dans Windows.",
                                AGENT_RESTART_WAIT.as_secs()
                            ),
                        ),
                    }
                }
                Err(e) => report(
                    false,
                    json!({ "ok": false, "error": e.to_string() }),
                    e.to_string(),
                ),
            }
        }
        AgentCommand::Drop { x, y, files } => {
            let inputs: Vec<String> = files
                .iter()
                .map(|f| {
                    if f.starts_with("file://") {
                        f.clone()
                    } else {
                        std::fs::canonicalize(f)
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|_| f.clone())
                    }
                })
                .collect();
            let ticket = match link.prepare_drop(&inputs) {
                Ok(t) => t,
                Err(e) => return report(false, json!({ "error": e.to_string() }), e.to_string()),
            };
            if let Err(e) = link.drop_files(&ticket.id, x, y, ticket.unc_paths.clone()) {
                return report(false, json!({ "error": e.to_string() }), e.to_string());
            }
            let id = ticket.id.clone();
            let got = wait_event(&events, AGENT_DROP_WAIT, |e| match e {
                AgentEvent::DropResult {
                    id: got,
                    ok,
                    effect,
                    message,
                } if *got == id => Some((*ok, *effect, message.clone())),
                _ => None,
            });
            match got {
                Some((ok, effect, message)) => report(
                    ok,
                    json!({ "id": id, "ok": ok, "effect": effect, "message": message,
                            "paths": ticket.unc_paths }),
                    format!(
                        "{} (effet {effect}) : {message}",
                        if ok && effect == 0 {
                            "Repli sur le Bureau"
                        } else if ok {
                            "Déposé"
                        } else {
                            "Échec"
                        }
                    ),
                ),
                None => report(
                    false,
                    json!({ "id": id, "ok": null }),
                    format!(
                        "Pas de DropResult de l'agent dans les {} s (agent trop ancien ? \
                         Réinstallez-le depuis le média des outils).",
                        AGENT_DROP_WAIT.as_secs()
                    ),
                ),
            }
        }
        AgentCommand::Watch => {
            eprintln!("Écoute des événements de l'agent (Ctrl-C pour quitter)...");
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
    }
}

/// Montage signalé par l'agent : ouvre un lien temporaire sur le relais (le `Hello` rejoué
/// déclenche une demande de montage idempotente).
fn reported_mount(manager: &Manager, vm: &str) -> Option<fv_core::agent::MountState> {
    let link = manager.open_agent(vm, |_| {}).ok()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    while std::time::Instant::now() < deadline {
        if let Some(m) = link.mount_state() {
            return Some(m);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

fn run_share(
    manager: &Manager,
    vm: &str,
    command: ShareCommand,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    match command {
        ShareCommand::Set { folder, read_only } => {
            let folder = std::fs::canonicalize(&folder).unwrap_or(folder);
            let ch = manager.set_share(vm, &folder, read_only)?;
            if json_out {
                print_json(&serde_json::to_value(&ch).unwrap_or_default());
            } else {
                println!(
                    "Dossier partagé de « {vm} » : {}{}",
                    folder.display(),
                    if read_only { " (lecture seule)" } else { "" }
                );
                if ch.samba_missing {
                    println!("{}", fv_core::SAMBA_MISSING);
                }
                if ch.restart_needed {
                    println!(
                        "La VM tourne sans la redirection SMB : le partage sera actif après \
                         son redémarrage (la ligne de commande de QEMU ne change pas à chaud)."
                    );
                } else if ch.info.state == fv_backend::VmState::Running {
                    println!("smbd relit sa configuration à chaque connexion : pris en compte.");
                } else {
                    println!("Actif au prochain démarrage de la VM.");
                }
            }
        }
        ShareCommand::Clear => {
            let ch = manager.clear_share(vm)?;
            if json_out {
                print_json(&serde_json::to_value(&ch).unwrap_or_default());
            } else {
                println!("Dossier partagé retiré de « {vm} ».");
                if ch.info.state == fv_backend::VmState::Running {
                    println!(
                        "Le lecteur reste monté dans Windows jusqu'au prochain démarrage de la \
                         VM (ou son démontage par l'app)."
                    );
                }
            }
        }
        ShareCommand::Status => {
            let st = manager.share_state(vm)?;
            let mount = (st.running && st.forwarded && st.folder.is_some())
                .then(|| reported_mount(manager, vm))
                .flatten();
            if json_out {
                print_json(&json!({
                    "samba_installed": st.samba_installed,
                    "folder": st.folder,
                    "drive_letter": st.drive_letter.to_string(),
                    "running": st.running,
                    "forwarded": st.forwarded,
                    "transfer_available": st.running && st.forwarded,
                    "mount": mount.as_ref().map(|m| json!({
                        "ok": m.ok, "letter": m.letter, "message": m.message,
                    })),
                }));
            } else {
                let yn = |b: bool| if b { "oui" } else { "non" };
                println!("Samba installé : {}", yn(st.samba_installed));
                if !st.samba_installed {
                    println!("  {}", fv_core::SAMBA_MISSING);
                }
                if st.running {
                    println!(
                        "Glisser-déposer (partage de transfert) : {}",
                        if st.forwarded {
                            "disponible"
                        } else if st.samba_installed {
                            "indisponible (redémarrez la VM)"
                        } else {
                            "indisponible (Samba absent)"
                        }
                    );
                }
                match &st.folder {
                    None => println!("Dossier partagé : aucun"),
                    Some(f) => {
                        println!(
                            "Dossier partagé : {}{} → {}:",
                            f.path.display(),
                            if f.read_only { " (lecture seule)" } else { "" },
                            st.drive_letter
                        );
                        if st.running {
                            println!("Redirection SMB dans QEMU : {}", yn(st.forwarded));
                            if !st.forwarded {
                                println!("  (redémarrez la VM pour activer le partage)");
                            }
                        }
                        match &mount {
                            Some(m) => println!(
                                "Montage signalé par l'agent : {} ({}: {})",
                                if m.ok { "monté" } else { "échec" },
                                m.letter,
                                m.message
                            ),
                            None if st.running && st.forwarded => println!(
                                "Montage signalé par l'agent : aucun (agent absent ou assistant de \
                                 session non lancé)"
                            ),
                            None => {}
                        }
                    }
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Affiche la progression d'une opération longue sur stderr (rien en mode JSON).
fn progress_printer(json_out: bool) -> impl Fn(fv_core::Progress) + Sync {
    let last = std::sync::Mutex::new(String::new());
    move |p: fv_core::Progress| {
        if json_out {
            return;
        }
        let line = match p.fraction {
            Some(f) if f > 0.0 && f < 1.0 => format!("{} : {:.0} %", p.phase, f * 100.0),
            _ => p.phase.clone(),
        };
        let mut g = last.lock().unwrap_or_else(|e| e.into_inner());
        // Une ligne par palier de 10 % pour ne pas inonder le terminal.
        let key = match p.fraction {
            Some(f) => format!("{}#{}", p.phase, (f * 10.0) as u32),
            None => p.phase.clone(),
        };
        if *g != key {
            eprintln!("{line}");
            *g = key;
        }
    }
}

fn human_bytes(b: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    if b == 0 {
        "-".into()
    } else if (b as f64) < 1024.0 * MIB {
        format!("{:.0} Mio", b as f64 / MIB)
    } else {
        format!("{:.1} Gio", b as f64 / (1024.0 * MIB))
    }
}

fn snapshot_json(e: &fv_core::SnapshotEntry) -> serde_json::Value {
    serde_json::to_value(e).unwrap_or(serde_json::Value::Null)
}

fn run_snapshot(
    manager: &Manager,
    vm: &str,
    command: SnapshotCommand,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    let progress = progress_printer(json_out);
    match command {
        SnapshotCommand::List => {
            let list = manager.snapshots(vm)?;
            if json_out {
                print_json(&json!(list.iter().map(snapshot_json).collect::<Vec<_>>()));
            } else if list.is_empty() {
                println!("Aucun instantané.");
            } else {
                println!(
                    "{:<9} {:<28} {:<17} {:<12} {:>9}",
                    "ID", "NOM", "DATE", "TYPE", "MÉMOIRE"
                );
                for e in &list {
                    let local = e.meta.created_at.with_timezone(&chrono::Local);
                    println!(
                        "{:<9} {:<28} {:<17} {:<12} {:>9}{}{}",
                        e.meta.id,
                        e.meta.name,
                        local.format("%d/%m/%Y %H:%M"),
                        match e.meta.kind {
                            fv_core::SnapshotKind::Cold => "à froid",
                            fv_core::SnapshotKind::Live => "avec mémoire",
                        },
                        human_bytes(e.vm_state_bytes),
                        if e.current { "  (état courant)" } else { "" },
                        if e.disk_present {
                            ""
                        } else {
                            "  (disque manquant)"
                        },
                    );
                    if !e.meta.description.is_empty() {
                        println!("          {}", e.meta.description);
                    }
                }
            }
        }
        SnapshotCommand::Take {
            name,
            description,
            shutdown,
            restart,
        } => {
            let snap = if shutdown {
                manager.take_snapshot_after_shutdown(vm, &name, &description, restart, &progress)
            } else {
                manager.take_snapshot(vm, &name, &description, &progress)
            };
            let snap = match snap {
                Ok(s) => s,
                Err(CoreError::LiveUnsupported(m)) => {
                    eprintln!("fvctl : {m}");
                    eprintln!("Relancez avec --shutdown pour arrêter Windows puis prendre un instantané à froid.");
                    return Ok(ExitCode::from(1));
                }
                Err(e) => return Err(e),
            };
            if json_out {
                print_json(&serde_json::to_value(&snap).unwrap_or_default());
            } else {
                println!(
                    "Instantané « {} » pris ({}, id {}).",
                    snap.name,
                    match snap.kind {
                        fv_core::SnapshotKind::Cold => "à froid",
                        fv_core::SnapshotKind::Live => "avec la mémoire",
                    },
                    snap.id
                );
            }
        }
        SnapshotCommand::Restore {
            snapshot,
            restore_config,
            disk_only,
            yes,
        } => {
            if !yes {
                let extra = if disk_only {
                    " Seul le disque est restauré : Windows redémarrera comme après une coupure de courant."
                } else {
                    ""
                };
                match confirm_text(&format!(
                    "Revenir à l'instantané « {snapshot} » ? L'état actuel non sauvegardé de « {vm} » sera perdu.{extra}"
                )) {
                    Ok(true) => {}
                    Ok(false) => {
                        eprintln!("Annulé.");
                        return Ok(ExitCode::from(1));
                    }
                    Err(e) => {
                        eprintln!("fvctl : {e}");
                        return Ok(ExitCode::from(2));
                    }
                }
            }
            let out = manager.restore_snapshot(
                vm,
                &snapshot,
                fv_core::RestoreOptions {
                    restore_config,
                    resume_memory: !disk_only,
                },
                &progress,
            )?;
            if json_out {
                print_json(&json!({
                    "snapshot": out.snapshot,
                    "resumed_memory": out.resumed_memory,
                    "warning": out.warning,
                }));
            } else {
                println!(
                    "VM « {vm} » revenue à l'instantané « {} »{}.",
                    out.snapshot.name,
                    if out.resumed_memory {
                        " (mémoire rechargée, Windows n'a pas redémarré)"
                    } else {
                        ""
                    }
                );
                if let Some(w) = &out.warning {
                    eprintln!("Attention : {w}");
                }
            }
        }
        SnapshotCommand::Delete { snapshot, yes } => {
            if !yes {
                match confirm_text(&format!("Supprimer l'instantané « {snapshot} » ?")) {
                    Ok(true) => {}
                    Ok(false) => {
                        eprintln!("Annulé.");
                        return Ok(ExitCode::from(1));
                    }
                    Err(e) => {
                        eprintln!("fvctl : {e}");
                        return Ok(ExitCode::from(2));
                    }
                }
            }
            manager.delete_snapshot(vm, &snapshot)?;
            if json_out {
                print_json(&json!({ "snapshot": snapshot, "deleted": true }));
            } else {
                println!("Instantané « {snapshot} » supprimé.");
                println!(
                    "(qcow2 ne rend pas toujours la place disque tout de suite : elle est \
                     réutilisée par le disque.)"
                );
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run(cli: Cli) -> Result<ExitCode, CoreError> {
    let json_out = cli.json;
    // Le diagnostic doit fonctionner même si le dossier des VM n'existe pas.
    let manager = Manager::new();
    match cli.command {
        Command::List => {
            let vms = manager.list()?;
            if json_out {
                print_json(&json!(vms.iter().map(vm_json).collect::<Vec<_>>()));
            } else if vms.is_empty() {
                println!("Aucune VM.");
            } else {
                println!(
                    "{:<24} {:<14} {:>5} {:>9} {:>8}",
                    "NOM", "ÉTAT", "VCPU", "MÉMOIRE", "DISQUE"
                );
                for v in vms {
                    println!(
                        "{:<24} {:<14} {:>5} {:>6} Mio {:>5} Gio",
                        v.config.name,
                        v.state.to_string(),
                        v.config.cpus,
                        v.config.memory_mib,
                        v.config.disk_gib
                    );
                }
            }
        }
        Command::Create {
            name,
            iso,
            cpus,
            memory,
            disk,
        } => {
            let info = manager.create(CreateRequest {
                name,
                iso,
                cpus,
                memory_mib: memory,
                disk_gib: disk,
            })?;
            if json_out {
                print_json(&vm_json(&info));
            } else {
                println!("VM « {} » créée.", info.config.name);
                print_vm(&info);
            }
        }
        Command::Start {
            name,
            dry_run,
            no_autokey,
            qemu_window,
        } => {
            let opts = StartOptions {
                display_override: qemu_window.then_some(DisplayFrontend::QemuWindow),
                ..StartOptions::default()
            };
            if dry_run {
                let lines = manager.start_dry_run(&name, &opts)?;
                if json_out {
                    print_json(&json!({ "dry_run": true, "commands": lines }));
                } else {
                    for l in lines {
                        println!("{l}");
                    }
                }
            } else {
                let r = manager.start_with(&name, &opts)?;
                if json_out {
                    print_json(&json!({ "name": name, "running": r }));
                } else {
                    println!("VM « {name} » démarrée (QEMU pid {}).", r.qemu_pid);
                }
                if !no_autokey && manager.needs_autokey(&name)? {
                    // 12 s couvrent l'invite « Press any key to boot from CD » (qui apparaît
                    // dans les premières secondes) sans atteindre l'interface de l'installateur,
                    // où des appuis sur Espace actionneraient des boutons.
                    eprintln!(
                        "Installateur détecté : appui automatique sur une touche pendant 12 s \
                         (« Press any key to boot from CD »)..."
                    );
                    manager.autokey(&name, Duration::from_secs(12), Duration::from_millis(500))?;
                }
            }
        }
        Command::Stop { name, force } => {
            manager.stop(&name, !force)?;
            if json_out {
                print_json(&json!({ "name": name, "state": "stopped" }));
            } else {
                println!("VM « {name} » arrêtée.");
            }
        }
        Command::Status { name } => {
            let info = manager.get(&name)?;
            if json_out {
                print_json(&vm_json(&info));
            } else {
                print_vm(&info);
            }
        }
        Command::Eject { name } => {
            let info = manager.eject(&name)?;
            if json_out {
                print_json(&vm_json(&info));
            } else {
                println!("ISO d'installation et média unattend retirés de « {name} ».");
            }
        }
        Command::Screenshot { name, file } => {
            let abs = std::path::absolute(&file).map_err(|e| CoreError::Io {
                context: format!("chemin {}", file.display()),
                source: e,
            })?;
            manager.screenshot(&name, &abs)?;
            if json_out {
                print_json(&json!({ "name": name, "file": abs }));
            } else {
                println!("Capture enregistrée : {}", abs.display());
            }
        }
        Command::SendKey { name, keys } => {
            manager.send_keys(&name, &keys)?;
            if json_out {
                print_json(&json!({ "name": name, "keys": keys }));
            } else {
                println!("Touches envoyées : {}", keys.join(" + "));
            }
        }
        Command::Delete { name, yes } => {
            manager.get(&name)?;
            if !yes {
                match confirm(&name) {
                    Ok(true) => {}
                    Ok(false) => {
                        eprintln!("Annulé.");
                        return Ok(ExitCode::from(1));
                    }
                    Err(e) => {
                        eprintln!("fvctl : {e}");
                        return Ok(ExitCode::from(2));
                    }
                }
            }
            manager.delete(&name)?;
            if json_out {
                print_json(&json!({ "name": name, "deleted": true }));
            } else {
                println!("VM « {name} » supprimée.");
            }
        }
        Command::Tools { command } => match command {
            ToolsCommand::Fetch { from } => {
                let iso = manager.fetch_tools(from.as_deref())?;
                if json_out {
                    print_json(&json!({ "virtio_win_iso": iso }));
                } else {
                    println!("ISO virtio-win en cache : {}", iso.display());
                }
            }
            ToolsCommand::Attach { vm, from } => {
                if !json_out {
                    eprintln!("Préparation du média (le premier téléchargement pèse ~880 Mo)...");
                }
                let info = manager.attach_tools(&vm, from)?;
                if json_out {
                    print_json(&vm_json(&info));
                } else {
                    let how = if info.state == fv_backend::VmState::Running {
                        "branché à chaud"
                    } else {
                        "pris en compte au prochain démarrage"
                    };
                    println!("Média des outils attaché à « {vm} » ({how}).");
                    println!("Dans Windows, ouvrez le lecteur FV_TOOLS et lancez Installer.cmd.");
                }
            }
            ToolsCommand::Detach { vm } => {
                let info = manager.detach_tools(&vm)?;
                if json_out {
                    print_json(&vm_json(&info));
                } else {
                    println!("Média des outils retiré de « {vm} ».");
                }
            }
            ToolsCommand::Status => {
                let st = manager.tools_status();
                let attached: Vec<String> = manager
                    .list()?
                    .into_iter()
                    .filter(|v| v.config.tools_media)
                    .map(|v| v.config.name)
                    .collect();
                if json_out {
                    print_json(&json!({ "status": st, "attached_to": attached }));
                } else {
                    let yn = |b: bool| if b { "oui" } else { "non" };
                    println!(
                        "virtio-win {} en cache : {} ({})",
                        st.virtio_win_version,
                        yn(st.virtio_win_cached),
                        st.virtio_win_iso.display()
                    );
                    println!(
                        "Média des outils construit : {} ({}, générateur v{})",
                        yn(st.tools_iso_built),
                        st.tools_iso.display(),
                        st.generator_version
                    );
                    if attached.is_empty() {
                        println!("Attaché à : aucune VM");
                    } else {
                        println!("Attaché à : {}", attached.join(", "));
                    }
                }
            }
        },
        Command::Snapshot { vm, command } => return run_snapshot(&manager, &vm, command, json_out),
        Command::Clone {
            vm,
            new_name,
            keep_snapshots,
            fresh_tpm,
        } => {
            let progress = progress_printer(json_out);
            let info = manager.clone_vm(
                &vm,
                &new_name,
                fv_core::CloneOptions {
                    keep_snapshots,
                    fresh_tpm,
                },
                &progress,
            )?;
            if json_out {
                print_json(&vm_json(&info));
            } else {
                println!("VM « {vm} » clonée sous « {new_name} ».");
                println!(
                    "Windows est en double (même nom de machine et même SID) : à éviter si les \
                     deux VM rejoignent un même domaine."
                );
                if fresh_tpm {
                    println!(
                        "TPM réinitialisé : si BitLocker est actif, Windows demandera la clé de \
                         récupération au premier démarrage."
                    );
                }
            }
        }
        Command::Share { vm, command } => return run_share(&manager, &vm, command, json_out),
        Command::Agent { vm, command } => return run_agent(&manager, &vm, command, json_out),
        Command::Doctor => {
            let checks = fv_core::doctor();
            let all_ok = checks.iter().all(|c| c.ok);
            if json_out {
                print_json(&json!({ "ok": all_ok, "checks": checks }));
            } else {
                for c in &checks {
                    match (&c.path, c.ok) {
                        (Some(p), true) => println!("[ok]       {:<24} {}", c.name, p.display()),
                        _ => println!(
                            "[manquant] {:<24} {}",
                            c.name,
                            c.hint.as_deref().unwrap_or("")
                        ),
                    }
                }
                if all_ok {
                    println!("Tout est en ordre.");
                } else {
                    println!("Des éléments manquent : corrigez-les avant de démarrer une VM.");
                }
            }
            if !all_ok {
                return Ok(ExitCode::from(1));
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let json_out = cli.json;
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            if json_out {
                eprintln!("{}", json!({ "error": e.to_string() }));
            } else {
                eprintln!("fvctl : {e}");
            }
            ExitCode::from(1)
        }
    }
}
