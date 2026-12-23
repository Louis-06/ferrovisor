//! Point d'entrée : analyse de la ligne de commande, mise en place des fichiers (socket de
//! contrôle, pid, journal), lancement du démon et nettoyage.

use std::io::Write;

use crate::consts::*;
use crate::daemon::{open_ctrl_socket, Daemon, Stop};
use crate::engine::Engine;
use crate::log;
use crate::nvstore::NvDir;
use crate::options::{self, Action, Settings};
use crate::tpm_log;

/// Version de libtpms liée (« 0.10.3 »), ou « aucune ».
fn libtpms_version() -> String {
    #[cfg(fv_libtpms)]
    {
        crate::libtpms::version()
    }
    #[cfg(not(fv_libtpms))]
    {
        "aucune".to_string()
    }
}

/// « libtpms 0.10.3 » ou « sans libtpms ».
fn libtpms_label() -> String {
    if crate::HAS_LIBTPMS {
        format!("libtpms {}", libtpms_version())
    } else {
        "sans libtpms".to_string()
    }
}

fn capabilities_json() -> String {
    let features = [
        "tpm-2.0",
        "flags-opt-startup",
        "flags-opt-disable-auto-shutdown",
        "ctrl-opt-terminate",
        "cmdarg-print-states",
        "nvram-backend-dir",
        "tpmstate-opt-lock",
    ]
    .map(|f| format!("\"{f}\""))
    .join(", ");
    format!(
        "{{ \"type\": \"fv-tpmd\", \"features\": [ {features} ], \"version\": \"{}\", \"libtpms\": \"{}\" }}",
        crate::VERSION,
        libtpms_version()
    )
}

fn print_states(s: &Settings) -> Result<String, String> {
    let nv = NvDir::new(&s.tpmstate, s.state_mode)?;
    let mut items = Vec::new();
    for name in [NAME_PERMALL, NAME_VOLATILE, NAME_SAVESTATE] {
        match nv.state_size(name) {
            Ok(Some(size)) => items.push(format!("{{\"name\": \"{name}\", \"size\": {size}}}")),
            Ok(None) => {}
            Err(rc) => return Err(format!("état « {name} » illisible (code {rc:#x})")),
        }
    }
    let sep = if items.is_empty() { "" } else { " " };
    Ok(format!(
        "{{ \"type\": \"swtpm\", \"states\": [{}{sep}] }}",
        items.join(",")
    ))
}

/// Sert avec un moteur donné (réel, ou faux dans les tests). Renvoie le code de sortie.
#[cfg_attr(not(fv_libtpms), allow(dead_code))] // construit sans libtpms : seuls les tests l'appellent
pub fn serve<E: Engine>(engine: E, nv: NvDir, s: Settings) -> Result<(), String> {
    let ctrl = s.ctrl.clone().ok_or("canal de contrôle manquant")?;
    let mut d = Daemon::new(engine, nv, s.clone());
    d.startup()?;
    let listener = open_ctrl_socket(&ctrl.path, ctrl.mode)?;
    let pid_ok = match &s.pid_file {
        Some(p) => std::fs::write(p, std::process::id().to_string())
            .map_err(|e| format!("fichier pid {} : {e}", p.display())),
        None => Ok(()),
    };
    let result = pid_ok.and_then(|()| {
        let stop = Stop::new().map_err(|e| format!("tube d'arrêt : {e}"))?;
        stop.install_signal_handlers();
        d.run(&listener, &stop);
        Ok(())
    });
    if result.is_err() {
        d.finish();
    }
    drop(listener);
    let _ = std::fs::remove_file(&ctrl.path);
    if let Some(p) = &s.pid_file {
        let _ = std::fs::remove_file(p);
    }
    result
}

#[cfg(fv_libtpms)]
fn run(s: Settings) -> Result<(), String> {
    let nv = NvDir::new(&s.tpmstate, s.state_mode)?;
    if !s.tpmstate.is_dir() {
        return Err(format!(
            "le dossier d'état {} n'existe pas",
            s.tpmstate.display()
        ));
    }
    let engine = crate::libtpms::LibTpms::new(nv.clone())?;
    serve(engine, nv, s)
}

#[cfg(not(fv_libtpms))]
fn run(_s: Settings) -> Result<(), String> {
    Err("fv-tpmd a été compilé sans libtpms (cargo xtask tpm)".into())
}

/// `main` : renvoie le code de sortie du processus.
pub fn main_entry(args: &[String]) -> i32 {
    let action = match options::parse(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("fv-tpmd : {e}");
            return 1;
        }
    };
    match action {
        Action::Help => {
            print!("{}", options::HELP);
            0
        }
        Action::Version => {
            println!("fv-tpmd {} ({})", crate::VERSION, libtpms_label());
            0
        }
        Action::PrintCapabilities => {
            println!("{}", capabilities_json());
            0
        }
        Action::PrintStates(s) => match print_states(&s) {
            Ok(j) => {
                println!("{j}");
                0
            }
            Err(e) => {
                eprintln!("fv-tpmd : {e}");
                1
            }
        },
        Action::Run(s) => {
            if let Err(e) = log::configure(s.log_file.as_deref(), &s.log_prefix, s.log_truncate) {
                eprintln!("fv-tpmd : {e}");
                return 1;
            }
            match run(*s) {
                Ok(()) => 0,
                Err(e) => {
                    tpm_log!("Erreur : {e}");
                    let _ = std::io::stdout().flush();
                    1
                }
            }
        }
    }
}
