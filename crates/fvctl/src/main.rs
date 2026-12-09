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
    /// Vérifie que les outils nécessaires sont installés
    Doctor,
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
    if let Some(iso) = &c.install_iso {
        println!("ISO      : {}", iso.display());
    }
    println!("Bundle   : {}", v.path.display());
}

fn confirm(name: &str) -> Result<bool, String> {
    if !std::io::stdin().is_terminal() {
        return Err("confirmation impossible hors terminal : utilisez --yes".into());
    }
    print!("Supprimer définitivement la VM « {name} » et son disque ? [o/N] ");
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
