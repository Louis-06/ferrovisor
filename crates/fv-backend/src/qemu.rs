//! Backend QEMU (HVF) avec TPM émulé par swtpm.

use std::fs;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use fv_config::{DisplayFrontend, GpuMode, GuestOs, VmBundle, VmConfig};
use tracing::{debug, info, warn};

use crate::process::{
    pid_alive, read_pid, signal, spawn_detached, stop_timeout_message, tail, wait_gone,
    wait_gone_with_grace,
};
use crate::sharing::{self, SambaTools, ShareLaunch, ShareLayout};
use crate::tools::{ResolvedTools, Tools};
use crate::usb::{
    capture_support, host_device_add, kind_of_id, manual_id, redir_chardev, redir_chardev_add,
    redir_device_add, redir_id, redir_ids_vid_pid, rule_id, test_image_id, test_node, usb_ids,
    CaptureSupport, UsbAttachSpec, UsbAttached, UsbAttachedKind, XHCI_BUS,
};
use crate::{
    qmp::QmpClient, qmp_execute, qmp_execute_with, Backend, BackendError, DiskSnapshot, ProgressFn,
    RunState, RunningVm, StartOptions, VmState,
};

/// Longueur maximale d'un chemin de socket Unix sur macOS (sun_path = 104 octets, NUL inclus).
const SOCKET_PATH_MAX: usize = 103;
const SWTPM_SOCKET_TIMEOUT: Duration = Duration::from_secs(5);
const QEMU_START_TIMEOUT: Duration = Duration::from_secs(10);
/// Âge minimal de `swtpm.pid` avant de considérer un swtpm sans QEMU comme orphelin.
const ORPHAN_SWTPM_MIN_AGE: Duration = Duration::from_secs(30);
/// Noeud bloc et périphérique USB du média des outils (branchement à chaud).
const TOOLS_NODE: &str = "fvtools";
const TOOLS_DEVICE: &str = "fvtools-dev";
const TOOLS_CD: &str = "fvtools-cd";
/// Port USB fixe du lecteur des outils (xHCI) : le port fait partie de l'identité du périphérique
/// dans l'état sauvegardé (`snapshot-load`). Sans port imposé, QEMU en donne un autre après un
/// débranchement (la liste des ports libres tourne) et le chargement d'un instantané à chaud
/// échoue (« Unknown section … usb-storage »). Le xHCI n'a que 4 ports : 1 et 2 pour le clavier
/// et la tablette, 3 pour les outils (le port qu'ils prenaient déjà au démarrage) ; les CD
/// d'installation et unattend (3 et 4) ne coexistent pas avec le média des outils.
const TOOLS_USB_PORT: &str = "3";
/// Nom du port virtio-série de l'agent invité.
pub const AGENT_PORT_NAME: &str = "io.github.ferrovisor.agent.0";
/// QEMU est client du relais d'agent et retente la connexion toutes les `n` ms.
const AGENT_RECONNECT_MS: u32 = 1000;
const RELAY_BINARY: &str = "fv-agent-relay";
const RELAY_START_TIMEOUT: Duration = Duration::from_secs(5);
const DEVICE_DELETED_TIMEOUT: Duration = Duration::from_secs(5);
const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(60);
const FORCED_STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// Lignes ajoutées à un journal depuis l'offset `from`.
fn new_log_lines(path: &Path, from: u64) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = fs::File::open(path) else {
        return Vec::new();
    };
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(from)).is_err() || f.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    String::from_utf8_lossy(&buf)
        .lines()
        .map(str::to_string)
        .collect()
}

/// Message clair pour un `device_add` USB refusé par QEMU.
fn usb_add_error(e: &BackendError) -> BackendError {
    let msg = e.to_string();
    if msg.contains("no free port") || msg.contains("free port") {
        BackendError::Usb(
            "plus de port USB libre sur le xHCI de la VM (4 ports : clavier, tablette, média des \
             outils… ; `fvctl usb <vm> ports 8` après arrêt de la VM, ou débranchez un appareil)"
                .into(),
        )
    } else {
        BackendError::Usb(msg)
    }
}

/// Échappe une valeur pour les options QEMU `clé=valeur,...` (la virgule se double).
fn esc(p: &Path) -> String {
    p.to_string_lossy().replace(',', ",,")
}

/// Binaire du relais d'agent : `FV_AGENT_RELAY`, sinon à côté de l'exécutable courant (fvctl,
/// `Ferrovisor.app/Contents/MacOS`) ou un cran au-dessus (binaires de test dans `deps/`).
pub fn relay_binary() -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let is_exe = |p: &PathBuf| {
        p.metadata()
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    };
    if let Some(p) = std::env::var_os("FV_AGENT_RELAY").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let found = [Some(dir), dir.parent()]
        .into_iter()
        .flatten()
        .map(|d| d.join(RELAY_BINARY))
        .find(is_exe);
    found
}

/// Ligne de commande du relais d'agent (fonction pure).
pub fn build_relay_args(bundle: &VmBundle) -> Vec<String> {
    vec![bundle.root().to_string_lossy().into_owned()]
}

/// Construit les arguments de `swtpm` (fonction pure).
pub fn build_swtpm_args(bundle: &VmBundle) -> Vec<String> {
    let p = |p: PathBuf| p.to_string_lossy().into_owned();
    vec![
        "socket".into(),
        "--tpm2".into(),
        "--tpmstate".into(),
        format!("dir={}", p(bundle.tpm_dir())),
        "--ctrl".into(),
        format!("type=unixio,path={}", p(bundle.tpm_socket())),
        "--log".into(),
        format!("file={}", p(bundle.swtpm_log())),
        "--pid".into(),
        format!("file={}", p(bundle.swtpm_pid_file())),
        "--terminate".into(),
    ]
}

/// Construit les arguments de `qemu-system-aarch64` (fonction pure).
///
/// `tools_iso` : chemin de l'ISO « Outils Ferrovisor », utilisée si `config.tools_media`.
pub fn build_qemu_args(
    config: &VmConfig,
    bundle: &VmBundle,
    firmware_code: &Path,
    tools_iso: Option<&Path>,
) -> Vec<String> {
    build_qemu_args_with_share(config, bundle, firmware_code, tools_iso, None)
}

