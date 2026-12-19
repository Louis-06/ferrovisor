//! `fv-agent-relay <bundle>` : relais du canal de l'agent d'une VM. Lancé détaché avec la VM
//! par le backend ; s'arrête avec elle (SIGTERM, ou disparition du moteur).

use std::path::PathBuf;
use std::process::ExitCode;

use fv_backend::relay::{install_signal_handlers, run, RelayConfig};

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    let mut args = std::env::args_os().skip(1);
    let Some(root) = args.next().map(PathBuf::from) else {
        eprintln!("usage : fv-agent-relay <bundle.fvm> [--native]");
        return ExitCode::from(2);
    };
    let native = args.next().is_some_and(|a| a == "--native");
    let bundle = fv_config::VmBundle::at(root);
    let stop = install_signal_handlers();
    let mut config = RelayConfig::for_bundle(&bundle);
    if native {
        // Moteur natif : le relais suit le pid de `fv-vmm` (et non celui d'un autre moteur).
        config.engine_pid_file = Some(bundle.vmm_pid_file());
    }
    match run(&config, stop) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("fv-agent-relay : {e}");
            ExitCode::FAILURE
        }
    }
}
