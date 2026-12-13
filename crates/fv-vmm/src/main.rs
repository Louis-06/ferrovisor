//! Binaire `fv-vmm` : lance une machine Ferrovisor. Doit être signé (même ad hoc) avec
//! l'entitlement `com.apple.security.hypervisor` (voir `scripts/build-vmm.sh`).

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod app {
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use fv_vmm::serial::Console;
    use fv_vmm::vm::{Vm, VmExit, VmSpec};

    const USAGE: &str = "\
Usage : fv-vmm --code <firmware.fd> --vars <variables.fd> [options]

  --code FICHIER        flash CODE du firmware (lecture seule)
  --vars FICHIER        flash VARS (variables UEFI, modifiée)
  --memory MIO          RAM de l'invité (défaut 1024)
  --cpus N              processeurs (défaut 1)
  --serial MODE         stdio (défaut), unix:CHEMIN ou none
  --serial-log FICHIER  copie de la sortie série
  --pid-file FICHIER    écrit le pid au démarrage
  --disk CHEMIN         disque virtio-blk (image brute) ; --disk-ro en lecture seule
  --disk-ro             ouvre le disque en lecture seule
  --bootargs TEXTE      ligne de commande noyau (/chosen/bootargs)
  --trace               trace des sorties inattendues sur stderr
  --timeout SECONDES    arrête la machine après ce délai
";

    struct Args {
        code: PathBuf,
        vars: PathBuf,
        memory: u64,
        cpus: u32,
        serial: String,
        serial_log: Option<PathBuf>,
        pid_file: Option<PathBuf>,
        disk: Option<PathBuf>,
        disk_ro: bool,
        bootargs: Option<String>,
        trace: bool,
        timeout: Option<u64>,
    }

    fn parse() -> Result<Args, String> {
        let mut it = std::env::args().skip(1);
        let mut a = Args {
            code: PathBuf::new(),
            vars: PathBuf::new(),
            memory: 1024,
            cpus: 1,
            serial: "stdio".into(),
            serial_log: None,
            pid_file: None,
            disk: None,
            disk_ro: false,
            bootargs: None,
            trace: false,
            timeout: None,
        };
        while let Some(k) = it.next() {
            let mut val = |name: &str| it.next().ok_or_else(|| format!("{name} attend une valeur"));
            match k.as_str() {
                "--code" => a.code = val("--code")?.into(),
                "--vars" => a.vars = val("--vars")?.into(),
                "--memory" => {
                    a.memory = val("--memory")?
                        .parse()
                        .map_err(|_| "--memory : nombre attendu")?
                }
                "--cpus" => {
                    a.cpus = val("--cpus")?
                        .parse()
                        .map_err(|_| "--cpus : nombre attendu")?
                }
                "--serial" => a.serial = val("--serial")?,
                "--serial-log" => a.serial_log = Some(val("--serial-log")?.into()),
                "--pid-file" => a.pid_file = Some(val("--pid-file")?.into()),
                "--disk" => a.disk = Some(val("--disk")?.into()),
                "--disk-ro" => a.disk_ro = true,
                "--bootargs" => a.bootargs = Some(val("--bootargs")?),
                "--trace" => a.trace = true,
                "--timeout" => {
                    a.timeout = Some(
                        val("--timeout")?
                            .parse()
                            .map_err(|_| "--timeout : nombre attendu")?,
                    )
                }
                "-h" | "--help" => return Err(String::new()),
                other => return Err(format!("option inconnue : {other}")),
            }
        }
        if a.code.as_os_str().is_empty() || a.vars.as_os_str().is_empty() {
            return Err("--code et --vars sont obligatoires".into());
        }
        if a.cpus < 1 || a.cpus > 64 {
            return Err("--cpus : entre 1 et 64".into());
        }
        if a.memory < 64 || a.memory % 16 != 0 {
            return Err("--memory : au moins 64 Mio, multiple de 16".into());
        }
        Ok(a)
    }

    static TERM: AtomicBool = AtomicBool::new(false);

    extern "C" fn on_signal(_: libc::c_int) {
        TERM.store(true, Ordering::SeqCst);
    }

    pub fn main() -> ExitCode {
        let args = match parse() {
            Ok(a) => a,
            Err(e) => {
                if e.is_empty() {
                    print!("{USAGE}");
                    return ExitCode::SUCCESS;
                }
                eprintln!("fv-vmm : {e}\n\n{USAGE}");
                return ExitCode::from(2);
            }
        };
        let console = Console::new();
        match args.serial.as_str() {
            "stdio" => {
                console.add_sink(Box::new(std::io::stdout()));
                console.spawn_stdin();
            }
            "none" => {}
            s if s.starts_with("unix:") => {
                if let Err(e) = console.listen_unix(std::path::Path::new(&s[5..])) {
                    eprintln!("fv-vmm : socket série {} : {e}", &s[5..]);
                    return ExitCode::from(1);
                }
            }
            other => {
                eprintln!("fv-vmm : mode série inconnu : {other}");
                return ExitCode::from(2);
            }
        }
        if let Some(p) = &args.serial_log {
            match std::fs::File::create(p) {
                Ok(f) => console.add_sink(Box::new(f)),
                Err(e) => {
                    eprintln!("fv-vmm : journal série {} : {e}", p.display());
                    return ExitCode::from(1);
                }
            }
        }
        if let Some(p) = &args.pid_file {
            if let Err(e) = std::fs::write(p, format!("{}\n", std::process::id())) {
                eprintln!("fv-vmm : fichier pid {} : {e}", p.display());
                return ExitCode::from(1);
            }
        }
        // SAFETY: le gestionnaire ne fait qu'écrire un booléen atomique.
        unsafe {
            libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
            libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        }

        let spec = VmSpec {
            cpus: args.cpus,
            ram_mib: args.memory,
            code: args.code.clone(),
            vars: args.vars.clone(),
            console: console.clone(),
            bootargs: args.bootargs.clone(),
            disk: args.disk.clone().map(|d| (d, args.disk_ro)),
            trace: args.trace,
        };
        let code = loop {
            let vm = match Vm::new(&spec) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("fv-vmm : {e}");
                    break ExitCode::from(1);
                }
            };
            // Veilleur : signaux et délai.
            let stop = vm.stop_handle();
            let done = Arc::new(AtomicBool::new(false));
            let d = done.clone();
            let timeout = args.timeout;
            let trace = args.trace;
            let watcher = std::thread::spawn(move || {
                let start = std::time::Instant::now();
                while !d.load(Ordering::SeqCst) {
                    if TERM.load(Ordering::SeqCst)
                        || timeout.is_some_and(|t| start.elapsed() >= Duration::from_secs(t))
                    {
                        stop.power_off();
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                    if trace && start.elapsed().as_millis() % 2000 < 60 {
                        stop.sample_pc();
                    }
                }
            });
            let exit = vm.run();
            done.store(true, Ordering::SeqCst);
            let _ = watcher.join();
            match exit {
                VmExit::Reset => {
                    if TERM.load(Ordering::SeqCst) {
                        break ExitCode::SUCCESS;
                    }
                    eprintln!("fv-vmm : redémarrage de la machine");
                }
                VmExit::Off => break ExitCode::SUCCESS,
                VmExit::Error(e) => {
                    eprintln!("fv-vmm : erreur fatale : {e}");
                    break ExitCode::from(1);
                }
            }
        };
        if let Some(p) = &args.pid_file {
            let _ = std::fs::remove_file(p);
        }
        code
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn main() -> std::process::ExitCode {
    app::main()
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn main() {
    eprintln!("fv-vmm : nécessite macOS sur Apple Silicon");
    std::process::exit(1);
}