/// Comme [`build_qemu_args`], avec la redirection SMB (`guestfwd`) du dossier partagé.
pub fn build_qemu_args_with_share(
    config: &VmConfig,
    bundle: &VmBundle,
    firmware_code: &Path,
    tools_iso: Option<&Path>,
    share: Option<&ShareLaunch>,
) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| (*s).to_string()));

    push(&["-name", &config.name]);
    push(&[
        "-machine",
        "virt,highmem=on",
        "-accel",
        "hvf",
        "-cpu",
        "host",
    ]);
    push(&["-smp", &config.cpus.to_string()]);
    push(&["-m", &config.memory_mib.to_string()]);
    push(&[
        "-drive",
        &format!(
            "if=pflash,format=raw,unit=0,file={},readonly=on",
            esc(firmware_code)
        ),
    ]);
    push(&[
        "-drive",
        &format!(
            "if=pflash,format=raw,unit=1,file={}",
            esc(&bundle.efi_vars_path())
        ),
    ]);
    push(&[
        "-chardev",
        &format!("socket,id=chrtpm,path={}", esc(&bundle.tpm_socket())),
        "-tpmdev",
        "emulator,id=tpm0,chardev=chrtpm",
        "-device",
        // ppi=off : sous HVF sur Apple Silicon, la zone RAM PPI du TPM n'est pas alignée
        // sur les pages de 16 Kio et QEMU échoue avec HV_BAD_ARGUMENT au démarrage.
        "tpm-tis-device,tpmdev=tpm0,ppi=off",
    ]);
    // Windows 11 : virtio-gpu (pilote viogpudo) ; autres invités : ramfb. La taille de démarrage
    // 3840x2400 fixe la mémoire d'écran du pilote (~37 Mio) et donc la plus grande résolution
    // acceptable ensuite (Retina compris) ; l'app redimensionne dès la connexion de l'écran.
    let gpu_device = gpu_device_arg(config);
    push(&[
        "-device",
        &gpu_device,
        "-device",
        &xhci_device_arg(config),
        "-device",
        "usb-kbd",
        "-device",
        "usb-tablet",
    ]);

    push(&[
        "-drive",
        &format!(
            "if=none,id=disk0,file={},format=qcow2,discard=unmap",
            esc(&bundle.disk_path())
        ),
        "-device",
        "nvme,drive=disk0,serial=ferrovisor0,bootindex=1",
    ]);
    if let Some(iso) = &config.install_iso {
        push(&[
            "-drive",
            &format!("if=none,id=cd0,media=cdrom,file={},readonly=on", esc(iso)),
            "-device",
            "usb-storage,drive=cd0,removable=true,bootindex=0",
        ]);
    }
    if crate::unattend::applies_to(config) {
        // Second média : autounattend.xml (contournement Secure Boot / réseau OOBE), sans bootindex.
        push(&[
            "-drive",
            &format!(
                "if=none,id=cd1,media=cdrom,file={},readonly=on",
                esc(&bundle.unattend_iso())
            ),
            "-device",
            "usb-storage,drive=cd1,removable=true",
        ]);
    }
    if config.os == GuestOs::Windows11Arm {
        // Périphériques virtio permanents (pilotes installés depuis le média des outils) :
        // canal du futur agent invité, ballon mémoire et générateur aléatoire.
        push(&[
            "-device",
            "virtio-serial-pci,id=vser0",
            "-chardev",
            &format!(
                "socket,id=fvagent,path={},reconnect-ms={AGENT_RECONNECT_MS}",
                esc(&bundle.agent_qemu_socket())
            ),
            "-device",
            &format!("virtserialport,bus=vser0.0,chardev=fvagent,name={AGENT_PORT_NAME}"),
            "-device",
            "virtio-balloon-pci",
            "-device",
            "virtio-rng-pci",
        ]);
        if let (true, Some(iso)) = (config.tools_media, tools_iso) {
            // -blockdev (et non -drive) : le noeud `fvtools` peut ensuite être retiré à chaud
            // (`blockdev-del`) et rajouté sous le même nom. `usb-bot` + `scsi-cd` (et non
            // `usb-storage`, qui exposerait un disque `scsi-hd` pour un -blockdev) : Windows
            // ne monte un système de fichiers ISO 9660 que sur un lecteur de CD-ROM.
            push(&[
                "-blockdev",
                &format!(
                    "driver=raw,node-name={TOOLS_NODE},read-only=on,file.driver=file,file.filename={},file.read-only=on",
                    esc(iso)
                ),
                "-device",
                &format!("usb-bot,id={TOOLS_DEVICE},port={TOOLS_USB_PORT}"),
                "-device",
                &format!("scsi-cd,bus={TOOLS_DEVICE}.0,id={TOOLS_CD},drive={TOOLS_NODE}"),
            ]);
        }
    }
    // Règles « toujours connecter » (phase 9) : QEMU connecte l'appareil dès qu'il est présent
    // sur le Mac et le rend au Mac quand on le débranche. Un `usb-host` réserve un port dès sa
    // création, même sans appareil : il vient APRÈS les périphériques à port imposé (média des
    // outils, port 3), sinon il leur prend leur port.
    // VM « USB capturé » (phase 9b) : les appareils déjà branchés qui ont un pilote macOS sont
    // captés par l'assistant après le démarrage (`usb_apply_rules`), pas par un `usb-host` qui
    // échouerait à les réserver.
    let host_devices = if config.usb.redir {
        crate::usb::list_host_devices().unwrap_or_default()
    } else {
        Vec::new()
    };
    for r in &config.usb.rules {
        if host_devices.iter().any(|d| {
            d.vendor_id == r.vendor_id
                && d.product_id == r.product_id
                && d.interfaces.iter().any(|i| i.has_driver)
        }) {
            continue;
        }
        push(&[
            "-device",
            &crate::usb::rule_device_arg(r.vendor_id, r.product_id),
        ]);
    }
    // Dossier partagé : même mécanisme que `smb=` de QEMU, mais avec notre smbd et notre
    // smb.conf (voir `sharing`). La redirection est dans le réseau « user » de la carte.
    // Avec des cartes `network.adapters` (étape 15a) : un socket datagramme par carte vers
    // `fv-netd` (le `smbd` est alors derrière 10.0.2.4 du réseau, pas ici). Sinon, mode `user`
    // historique, inchangé.
    let nics = crate::netcards::nics(config, bundle);
    if nics.is_empty() {
        match share {
            Some(s) => push(&[
                "-nic",
                &format!(
                    "user,model=virtio-net-pci,{}",
                    crate::sharing::guestfwd_option(&s.smbd_command)
                ),
            ]),
            None => push(&["-nic", "user,model=virtio-net-pci"]),
        }
    }
    for n in &nics {
        push(&[
            "-netdev",
            &format!(
                "dgram,id=net{},local.type=fd,local.str={}",
                n.index,
                crate::netcards::QEMU_FD_BASE + n.index as i32,
            ),
            "-device",
            &format!("virtio-net-pci,netdev=net{},mac={}", n.index, n.mac),
        ]);
    }
    // Windows lit le RTC en heure locale ; Linux en UTC.
    push(&[
        "-rtc",
        if config.is_linux() {
            "base=utc"
        } else {
            "base=localtime"
        },
    ]);
    // GPU 3D (phase 7a) : `virtio-gpu-gl` exige un affichage QEMU compatible GL. `cocoa,gl=es`
    // (fenêtre QEMU, ANGLE/Metal) n'accepte pas le VNC (« incompatible with the GL context »),
    // mais `egl-headless` (même ANGLE, sans fenêtre) relit chaque image dans la surface 2D de la
    // console : le VNC, donc l'app, fonctionne alors sans changement. Le scanout de Neptune
    // (blob en mémoire partagée) est copié dans cette surface par notre correctif QEMU
    // (`scripts/lib/qemu-fv-scanout.patch`). Sur les autres invités `display.gpu` est ignoré.
    let virgl = config.os == GuestOs::Windows11Arm && config.display.gpu == GpuMode::Virgl;
    match config.display.frontend {
        DisplayFrontend::QemuWindow if virgl => push(&["-display", "cocoa,gl=es"]),
        DisplayFrontend::QemuWindow => push(&["-display", "cocoa"]),
        // lock-key-sync=off : sinon QEMU déduit l'état de Verr. maj. de la casse du keysym.
        // Ferrovisor envoie des scancodes physiques avec un keysym toujours en minuscule,
        // donc « Maj + g » ferait basculer Verr. maj. et produirait une minuscule.
        DisplayFrontend::App => {
            push(&[
                "-display",
                if virgl { "egl-headless,gl=es" } else { "none" },
                "-vnc",
                &format!("unix:{},lock-key-sync=off", esc(&bundle.vnc_socket())),
            ]);
        }
    }
    push(&[
        "-qmp",
        &format!("unix:{},server=on,wait=off", esc(&bundle.qmp_socket())),
    ]);
    push(&["-pidfile", &bundle.qemu_pid_file().to_string_lossy()]);
    a
}

/// Ce qui manque sur cette machine pour démarrer la VM sous QEMU (vide : tout est là).
pub fn missing_for_qemu(config: &VmConfig) -> Vec<String> {
    let tools = crate::tools::Tools::discover();
    let fw = tools.ferrovisor_firmware.is_some();
    let mut v = Vec::new();
    match tools.resolve() {
        Ok(_) => {}
        Err(BackendError::MissingTools(m)) => v.push(m),
        Err(e) => v.push(e.to_string()),
    }
    if (config.firmware.ferrovisor || config.firmware.secure_boot) && !fw {
        v.push("firmware Ferrovisor (scripts/build-firmware.sh)".to_string());
    }
    v
}

/// Taille de la fenêtre mémoire des blobs 3D (`hostmem`, BAR de `virtio-gpu-gl`) pour une VM de
/// `memory_mib` Mio : toujours 4 Gio. 1 Gio et 2 Gio ne suffisent pas : l'écran de connexion à
/// 3840x2400 et DWM épuisent la fenêtre (RESOURCE_CREATE_BLOB refusé, erreur 0x1200, écran
/// inactif), mesuré sur win11-test (4 Gio de RAM). Ce n'est qu'un espace d'adressage : la mémoire
/// n'est consommée qu'à l'usage, indépendamment de la RAM de la VM.
pub fn hostmem_mib(_memory_mib: u64) -> u64 {
    4096
}

/// Argument `-device` du contrôleur xHCI : `p2`/`p3` seulement s'ils diffèrent du défaut de QEMU
/// (le matériel des VM existantes ne change pas).
pub fn xhci_device_arg(config: &VmConfig) -> String {
    let ports = config.usb.ports;
    if ports == fv_config::DEFAULT_XHCI_PORTS {
        "qemu-xhci,id=xhci".to_string()
    } else {
        format!(
            "qemu-xhci,id=xhci,p2={ports},p3={}",
            fv_config::DEFAULT_XHCI_PORTS
        )
    }
}

/// Périphérique graphique de l'invité. Windows 11 : virtio-gpu 2D (pilote viogpudo), ou, avec
/// `display.gpu = "virgl"` (accélération 3D, expérimental), `virtio-gpu-gl-pci` avec blobs,
/// Venus (Vulkan) et Neptune (Direct3D 11 par DXMT) : pilote viogpu3d, QEMU 3D unique.
/// `FV_3D_HOSTMEM` (débogage) remplace la taille calculée par [`hostmem_mib`] ;
/// `FV_3D_NEPTUNE=0` désactive Neptune. Les autres invités gardent `ramfb`.
pub fn gpu_device_arg(config: &VmConfig) -> String {
    if config.is_linux() {
        // Étape 16a : pilote DRM `virtio_gpu` du noyau.
        return "virtio-gpu-pci".into();
    }
    if config.os != GuestOs::Windows11Arm {
        return "ramfb".into();
    }
    match config.display.gpu {
        GpuMode::Virtio => "virtio-gpu-pci,xres=3840,yres=2400".into(),
        GpuMode::Virgl => {
            let hostmem = std::env::var("FV_3D_HOSTMEM")
                .ok()
                .filter(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric()))
                .unwrap_or_else(|| format!("{}M", hostmem_mib(config.memory_mib)));
            let neptune = if std::env::var_os("FV_3D_NEPTUNE").is_some_and(|v| v == "0") {
                ""
            } else {
                ",neptune=on"
            };
            format!(
                "virtio-gpu-gl-pci,xres=3840,yres=2400,blob=on,hostmem={hostmem},venus=on{neptune}"
            )
        }
    }
}

