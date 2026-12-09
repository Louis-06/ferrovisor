//! `fv-agent-relay <bundle>` : relais du canal de l'agent d'une VM. Lancé détaché avec la VM
//! par le backend QEMU ; s'arrête avec elle (SIGTERM, ou disparition de QEMU).

use std::path::PathBuf;
use std::process::ExitCode;

use fv_backend::relay::{install_signal_handlers, run, RelayConfig};

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    let Some(root) = std::env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("usage : fv-agent-relay <bundle.fvm>");
        return ExitCode::from(2);
    };
    let bundle = fv_config::VmBundle::at(root);
    let stop = install_signal_handlers();
    match run(&RelayConfig::for_bundle(&bundle), stop) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("fv-agent-relay : {e}");
            ExitCode::FAILURE
        }
    }
}
