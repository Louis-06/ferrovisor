//! `fv-net-helper-setup` : installe ou retire l'assistant réseau (voir la bibliothèque).

use std::path::PathBuf;
use std::process::ExitCode;

use fv_net_helper_setup::cli::{self, Command, USAGE};
use fv_net_helper_setup::plan::Layout;
use fv_net_helper_setup::run::{install, uninstall, InstallOpts, RealSys};

fn main() -> ExitCode {
    // Arguments uniquement : aucune variable d'environnement n'est lue.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = match cli::parse(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("install-net-helper : {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let layout = Layout::system();
    let stdout = &mut std::io::stdout();
    let result = match cmd {
        Command::Help => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Command::Version => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Command::Install {
            binary,
            client,
            uid,
            no_sandbox,
            dry_run,
        } => {
            let binary = match binary.map(Ok).unwrap_or_else(default_binary) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("install-net-helper : {e}");
                    return ExitCode::from(1);
                }
            };
            let client = match client.map(Ok).unwrap_or_else(default_client) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("install-net-helper : {e}");
                    return ExitCode::from(1);
                }
            };
            install(
                &layout,
                (0, 0),
                &InstallOpts {
                    binary,
                    client,
                    uid,
                    no_sandbox,
                    dry_run,
                },
                &mut RealSys,
                stdout,
                true,
            )
        }
        Command::Uninstall {
            purge_logs,
            dry_run,
        } => uninstall(
            &layout,
            (0, 0),
            purge_logs,
            dry_run,
            &mut RealSys,
            stdout,
            true,
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("install-net-helper : {e}");
            ExitCode::from(1)
        }
    }
}

/// Binaire à côté de l'installateur (dans l'app comme dans `target/release`).
fn default_binary() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("exécutable courant : {e}"))?;
    let c = exe
        .parent()
        .map(|d| d.join("fv-net-helper"))
        .ok_or("dossier de l'installateur introuvable")?;
    if c.is_file() {
        Ok(c)
    } else {
        Err("binaire introuvable : lancer cargo xtask net-helper d'abord (ou --binary)".into())
    }
}

/// `fv-netd` de la même app (`Contents/Resources/net-helper` → `Contents/MacOS`), ou à côté de l'installateur (dépôt).
fn default_client() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("exécutable courant : {e}"))?;
    let dir = exe
        .parent()
        .ok_or("dossier de l'installateur introuvable")?;
    [dir.join("fv-netd"), dir.join("../../MacOS/fv-netd")]
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| "fv-netd introuvable à côté de l'installateur (ou --client)".into())
}