/// Met entre apostrophes un argument s'il contient des caractères spéciaux pour le shell.
pub fn shell_quote(s: &str) -> String {
    let safe = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=,@+%".contains(c));
    if safe {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn command_line(program: &Path, args: &[String]) -> String {
    std::iter::once(program.to_string_lossy().into_owned())
        .chain(args.iter().cloned())
        .map(|s| shell_quote(&s))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Session QMP ouverte sur une VM (`ctl` : même socket, pour régler les délais de lecture).
pub(crate) struct QmpSession {
    pub(crate) client: QmpClient<UnixStream>,
    pub(crate) ctl: UnixStream,
}

/// Backend QEMU.
#[derive(Debug, Clone, Default)]
pub struct QemuBackend {
    tools: Option<Tools>,
    data_root: Option<PathBuf>,
}

impl QemuBackend {
    /// Backend dont les outils sont découverts à chaque opération (env, `$PATH`, Homebrew).
    pub fn new() -> Self {
        Self::default()
    }

    /// Backend avec des outils imposés (tests).
    pub fn with_tools(tools: Tools) -> Self {
        Self {
            tools: Some(tools),
            data_root: None,
        }
    }

    /// Fixe le dossier de données (par défaut `fv_config::data_root()`) : `tools/` y est cherché.
    pub fn with_data_root(mut self, root: PathBuf) -> Self {
        self.data_root = Some(root);
        self
    }

    /// ISO des outils à brancher au démarrage, si elle existe.
    fn tools_iso(&self) -> Option<PathBuf> {
        let root = self.data_root.clone().unwrap_or_else(fv_config::data_root);
        Some(crate::tools_media::tools_iso_path(&root.join("tools"))).filter(|p| p.is_file())
    }

    pub(crate) fn tools(&self) -> Result<ResolvedTools, BackendError> {
        self.tools.clone().unwrap_or_else(Tools::discover).resolve()
    }

    /// Arguments QEMU supplémentaires de débogage (`FV_QEMU_EXTRA_ARGS`, séparés par des espaces).
    fn extra_args() -> Vec<String> {
        std::env::var("FV_QEMU_EXTRA_ARGS")
            .map(|v| v.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default()
    }

    /// Arrête un processus orphelin : SIGTERM, puis SIGKILL après 2 s.
    fn kill_orphan(pid: u32) {
        signal(pid, libc::SIGTERM);
        if !wait_gone(pid, Duration::from_secs(2)) {
            signal(pid, libc::SIGKILL);
            wait_gone(pid, Duration::from_secs(2));
        }
    }

    /// Arrête le relais d'agent de la VM (SIGTERM, puis SIGKILL), s'il tourne.
    fn kill_relay(bundle: &VmBundle) {
        if let Some(pid) = read_pid(&bundle.agent_relay_pid_file()).filter(|p| pid_alive(*p)) {
            Self::kill_orphan(pid);
        }
    }

    /// Lance le relais d'agent détaché et attend que ses deux sockets existent.
    fn start_relay(bundle: &VmBundle) -> Result<(), BackendError> {
        let bin = relay_binary().ok_or_else(|| BackendError::MissingTools(RELAY_BINARY.into()))?;
        let mut cmd = Command::new(bin);
        cmd.args(build_relay_args(bundle));
        cmd.current_dir(bundle.root());
        let mut child = spawn_detached(cmd, &bundle.agent_relay_log())?;
        let (qs, cs, pf) = (
            bundle.agent_qemu_socket(),
            bundle.agent_socket(),
            bundle.agent_relay_pid_file(),
        );
        let r = Self::wait_for(
            RELAY_BINARY,
            RELAY_START_TIMEOUT,
            &bundle.agent_relay_log(),
            Some(&mut child),
            || qs.exists() && cs.exists() && pf.exists(),
        );
        if r.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        r
    }

    /// Exécute une commande QMP sur la VM en cours.
    pub(crate) fn qmp_call(
        bundle: &VmBundle,
        command: &str,
        args: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, BackendError> {
        if !read_pid(&bundle.qemu_pid_file()).is_some_and(pid_alive) {
            return Err(BackendError::NotRunning);
        }
        let s = UnixStream::connect(bundle.qmp_socket())
            .map_err(|e| BackendError::io("connexion QMP", e))?;
        s.set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|e| BackendError::io("délai QMP", e))?;
        qmp_execute_with(s, command, args)
    }

    /// Ouvre une session QMP (plusieurs commandes) sur la VM en cours.
    pub(crate) fn qmp_session(bundle: &VmBundle) -> Result<QmpSession, BackendError> {
        if !read_pid(&bundle.qemu_pid_file()).is_some_and(pid_alive) {
            return Err(BackendError::NotRunning);
        }
        let s = UnixStream::connect(bundle.qmp_socket())
            .map_err(|e| BackendError::io("connexion QMP", e))?;
        s.set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|e| BackendError::io("délai QMP", e))?;
        let ctl = s
            .try_clone()
            .map_err(|e| BackendError::io("connexion QMP", e))?;
        Ok(QmpSession {
            client: QmpClient::new(s)?,
            ctl,
        })
    }

    /// Capture un appareil par l'assistant USB privilégié et le branche en `usb-redir` :
    /// l'assistant (root) détache le pilote macOS et parle usbredir sur une extrémité de
    /// `socketpair` ; l'autre extrémité est donnée à QEMU (`getfd`) comme chardev socket. Tout
    /// échec laisse l'appareil à macOS (l'extrémité fermée suffit à l'assistant pour relâcher).
    fn attach_redir(
        qmp: &mut QmpSession,
        id: &str,
        (vid, pid): (u16, u16),
        bus: u8,
        ports: &str,
        vm: &str,
    ) -> Result<(), BackendError> {
        use std::os::fd::AsRawFd;
        let types = qmp.client.execute(
            "qom-list-types",
            Some(&serde_json::json!({ "implements": "usb-device" })),
        )?;
        let has_redir = types
            .as_array()
            .is_some_and(|a| a.iter().any(|t| t["name"] == "usb-redir"));
        if !has_redir {
            return Err(BackendError::Usb(
                "cette VM tourne avec un QEMU sans usbredir : activez l'USB capturé \
                 (fvctl usb <vm> redir on), puis redémarrez la VM"
                    .into(),
            ));
        }
        let ports_vec = fv_usb_proto::parse_ports(ports)
            .ok_or_else(|| BackendError::Usb(format!("emplacement invalide : {bus}-{ports}")))?;
        let capture = fv_usb_proto::client::HelperClient::system()
            .capture(vid, pid, bus, &ports_vec, vm)
            .map_err(|e| BackendError::Usb(e.to_string()))?;
        let fdname = format!("fvfd-{id}");
        let chardev = redir_chardev(id);
        qmp.client.execute_with_fd(
            "getfd",
            Some(&serde_json::json!({ "fdname": fdname })),
            capture.qemu_end.as_raw_fd(),
        )?;
        if let Err(e) = qmp
            .client
            .execute("chardev-add", Some(&redir_chardev_add(&chardev, &fdname)))
        {
            let _ = qmp
                .client
                .execute("closefd", Some(&serde_json::json!({ "fdname": fdname })));
            return Err(e);
        }
        if let Err(e) = qmp
            .client
            .execute("device_add", Some(&redir_device_add(id, &chardev)))
        {
            let _ = qmp.client.execute(
                "chardev-remove",
                Some(&serde_json::json!({ "id": chardev })),
            );
            return Err(usb_add_error(&e));
        }
        // Notre copie du descripteur se ferme ici (`capture` sort de portée) : seul QEMU garde
        // son extrémité ; sa mort suffit à faire relâcher l'appareil par l'assistant.
        drop(capture);
        Ok(())
    }

    /// Retire tous les appareils USB de Ferrovisor du xHCI (au mieux : l'arrêt continue en cas
    /// d'échec). QEMU libère ainsi les appareils du Mac proprement, avant l'extinction.
    fn release_usb(bundle: &VmBundle) {
        let Ok(mut qmp) = Self::qmp_session(bundle) else {
            return;
        };
        let Ok(periph) = qmp.client.execute(
            "qom-list",
            Some(&serde_json::json!({ "path": "/machine/peripheral" })),
        ) else {
            return;
        };
        let ids = usb_ids(&periph);
        for id in &ids {
            let _ = qmp
                .client
                .execute("device_del", Some(&serde_json::json!({ "id": id })));
        }
        let _ = qmp.ctl.set_read_timeout(Some(Duration::from_millis(250)));
        for id in &ids {
            // Au plus 2 s par appareil ; un échec n'empêche pas l'arrêt.
            let _ = qmp.client.wait_event(Duration::from_secs(2), |name, data| {
                name == "DEVICE_DELETED" && data["device"] == id.as_str()
            });
        }
    }

    /// Débranche le lecteur USB puis supprime le noeud bloc (selon ce qui existe).
    fn unplug_tools(
        qmp: &mut QmpSession,
        have_node: bool,
        have_dev: bool,
    ) -> Result<(), BackendError> {
        if have_dev {
            qmp.client.execute(
                "device_del",
                Some(&serde_json::json!({ "id": TOOLS_DEVICE })),
            )?;
            // Lectures courtes pour pouvoir expirer ; la suite de l'échange a son propre délai.
            qmp.ctl
                .set_read_timeout(Some(Duration::from_millis(250)))
                .map_err(|e| BackendError::io("délai QMP", e))?;
            let gone = qmp
                .client
                .wait_event(DEVICE_DELETED_TIMEOUT, |name, data| {
                    name == "DEVICE_DELETED" && data["device"] == TOOLS_DEVICE
                })?;
            if !gone {
                return Err(BackendError::Timeout(format!(
                    "l'invité n'a pas libéré le média des outils après {} s",
                    DEVICE_DELETED_TIMEOUT.as_secs()
                )));
            }
            qmp.ctl
                .set_read_timeout(Some(Duration::from_secs(10)))
                .map_err(|e| BackendError::io("délai QMP", e))?;
        }
        if have_node || have_dev {
            let _ = qmp.client.execute(
                "blockdev-del",
                Some(&serde_json::json!({ "node-name": TOOLS_NODE })),
            );
        }
        Ok(())
    }

    /// (noeud `fvtools` présent, périphérique `fvtools-dev` présent).
    pub(crate) fn tools_state(
        client: &mut QmpClient<UnixStream>,
    ) -> Result<(bool, bool), BackendError> {
        let nodes = client.execute("query-named-block-nodes", None)?;
        let have_node = nodes
            .as_array()
            .is_some_and(|a| a.iter().any(|n| n["node-name"] == TOOLS_NODE));
        let periph = client.execute(
            "qom-list",
            Some(&serde_json::json!({ "path": "/machine/peripheral" })),
        )?;
        let have_dev = periph
            .as_array()
            .is_some_and(|a| a.iter().any(|n| n["name"] == TOOLS_DEVICE));
        Ok((have_node, have_dev))
    }

    fn check_socket_paths(bundle: &VmBundle, config: &VmConfig) -> Result<(), BackendError> {
        let mut paths = vec![bundle.qmp_socket(), bundle.tpm_socket()];
        if config.os == GuestOs::Windows11Arm {
            paths.push(bundle.agent_socket());
            paths.push(bundle.agent_qemu_socket());
        }
        if config.display.frontend == DisplayFrontend::App {
            paths.push(bundle.vnc_socket());
        }
        for p in paths {
            let len = p.as_os_str().len();
            if len > SOCKET_PATH_MAX {
                return Err(BackendError::SocketPathTooLong {
                    path: p,
                    len,
                    max: SOCKET_PATH_MAX,
                });
            }
        }
        Ok(())
    }

    /// Prépare le partage Samba (voir [`sharing::prepare_for_vm`]).
    fn prepare_share(bundle: &VmBundle, config: &VmConfig) -> Option<ShareLaunch> {
        sharing::prepare_for_vm(bundle, config)
    }

    fn clean_run_dir(bundle: &VmBundle) {
        crate::netcards::detach_all(bundle);
        for f in [
            bundle.qemu_pid_file(),
            bundle.swtpm_pid_file(),
            bundle.qmp_socket(),
            bundle.tpm_socket(),
            bundle.vnc_socket(),
            bundle.agent_socket(),
            bundle.agent_qemu_socket(),
            bundle.agent_relay_pid_file(),
            bundle.share_active_marker(),
        ] {
            let _ = fs::remove_file(f);
        }
    }

    fn wait_for(
        what: &str,
        timeout: Duration,
        log: &Path,
        mut child: Option<&mut std::process::Child>,
        ready: impl Fn() -> bool,
    ) -> Result<(), BackendError> {
        let start = Instant::now();
        loop {
            if ready() {
                return Ok(());
            }
            if let Some(c) = child.as_deref_mut() {
                if let Ok(Some(status)) = c.try_wait() {
                    return Err(BackendError::CommandFailed {
                        program: what.to_string(),
                        status: status.to_string(),
                        stderr: tail(log, 15),
                    });
                }
            }
            if start.elapsed() >= timeout {
                return Err(BackendError::Timeout(format!(
                    "{what} n'est pas prêt après {} s ({})",
                    timeout.as_secs(),
                    tail(log, 5)
                )));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn stop_inner(&self, bundle: &VmBundle, graceful: bool) -> Result<(), BackendError> {
        let Some(pid) = read_pid(&bundle.qemu_pid_file()).filter(|p| pid_alive(*p)) else {
            Self::kill_relay(bundle);
            Self::clean_run_dir(bundle);
            return Err(BackendError::NotRunning);
        };
        // Rend d'abord les appareils USB au Mac (le pilote macOS est rattaché au retrait).
        Self::release_usb(bundle);
        let command = if graceful { "system_powerdown" } else { "quit" };
        let qmp = UnixStream::connect(bundle.qmp_socket())
            .map_err(|e| BackendError::io("connexion QMP", e))
            .and_then(|s| {
                s.set_read_timeout(Some(Duration::from_secs(5)))
                    .map_err(|e| BackendError::io("délai QMP", e))?;
                qmp_execute(s, command)
            });
        if let Err(e) = qmp {
            if graceful {
                return Err(e);
            }
            warn!(%e, "QMP indisponible, envoi de SIGTERM");
            signal(pid, libc::SIGTERM);
        }

        let timeout = if graceful {
            GRACEFUL_STOP_TIMEOUT
        } else {
            FORCED_STOP_TIMEOUT
        };
        let start = Instant::now();
        let gone = if graceful {
            wait_gone_with_grace(pid, start, timeout)
        } else {
            wait_gone(pid, timeout)
        };
        if !gone {
            if graceful {
                return Err(BackendError::Timeout(stop_timeout_message(start.elapsed())));
            }
            warn!(pid, "QEMU ne répond pas, envoi de SIGKILL");
            signal(pid, libc::SIGKILL);
            wait_gone(pid, Duration::from_secs(5));
        }

        // swtpm se termine seul (--terminate) ; on s'en assure.
        if let Some(tpm) = read_pid(&bundle.swtpm_pid_file()) {
            if !wait_gone(tpm, Duration::from_secs(3)) {
                signal(tpm, libc::SIGTERM);
                wait_gone(tpm, Duration::from_secs(3));
            }
        }
        // Le relais s'arrête seul quand QEMU disparaît ; on s'en assure.
        Self::kill_relay(bundle);
        Self::clean_run_dir(bundle);
        crate::transfer::cleanup_bundle(bundle);
        Ok(())
    }
}

impl Backend for QemuBackend {
    fn prepare(&self, bundle: &VmBundle) -> Result<(), BackendError> {
        let tools = self.tools()?;
        let config = bundle.load()?;
        for dir in [bundle.tpm_dir(), bundle.run_dir(), bundle.logs_dir()] {
            fs::create_dir_all(&dir)
                .map_err(|e| BackendError::io(format!("création de {}", dir.display()), e))?;
        }
        if !bundle.disk_path().exists() {
            info!(disk = %bundle.disk_path().display(), "création du disque qcow2");
            let out = Command::new(&tools.qemu_img)
                .args(["create", "-f", "qcow2"])
                .arg(bundle.disk_path())
                .arg(format!("{}G", config.disk_gib))
                .output()
                .map_err(|e| BackendError::io("lancement de qemu-img", e))?;
            if !out.status.success() {
                return Err(BackendError::CommandFailed {
                    program: "qemu-img create".into(),
                    status: out.status.to_string(),
                    stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                });
            }
        }
        if !bundle.efi_vars_path().exists() {
            let (_, vars) = tools.firmware_for(&config.firmware)?;
            fs::copy(vars, bundle.efi_vars_path())
                .map_err(|e| BackendError::io(format!("copie de {}", vars.display()), e))?;
        }
        if crate::unattend::applies_to(&config) {
            crate::unattend::prepare_unattend(bundle)?;
        }
        Ok(())
    }

    fn start(&self, bundle: &VmBundle, opts: &StartOptions) -> Result<RunningVm, BackendError> {
        match self.status(bundle) {
            VmState::Running | VmState::Starting | VmState::Stopping => {
                return Err(BackendError::AlreadyRunning)
            }
            _ => {}
        }
        let tools = self.tools()?;
        let mut config = bundle.load()?;
        if let Some(f) = opts.display_override {
            config.display.frontend = f;
        }
        Self::check_socket_paths(bundle, &config)?;
        self.prepare(bundle)?;
        Self::clean_run_dir(bundle);
        crate::process::reset_session_markers(bundle);
        // Dépôts de glisser-déposer oubliés (> 24 h).
        crate::transfer::cleanup_bundle(bundle);

        // 1. swtpm
        let mut swtpm_cmd = Command::new(&tools.swtpm);
        swtpm_cmd.args(build_swtpm_args(bundle));
        // Répertoire courant = bundle : des chemins relatifs n'écrivent jamais ailleurs.
        swtpm_cmd.current_dir(bundle.root());
        debug!(?swtpm_cmd, "lancement de swtpm");
        let mut swtpm = spawn_detached(swtpm_cmd, &bundle.swtpm_log())?;
        let tpm_sock = bundle.tpm_socket();
        if let Err(e) = Self::wait_for(
            "swtpm",
            SWTPM_SOCKET_TIMEOUT,
            &bundle.swtpm_log(),
            Some(&mut swtpm),
            || tpm_sock.exists(),
        ) {
            let _ = swtpm.kill();
            let _ = swtpm.wait();
            Self::clean_run_dir(bundle);
            return Err(e);
        }
        let swtpm_pid = read_pid(&bundle.swtpm_pid_file()).or(Some(swtpm.id()));

        // 1b. Relais d'agent : QEMU s'y connecte en client, les clients hôtes en serveur.
        if config.os == GuestOs::Windows11Arm {
            if let Err(e) = Self::start_relay(bundle) {
                let _ = swtpm.kill();
                let _ = swtpm.wait();
                Self::clean_run_dir(bundle);
                return Err(e);
            }
        }

        // 2. QEMU
        let mut qemu_cmd = Command::new(tools.qemu_for_vm(config.display.gpu, config.usb.redir)?);
        let tools_iso = self.tools_iso();
        let share = Self::prepare_share(bundle, &config);
        // Cartes `fv-netd` : le démon doit avoir créé ses sockets avant le lancement de QEMU.
        if let Err(e) =
            crate::netcards::attach_all(bundle, &config, &bundle.qemu_pid_file(), share.as_ref())
        {
            let _ = swtpm.kill();
            let _ = swtpm.wait();
            Self::kill_relay(bundle);
            Self::clean_run_dir(bundle);
            return Err(e);
        }
        if config.tools_media && tools_iso.is_none() {
            warn!("média des outils absent : non branché (réattachez-le)");
        }
        qemu_cmd.args(build_qemu_args_with_share(
            &config,
            bundle,
            tools.firmware_for(&config.firmware)?.0,
            tools_iso.as_deref(),
            share.as_ref(),
        ));
        qemu_cmd.args(Self::extra_args());
        // Sockets des cartes `fv-netd` (voir `open_engine_sockets`) : hérités sous des numéros fixes.
        let engine_socks = match crate::netcards::open_engine_sockets(bundle, &config) {
            Ok(v) => v,
            Err(e) => {
                let _ = swtpm.kill();
                let _ = swtpm.wait();
                Self::kill_relay(bundle);
                Self::clean_run_dir(bundle);
                return Err(e);
            }
        };
        if !engine_socks.is_empty() {
            use std::os::fd::AsRawFd;
            use std::os::unix::process::CommandExt;
            let map: Vec<(i32, i32)> = engine_socks
                .iter()
                .map(|(n, s)| (s.as_raw_fd(), *n))
                .collect();
            // SAFETY: seulement des appels async-signal-safe (dup2) entre fork et exec.
            unsafe {
                qemu_cmd.pre_exec(move || {
                    for (src, dst) in &map {
                        if libc::dup2(*src, *dst) < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                    }
                    Ok(())
                });
            }
        }
        if opts.paused {
            qemu_cmd.arg("-S");
        }
        qemu_cmd.current_dir(bundle.root());
        if config.display.gpu == GpuMode::Virgl {
            // virglrenderer (Venus) charge `libMoltenVK.dylib` par son nom nu : sans ce chemin de
            // repli le serveur de rendu échoue (« failed to open libvulkan »). Homebrew core.
            let mut paths = std::env::var("DYLD_FALLBACK_LIBRARY_PATH").unwrap_or_default();
            for dir in ["/opt/homebrew/lib", "/usr/local/lib"] {
                if !paths.is_empty() {
                    paths.push(':');
                }
                paths.push_str(dir);
            }
            qemu_cmd.env("DYLD_FALLBACK_LIBRARY_PATH", paths);
        }
        debug!(?qemu_cmd, "lancement de QEMU");
        crate::crash::begin_log_session(&bundle.qemu_log());
        let spawned = spawn_detached(qemu_cmd, &bundle.qemu_log());
        drop(engine_socks); // QEMU en a gardé sa copie
        let mut qemu = match spawned {
            Ok(c) => c,
            Err(e) => {
                let _ = swtpm.kill();
                Self::kill_relay(bundle);
                Self::clean_run_dir(bundle);
                return Err(e);
            }
        };
        let (pidf, qmp) = (bundle.qemu_pid_file(), bundle.qmp_socket());
        if let Err(e) = Self::wait_for(
            "qemu-system-aarch64",
            QEMU_START_TIMEOUT,
            &bundle.qemu_log(),
            Some(&mut qemu),
            || pidf.exists() && qmp.exists(),
        ) {
            let _ = qemu.kill();
            let _ = qemu.wait();
            let _ = swtpm.kill();
            Self::kill_relay(bundle);
            Self::clean_run_dir(bundle);
            return Err(e);
        }
        let qemu_pid = read_pid(&pidf).unwrap_or_else(|| qemu.id());
        if share.is_some() {
            // Les liens d'agent ne montent le partage que si QEMU a bien la redirection SMB.
            let _ = fs::write(bundle.share_active_marker(), "");
        }
        // QEMU peut créer pid et socket puis mourir pendant l'initialisation des périphériques :
        // on confirme par un QMP `query-status`, puis on revérifie la vie du processus.
        let alive_check = UnixStream::connect(&qmp)
            .map_err(|e| BackendError::io("connexion QMP", e))
            .and_then(|s| {
                s.set_read_timeout(Some(Duration::from_secs(5)))
                    .map_err(|e| BackendError::io("délai QMP", e))?;
                qmp_execute(s, "query-status")
            })
            .and_then(|_| {
                std::thread::sleep(Duration::from_secs(1));
                if pid_alive(qemu_pid) {
                    Ok(())
                } else {
                    Err(BackendError::Qmp(
                        "QEMU s'est arrêté après le démarrage".into(),
                    ))
                }
            });
        if let Err(e) = alive_check {
            // Laisser le temps au processus mort d'écrire ses dernières lignes.
            let _ = qemu.try_wait();
            if pid_alive(qemu_pid) {
                signal(qemu_pid, libc::SIGKILL);
            }
            if let Some(tpm) = swtpm_pid {
                Self::kill_orphan(tpm);
            }
            let _ = qemu.wait();
            Self::kill_relay(bundle);
            let log = tail(&bundle.qemu_log(), 15);
            Self::clean_run_dir(bundle);
            return Err(BackendError::CommandFailed {
                program: "qemu-system-aarch64".into(),
                status: e.to_string(),
                stderr: log,
            });
        }
        // Coupure réseau persistante : les cartes débranchées le restent au redémarrage.
        crate::netcards::apply_initial_links(bundle, &config);
        info!(qemu_pid, ?swtpm_pid, "VM démarrée");
        Ok(RunningVm {
            qemu_pid,
            swtpm_pid,
        })
    }

    fn stop(&self, bundle: &VmBundle, graceful: bool) -> Result<(), BackendError> {
        if self.status(bundle) != VmState::Running {
            return self.stop_inner(bundle, graceful);
        }
        // Un arrêt demandé par l'hôte n'est jamais la fin d'une installation automatique.
        crate::process::mark_stop_requested(bundle);
        let r = self.stop_inner(bundle, graceful);
        if r.is_err() && self.status(bundle) == VmState::Running {
            crate::process::withdraw_stop_requested(bundle);
        }
        r
    }

    fn status(&self, bundle: &VmBundle) -> VmState {
        if read_pid(&bundle.qemu_pid_file()).is_some_and(pid_alive) {
            return VmState::Running;
        }
        if let Some(tpm) = read_pid(&bundle.swtpm_pid_file()).filter(|p| pid_alive(*p)) {
            // Un swtpm récent peut appartenir à un `start` en cours dans un autre processus.
            let age = bundle
                .swtpm_pid_file()
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .unwrap_or(Duration::MAX);
            if age < ORPHAN_SWTPM_MIN_AGE {
                return VmState::Starting;
            }
            // `start` est synchrone : swtpm sans QEMU depuis longtemps = orphelin.
            warn!(pid = tpm, "swtpm orphelin, arrêt");
            Self::kill_orphan(tpm);
        }
        if bundle.qemu_pid_file().exists()
            || bundle.swtpm_pid_file().exists()
            || bundle.qmp_socket().exists()
            || bundle.tpm_socket().exists()
            || bundle.vnc_socket().exists()
            || bundle.agent_socket().exists()
            || bundle.agent_qemu_socket().exists()
            || bundle.agent_relay_pid_file().exists()
        {
            Self::kill_relay(bundle);
            Self::clean_run_dir(bundle);
        }
        VmState::Stopped
    }

    fn send_keys(&self, bundle: &VmBundle, keys: &[String]) -> Result<(), BackendError> {
        let keys: Vec<_> = keys
            .iter()
            .map(|k| serde_json::json!({ "type": "qcode", "data": k }))
            .collect();
        Self::qmp_call(
            bundle,
            "send-key",
            Some(&serde_json::json!({ "keys": keys })),
        )
        .map(|_| ())
    }

    fn screendump(&self, bundle: &VmBundle, path: &Path) -> Result<(), BackendError> {
        let args = serde_json::json!({ "filename": path.to_string_lossy(), "format": "png" });
        Self::qmp_call(bundle, "screendump", Some(&args)).map(|_| ())
    }

    fn disk_usage_bytes(&self, bundle: &VmBundle) -> Result<u64, BackendError> {
        let tools = self.tools()?;
        let out = Command::new(&tools.qemu_img)
            .args(["info", "-U", "--output=json"])
            .arg(bundle.disk_path())
            .output()
            .map_err(|e| BackendError::io("lancement de qemu-img", e))?;
        if !out.status.success() {
            return Err(BackendError::CommandFailed {
                program: "qemu-img info".into(),
                status: out.status.to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
        let v: serde_json::Value = serde_json::from_slice(&out.stdout)
            .map_err(|e| BackendError::Qmp(format!("sortie qemu-img invalide : {e}")))?;
        v["actual-size"]
            .as_u64()
            .ok_or_else(|| BackendError::Qmp("actual-size absent de qemu-img info".into()))
    }

    fn hotplug_tools_media(&self, bundle: &VmBundle, iso: &Path) -> Result<(), BackendError> {
        let mut qmp = Self::qmp_session(bundle)?;
        let (have_node, have_dev) = Self::tools_state(&mut qmp.client)?;
        if have_dev {
            return Ok(());
        }
        if !have_node {
            let args = serde_json::json!({
                "driver": "raw",
                "node-name": TOOLS_NODE,
                "read-only": true,
                "file": {
                    "driver": "file",
                    "filename": iso.to_string_lossy(),
                    "read-only": true,
                },
            });
            qmp.client.execute("blockdev-add", Some(&args))?;
        }
        let dev = serde_json::json!({
            "driver": "usb-bot",
            "id": TOOLS_DEVICE,
            "port": TOOLS_USB_PORT,
        });
        let cd = serde_json::json!({
            "driver": "scsi-cd",
            "id": TOOLS_CD,
            "bus": format!("{TOOLS_DEVICE}.0"),
            "drive": TOOLS_NODE,
        });
        let added = qmp
            .client
            .execute("device_add", Some(&dev))
            .and_then(|_| qmp.client.execute("device_add", Some(&cd)));
        if let Err(e) = added {
            // Annule ce qui a été fait pour pouvoir réessayer.
            let _ = Self::unplug_tools(&mut qmp, true, true);
            return Err(e);
        }
        Ok(())
    }

    fn hotunplug_tools_media(&self, bundle: &VmBundle) -> Result<(), BackendError> {
        let mut qmp = Self::qmp_session(bundle)?;
        let (have_node, have_dev) = Self::tools_state(&mut qmp.client)?;
        Self::unplug_tools(&mut qmp, have_node, have_dev)
    }

    fn usb_attach(&self, bundle: &VmBundle, spec: &UsbAttachSpec) -> Result<String, BackendError> {
        let mut qmp = Self::qmp_session(bundle)?;
        let existing = usb_ids(&qmp.client.execute(
            "qom-list",
            Some(&serde_json::json!({ "path": "/machine/peripheral" })),
        )?);
        match spec {
            UsbAttachSpec::Host {
                vendor_id,
                product_id,
                location,
                rule,
            } => {
                let (id, location) = if *rule {
                    (rule_id(*vendor_id, *product_id), None)
                } else {
                    (
                        manual_id(*vendor_id, *product_id, location),
                        location.clone(),
                    )
                };
                if existing.contains(&id) {
                    return Err(BackendError::Usb(
                        "cet appareil est déjà connecté à la VM".into(),
                    ));
                }
                let args = host_device_add(&id, *vendor_id, *product_id, &location);
                let log = bundle.qemu_log();
                let before = fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
                qmp.client
                    .execute("device_add", Some(&args))
                    .map_err(|e| usb_add_error(&e))?;
                // libusb signale dans le journal de QEMU qu'il n'a pas pu réserver une interface
                // (pilote macOS, sans capture possible) alors que `device_add` a réussi.
                if !*rule {
                    std::thread::sleep(Duration::from_millis(1500));
                    if let Some(line) = new_log_lines(&log, before)
                        .into_iter()
                        .find(|l| l.contains("libusb_claim_interface:"))
                    {
                        let _ = qmp
                            .client
                            .execute("device_del", Some(&serde_json::json!({ "id": id })));
                        return Err(BackendError::Usb(format!(
                            "libusb n'a pas pu réserver l'appareil (« {} ») : macOS le garde \
                             (pilote noyau, capture impossible sans privilège)",
                            line.trim_start_matches("qemu-system-aarch64: ")
                        )));
                    }
                }
                Ok(id)
            }
            UsbAttachSpec::Redir {
                vendor_id,
                product_id,
                bus,
                ports,
                vm,
            } => {
                let id = redir_id(*vendor_id, *product_id, *bus, ports);
                if existing.contains(&id) {
                    return Err(BackendError::Usb(
                        "cet appareil est déjà connecté à la VM".into(),
                    ));
                }
                Self::attach_redir(&mut qmp, &id, (*vendor_id, *product_id), *bus, ports, vm)?;
                Ok(id)
            }
            UsbAttachSpec::TestImage { path } => {
                let id = test_image_id(path);
                if existing.contains(&id) {
                    return Err(BackendError::Usb(
                        "cette image est déjà connectée à la VM".into(),
                    ));
                }
                let node = test_node(&id);
                let blk = serde_json::json!({
                    "driver": "raw",
                    "node-name": node,
                    "file": { "driver": "file", "filename": path.to_string_lossy() },
                });
                qmp.client.execute("blockdev-add", Some(&blk))?;
                let dev = serde_json::json!({
                    "driver": "usb-storage",
                    "id": id,
                    "bus": XHCI_BUS,
                    "drive": node,
                    "removable": true,
                });
                if let Err(e) = qmp.client.execute("device_add", Some(&dev)) {
                    let _ = qmp.client.execute(
                        "blockdev-del",
                        Some(&serde_json::json!({ "node-name": node })),
                    );
                    return Err(usb_add_error(&e));
                }
                Ok(id)
            }
        }
    }

    fn usb_helper_state(&self) -> fv_usb_proto::client::HelperState {
        fv_usb_proto::client::probe()
    }

    fn usb_detach(&self, bundle: &VmBundle, id: &str) -> Result<(), BackendError> {
        if kind_of_id(id).is_none() {
            return Err(BackendError::Usb(format!(
                "identifiant USB invalide : {id}"
            )));
        }
        let mut qmp = Self::qmp_session(bundle)?;
        let periph = qmp.client.execute(
            "qom-list",
            Some(&serde_json::json!({ "path": "/machine/peripheral" })),
        )?;
        if !usb_ids(&periph).iter().any(|i| i == id) {
            return Err(BackendError::Usb(format!("appareil {id} non connecté")));
        }
        qmp.client
            .execute("device_del", Some(&serde_json::json!({ "id": id })))?;
        qmp.ctl
            .set_read_timeout(Some(Duration::from_millis(250)))
            .map_err(|e| BackendError::io("délai QMP", e))?;
        let gone = qmp
            .client
            .wait_event(DEVICE_DELETED_TIMEOUT, |name, data| {
                name == "DEVICE_DELETED" && data["device"] == id
            })?;
        qmp.ctl
            .set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|e| BackendError::io("délai QMP", e))?;
        if !gone {
            return Err(BackendError::Timeout(format!(
                "QEMU n'a pas libéré {id} après {} s",
                DEVICE_DELETED_TIMEOUT.as_secs()
            )));
        }
        match kind_of_id(id) {
            Some(UsbAttachedKind::TestImage) => {
                let _ = qmp.client.execute(
                    "blockdev-del",
                    Some(&serde_json::json!({ "node-name": test_node(id) })),
                );
            }
            Some(UsbAttachedKind::Redir) => {
                // QEMU libère normalement le chardev avec le périphérique ; au cas où.
                let _ = qmp.client.execute(
                    "chardev-remove",
                    Some(&serde_json::json!({ "id": redir_chardev(id) })),
                );
            }
            _ => {}
        }
        Ok(())
    }

    fn usb_list(&self, bundle: &VmBundle) -> Result<Vec<UsbAttached>, BackendError> {
        let mut qmp = Self::qmp_session(bundle)?;
        let periph = qmp.client.execute(
            "qom-list",
            Some(&serde_json::json!({ "path": "/machine/peripheral" })),
        )?;
        let mut out = Vec::new();
        for id in usb_ids(&periph) {
            let Some(kind) = kind_of_id(&id) else {
                continue;
            };
            let mut prop = |name: &str| {
                qmp.client
                    .execute(
                        "qom-get",
                        Some(&serde_json::json!({
                            "path": format!("/machine/peripheral/{id}"),
                            "property": name,
                        })),
                    )
                    .ok()
            };
            if kind == UsbAttachedKind::TestImage {
                out.push(UsbAttached {
                    id,
                    kind,
                    vendor_id: None,
                    product_id: None,
                    connected: true,
                });
                continue;
            }
            if kind == UsbAttachedKind::Redir {
                // `usb-redir` n'a pas de propriétés vendorid/productid : elles sont dans l'identifiant.
                let (v, p) = redir_ids_vid_pid(&id).unzip();
                let connected = prop("attached").and_then(|v| v.as_bool()).unwrap_or(false);
                out.push(UsbAttached {
                    id,
                    kind,
                    vendor_id: v,
                    product_id: p,
                    connected,
                });
                continue;
            }
            let vendor_id = prop("vendorid").and_then(|v| v.as_u64()).map(|v| v as u16);
            let product_id = prop("productid").and_then(|v| v.as_u64()).map(|v| v as u16);
            // `attached` : le port du xHCI est occupé, c'est-à-dire l'appareil du Mac est pris.
            let connected = prop("attached").and_then(|v| v.as_bool()).unwrap_or(false);
            out.push(UsbAttached {
                id,
                kind,
                vendor_id,
                product_id,
                connected,
            });
        }
        Ok(out)
    }

    fn usb_capture_support(&self, bundle: &VmBundle) -> CaptureSupport {
        let cfg = bundle.load().ok();
        let gpu = cfg
            .as_ref()
            .map(|c| c.display.gpu)
            .unwrap_or(GpuMode::Virtio);
        let redir = cfg.as_ref().is_some_and(|c| c.usb.redir);
        let helper = self.usb_helper_state();
        // Phase 9b : VM configurée pour l'USB capturé, QEMU usbredir construit, assistant prêt.
        if redir {
            match self
                .tools()
                .and_then(|t| t.qemu_for_vm(gpu, true).map(Path::to_path_buf))
            {
                Ok(_) if helper.is_ready() => {
                    return CaptureSupport {
                        available: true,
                        reason: "assistant USB (root) : capture par usbredir".into(),
                        via_helper: true,
                    }
                }
                Ok(_) => {
                    return CaptureSupport {
                        available: false,
                        reason: format!("assistant USB {}", helper.describe()),
                        via_helper: false,
                    }
                }
                Err(e) => {
                    return CaptureSupport {
                        available: false,
                        reason: e.to_string(),
                        via_helper: false,
                    }
                }
            }
        }
        let mut support = match self
            .tools()
            .and_then(|t| t.qemu_for(gpu).map(Path::to_path_buf))
        {
            Ok(path) => {
                // Le lanceur `-d3d` est un script : le binaire signé est son voisin.
                let real = path
                    .parent()
                    .map(|d| d.join("qemu-system-aarch64"))
                    .filter(|p| p.is_file())
                    .unwrap_or(path);
                capture_support(&real)
            }
            Err(e) => CaptureSupport {
                available: false,
                reason: e.to_string(),
                via_helper: false,
            },
        };
        if !support.available {
            support.reason = if helper.is_ready() {
                format!(
                    "{} ; l'assistant USB est installé : fvctl usb <vm> redir on, puis redémarrer la VM",
                    support.reason
                )
            } else {
                format!("{} ; assistant USB {}", support.reason, helper.describe())
            };
        }
        support
    }

    fn list_disk_snapshots(&self, bundle: &VmBundle) -> Result<Vec<DiskSnapshot>, BackendError> {
        self.disk_snapshots(bundle)
    }
    fn create_disk_snapshot(&self, bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
        self.offline_snapshot_op(bundle, "-c", tag)
    }
    fn apply_disk_snapshot(&self, bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
        self.offline_snapshot_op(bundle, "-a", tag)
    }
    fn delete_disk_snapshot(&self, bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
        self.offline_snapshot_op(bundle, "-d", tag)
    }
    fn vm_run_state(&self, bundle: &VmBundle) -> Result<RunState, BackendError> {
        Self::run_state(bundle)
    }
    fn vm_pause(&self, bundle: &VmBundle) -> Result<(), BackendError> {
        Self::qmp_call(bundle, "stop", None).map(|_| ())
    }
    fn vm_resume(&self, bundle: &VmBundle) -> Result<(), BackendError> {
        Self::qmp_call(bundle, "cont", None).map(|_| ())
    }
    fn tools_media_attached(&self, bundle: &VmBundle) -> Result<bool, BackendError> {
        let mut qmp = Self::qmp_session(bundle)?;
        Ok(Self::tools_state(&mut qmp.client)?.1)
    }
    fn live_snapshot_save(
        &self,
        bundle: &VmBundle,
        tag: &str,
        progress: ProgressFn<'_>,
    ) -> Result<u64, BackendError> {
        self.live_save(bundle, tag, progress)
    }
    fn live_snapshot_load(
        &self,
        bundle: &VmBundle,
        tag: &str,
        progress: ProgressFn<'_>,
    ) -> Result<(), BackendError> {
        self.live_load(bundle, tag, progress)
    }
    fn live_snapshot_delete(&self, bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
        self.live_delete(bundle, tag)
    }

    fn dry_run(&self, bundle: &VmBundle, opts: &StartOptions) -> Result<Vec<String>, BackendError> {
        let tools = self.tools()?;
        let mut config = bundle.load()?;
        if let Some(f) = opts.display_override {
            config.display.frontend = f;
        }
        Self::check_socket_paths(bundle, &config)?;
        // Simulation : n'écrit rien (pas de smb.conf ni de compte Samba).
        let share = match SambaTools::locate() {
            Some(t) if config.os == GuestOs::Windows11Arm => Some(ShareLaunch {
                smbd_command: sharing::smbd_command(&t, &ShareLayout::new(bundle)),
            }),
            _ => None,
        };
        let mut qemu_args = build_qemu_args_with_share(
            &config,
            bundle,
            tools.firmware_for(&config.firmware)?.0,
            self.tools_iso().as_deref(),
            share.as_ref(),
        );
        qemu_args.extend(Self::extra_args());
        if opts.paused {
            qemu_args.push("-S".into());
        }
        let mut lines = vec![command_line(&tools.swtpm, &build_swtpm_args(bundle))];
        if config.os == GuestOs::Windows11Arm {
            let relay = relay_binary().unwrap_or_else(|| PathBuf::from(RELAY_BINARY));
            lines.push(command_line(&relay, &build_relay_args(bundle)));
        }
        lines.push(command_line(
            tools.qemu_for_vm(config.display.gpu, config.usb.redir)?,
            &qemu_args,
        ));
        Ok(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn pairs(args: &[String]) -> Vec<(&str, &str)> {
        args.windows(2)
            .filter(|w| w[0].starts_with('-'))
            .map(|w| (w[0].as_str(), w[1].as_str()))
            .collect()
    }

    fn sample(iso: Option<&str>) -> (VmConfig, VmBundle) {
        let mut c = VmConfig::new("win11");
        c.install_iso = iso.map(PathBuf::from);
        (c, VmBundle::at("/v/win11.fvm"))
    }

    #[test]
    fn arguments_sans_iso() {
        let (c, b) = sample(None);
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), None);
        let p = pairs(&a);
        assert!(p.contains(&("-name", "win11")));
        assert!(p.contains(&("-machine", "virt,highmem=on")));
        assert!(p.contains(&("-accel", "hvf")));
        assert!(p.contains(&("-cpu", "host")));
        assert!(p.contains(&("-smp", "4")));
        assert!(p.contains(&("-m", "6144")));
        assert!(p.contains(&(
            "-drive",
            "if=pflash,format=raw,unit=0,file=/fw/code.fd,readonly=on"
        )));
        assert!(p.contains(&(
            "-drive",
            "if=pflash,format=raw,unit=1,file=/v/win11.fvm/efi-vars.fd"
        )));
        assert!(p.contains(&(
            "-chardev",
            "socket,id=chrtpm,path=/v/win11.fvm/run/tpm.sock"
        )));
        assert!(p.contains(&("-tpmdev", "emulator,id=tpm0,chardev=chrtpm")));
        assert!(p.contains(&("-device", "tpm-tis-device,tpmdev=tpm0,ppi=off")));
        assert!(p.contains(&("-device", "nvme,drive=disk0,serial=ferrovisor0,bootindex=1")));
        assert!(p.contains(&(
            "-drive",
            "if=none,id=disk0,file=/v/win11.fvm/disk.qcow2,format=qcow2,discard=unmap"
        )));
        assert!(p.contains(&("-nic", "user,model=virtio-net-pci")));
        assert!(p.contains(&("-rtc", "base=localtime")));
        assert!(p.contains(&("-display", "none")));
        assert!(p.contains(&("-vnc", "unix:/v/win11.fvm/run/vnc.sock,lock-key-sync=off")));
        assert!(!a.iter().any(|s| s == "cocoa"));
        assert!(p.contains(&("-qmp", "unix:/v/win11.fvm/run/qmp.sock,server=on,wait=off")));
        assert!(p.contains(&("-pidfile", "/v/win11.fvm/run/qemu.pid")));
        assert!(!a.iter().any(|s| s.contains("cd0")));
        // Windows 11 : virtio-gpu à la place de ramfb.
        assert!(p.contains(&("-device", "virtio-gpu-pci,xres=3840,yres=2400")));
        assert!(!a.iter().any(|s| s == "ramfb"));
    }

    #[test]
    fn guestfwd_smb_seulement_avec_partage() {
        let (c, b) = sample(None);
        let sans = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), None);
        assert!(!sans.iter().any(|s| s.contains("guestfwd")));
        let launch = ShareLaunch {
            smbd_command: sharing::smbd_command(
                &SambaTools {
                    smbd: PathBuf::from("/opt/homebrew/sbin/samba-dot-org-smbd"),
                    pdbedit: PathBuf::from("/opt/homebrew/bin/pdbedit"),
                },
                &ShareLayout::new(&b),
            ),
        };
        let a = build_qemu_args_with_share(&c, &b, Path::new("/fw/code.fd"), None, Some(&launch));
        let p = pairs(&a);
        assert!(p.contains(&(
            "-nic",
            "user,model=virtio-net-pci,guestfwd=tcp:10.0.2.4:445-cmd:/opt/homebrew/sbin/samba-dot-org-smbd -l /v/win11.fvm/shares/logs -s /v/win11.fvm/shares/smb.conf"
        )));
        // Un seul -nic.
        assert_eq!(a.iter().filter(|s| *s == "-nic").count(), 1);
    }

    #[test]
    fn linux_virtio_gpu_et_rtc_utc() {
        let (mut c, b) = sample(None);
        c.os = GuestOs::Linux;
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), None);
        let p = pairs(&a);
        assert!(p.contains(&("-device", "virtio-gpu-pci")));
        assert!(!a.iter().any(|s| s == "ramfb"));
        assert!(p.contains(&("-rtc", "base=utc")));
    }

    #[test]
    fn arguments_avec_iso() {
        let (c, b) = sample(Some("/iso/Win11.iso"));
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), None);
        let p = pairs(&a);
        assert!(p.contains(&(
            "-drive",
            "if=none,id=cd0,media=cdrom,file=/iso/Win11.iso,readonly=on"
        )));
        assert!(p.contains(&(
            "-device",
            "usb-storage,drive=cd0,removable=true,bootindex=0"
        )));
    }

    #[test]
    fn virgules_doublees_dans_les_chemins() {
        let (c, b) = sample(Some("/iso/a,b.iso"));
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), None);
        assert!(a
            .iter()
            .any(|s| s.contains("file=/iso/a,,b.iso,readonly=on")));
    }

    #[test]
    fn peripheriques_virtio_permanents_windows() {
        let (c, b) = sample(None);
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), None);
        let p = pairs(&a);
        assert!(p.contains(&("-device", "virtio-serial-pci,id=vser0")));
        assert!(p.contains(&(
            "-chardev",
            "socket,id=fvagent,path=/v/win11.fvm/run/agent-qemu.sock,reconnect-ms=1000"
        )));
        assert!(p.contains(&(
            "-device",
            "virtserialport,bus=vser0.0,chardev=fvagent,name=io.github.ferrovisor.agent.0"
        )));
        assert!(p.contains(&("-device", "virtio-balloon-pci")));
        assert!(p.contains(&("-device", "virtio-rng-pci")));
        assert!(p.contains(&("-nic", "user,model=virtio-net-pci")));
        // Pas de média des outils par défaut.
        assert!(!a.iter().any(|s| s.contains("fvtools")));
        // Linux : aucun périphérique virtio ajouté.
        let mut l = c.clone();
        l.os = GuestOs::Linux;
        let a = build_qemu_args(&l, &b, Path::new("/fw/code.fd"), None);
        assert!(!a
            .iter()
            .any(|s| s.contains("virtio-serial") || s.contains("balloon")));
    }

    #[test]
    fn xhci_ports_et_regles_usb() {
        let (mut cfg, bundle) = sample(None);
        let fw = Path::new("/fw/code.fd");
        let args = build_qemu_args(&cfg, &bundle, fw, None);
        let p = pairs(&args);
        // VM existante : matériel inchangé, aucun usb-host.
        assert!(p.contains(&("-device", "qemu-xhci,id=xhci")));
        assert!(!p.iter().any(|(_, v)| v.starts_with("usb-host")));
        cfg.usb.ports = 8;
        cfg.usb.rules.push(fv_config::UsbRule {
            vendor_id: 0x1234,
            product_id: 0xabcd,
            name: "Test".into(),
        });
        let args = build_qemu_args(&cfg, &bundle, fw, None);
        let p = pairs(&args);
        assert!(p.contains(&("-device", "qemu-xhci,id=xhci,p2=8,p3=4")));
        assert!(p.contains(&(
            "-device",
            "usb-host,id=fvusb-r-1234-abcd,vendorid=0x1234,productid=0xabcd"
        )));
    }

    #[test]
    fn media_des_outils_seulement_si_configure() {
        let (mut c, b) = sample(None);
        let iso = Path::new("/t/tools,x.iso");
        // Configuré mais ISO absente : rien.
        c.tools_media = true;
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), None);
        assert!(!a.iter().any(|s| s.contains("fvtools")));
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), Some(iso));
        let p = pairs(&a);
        assert!(p.contains(&(
            "-blockdev",
            "driver=raw,node-name=fvtools,read-only=on,file.driver=file,file.filename=/t/tools,,x.iso,file.read-only=on"
        )));
        assert!(p.contains(&("-device", "usb-bot,id=fvtools-dev,port=3")));
        assert!(p.contains(&(
            "-device",
            "scsi-cd,bus=fvtools-dev.0,id=fvtools-cd,drive=fvtools"
        )));
        // Désactivé dans la config : rien, même avec une ISO.
        c.tools_media = false;
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), Some(iso));
        assert!(!a.iter().any(|s| s.contains("fvtools")));
    }

    #[test]
    fn arguments_swtpm() {
        let (_, b) = sample(None);
        let a = build_swtpm_args(&b);
        assert_eq!(a[0], "socket");
        assert!(a.contains(&"--tpm2".to_string()));
        assert!(a.contains(&"dir=/v/win11.fvm/tpm".to_string()));
        assert!(a.contains(&"type=unixio,path=/v/win11.fvm/run/tpm.sock".to_string()));
        assert!(a.contains(&"file=/v/win11.fvm/logs/swtpm.log".to_string()));
        assert_eq!(a.last().map(String::as_str), Some("--terminate"));
    }

    #[test]
    fn quoting_shell() {
        assert_eq!(shell_quote("abc-1/x.fd"), "abc-1/x.fd");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn statut_arrete_et_nettoyage() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("t.fvm"));
        fs::create_dir_all(b.run_dir()).unwrap();
        let be = QemuBackend::new();
        assert_eq!(be.status(&b), VmState::Stopped);
        // pid périmé (très grand, inexistant)
        fs::write(b.qemu_pid_file(), "2147483000").unwrap();
        fs::write(b.qmp_socket(), "").unwrap();
        assert_eq!(be.status(&b), VmState::Stopped);
        assert!(!b.qemu_pid_file().exists());
        assert!(!b.qmp_socket().exists());
    }

    #[test]
    fn statut_en_cours() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("t.fvm"));
        fs::create_dir_all(b.run_dir()).unwrap();
        fs::write(b.qemu_pid_file(), std::process::id().to_string()).unwrap();
        assert_eq!(QemuBackend::new().status(&b), VmState::Running);
    }

    #[test]
    fn swtpm_recent_donne_starting() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("t.fvm"));
        fs::create_dir_all(b.run_dir()).unwrap();
        let mut child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        fs::write(b.swtpm_pid_file(), child.id().to_string()).unwrap();
        assert_eq!(QemuBackend::new().status(&b), VmState::Starting);
        assert!(b.swtpm_pid_file().exists());
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn arguments_unattend_seulement_windows_avec_iso() {
        let (c, b) = sample(Some("/iso/Win11.iso"));
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), None);
        let p = pairs(&a);
        assert!(p.contains(&(
            "-drive",
            "if=none,id=cd1,media=cdrom,file=/v/win11.fvm/unattend.iso,readonly=on"
        )));
        assert!(p.contains(&("-device", "usb-storage,drive=cd1,removable=true")));
        let (c, b) = sample(None);
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), None);
        assert!(!a.iter().any(|s| s.contains("cd1")));
    }

    #[test]
    fn swtpm_orphelin_tue_et_statut_arrete() {
        use std::os::unix::process::ExitStatusExt;
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("t.fvm"));
        fs::create_dir_all(b.run_dir()).unwrap();
        let mut child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        fs::write(b.swtpm_pid_file(), child.id().to_string()).unwrap();
        fs::write(b.tpm_socket(), "").unwrap();
        let old = SystemTime::now() - Duration::from_secs(120);
        fs::File::options()
            .write(true)
            .open(b.swtpm_pid_file())
            .unwrap()
            .set_modified(old)
            .unwrap();
        let waiter = std::thread::spawn(move || child.wait().unwrap());
        assert_eq!(QemuBackend::new().status(&b), VmState::Stopped);
        assert_eq!(waiter.join().unwrap().signal(), Some(libc::SIGTERM));
        assert!(!b.swtpm_pid_file().exists());
        assert!(!b.tpm_socket().exists());
    }

    #[test]
    fn socket_trop_long() {
        let b = VmBundle::at(format!("/{}/x.fvm", "a".repeat(120)));
        assert!(matches!(
            QemuBackend::check_socket_paths(&b, &VmConfig::new("x")),
            Err(BackendError::SocketPathTooLong { .. })
        ));
    }

    #[test]
    fn qemu_est_client_du_relais_d_agent() {
        let (c, b) = sample(None);
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), None);
        let chardev = pairs(&a)
            .into_iter()
            .find(|(k, v)| *k == "-chardev" && v.contains("id=fvagent"))
            .unwrap()
            .1;
        // Client qui se reconnecte (QEMU 11.1 : `reconnect-ms`), jamais serveur.
        assert!(chardev.contains("reconnect-ms=1000"));
        assert!(!chardev.contains("server=on") && !chardev.contains("wait=off"));
        assert!(chardev.contains("run/agent-qemu.sock"));
        assert!(
            !chardev.contains("run/agent.sock"),
            "agent.sock est celui des clients hôtes"
        );
        assert_eq!(
            build_relay_args(&b),
            vec!["/v/win11.fvm".to_string()],
            "le relais reçoit le bundle"
        );
    }

    #[test]
    fn socket_du_relais_trop_long() {
        // `agent.sock` tient (99 octets), `agent-qemu.sock` non (104 > 103).
        let b = VmBundle::at(format!("/{}/x.fvm", "a".repeat(77)));
        assert!(b.agent_socket().as_os_str().len() <= SOCKET_PATH_MAX);
        assert!(b.agent_qemu_socket().as_os_str().len() > SOCKET_PATH_MAX);
        assert!(matches!(
            QemuBackend::check_socket_paths(&b, &VmConfig::new("x")),
            Err(BackendError::SocketPathTooLong { .. })
        ));
    }

    #[test]
    fn frontend_fenetre_qemu() {
        let (mut c, b) = sample(None);
        c.display.frontend = DisplayFrontend::QemuWindow;
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), None);
        let p = pairs(&a);
        assert!(p.contains(&("-display", "cocoa")));
        assert!(!a.iter().any(|s| s == "-vnc"));
    }

    #[test]
    fn gpu_virgl_utilise_egl_headless_et_vnc() {
        let dir = tempfile::tempdir().unwrap();
        let b = VmBundle::at(dir.path().join("v.fvm"));
        let mut c = VmConfig::new("v");
        c.os = GuestOs::Windows11Arm;
        c.display.gpu = GpuMode::Virgl;
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), None);
        let p = pairs(&a);
        let dev = p
            .iter()
            .find(|(k, v)| *k == "-device" && v.starts_with("virtio-gpu-gl-pci"))
            .expect("périphérique GL");
        assert!(
            dev.1.contains("blob=on") && dev.1.contains("venus=on") && dev.1.contains("hostmem=")
        );
        assert!(dev.1.contains("neptune=on"));
        // hostmem fixe (4 Gio), quelle que soit la RAM.
        assert!(dev
            .1
            .contains(&format!("hostmem={}M", hostmem_mib(c.memory_mib))));
        assert!(p.contains(&("-display", "egl-headless,gl=es")));
        assert!(a.iter().any(|s| s == "-vnc"));
        // Fenêtre QEMU demandée : cocoa GL, sans VNC.
        c.display.frontend = DisplayFrontend::QemuWindow;
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), None);
        assert!(pairs(&a).contains(&("-display", "cocoa,gl=es")));
        assert!(!a.iter().any(|s| s == "-vnc"));
        c.display.frontend = DisplayFrontend::App;
        // Mode par défaut inchangé.
        c.display.gpu = GpuMode::Virtio;
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), None);
        assert!(pairs(&a).contains(&("-device", "virtio-gpu-pci,xres=3840,yres=2400")));
        assert!(a.iter().any(|s| s == "-vnc"));
    }

    #[test]
    fn hostmem_selon_la_ram() {
        assert_eq!(hostmem_mib(16384), 4096);
        assert_eq!(hostmem_mib(32768), 4096);
        assert_eq!(hostmem_mib(8192), 4096);
        assert_eq!(hostmem_mib(6144), 4096);
        assert_eq!(hostmem_mib(4096), 4096);
        assert_eq!(hostmem_mib(2048), 4096);
    }

    #[test]
    fn qemu_3d_exige_pour_virgl() {
        let tools = ResolvedTools {
            qemu: "/q".into(),
            qemu_img: "/i".into(),
            swtpm: "/s".into(),
            firmware_code: "/c".into(),
            firmware_vars: "/v".into(),
            qemu_3d: None,
            qemu_usb: None,
            ferrovisor_firmware: None,
        };
        assert_eq!(tools.qemu_for(GpuMode::Virtio).unwrap(), Path::new("/q"));
        assert!(tools.qemu_for(GpuMode::Virgl).is_err());
        let t3 = ResolvedTools {
            qemu_3d: Some("/q3".into()),
            qemu_usb: None,
            ..tools
        };
        assert_eq!(t3.qemu_for(GpuMode::Virgl).unwrap(), Path::new("/q3"));
    }

    #[test]
    fn dry_run_avec_surcharge_du_frontend() {
        let dir = tempfile::tempdir().unwrap();
        let b = VmBundle::at(dir.path().join("v.fvm"));
        b.create(&VmConfig::new("v")).unwrap();
        let tools = Tools {
            qemu: Some("/bin/echo".into()),
            qemu_img: Some("/bin/echo".into()),
            swtpm: Some("/bin/echo".into()),
            firmware_code: Some("/fw/code.fd".into()),
            firmware_vars: Some("/fw/vars.fd".into()),
            qemu_3d: Some("/bin/echo".into()),
            qemu_usb: None,
            ferrovisor_firmware: None,
        };
        let be = QemuBackend::with_tools(tools);
        let app = be.dry_run(&b, &StartOptions::default()).unwrap();
        assert!(app[1].contains("fv-agent-relay") && app[1].contains("v.fvm"));
        assert!(app[2].contains("-vnc unix:") && app[2].contains("-display none"));
        let win = be
            .dry_run(
                &b,
                &StartOptions {
                    display_override: Some(DisplayFrontend::QemuWindow),
                    ..StartOptions::default()
                },
            )
            .unwrap();
        assert!(win[2].contains("-display cocoa") && !win[2].contains("-vnc"));
        // La configuration sur disque n'est pas modifiée.
        assert_eq!(b.load().unwrap().display.frontend, DisplayFrontend::App);
    }

    #[test]
    fn firmware_choisi_par_vm() {
        let dir = tempfile::tempdir().unwrap();
        let b = VmBundle::at(dir.path().join("v.fvm"));
        let mut cfg = VmConfig::new("v");
        b.create(&cfg).unwrap();
        let mut tools = Tools {
            qemu: Some("/bin/echo".into()),
            qemu_img: Some("/bin/echo".into()),
            swtpm: Some("/bin/echo".into()),
            firmware_code: Some("/fw/code.fd".into()),
            firmware_vars: Some("/fw/vars.fd".into()),
            qemu_3d: None,
            qemu_usb: None,
            ferrovisor_firmware: None,
        };
        // VM existante (défaut) : firmware de Homebrew, même sans firmware Ferrovisor.
        let be = QemuBackend::with_tools(tools.clone());
        let args = be.dry_run(&b, &StartOptions::default()).unwrap()[2].clone();
        assert!(args.contains("file=/fw/code.fd,readonly=on"), "{args}");
        // VM Secure Boot sans firmware Ferrovisor : erreur claire.
        cfg.firmware = fv_config::FirmwareConfig {
            ferrovisor: true,
            secure_boot: true,
        };
        b.save(&cfg).unwrap();
        let err = be
            .dry_run(&b, &StartOptions::default())
            .unwrap_err()
            .to_string();
        assert!(err.contains("scripts/build-firmware.sh"), "{err}");
        // Avec le firmware Ferrovisor : c'est lui qui est passé à QEMU.
        tools.ferrovisor_firmware = Some(fv_secureboot::FerrovisorFirmware {
            code: "/fv/code.fd".into(),
            vars: "/fv/vars.fd".into(),
            manifest: None,
        });
        let be = QemuBackend::with_tools(tools);
        let args = be.dry_run(&b, &StartOptions::default()).unwrap()[2].clone();
        assert!(args.contains("file=/fv/code.fd,readonly=on"), "{args}");
    }

    #[test]
    fn demarrage_en_pause_ajoute_s() {
        let dir = tempfile::tempdir().unwrap();
        let b = VmBundle::at(dir.path().join("v.fvm"));
        b.create(&VmConfig::new("v")).unwrap();
        let be = QemuBackend::with_tools(Tools {
            qemu: Some("/bin/echo".into()),
            qemu_img: Some("/bin/echo".into()),
            swtpm: Some("/bin/echo".into()),
            firmware_code: Some("/fw/code.fd".into()),
            firmware_vars: Some("/fw/vars.fd".into()),
            qemu_3d: None,
            qemu_usb: None,
            ferrovisor_firmware: None,
        });
        let normal = be.dry_run(&b, &StartOptions::default()).unwrap();
        let paused = be
            .dry_run(
                &b,
                &StartOptions {
                    paused: true,
                    ..StartOptions::default()
                },
            )
            .unwrap();
        assert!(!normal.last().unwrap().ends_with(" -S"));
        assert!(paused.last().unwrap().ends_with(" -S"));
    }

    #[test]
    fn cartes_fv_netd_remplacent_nic_user() {
        let (mut c, b) = sample(None);
        c.network.adapters = vec![
            fv_config::NetAdapter {
                network: "partage".into(),
                mac: "52:54:00:aa:00:01".into(),
                link_down: false,
                firewall: Default::default(),
                shaping: Default::default(),
                egress: Default::default(),
            },
            fv_config::NetAdapter {
                network: "lab".into(),
                mac: "52:54:00:aa:00:02".into(),
                link_down: false,
                firewall: Default::default(),
                shaping: Default::default(),
                egress: Default::default(),
            },
        ];
        let a = build_qemu_args(&c, &b, Path::new("/fw/code.fd"), None);
        assert!(!a.iter().any(|s| s == "-nic"), "plus de -nic user");
        let netdevs: Vec<&String> = a.iter().filter(|s| s.starts_with("dgram,")).collect();
        assert_eq!(netdevs.len(), 2);
        assert_eq!(
            netdevs[0].as_str(),
            "dgram,id=net0,local.type=fd,local.str=200"
        );
        assert!(a.contains(&"virtio-net-pci,netdev=net0,mac=52:54:00:aa:00:01".to_string()));
        assert!(a.contains(&"virtio-net-pci,netdev=net1,mac=52:54:00:aa:00:02".to_string()));
        assert!(
            !a.iter().any(|s| s.contains("guestfwd")),
            "le smbd est porté par fv-netd"
        );
        // Sans cartes : strictement le mode historique.
        let (c0, b0) = sample(None);
        let a0 = build_qemu_args(&c0, &b0, Path::new("/fw/code.fd"), None);
        assert!(pairs(&a0).contains(&("-nic", "user,model=virtio-net-pci")));
        assert!(!a0.iter().any(|s| s.starts_with("dgram,")));
    }
}
