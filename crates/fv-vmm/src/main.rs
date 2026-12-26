//! Binaire `fv-vmm` : lance une machine Ferrovisor. Doit être signé (même ad hoc) avec
//! l'entitlement `com.apple.security.hypervisor` (voir `scripts/build-vmm.sh`).

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod app {
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use fv_vmm::console::Hub;
    use fv_vmm::ctl::CtlServer;
    use fv_vmm::serial::Console;
    use fv_vmm::vm::{ControlHub, GpuSpec, NvmeSpec, Vm, VmExit, VmSpec};
    use fv_vmm::vnc::VncServer;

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
  --nvme CHEMIN         disque NVMe (image brute, blocs de 512 octets), répétable
  --nvme-ro CHEMIN      idem en lecture seule
  --cdrom CHEMIN        lecteur de CD-ROM AHCI/ATAPI en lecture seule (image ISO, blocs de 2048 octets),
                        répétable (6 au plus) : Windows PE ne monte l'ISO d'installation que sur un
                        vrai lecteur de CD ; nécessite le firmware avec la pile AHCI (phase 12)
  --iso CHEMIN          image ISO sur un NVMe en lecture seule, blocs de 2048 octets (support
                        d'installation, vu comme un CD par le firmware et par Windows)
  --no-acpi             ne fournit pas les tables ACPI (le firmware expose alors le device tree)
  --gpu MODE            ramfb (défaut : framebuffer du firmware, taille fixe) ou virtio (virtio-gpu 2D,
                        taille libre, EDID ; pilote viogpudo de Windows)
                        virgl : virtio-gpu 3D (Venus/Neptune par virglrenderer, pilote viogpu3d)
  --3d-prefix DIR       pile 3D (défaut : FV_VMM_3D_PREFIX, FV_3D_PREFIX, Resources/3d de l'app, ~/.ferrovisor/3d)
  --gpu-boot-screen     avec --gpu virtio : le firmware affiche son écran et GRUB (invités Linux)
  --gl-engine           avec --gpu virgl : moteur OpenGL (virgl/vrend, CGL) + Venus, pour un invité Linux (expérimental)
  --hostmem MIB         fenêtre de mémoire partagée du GPU 3D (puissance de 2, défaut 4096)
  --gpu-size LxH        taille annoncée au démarrage avec --gpu virtio (défaut 3840x2400)
  --audio               carte son Intel HD Audio, jouée sur les haut-parleurs du Mac
  --nested              virtualisation imbriquée : la VM peut lancer ses propres VM (puce M3 ou +)
  --usb                 contrôleur USB (prises pour les appareils du Mac)
  --mic                 avec --audio : ajoute un micro, celui du Mac (il faut l'accord de macOS)
  --rng                 générateur aléatoire virtio-rng (/dev/hwrng de Linux)
  --share TAG=DOSSIER[,ro][,uid=N][,gid=N]
                        dossier partagé virtio-fs (Linux : mount -t virtiofs TAG ...), répétable ;
                        l'invité voit uid:gid (1000 par défaut), jamais rien hors de DOSSIER
  --protect DOSSIER     jamais montré par un dossier partagé, même s'il est dedans ; répétable
  --extra-screens N     écrans en plus du principal (0 à 2) : `vnc2.sock`, `vnc3.sock` à côté de la socket --vnc
  --screen-mouse        souris relative pour ces écrans (invités Windows)
  --input               clavier et tablette virtio-input
  --vnc unix:CHEMIN     serveur VNC (RFB 3.8) de l'écran et des entrées, sur un socket Unix
  --qmp CHEMIN          socket de contrôle (QMP : system_powerdown, system_reset, quit,
                        query-status, screendump, send-key)
  --agent-socket CHEMIN port virtio-série de l'agent invité (virtio-console multiport) relié, en
                        client (reconnexion toutes les secondes), au socket Unix CHEMIN
  --tpm CHEMIN          TPM 2.0 CRB relayé vers le canal de contrôle d'un swtpm (socket Unix)
  --guestfwd A:P=CMD    connexions de l'invité vers A:P (réseau user) -> commande CMD (flux sur son
                        entrée/sortie, ex. smbd), répétable
  --net user            carte virtio-net sur un réseau utilisateur 10.0.2.0/24 (DHCP, DNS, NAT)
  --net socket=CHEMIN,mac=MAC[,local=CHEMIN][,id=net0][,link=down]
                        carte virtio-net reliée au démon fv-netd (socket datagramme du démon ; `local`
                        : notre socket, défaut CHEMIN.vm), répétable pour plusieurs cartes
  --agent-port NOM      nom du port (défaut io.github.ferrovisor.agent.0)
  --name TEXTE          nom de la VM (annoncé par le VNC)
  --screenshot FICHIER  capture PNG de l'écran (ramfb) à la sortie, sur SIGUSR1 et périodiquement
  --screenshot-every S  intervalle des captures périodiques (secondes)
  --dump-acpi DOSSIER   écrit à la sortie les tables ACPI installées par le firmware (diagnostic)
  --bootargs TEXTE      ligne de commande noyau (/chosen/bootargs)
  --trace               trace des sorties inattendues sur stderr
  --timeout SECONDES    arrête la machine après ce délai
";

    struct Args {
        gpu: GpuSpec,
        gl_prefix: Option<PathBuf>,
        gl_hostmem_mib: u64,
        gl_opengl: bool,
        gpu_boot_screen: bool,
        extra_screens: u32,
        screen_mouse: bool,
        input: bool,
        agent_socket: Option<PathBuf>,
        agent_port: String,
        tpm: Option<PathBuf>,
        net: bool,
        socket_nets: Vec<fv_vmm::dev::virtio_net::SocketNet>,
        guestfwd: Vec<fv_vmm::slirp::GuestFwd>,
        vnc: Option<PathBuf>,
        qmp: Option<PathBuf>,
        name: String,
        code: PathBuf,
        vars: PathBuf,
        memory: u64,
        cpus: u32,
        serial: String,
        serial_log: Option<PathBuf>,
        pid_file: Option<PathBuf>,
        disk: Option<PathBuf>,
        disk_ro: bool,
        nvme: Vec<NvmeSpec>,
        cdroms: Vec<PathBuf>,
        no_acpi: bool,
        screenshot: Option<PathBuf>,
        screenshot_every: Option<u64>,
        dump_acpi: Option<PathBuf>,
        bootargs: Option<String>,
        trace: bool,
        paused: bool,
        rtc_localtime: bool,
        rng: bool,
        audio: bool,
        mic: bool,
        protect: Vec<std::path::PathBuf>,
        usb: bool,
        nested: bool,
        shares: Vec<fv_vmm::dev::virtio_fs::ShareSpec>,
        timeout: Option<u64>,
    }

    fn parse() -> Result<Args, String> {
        let mut it = std::env::args().skip(1);
        let mut a = Args {
            gpu: GpuSpec::Ramfb,
            gl_prefix: None,
            gl_hostmem_mib: 4096,
            gl_opengl: false,
            gpu_boot_screen: false,
            extra_screens: 0,
            screen_mouse: false,
            input: false,
            agent_socket: None,
            tpm: None,
            net: false,
            socket_nets: Vec::new(),
            guestfwd: Vec::new(),
            agent_port: "io.github.ferrovisor.agent.0".into(),
            vnc: None,
            qmp: None,
            name: "VM".into(),
            code: PathBuf::new(),
            vars: PathBuf::new(),
            memory: 1024,
            cpus: 1,
            serial: "stdio".into(),
            serial_log: None,
            pid_file: None,
            disk: None,
            disk_ro: false,
            nvme: Vec::new(),
            cdroms: Vec::new(),
            no_acpi: false,
            screenshot: None,
            screenshot_every: None,
            dump_acpi: None,
            bootargs: None,
            trace: false,
            paused: false,
            rtc_localtime: false,
            rng: false,
            audio: false,
            mic: false,
            protect: Vec::new(),
            usb: false,
            nested: false,
            shares: Vec::new(),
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
                "--nvme" | "--nvme-ro" => {
                    let path: PathBuf = val(&k)?.into();
                    a.nvme.push(NvmeSpec {
                        path,
                        readonly: k == "--nvme-ro",
                        block_size: 512,
                    });
                }
                "--cdrom" => a.cdroms.push(val("--cdrom")?.into()),
                "--iso" => a.nvme.push(NvmeSpec {
                    path: val("--iso")?.into(),
                    readonly: true,
                    block_size: 2048,
                }),
                "--no-acpi" => a.no_acpi = true,
                "--gpu" => {
                    let v = val("--gpu")?;
                    let (w, h) = match &a.gpu {
                        GpuSpec::Virtio { width, height } | GpuSpec::Virgl { width, height } => {
                            (*width, *height)
                        }
                        GpuSpec::Ramfb => (3840, 2400),
                    };
                    a.gpu = match v.as_str() {
                        "ramfb" => GpuSpec::Ramfb,
                        "virtio" => GpuSpec::Virtio {
                            width: w,
                            height: h,
                        },
                        "virgl" => GpuSpec::Virgl {
                            width: w,
                            height: h,
                        },
                        o => return Err(format!("--gpu : ramfb, virtio ou virgl (reçu {o})")),
                    };
                }
                "--gpu-size" => {
                    let v = val("--gpu-size")?;
                    let (w, h) = v
                        .split_once('x')
                        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                        .filter(|(w, h): &(u32, u32)| {
                            (64..=8192).contains(w) && (64..=8192).contains(h)
                        })
                        .ok_or("--gpu-size : LARGEURxHAUTEUR entre 64 et 8192")?;
                    a.gpu = match a.gpu {
                        GpuSpec::Virgl { .. } => GpuSpec::Virgl {
                            width: w,
                            height: h,
                        },
                        _ => GpuSpec::Virtio {
                            width: w,
                            height: h,
                        },
                    };
                }
                "--gl-engine" => a.gl_opengl = true,
                "--gpu-boot-screen" => a.gpu_boot_screen = true,
                "--extra-screens" => {
                    a.extra_screens = val("--extra-screens")?
                        .parse()
                        .ok()
                        .filter(|n| *n <= fv_vmm::screens::MAX_EXTRA)
                        .ok_or("--extra-screens : 0, 1 ou 2 attendu")?;
                }
                "--screen-mouse" => a.screen_mouse = true,
                "--3d-prefix" => a.gl_prefix = Some(val("--3d-prefix")?.into()),
                "--hostmem" => {
                    a.gl_hostmem_mib = val("--hostmem")?
                        .parse()
                        .ok()
                        .filter(|m: &u64| m.is_power_of_two() && (16..=65536).contains(m))
                        .ok_or("--hostmem : puissance de 2 en Mio entre 16 et 65536")?;
                }
                "--input" => a.input = true,
                "--agent-socket" => a.agent_socket = Some(val("--agent-socket")?.into()),
                "--net" => match val("--net")?.as_str() {
                    "user" => a.net = true,
                    "none" => a.net = false,
                    o if o.starts_with("socket=") => a
                        .socket_nets
                        .push(fv_vmm::dev::virtio_net::SocketNet::parse(o)?),
                    o => return Err(format!("--net : user, none ou socket=… (reçu {o})")),
                },
                "--guestfwd" => a
                    .guestfwd
                    .push(fv_vmm::slirp::GuestFwd::parse(&val("--guestfwd")?)?),
                "--tpm" => a.tpm = Some(val("--tpm")?.into()),
                "--agent-port" => a.agent_port = val("--agent-port")?,
                "--vnc" => {
                    let v = val("--vnc")?;
                    let p = v
                        .strip_prefix("unix:")
                        .ok_or("--vnc : unix:CHEMIN attendu")?;
                    a.vnc = Some(p.into());
                }
                "--qmp" => a.qmp = Some(val("--qmp")?.into()),
                "--name" => a.name = val("--name")?,
                "--screenshot" => a.screenshot = Some(val("--screenshot")?.into()),
                "--screenshot-every" => {
                    a.screenshot_every = Some(
                        val("--screenshot-every")?
                            .parse()
                            .map_err(|_| "--screenshot-every : nombre attendu")?,
                    )
                }
                "--dump-acpi" => a.dump_acpi = Some(val("--dump-acpi")?.into()),
                "--bootargs" => a.bootargs = Some(val("--bootargs")?),
                "--trace" => a.trace = true,
                "--paused" => a.paused = true,
                // Restauration d'un instantané à chaud : le compteur virtuel de l'invité reprend
                // à la valeur sauvegardée au lieu de rattraper le temps écoulé (voir vmsnap.rs).
                // Lu une fois, ici, avant tout fil : réglage du processus.
                "--restore-clock-frozen" => {
                    std::env::set_var("FV_VMM_RESTORE_CLOCK_FROZEN", "1");
                }
                "--rtc-localtime" => a.rtc_localtime = true,
                "--rng" => a.rng = true,
                "--audio" => a.audio = true,
                "--nested" => a.nested = true,
                "--mic" => a.mic = true,
                "--usb" => a.usb = true,
                "--protect" => a.protect.push(val("--protect")?.into()),
                "--share" => a
                    .shares
                    .push(fv_vmm::dev::virtio_fs::ShareSpec::parse(&val("--share")?)?),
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
    static SNAP: AtomicBool = AtomicBool::new(false);

    extern "C" fn on_signal(_: libc::c_int) {
        TERM.store(true, Ordering::SeqCst);
    }

    extern "C" fn on_usr1(_: libc::c_int) {
        SNAP.store(true, Ordering::SeqCst);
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
        fv_fspass::protect(&args.protect);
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
        // Écran, entrées et contrôle : sockets prêts avant que le fichier pid n'annonce la VM.
        let hub = Hub::new();
        let chub = ControlHub::new();
        let mut vnc = Vec::new();
        let extra_hubs: Vec<_> = (0..args.extra_screens).map(|_| Hub::new()).collect();
        let mut qmp = None;
        if let Some(p) = &args.vnc {
            match VncServer::serve(p, hub.clone(), &format!("Ferrovisor ({})", args.name), true) {
                Ok(s) => vnc.push(s),
                Err(e) => {
                    eprintln!("fv-vmm : socket VNC {} : {e}", p.display());
                    return ExitCode::from(1);
                }
            }
            for (i, h) in extra_hubs.iter().enumerate() {
                let p = p.with_file_name(format!("vnc{}.sock", i + 2));
                let name = format!("Ferrovisor ({}) {}", args.name, i + 2);
                match VncServer::serve(&p, h.clone(), &name, false) {
                    Ok(s) => vnc.push(s),
                    Err(e) => {
                        eprintln!("fv-vmm : socket VNC {} : {e}", p.display());
                        return ExitCode::from(1);
                    }
                }
            }
            // Sans elle, l'app affiche tout par RFB : une erreur n'arrête rien.
            let image = p.with_file_name("image.sock");
            if let Some(Err(e)) = fv_vmm::direct::direct().map(|d| d.serve(&image)) {
                eprintln!("fv-vmm : socket {} : {e}", image.display());
            }
        }
        if let Some(p) = &args.qmp {
            match CtlServer::serve(p, chub.clone(), hub.clone()) {
                Ok(s) => qmp = Some(s),
                Err(e) => {
                    eprintln!("fv-vmm : socket de contrôle {} : {e}", p.display());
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
        // Un processeur virtuel ou le fil du disque qui panique laisse une VM figée, sans fin ni message
        // pour l'app : mieux vaut un arrêt net, que l'app sait signaler.
        let report = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            report(info);
            let name = std::thread::current().name().unwrap_or("").to_string();
            if name.starts_with("vcpu") || name == "nvme-io" {
                std::process::exit(101);
            }
        }));
        fv_vmm::logguard::spawn_stderr_guard(fv_vmm::logguard::MAX_LOG_BYTES);
        // SAFETY: le gestionnaire ne fait qu'écrire un booléen atomique.
        unsafe {
            libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
            libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
            libc::signal(libc::SIGUSR1, on_usr1 as *const () as libc::sighandler_t);
        }

        // TPM : la liaison avec swtpm survit aux redémarrages (la fermer arrêterait swtpm).
        let tpm = match &args.tpm {
            Some(p) => match fv_vmm::dev::tpm_crb::SwtpmLink::connect(p) {
                Ok(l) => Some(l),
                Err(e) => {
                    eprintln!("fv-vmm : {e}");
                    return ExitCode::from(1);
                }
            },
            None => None,
        };
        let mut spec = VmSpec {
            cpus: args.cpus,
            ram_mib: args.memory,
            code: args.code.clone(),
            vars: args.vars.clone(),
            console: console.clone(),
            bootargs: args.bootargs.clone(),
            disk: args.disk.clone().map(|d| (d, args.disk_ro)),
            nvme: args.nvme.clone(),
            cdroms: args.cdroms.clone(),
            acpi: !args.no_acpi,
            gpu: args.gpu,
            gl_prefix: args.gl_prefix.clone(),
            gl_hostmem_mib: args.gl_hostmem_mib,
            gl_opengl: args.gl_opengl,
            gpu_boot_screen: args.gpu_boot_screen,
            extra_screens: args.extra_screens,
            screen_mouse: args.screen_mouse,
            input: args.input,
            agent: args
                .agent_socket
                .clone()
                .map(|p| (args.agent_port.clone(), p)),
            tpm,
            net: args.net,
            socket_nets: args.socket_nets.clone(),
            guestfwd: args.guestfwd.clone(),
            trace: args.trace,
            paused: args.paused,
            rtc_localtime: args.rtc_localtime,
            rng: args.rng,
            audio: args.audio,
            mic: args.mic,
            usb: args.usb,
            nested: args.nested,
            shares: args.shares,
        };
        let mut confined = false;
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
            hub.attach(stop.console());
            for (h, c) in extra_hubs.iter().zip(stop.extra_consoles()) {
                h.attach(c);
            }
            chub.attach(stop.clone());
            let final_handle = stop.clone();
            let done = Arc::new(AtomicBool::new(false));
            let d = done.clone();
            let timeout = args.timeout;
            let trace = args.trace;
            let shot = args.screenshot.clone();
            let every = args.screenshot_every;
            let run_dir = args
                .pid_file
                .as_ref()
                .and_then(|p| p.parent())
                .map(std::path::Path::to_path_buf);
            let watcher = std::thread::spawn(move || {
                let start = std::time::Instant::now();
                let mut last_shot = start;
                let take = |why: &str| {
                    if let Some(p) = &shot {
                        if let Err(e) = stop.screenshot(p) {
                            if trace {
                                eprintln!("fv-vmm : capture ({why}) : {e}");
                            }
                        }
                    }
                };
                while !d.load(Ordering::SeqCst) {
                    if TERM.load(Ordering::SeqCst)
                        || timeout.is_some_and(|t| start.elapsed() >= Duration::from_secs(t))
                    {
                        take("arrêt");
                        stop.power_off();
                        return;
                    }
                    if SNAP.swap(false, Ordering::SeqCst) {
                        take("SIGUSR1");
                    }
                    if every.is_some_and(|s| last_shot.elapsed() >= Duration::from_secs(s)) {
                        last_shot = std::time::Instant::now();
                        take("périodique");
                    }
                    fv_vmm::diskfull::check(run_dir.as_deref(), || {
                        fv_vmm::ctl::Control::pause(&stop)
                    });
                    // Le tracé échantillonne à cette cadence ; sinon, quelques réveils suffisent.
                    std::thread::park_timeout(Duration::from_millis(if trace { 50 } else { 200 }));
                    if trace && start.elapsed().as_millis() % 2000 < 60 {
                        stop.sample_pc();
                    }
                }
            });
            // Après la création de la carte graphique, qui lance le serveur de rendu 3D ; une fois pour toutes.
            if !std::mem::replace(&mut confined, true) {
                let programs: Vec<_> = args
                    .guestfwd
                    .iter()
                    .filter_map(|g| {
                        fv_net::nat::split_command(&g.command)
                            .ok()?
                            .first()
                            .cloned()
                    })
                    .map(std::path::PathBuf::from)
                    .collect();
                match fv_vmm::sandbox::enter(&programs) {
                    Ok(()) => eprintln!("fv-vmm : bac à sable actif"),
                    Err(e) => eprintln!("fv-vmm : bac à sable indisponible : {e}"),
                }
            }
            let exit = vm.run();
            hub.detach();
            extra_hubs.iter().for_each(|h| h.detach());
            chub.detach();
            done.store(true, Ordering::SeqCst);
            watcher.thread().unpark();
            let _ = watcher.join();
            // Dernière capture et tables ACPI : la RAM invité reste lisible après l'arrêt.
            if let Some(p) = &args.screenshot {
                if final_handle.screenshot(p).is_err() && args.trace {
                    eprintln!("fv-vmm : pas d'écran à capturer");
                }
            }
            if let Some(dir) = &args.dump_acpi {
                match final_handle.dump_acpi(dir) {
                    Ok(n) => eprintln!(
                        "fv-vmm : {} tables ACPI écrites dans {}",
                        n.len(),
                        dir.display()
                    ),
                    Err(e) => eprintln!("fv-vmm : tables ACPI : {e}"),
                }
            }
            match exit {
                VmExit::Reset => {
                    if TERM.load(Ordering::SeqCst) || chub.quit_requested() {
                        break ExitCode::SUCCESS;
                    }
                    eprintln!("fv-vmm : redémarrage de la machine");
                    // `--paused` ne vaut que pour le premier départ (chargement d'un instantané) :
                    // sinon la machine recréée attendrait un `cont` que personne n'enverra.
                    spec.paused = false;
                }
                VmExit::Off => break ExitCode::SUCCESS,
                VmExit::Error(e) => {
                    eprintln!("fv-vmm : erreur fatale : {e}");
                    break ExitCode::from(1);
                }
            }
        };
        drop(vnc);
        if let Some(d) = fv_vmm::direct::direct() {
            d.close();
        }
        drop(qmp);
        // GPU 3D : libère le moteur de rendu et écrit le journal de commandes avant de sortir.
        fv_vmm::dev::virtio_gpu3d::shutdown_worker(std::time::Duration::from_secs(5));
        // `smbd` (enfant direct) s'arrête avec ses sockets, mais ses assistants `samba-dcerpcd` et
        // `rpcd_*` se détachent : on arrête ceux de cette VM, et d'elle seule (étape 19d).
        for g in &args.guestfwd {
            let conf = fv_net::nat::split_command(&g.command)
                .ok()
                .and_then(|argv| {
                    fv_net::smbreap::conf_of_command(&argv).map(std::path::PathBuf::from)
                });
            if let Some(conf) = conf {
                let r =
                    fv_net::smbreap::reap_share_processes(&conf, std::time::Duration::from_secs(2));
                if r != Default::default() {
                    eprintln!(
                        "fv-vmm : processus Samba de la VM arrêtés ({} SIGTERM, {} SIGKILL)",
                        r.terminated, r.killed
                    );
                }
            }
        }
        if let Some(p) = &args.pid_file {
            let _ = std::fs::remove_file(p);
        }
        code
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn main() -> std::process::ExitCode {
    // Une app lancée par le Finder donne 256 descripteurs à ses enfants. La 3D de Windows en ouvre un
    // par surface partagée : au-delà, plus aucune image ne se crée et le bureau devient noir. Fait
    // avant tout le reste : les processus de rendu héritent de la limite.
    fv_fspass::raise_nofile_limit();
    // Processus du moteur OpenGL d'une VM Linux, lancé par la machine elle-même.
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == "--gl-server") {
        let args: Vec<_> = args.collect();
        return match fv_vmm::glproc::serve(&args) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("[fv-vmm] moteur OpenGL : {e}");
                std::process::ExitCode::from(1)
            }
        };
    }
    app::main()
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn main() {
    eprintln!("fv-vmm : nécessite macOS sur Apple Silicon");
    std::process::exit(1);
}
