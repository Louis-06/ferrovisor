//! Backend natif (phase 10) : le VMM maison `fv-vmm` sur Hypervisor.framework.
//!
//! Jalon 10a : la VM démarre le firmware EDK2 jusqu'au shell UEFI (console série sur une socket
//! Unix, flash VARS = `efi-vars.fd` du bundle). Jalon 10e : disque brut NVMe (`disk.raw` du
//! bundle), ISO, écran virtio-gpu, clavier/tablette virtio, serveur VNC sur `run/vnc.sock` et
//! contrôle QMP sur `run/qmp.sock` : l'app et `fvctl` pilotent la VM par ce protocole. Pas encore
//! de réseau, de TPM ni de canal agent (voir `docs/phase-10.md`).

use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use fv_config::{VmBundle, VmConfig};
use tracing::{info, warn};

use crate::process::{
    read_live_pid, read_pid, signal, spawn_detached, stop_timeout_message, tail, wait_gone,
    wait_gone_with_grace,
};
use crate::qmp::qmp_execute_with;
use crate::sharing::ShareLaunch;
use crate::{
    Backend, BackendError, DiskSnapshot, Progress, ProgressFn, RunState, RunningVm, StartOptions,
    VmState,
};

/// Nom du binaire du VMM.
pub const VMM_BINARY: &str = "fv-vmm";
pub const FIRMWARE_CODE: &str = "ferrovisor-aarch64-code.fd";
pub const FIRMWARE_VARS: &str = "ferrovisor-aarch64-vars.fd";
const SOCKET_PATH_MAX: usize = 103;
/// Raison affichée quand un instantané avec la mémoire est demandé avec l'écran 3D actif (le
/// moteur de rendu hôte, `virglrenderer`, n'a pas d'état sérialisable ; voir docs/phase-10.md
/// §13.2).
const LIVE_SNAPSHOT_3D_UNSUPPORTED: &str = "l'accélération 3D est active, et l'état de la carte \
    graphique ne peut pas être sauvegardé";
/// Délai d'une sauvegarde ou d'un chargement d'état (écriture de toute la RAM).
const LIVE_STATE_TIMEOUT: Duration = Duration::from_secs(300);
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// Délai avant de répéter l'appui sur le bouton d'alimentation virtuel (arrêt ACPI).
const GRACEFUL_RETRY: Duration = Duration::from_secs(15);
const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(60);
const FORCED_STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// Taille au-delà de laquelle `vmm.log` est mis de côté (`vmm.log.1`) au démarrage suivant.
const VMM_LOG_ROTATE_BYTES: u64 = 1024 * 1024;

/// Fait tourner un journal trop gros : `x.log` devient `x.log.1` (l'ancien `.1` est écrasé).
fn rotate_log(path: &Path, limit: u64) {
    if fs::metadata(path).is_ok_and(|m| m.len() > limit) {
        let mut old = path.as_os_str().to_owned();
        old.push(".1");
        let _ = fs::rename(path, old);
    }
}

fn is_exe(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Binaire `fv-vmm` : `FV_VMM`, sinon à côté de l'exécutable courant (app, fvctl) ou un cran
/// au-dessus (binaires de test), sinon `~/.ferrovisor/bin`. Il doit être signé avec l'entitlement
/// `com.apple.security.hypervisor` (`scripts/build-vmm.sh`).
pub fn vmm_binary() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("FV_VMM").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let mut cands = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            cands.push(dir.join(VMM_BINARY));
            if let Some(up) = dir.parent() {
                cands.push(up.join(VMM_BINARY));
            }
        }
    }
    if let Some(d) = fv_net::dev_dir() {
        cands.push(d.join("bin").join(VMM_BINARY));
    }
    // Préfère un binaire portant l'entitlement (le `target/debug/fv-vmm` de cargo n'en a pas) ;
    // à défaut le premier exécutable, pour que l'erreur du framework (HV_DENIED) soit explicite.
    let exes: Vec<PathBuf> = cands.into_iter().filter(|p| is_exe(p)).collect();
    exes.iter()
        .find(|p| has_hypervisor_entitlement(p))
        .or_else(|| exes.first())
        .cloned()
}

/// La signature du binaire porte-t-elle `com.apple.security.hypervisor` ? Lue directement dans le
/// bloc de signature du Mach-O (`fv-macos`, aucun `codesign` lancé) ; un entitlement à `false` ne
/// compte pas, puisque Hypervisor.framework le refuserait.
pub fn has_hypervisor_entitlement(path: &Path) -> bool {
    fv_macos::codesign::has_entitlement(path, "com.apple.security.hypervisor")
}

/// Dossier du firmware du VMM natif : `FV_VMM_FIRMWARE_DIR`, sinon la variante « shell » de test
/// (`~/.ferrovisor/firmware-shell`, jalon 10a), sinon le firmware Ferrovisor de production (celui
/// de l'app d'abord).
pub fn native_firmware_dir() -> Option<PathBuf> {
    native_firmware_dir_for(false)
}

/// `Contents/Resources/firmware` de l'app qui contient l'exécutable courant (`None` hors d'une app
/// ou sans firmware embarqué).
pub fn bundled_firmware_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let d = exe.parent()?.parent()?.join("Resources/firmware");
    (d.join(FIRMWARE_CODE).is_file() && d.join(FIRMWARE_VARS).is_file()).then_some(d)
}

/// Comme [`native_firmware_dir`] ; `production` : préfère le firmware Ferrovisor de production
/// (VM avec disque ou ISO : le firmware « shell » ne sait pas démarrer Windows).
///
/// Ordre (production) : `FV_VMM_FIRMWARE_DIR`, firmware embarqué dans l'app
/// (`Contents/Resources/firmware`), puis `<dev>/firmware` (`~/.ferrovisor`, ou `FV_DEV_DIR`), puis
/// `<dev>/firmware-shell`. Hors production, la variante « shell » de test passe en premier. Le
/// dossier ne fournit que le code et le modèle de variables : le `vars.fd` d'une VM existante n'est
/// jamais réécrit (voir `prepare`).
pub fn native_firmware_dir_for(production: bool) -> Option<PathBuf> {
    let has = |d: &Path| d.join(FIRMWARE_CODE).is_file() && d.join(FIRMWARE_VARS).is_file();
    if let Some(d) = std::env::var_os("FV_VMM_FIRMWARE_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(d));
    }
    let dev = fv_net::dev_dir();
    let dev_prod = dev.as_ref().map(|d| d.join("firmware"));
    let dev_shell = dev.as_ref().map(|d| d.join("firmware-shell"));
    let order: Vec<Option<PathBuf>> = if production {
        vec![bundled_firmware_dir(), dev_prod, dev_shell]
    } else {
        vec![dev_shell, bundled_firmware_dir(), dev_prod]
    };
    order.into_iter().flatten().find(|d| has(d))
}

/// Le firmware de ce dossier sait-il lire un lecteur de CD-ROM AHCI (pile `AtaAtapiPassThru`,
/// `scripts/build-firmware.sh`, phase 12) ? Indiqué par `"cdrom_ahci": true` dans `manifest.json`.
pub fn firmware_has_cdrom(dir: &Path) -> bool {
    fs::read_to_string(dir.join("manifest.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .is_some_and(|v| v["cdrom_ahci"] == serde_json::Value::Bool(true))
}

/// Lecteurs de CD-ROM d'une VM, dans l'ordre des ports AHCI : l'ISO d'installation (port 0,
/// celle que le firmware démarre), le média `autounattend`, puis le média des outils.
pub fn cdrom_images(
    config: &VmConfig,
    bundle: &VmBundle,
    tools_iso: Option<&Path>,
) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(iso) = &config.install_iso {
        // Installation automatique de Linux (étape 16f) : le média d'amorçage généré passe
        // avant l'ISO (le firmware démarre le premier lecteur) ; l'ISO reste intacte.
        if config.is_linux() && config.unattended && bundle.answers_iso().is_file() {
            v.push(bundle.answers_iso());
        }
        v.push(iso.clone());
        if crate::unattend::applies_to(config) {
            v.push(bundle.unattend_iso());
        }
    }
    // Linux depuis une image cloud : média cloud-init NoCloud (`cidata`).
    if config.is_linux() && bundle.cidata_iso().is_file() {
        v.push(bundle.cidata_iso());
    }
    // Média des outils : « Outils Ferrovisor » (Windows) ou FVTOOLS-LINUX (agent Linux).
    if let (true, Some(t)) = (config.tools_media, tools_iso) {
        v.push(t.to_path_buf());
    }
    v
}

/// Arguments de `fv-vmm` pour une VM (fonction pure), sans média des outils.
pub fn build_vmm_args(
    config: &VmConfig,
    bundle: &VmBundle,
    code: &Path,
    vars: &Path,
    share: Option<&ShareLaunch>,
) -> Vec<String> {
    build_vmm_args_with_media(config, bundle, code, vars, share, None)
}

/// La 3D expérimentale de Linux (étape 16g) est-elle demandée par l'environnement ?
pub fn linux_3d_requested() -> bool {
    std::env::var_os("FV_EXPERIMENTAL_LINUX_3D").is_some_and(|v| !v.is_empty())
}

/// La 3D de cette VM Linux est-elle voulue ? Réglage de la VM (`fvctl gpu VM virgl`, étape 20c) ou,
/// pour les essais, la variable d'environnement. Désactivée par défaut.
pub fn linux_3d_wanted(config: &VmConfig) -> bool {
    config.display.gpu == fv_config::GpuMode::Virgl || linux_3d_requested()
}

/// Taille de départ du GPU virtio (`--gpu-size`) quand l'utilisateur impose une résolution
/// (étape 20a : mode « fixe » avec résolution) : annoncée par l'EDID et `GET_DISPLAY_INFO`, donc
/// déjà la bonne pour le firmware et le premier affichage. `None` : taille par défaut du moteur.
pub fn boot_gpu_size(config: &VmConfig) -> Option<String> {
    let d = &config.display;
    match (d.resize, d.fixed_resolution) {
        (fv_config::ResizeMode::Fixed, Some(r)) => Some(r.to_string()),
        _ => None,
    }
}

/// Écran et hasard d'un invité Linux : virtio-gpu 2D (défaut) ou, pour l'essai 16g seulement,
/// virtio-gpu 3D (`--gpu virgl` : Venus par `virglrenderer`, fenêtre de blobs comme pour Windows).
fn linux_gpu_args(config: &VmConfig, gpu3d: bool) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "--gpu".into(),
        if gpu3d { "virgl" } else { "virtio" }.into(),
    ];
    if gpu3d {
        a.extend(["--hostmem".into(), crate::common::HOSTMEM_MIB.to_string()]);
    }
    if gpu3d {
        // Moteur OpenGL (virgl/vrend par CGL) en plus de Venus : bureau accéléré (étape 20c).
        a.push("--gl-engine".into());
    } else {
        // Menu de démarrage et installateur visibles avant le pilote graphique de Linux (24d).
        a.push("--gpu-boot-screen".into());
    }
    a.extend([
        "--gpu-size".into(),
        boot_gpu_size(config)
            .unwrap_or_else(|| format!("{}x{}", config.display.width, config.display.height)),
        "--rng".into(),
    ]);
    a
}

/// Comme [`build_vmm_args`] ; `tools_iso` : ISO « Outils Ferrovisor », branchée si
/// `config.tools_media` (au démarrage seulement : pas de branchement à chaud sous le natif).
pub fn build_vmm_args_with_media(
    config: &VmConfig,
    bundle: &VmBundle,
    code: &Path,
    vars: &Path,
    share: Option<&ShareLaunch>,
    tools_iso: Option<&Path>,
) -> Vec<String> {
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let mut args: Vec<String> = vec![
        "--code".into(),
        s(code),
        "--vars".into(),
        s(vars),
        "--memory".into(),
        config.memory_mib.to_string(),
        "--cpus".into(),
        config.cpus.to_string(),
        "--serial".into(),
        format!("unix:{}", s(&bundle.serial_socket())),
        "--serial-log".into(),
        s(&bundle.serial_log()),
        "--pid-file".into(),
        s(&bundle.vmm_pid_file()),
        "--name".into(),
        config.name.clone(),
        "--vnc".into(),
        format!("unix:{}", s(&bundle.vnc_socket())),
        "--qmp".into(),
        s(&bundle.qmp_socket()),
        "--input".into(),
    ];
    // Disque brut (NVMe : Windows ne démarre pas sur virtio-blk) puis ISO d'installation.
    let has_disk = bundle.raw_disk_path().is_file();
    if has_disk {
        args.extend(["--nvme".into(), s(&bundle.raw_disk_path())]);
    }
    // Lecteurs de CD-ROM AHCI/ATAPI (et non NVMe : Windows PE ne monte l'ISO que sur un CD).
    for iso in cdrom_images(config, bundle, tools_iso) {
        args.extend(["--cdrom".into(), s(&iso)]);
    }
    // Windows : virtio-gpu (pilote viogpudo, taille libre, EDID) ; sinon ramfb du firmware.
    // Tant que l'ISO d'installation est présente : ramfb seul (le firmware et Windows PE n'ont
    // pas de pilote virtio-gpu ; l'écran du firmware sert d'affichage pendant l'installation).
    if has_disk && config.is_windows() && config.install_iso.is_none() {
        match config.display.gpu {
            fv_config::GpuMode::Virtio => args.extend(["--gpu".into(), "virtio".into()]),
            // Accélération 3D (jalon 10h) : virtio-gpu 3D de `fv-vmm`, pilote `viogpu3d` dans
            // l'invité. Fenêtre de blobs de 4 Gio.
            fv_config::GpuMode::Virgl => args.extend([
                "--gpu".into(),
                "virgl".into(),
                "--hostmem".into(),
                crate::common::HOSTMEM_MIB.to_string(),
            ]),
        }
    }
    // Résolution imposée (étape 20a) : taille de départ du GPU de Windows (sinon 3840x2400).
    if has_disk && config.is_windows() && config.install_iso.is_none() {
        if let Some(size) = boot_gpu_size(config) {
            args.extend(["--gpu-size".into(), size]);
        }
    }
    // Linux : virtio-gpu (pilote DRM `virtio_gpu` de tous les noyaux ; le firmware en tire aussi
    // le GOP, donc GRUB s'affiche sans ramfb), même avec une ISO ; virtio-rng (`/dev/hwrng`).
    // Taille de départ raisonnable (l'app la change ensuite par l'EDID, comme pour Windows).
    if config.is_linux() {
        // Essai 16g (EXPÉRIMENTAL, désactivé par défaut) : `FV_EXPERIMENTAL_LINUX_3D=1` donne à un
        // Linux le virtio-gpu 3D (Venus) de `fv-vmm`, avec la pile 3D (préfixe, `host3d`).
        let gpu3d = has_disk && linux_3d_wanted(config);
        args.extend(linux_gpu_args(config, gpu3d));
    }
    // Canal de l'agent invité (Windows et Linux) : port virtio-série nommé `fvagent`, relié
    // en client au socket que le relais `fv-agent-relay` écoute (même fichier
    // `run/agent-engine.sock`).
    args.extend([
        "--agent-socket".into(),
        s(&bundle.agent_engine_socket()),
        "--agent-port".into(),
        crate::common::AGENT_PORT_NAME.into(),
    ]);
    // Linux : dossiers partagés (utilisateur, transfert, boîte d'envoi) par virtio-fs, sans Samba.
    if crate::sharing::linux_uses_virtiofs(bundle, config) {
        for p in fv_config::protected_roots() {
            args.extend(["--protect".into(), p.display().to_string()]);
        }
        for sh in crate::sharing::virtiofs_shares(bundle, config) {
            args.extend([
                "--share".into(),
                sh.vmm_arg(config.sharing.guest_uid, config.sharing.guest_gid),
            ]);
        }
    }
    if config.is_windows() {
        // TPM 2.0 : interface CRB relayée vers le swtpm de la VM (état dans `tpm/`).
        args.extend(["--tpm".into(), s(&bundle.tpm_socket())]);
    }
    {
        // Réseau (tous les invités) : avec des cartes `network.adapters` (étape 15a), un socket vers `fv-netd` par
        // carte ; sinon NAT utilisateur intégré historique (vmnet exige un entitlement Apple
        // restreint), inchangé.
        let nics = crate::netcards::nics(config, bundle);
        for n in &nics {
            args.extend([
                "--net".into(),
                format!(
                    "socket={},mac={},local={},id={}{}",
                    s(&n.daemon_path),
                    n.mac,
                    s(&n.client_path),
                    crate::netcards::engine_name(n.index),
                    if n.link_down { ",link=down" } else { "" }
                ),
            ]);
        }
        if nics.is_empty() {
            args.extend(["--net".into(), "user".into()]);
        }
        if config.nested {
            args.push("--nested".into());
        }
        if config.extra_screens > 0 {
            let n = config.extra_screens.min(fv_config::MAX_EXTRA_SCREENS);
            args.extend(["--extra-screens".into(), n.to_string()]);
            if !config.is_linux() {
                args.push("--screen-mouse".into());
            }
        }
        if config.usb_ports {
            args.push("--usb".into());
        }
        if config.audio {
            args.push("--audio".into());
            if config.mic {
                args.push("--mic".into());
            }
        }
        // Dossier partagé : redirection `guestfwd` du réseau utilisateur vers
        // notre `smbd` en mode inetd), voir `sharing`. Avec `fv-netd`, la redirection est portée
        // par le démon (10.0.2.4 du réseau).
        if let (Some(sh), true) = (share, nics.is_empty()) {
            args.extend([
                "--guestfwd".into(),
                format!(
                    "{}:{}={}",
                    crate::sharing::SMB_GUEST_ADDR,
                    crate::sharing::SMB_PORT,
                    sh.smbd_command
                ),
            ]);
        }
    }
    args
}

/// ISO « Outils Ferrovisor » du dossier de données qui contient ce bundle
/// (`<données>/VMs/<nom>.fvm` : `<données>/tools/`).
fn tools_iso_for(bundle: &VmBundle, config: &VmConfig) -> Option<PathBuf> {
    let data = bundle.root().parent()?.parent()?;
    let tools = data.join("tools");
    Some(if config.is_linux() {
        crate::tools_media::linux_tools_iso_path(&tools)
    } else {
        crate::tools_media::tools_iso_path(&tools)
    })
}

/// Backend du VMM natif.
#[derive(Debug, Clone, Default)]
pub struct NativeBackend {
    vmm: Option<PathBuf>,
    firmware_dir: Option<PathBuf>,
}

impl NativeBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// Impose le binaire du VMM (tests).
    pub fn with_vmm(mut self, vmm: PathBuf) -> Self {
        self.vmm = Some(vmm);
        self
    }

    /// Impose le dossier du firmware (tests).
    pub fn with_firmware_dir(mut self, dir: PathBuf) -> Self {
        self.firmware_dir = Some(dir);
        self
    }

    fn vmm(&self) -> Result<PathBuf, BackendError> {
        self.vmm.clone().or_else(vmm_binary).ok_or_else(|| {
            BackendError::MissingTools(
                "fv-vmm introuvable : il est livré dans l'app (Contents/MacOS) ; en développement, \
                 scripts/build-vmm.sh (installé dans ~/.ferrovisor/bin) ou FV_VMM"
                    .into(),
            )
        })
    }

    fn firmware(&self, production: bool) -> Result<(PathBuf, PathBuf), BackendError> {
        let dir = self
            .firmware_dir
            .clone()
            .or_else(|| native_firmware_dir_for(production))
            .ok_or_else(|| {
                BackendError::MissingTools(
                    "firmware du VMM natif introuvable : il est livré dans l'app \
                     (Contents/Resources/firmware) ; en développement, scripts/build-firmware.sh \
                     (installé dans ~/.ferrovisor/firmware) ou FV_VMM_FIRMWARE_DIR"
                        .into(),
                )
            })?;
        Ok((dir.join(FIRMWARE_CODE), dir.join(FIRMWARE_VARS)))
    }

    /// Cœur de `live_snapshot_support` ; `env_3d` : la 3D de Linux est demandée par l'environnement.
    fn live_support(&self, bundle: &VmBundle, env_3d: bool) -> Result<(), String> {
        let config = bundle.load().map_err(|e| e.to_string())?;
        if config.nested {
            return Err("la virtualisation imbriquée est active".into());
        }
        if config.usb_ports && crate::usb::attached(bundle).is_ok_and(|v| !v.is_empty()) {
            return Err("un appareil USB est branché à la VM".into());
        }
        if config.is_windows()
            && bundle.raw_disk_path().is_file()
            && config.display.gpu == fv_config::GpuMode::Virgl
        {
            return Err(LIVE_SNAPSHOT_3D_UNSUPPORTED.into());
        }
        if config.is_linux() {
            // VM en marche : ce qu'elle utilise (marqueur du démarrage) ; arrêtée : ce que le
            // prochain démarrage utiliserait (restauration d'un instantané à chaud).
            let three_d = if self.status(bundle) == VmState::Running {
                bundle.linux_3d_marker().is_file()
            } else {
                bundle.raw_disk_path().is_file() && env_3d
            };
            if three_d {
                return Err(LIVE_SNAPSHOT_3D_UNSUPPORTED.into());
            }
        }
        // Le lecteur AHCI est sauvegardé (étape 16h) : le média des outils ne gêne pas. Une
        // installation de Windows en cours, si : son ISO partira avant la reprise.
        if config.is_windows() && !cdrom_images(&config, bundle, None).is_empty() {
            return Err(
                "un ISO d'installation est branché : terminez l'installation et \
                 éjectez-le avant l'instantané avec la mémoire"
                    .into(),
            );
        }
        Ok(())
    }

    fn check_socket(bundle: &VmBundle) -> Result<(), BackendError> {
        for p in [
            bundle.serial_socket(),
            bundle.vnc_socket(),
            bundle.qmp_socket(),
        ] {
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

    /// Une VM avec disque ou ISO démarre avec le firmware de production.
    fn wants_production_firmware(bundle: &VmBundle, config: &VmConfig) -> bool {
        // Une VM avec Secure Boot a des clés enrôlées dans `efi-vars.fd` : seul le firmware de
        // production (Secure Boot compilé) les vérifie ; le firmware « shell » ne les lirait pas.
        bundle.raw_disk_path().is_file()
            || config.install_iso.is_some()
            || config.firmware.secure_boot
    }

    /// Commande QMP sur la VM en cours.
    fn qmp_call(
        bundle: &VmBundle,
        command: &str,
        args: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, BackendError> {
        if read_live_pid(&bundle.vmm_pid_file()).is_none() {
            return Err(BackendError::NotRunning);
        }
        let s = UnixStream::connect(bundle.qmp_socket())
            .map_err(|e| BackendError::io("connexion QMP", e))?;
        s.set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|e| BackendError::io("délai QMP", e))?;
        qmp_execute_with(s, command, args)
    }

    /// Commande QMP longue (sauvegarde ou chargement de la mémoire) : délai de lecture étendu.
    fn qmp_call_long(
        bundle: &VmBundle,
        command: &str,
        args: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, BackendError> {
        if read_live_pid(&bundle.vmm_pid_file()).is_none() {
            return Err(BackendError::NotRunning);
        }
        let s = UnixStream::connect(bundle.qmp_socket())
            .map_err(|e| BackendError::io("connexion QMP", e))?;
        s.set_read_timeout(Some(LIVE_STATE_TIMEOUT))
            .map_err(|e| BackendError::io("délai QMP", e))?;
        qmp_execute_with(s, command, args)
    }

    /// Arrête le relais d'agent de la VM (SIGTERM, puis SIGKILL), s'il tourne.
    fn kill_relay(bundle: &VmBundle) {
        if let Some(pid) = read_live_pid(&bundle.agent_relay_pid_file()) {
            signal(pid, libc::SIGTERM);
            if !wait_gone(pid, Duration::from_secs(2)) {
                signal(pid, libc::SIGKILL);
                wait_gone(pid, Duration::from_secs(2));
            }
        }
    }

    /// Lance le relais d'agent (suivant le pid de `fv-vmm`) et attend ses deux sockets.
    fn start_relay(bundle: &VmBundle) -> Result<(), BackendError> {
        let bin = crate::common::relay_binary()
            .ok_or_else(|| BackendError::MissingTools("fv-agent-relay".into()))?;
        let mut cmd = Command::new(bin);
        cmd.args(crate::common::build_relay_args(bundle));
        cmd.arg("--native");
        cmd.current_dir(bundle.root());
        let mut child = spawn_detached(cmd, &bundle.agent_relay_log())?;
        let start = Instant::now();
        loop {
            if bundle.agent_engine_socket().exists()
                && bundle.agent_socket().exists()
                && bundle.agent_relay_pid_file().exists()
            {
                crate::process::reap(child);
                return Ok(());
            }
            let dead = child.try_wait().ok().flatten();
            if dead.is_some() || start.elapsed() > START_TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                return Err(BackendError::CommandFailed {
                    program: "fv-agent-relay".into(),
                    status: dead.map_or_else(|| "délai dépassé".into(), |s| s.to_string()),
                    stderr: tail(&bundle.agent_relay_log(), 15),
                });
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Lance le TPM (`fv-tpmd`, ou l'ancien `swtpm` : même ligne de commande ; état dans `tpm/`)
    /// et attend son socket de contrôle.
    fn start_swtpm(bundle: &VmBundle) -> Result<(), BackendError> {
        let tpm = crate::tools::Tools::discover().tpm.ok_or_else(|| {
            BackendError::MissingTools(
                "fv-tpmd (cargo xtask tpm --install : TPM 2.0 de Windows 11)".into(),
            )
        })?;
        let program = tpm
            .file_name()
            .map_or_else(|| "fv-tpmd".into(), |n| n.to_string_lossy().into_owned());
        fs::create_dir_all(bundle.tpm_dir())
            .map_err(|e| BackendError::io("création du dossier tpm", e))?;
        let mut cmd = Command::new(tpm);
        cmd.args(crate::common::build_swtpm_args(bundle));
        cmd.current_dir(bundle.root());
        let mut child = spawn_detached(cmd, &bundle.swtpm_log())?;
        let start = Instant::now();
        while !bundle.tpm_socket().exists() {
            let dead = child.try_wait().ok().flatten();
            if dead.is_some() || start.elapsed() > START_TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                return Err(BackendError::CommandFailed {
                    program,
                    status: dead.map_or_else(|| "délai dépassé".into(), |s| s.to_string()),
                    stderr: tail(&bundle.swtpm_log(), 15),
                });
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        crate::process::reap(child);
        Ok(())
    }

    fn kill_swtpm(bundle: &VmBundle) {
        // Le TPM se termine seul (--terminate) quand fv-vmm ferme le canal de contrôle.
        if let Some(pid) = read_live_pid(&bundle.swtpm_pid_file()) {
            if !wait_gone(pid, Duration::from_secs(3)) {
                signal(pid, libc::SIGTERM);
                wait_gone(pid, Duration::from_secs(3));
            }
        }
    }

    fn clean_run_dir(bundle: &VmBundle) {
        crate::netcards::detach_all(bundle);
        Self::kill_relay(bundle);
        Self::kill_swtpm(bundle);
        // Assistants Samba détachés (samba-dcerpcd, rpcd_*) de cette VM : à l'arrêt comme au
        // démarrage (restes d'un arrêt brutal), seulement ceux dont le `--configfile` est son smb.conf.
        crate::sharing::stop_share_processes(bundle);
        let _ = fs::remove_file(bundle.tpm_socket());
        let _ = fs::remove_file(bundle.swtpm_pid_file());
        let _ = fs::remove_file(bundle.agent_socket());
        let _ = fs::remove_file(bundle.agent_engine_socket());
        let _ = fs::remove_file(bundle.agent_relay_pid_file());
        let _ = fs::remove_file(bundle.vmm_pid_file());
        let _ = fs::remove_file(bundle.serial_socket());
        let _ = fs::remove_file(bundle.vnc_socket());
        let _ = fs::remove_file(bundle.qmp_socket());
        let _ = fs::remove_file(bundle.share_active_marker());
        let _ = fs::remove_file(bundle.virtiofs_active_marker());
    }

    fn command(
        &self,
        bundle: &VmBundle,
        share: Option<&ShareLaunch>,
    ) -> Result<(PathBuf, Vec<String>), BackendError> {
        let config = bundle.load()?;
        let (code, _) = self.firmware(Self::wants_production_firmware(bundle, &config))?;
        let tools_iso = tools_iso_for(bundle, &config).filter(|p| p.is_file());
        if config.tools_media && tools_iso.is_none() {
            return Err(BackendError::MissingTools(
                "le média des outils est activé mais son ISO est introuvable : \
                 fvctl tools attach <vm> la reconstruit"
                    .into(),
            ));
        }
        if !cdrom_images(&config, bundle, tools_iso.as_deref()).is_empty() {
            let dir = code.parent().unwrap_or(Path::new("."));
            if !firmware_has_cdrom(dir) {
                return Err(BackendError::MissingTools(format!(
                    "le firmware {} ne sait pas lire un lecteur de CD-ROM AHCI (installation depuis \
                     une ISO, média des outils) : reconstruisez-le avec scripts/build-firmware.sh \
                     (pile AHCI ajoutée en phase 12)",
                    dir.display()
                )));
            }
        }
        let mut args = build_vmm_args_with_media(
            &config,
            bundle,
            &code,
            &bundle.efi_vars_path(),
            share,
            tools_iso.as_deref(),
        );
        if args.iter().any(|a| a == "virgl") {
            // Pile 3D (libvirglrenderer, serveur de rendu, DXMT) : un préfixe (`FV_3D_PREFIX`,
            // `~/.ferrovisor/3d`, repli provisoire sur l'ancien emplacement). Erreur claire si
            // elle est absente (la VM peut être repassée en 2D).
            let prefix = crate::host3d::prefix_3d().ok_or_else(|| {
                BackendError::MissingTools(format!(
                    "pile 3D introuvable : elle est nécessaire à l'accélération 3D (expérimental). \
                     {} ; sinon repassez la VM en 2D.",
                    crate::host3d::HINT_3D_STACK
                ))
            })?;
            args.extend(["--3d-prefix".into(), prefix.to_string_lossy().into_owned()]);
        }
        Ok((self.vmm()?, args))
    }

    fn stop_inner(&self, bundle: &VmBundle, graceful: bool) -> Result<(), BackendError> {
        let Some(pid) = read_live_pid(&bundle.vmm_pid_file()) else {
            Self::clean_run_dir(bundle);
            return Err(BackendError::NotRunning);
        };
        // Extinction ACPI (bouton d'alimentation virtuel) ou arrêt immédiat, par le socket de
        // contrôle QMP ; SIGTERM en dernier recours pour un arrêt forcé.
        let command = if graceful { "system_powerdown" } else { "quit" };
        if graceful {
            // Écran de l'invité peut-être éteint : une touche inoffensive (Maj) le rallume avant le
            // premier appui, qui sinon serait absorbé (15 s perdues au moins avant la répétition).
            let wake = serde_json::json!({ "keys": [{ "type": "qcode", "data": "shift" }] });
            if Self::qmp_call(bundle, "send-key", Some(&wake)).is_ok() {
                std::thread::sleep(Duration::from_millis(800));
            }
        }
        let qmp = Self::qmp_call(bundle, command, None);
        if let Err(e) = qmp {
            if graceful {
                return Err(e);
            }
            warn!(%e, "contrôle indisponible, envoi de SIGTERM");
            signal(pid, libc::SIGTERM);
        }
        let timeout = if graceful {
            GRACEFUL_STOP_TIMEOUT
        } else {
            FORCED_STOP_TIMEOUT
        };
        let start = Instant::now();
        if graceful {
            // Un Windows dont l'écran est éteint (veille de l'écran) absorbe le premier appui sur le
            // bouton d'alimentation pour se réveiller (voir
            // docs/phase-5a.md) : sans réponse, on réveille l'écran par une touche inoffensive
            // (Maj) puis on appuie de nouveau, toutes les `RETRY` secondes.
            let mut presses = 1u32;
            while !wait_gone(
                pid,
                GRACEFUL_RETRY.min(timeout.saturating_sub(start.elapsed())),
            ) {
                if start.elapsed() >= timeout {
                    break;
                }
                let wake = serde_json::json!({ "keys": [{ "type": "qcode", "data": "shift" }] });
                let _ = Self::qmp_call(bundle, "send-key", Some(&wake));
                std::thread::sleep(Duration::from_millis(500));
                if Self::qmp_call(bundle, "system_powerdown", None).is_ok() {
                    presses += 1;
                }
            }
            if presses > 1 {
                info!(
                    presses,
                    "arrêt ACPI : appuis répétés (écran de l'invité en veille ?)"
                );
            }
        }
        // Arrêt forcé : le délai complet ; arrêt ACPI : une marge après le délai (l'invité peut
        // s'éteindre juste après, voir `stop_timeout_message`).
        let gone = if graceful {
            wait_gone_with_grace(pid, start, timeout)
        } else {
            wait_gone(pid, timeout)
        };
        if !gone {
            if graceful {
                return Err(BackendError::Timeout(stop_timeout_message(start.elapsed())));
            }
            signal(pid, libc::SIGKILL);
            if !wait_gone(pid, FORCED_STOP_TIMEOUT) {
                return Err(BackendError::Timeout(format!(
                    "fv-vmm (pid {pid}) ne s'arrête pas"
                )));
            }
        }
        Self::clean_run_dir(bundle);
        Ok(())
    }
}

impl Backend for NativeBackend {
    fn prepare(&self, bundle: &VmBundle) -> Result<(), BackendError> {
        for dir in [bundle.run_dir(), bundle.logs_dir()] {
            fs::create_dir_all(&dir)
                .map_err(|e| BackendError::io(format!("création de {}", dir.display()), e))?;
        }
        if !bundle.efi_vars_path().exists() {
            let production = bundle
                .load()
                .map(|c| Self::wants_production_firmware(bundle, &c))
                .unwrap_or(false);
            let (_, vars) = self.firmware(production)?;
            fs::copy(&vars, bundle.efi_vars_path())
                .map_err(|e| BackendError::io(format!("copie de {}", vars.display()), e))?;
        }
        if let Ok(config) = bundle.load() {
            if crate::unattend::applies_to(&config) {
                crate::unattend::prepare_unattend(bundle)?;
            }
        }
        Ok(())
    }

    fn start(&self, bundle: &VmBundle, opts: &StartOptions) -> Result<RunningVm, BackendError> {
        if self.status(bundle) != VmState::Stopped {
            return Err(BackendError::AlreadyRunning);
        }
        Self::check_socket(bundle)?;
        self.prepare(bundle)?;
        Self::clean_run_dir(bundle);
        crate::process::reset_session_markers(bundle);
        crate::transfer::cleanup_bundle(bundle);
        let config = bundle.load()?;
        // Reprise d'une VM suspendue : il faut exactement ce matériel, même si les réglages ont
        // changé entre-temps.
        let _ = fs::copy(bundle.config_path(), bundle.session_config());
        if !opts.paused {
            let _ = fs::remove_file(bundle.virtiofs_resume());
        }
        // Ce que cette séance utilise réellement (3D expérimentale de Linux) : lu plus tard par
        // `live_snapshot_support`, qui ne doit pas dépendre de l'environnement de l'appelant.
        let _ = fs::remove_file(bundle.linux_3d_marker());
        if config.is_linux() && bundle.raw_disk_path().is_file() && linux_3d_wanted(&config) {
            let _ = fs::write(bundle.linux_3d_marker(), "");
        }
        // Dossier partagé / transfert : smb.conf, mot de passe et compte Samba.
        let share = crate::sharing::prepare_for_vm(bundle, &config);
        let virtiofs = crate::sharing::linux_uses_virtiofs(bundle, &config);
        if virtiofs {
            crate::sharing::ensure_virtiofs_dirs(bundle)?;
        }
        let (vmm, mut args) = self.command(bundle, share.as_ref())?;
        // Cartes `fv-netd` : sockets créés avant le lancement du VMM (qui s'y connecte).
        crate::netcards::attach_all(bundle, &config, &bundle.vmm_pid_file(), share.as_ref())
            .inspect_err(|_| Self::clean_run_dir(bundle))?;
        if opts.paused {
            // Restauration d'un instantané à chaud : la machine attend `fv-load-state` puis `cont`.
            args.push("--paused".into());
            if bundle.load()?.is_linux() {
                // Linux : l'horloge monotone ne doit pas sauter de la durée écoulée depuis
                // l'instantané (systemd tue alors ses services sur « Watchdog timeout » et l'arrêt
                // reste bloqué : étape 18a) ; l'heure murale est remise juste par l'agent.
                args.push("--restore-clock-frozen".into());
            }
        }
        if bundle.load()?.is_windows() {
            // Windows lit le RTC comme une heure locale (`base=localtime`).
            args.push("--rtc-localtime".into());
        }
        if bundle.load()?.is_windows() {
            Self::start_swtpm(bundle).inspect_err(|_| Self::clean_run_dir(bundle))?;
        }
        Self::start_relay(bundle).inspect_err(|_| Self::clean_run_dir(bundle))?;
        rotate_log(&bundle.vmm_log(), VMM_LOG_ROTATE_BYTES);
        crate::crash::begin_log_session(&bundle.vmm_log());
        let mut cmd = Command::new(&vmm);
        cmd.args(args).current_dir(bundle.root());
        let mut child = spawn_detached(cmd, &bundle.vmm_log())?;
        let pidf = bundle.vmm_pid_file();
        let socks = [
            bundle.serial_socket(),
            bundle.vnc_socket(),
            bundle.qmp_socket(),
        ];
        let start = Instant::now();
        loop {
            if pidf.exists() && socks.iter().all(|s| s.exists()) {
                break;
            }
            let dead = child.try_wait().ok().flatten();
            if dead.is_some() || start.elapsed() > START_TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                let log = tail(&bundle.vmm_log(), 15);
                Self::clean_run_dir(bundle);
                return Err(BackendError::CommandFailed {
                    program: VMM_BINARY.into(),
                    status: dead.map_or_else(|| "délai dépassé".into(), |s| s.to_string()),
                    stderr: log,
                });
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let pid = read_pid(&pidf).unwrap_or_else(|| child.id());
        crate::process::reap(child);
        if share.is_some() {
            // Les liens d'agent ne montent le partage que si la redirection SMB est active.
            let _ = fs::write(bundle.share_active_marker(), "");
        }
        if virtiofs {
            // Ce avec quoi le moteur vient d'être lancé (chemins et modes figés jusqu'à l'arrêt).
            crate::sharing::write_virtiofs_marker(
                bundle,
                &crate::sharing::virtiofs_shares(bundle, &config),
            );
        }
        info!(pid, "VM native démarrée");
        Ok(RunningVm {
            engine_pid: pid,
            swtpm_pid: None,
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
        match read_live_pid(&bundle.vmm_pid_file()) {
            Some(_) => VmState::Running,
            None => VmState::Stopped,
        }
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

    fn set_display_size(
        &self,
        bundle: &VmBundle,
        width: u32,
        height: u32,
    ) -> Result<(), BackendError> {
        let args = serde_json::json!({ "width": width, "height": height });
        Self::qmp_call(bundle, "fv-resize", Some(&args)).map(|_| ())
    }

    fn list_disk_snapshots(&self, bundle: &VmBundle) -> Result<Vec<DiskSnapshot>, BackendError> {
        Ok(crate::native_snapshot::list(bundle))
    }

    fn create_disk_snapshot(&self, bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
        // Jamais de clone d'un disque ouvert par fv-vmm (blocs en cours d'écriture).
        if self.status(bundle) != VmState::Stopped {
            return Err(BackendError::AlreadyRunning);
        }
        crate::native_snapshot::create(bundle, tag)
    }

    /// En pause, le moteur a attendu la fin des écritures en cours : le fichier ne bouge plus.
    fn create_disk_snapshot_paused(
        &self,
        bundle: &VmBundle,
        tag: &str,
    ) -> Result<(), BackendError> {
        let state = self.vm_run_state(bundle)?;
        if state.status != "paused" {
            return Err(BackendError::Snapshot(
                "la VM n'est pas en pause : disque non copié".into(),
            ));
        }
        crate::native_snapshot::create(bundle, tag)
    }

    fn apply_disk_snapshot(&self, bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
        if self.status(bundle) != VmState::Stopped {
            return Err(BackendError::AlreadyRunning);
        }
        crate::native_snapshot::apply(bundle, tag)
    }

    fn delete_disk_snapshot(&self, bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
        crate::native_snapshot::delete(bundle, tag)
    }

    /// Les clones et fichiers d'état sont de simples fichiers : suppression possible VM en marche.
    fn live_snapshot_delete(&self, bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
        crate::native_snapshot::delete(bundle, tag)
    }

    fn live_snapshot_support(&self, bundle: &VmBundle) -> Result<(), String> {
        let wanted = bundle
            .load()
            .map(|c| c.is_linux() && linux_3d_wanted(&c))
            .unwrap_or_else(|_| linux_3d_requested());
        self.live_support(bundle, wanted)
    }

    fn vm_pause(&self, bundle: &VmBundle) -> Result<(), BackendError> {
        Self::qmp_call_long(bundle, "stop", None).map(|_| ())
    }

    fn vm_resume(&self, bundle: &VmBundle) -> Result<(), BackendError> {
        Self::qmp_call(bundle, "cont", None).map(|_| ())
    }

    /// Espace réellement occupé par le disque brut (blocs alloués d'un fichier creux) : sert à
    /// reconnaître un disque encore vierge (appui automatique sur une touche pour l'ISO).
    fn disk_usage_bytes(&self, bundle: &VmBundle) -> Result<u64, BackendError> {
        use std::os::unix::fs::MetadataExt;
        let path = bundle.raw_disk_path();
        let md = fs::metadata(&path)
            .map_err(|e| BackendError::io(format!("lecture de {}", path.display()), e))?;
        Ok(md.blocks() * 512)
    }

    /// Le média des outils ne se branche qu'au démarrage : la configuration fait foi.
    fn tools_media_attached(&self, bundle: &VmBundle) -> Result<bool, BackendError> {
        let session = fs::read_to_string(bundle.session_config())
            .ok()
            .and_then(|t| serde_json::from_str::<VmConfig>(&t).ok());
        Ok(match session {
            Some(c) => c.tools_media,
            None => bundle.load()?.tools_media,
        })
    }

    /// Instantané à chaud : la machine est déjà en pause (`vm_pause`) ; `fv-vmm` écrit l'état, la
    /// RAM (fichier creux) et clone le disque au même instant.
    fn live_snapshot_save(
        &self,
        bundle: &VmBundle,
        tag: &str,
        progress: ProgressFn<'_>,
    ) -> Result<u64, BackendError> {
        self.live_snapshot_support(bundle)
            .map_err(BackendError::LiveSnapshotBlocked)?;
        crate::native_snapshot::valid_tag(tag)?;
        let dir = bundle.snapshots_dir();
        fs::create_dir_all(&dir)
            .map_err(|e| BackendError::io(format!("création de {}", dir.display()), e))?;
        let disk = crate::native_snapshot::snapshot_file(bundle, tag);
        if disk.exists() {
            return Err(BackendError::Snapshot(format!(
                "l'instantané « {tag} » existe déjà"
            )));
        }
        progress(Progress::new("Enregistrement de la mémoire", None));
        let args = serde_json::json!({
            "state": crate::native_snapshot::state_file(bundle, tag),
            "ram": crate::native_snapshot::ram_file(bundle, tag),
            "disk-clone": disk,
        });
        let r = Self::qmp_call_long(bundle, "fv-save-state", Some(&args));
        let r = match r {
            Ok(v) => v,
            Err(e) => {
                // Un instantané partiel ne doit rien laisser.
                let _ = crate::native_snapshot::delete(bundle, tag);
                return Err(e);
            }
        };
        info!(tag, durees = %r["steps-ms"], "instantané à chaud enregistré");
        progress(Progress::new("Enregistrement de la mémoire", Some(1.0)));
        Ok(crate::native_snapshot::vm_state_size(bundle, tag))
    }

    /// Restaure l'état dans la VM fraîchement lancée en pause (`start(paused)`), puis la reprend.
    fn live_snapshot_load(
        &self,
        bundle: &VmBundle,
        tag: &str,
        progress: ProgressFn<'_>,
    ) -> Result<(), BackendError> {
        crate::native_snapshot::valid_tag(tag)?;
        let (state, ram) = (
            crate::native_snapshot::state_file(bundle, tag),
            crate::native_snapshot::ram_file(bundle, tag),
        );
        if !state.is_file() || !ram.is_file() {
            return Err(BackendError::Snapshot(format!(
                "l'instantané « {tag} » n'a pas d'état de machine enregistré"
            )));
        }
        progress(Progress::new("Restauration de la mémoire", None));
        let args = serde_json::json!({ "state": state, "ram": ram });
        Self::qmp_call_long(bundle, "fv-load-state", Some(&args)).map_err(|e| match e {
            BackendError::Qmp(m) => BackendError::Snapshot(format!(
                "restauration de l'état de la machine refusée : {m}"
            )),
            o => o,
        })?;
        Self::qmp_call(bundle, "cont", None)?;
        progress(Progress::new("Restauration de la mémoire", Some(1.0)));
        Ok(())
    }

    fn vm_run_state(&self, bundle: &VmBundle) -> Result<RunState, BackendError> {
        let v = Self::qmp_call(bundle, "query-status", None)?;
        Ok(RunState {
            running: v["running"].as_bool().unwrap_or(false),
            status: v["status"].as_str().unwrap_or("").to_string(),
        })
    }

    fn dry_run(
        &self,
        bundle: &VmBundle,
        _opts: &StartOptions,
    ) -> Result<Vec<String>, BackendError> {
        // Simulation : n'écrit rien (pas de smb.conf ni de compte Samba).
        let config = bundle.load()?;
        let share = match crate::sharing::SambaTools::locate() {
            Some(t)
                if config.is_windows()
                    || (config.is_linux()
                        && !crate::sharing::linux_uses_virtiofs(bundle, &config)) =>
            {
                Some(ShareLaunch {
                    smbd_command: crate::sharing::smbd_command(
                        &t,
                        &crate::sharing::ShareLayout::new(bundle),
                    ),
                })
            }
            _ => None,
        };
        let (vmm, args) = self.command(bundle, share.as_ref())?;
        let mut line = crate::shell_quote(&vmm.to_string_lossy());
        for a in args {
            line.push(' ');
            line.push_str(&crate::shell_quote(&a));
        }
        Ok(vec![line])
    }
}

/// Étapes franchies pendant l'amorçage jusqu'au shell UEFI (durées depuis l'appel).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShellTimings {
    /// Invite « Press any key to enter the Boot Manager Menu » du BDS.
    pub bds: Duration,
    /// Invite `Shell>`.
    pub shell: Duration,
}

/// Retire les séquences d'échappement VT100 (CSI et ESC + 1 caractère) d'une sortie série.
pub fn strip_vt100(raw: &[u8]) -> String {
    let mut out = String::new();
    let mut it = raw.iter().copied().peekable();
    while let Some(b) = it.next() {
        if b == 0x1b {
            if it.peek() == Some(&b'[') {
                it.next();
                for c in it.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else if matches!(it.next(), Some(b'(' | b')')) {
                it.next(); // choix de jeu de caractères : ESC ( B
            }
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Pilote la console série d'une VM native fraîchement démarrée : menu de démarrage, « EFI
/// Internal Shell », puis attend l'invite `Shell>`. Suppose le firmware « shell » (jalon 10a).
pub fn wait_for_shell(bundle: &VmBundle, timeout: Duration) -> Result<ShellTimings, BackendError> {
    let start = Instant::now();
    let mut stream = UnixStream::connect(bundle.serial_socket())
        .map_err(|e| BackendError::io("connexion à la console série", e))?;
    stream
        .set_read_timeout(Some(Duration::from_millis(20)))
        .map_err(|e| BackendError::io("délai de la console série", e))?;
    let mut buf: Vec<u8> = Vec::new();
    let expect = |stream: &mut UnixStream,
                  buf: &mut Vec<u8>,
                  needle: &str,
                  from: usize|
     -> Result<Duration, BackendError> {
        loop {
            if strip_vt100(&buf[from.min(buf.len())..]).contains(needle) {
                return Ok(start.elapsed());
            }
            if start.elapsed() > timeout {
                return Err(BackendError::Timeout(format!(
                    "« {needle} » absent de la console série après {} s",
                    timeout.as_secs()
                )));
            }
            let mut chunk = [0u8; 4096];
            match stream.read(&mut chunk) {
                Ok(0) => {
                    return Err(BackendError::Timeout(
                        "console série fermée (la VM s'est arrêtée)".into(),
                    ))
                }
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => return Err(BackendError::io("lecture de la console série", e)),
            }
        }
    };
    let send = |stream: &mut UnixStream, data: &[u8]| {
        stream
            .write_all(data)
            .map_err(|e| BackendError::io("écriture sur la console série", e))
    };
    let bds = expect(
        &mut stream,
        &mut buf,
        "Press any key to enter the Boot Manager Menu",
        0,
    )?;
    let mark = buf.len();
    send(&mut stream, b"\r")?;
    expect(&mut stream, &mut buf, "ESC to exit", mark)?;
    std::thread::sleep(Duration::from_millis(300));
    send(&mut stream, b"\x1b[B")?; // « EFI Internal Shell » suit « EFI Firmware Setup »
    std::thread::sleep(Duration::from_millis(300));
    send(&mut stream, b"\r")?;
    expect(&mut stream, &mut buf, "seconds to skip startup.nsh", mark)?;
    send(&mut stream, b"\x1b")?;
    let shell = expect(&mut stream, &mut buf, "Shell>", mark)?;
    Ok(ShellTimings { bds, shell })
}

#[cfg(test)]
mod tests {
    #[test]
    fn secure_boot_demande_le_firmware_de_production() {
        let d = tempfile::tempdir().unwrap();
        let bundle = super::VmBundle::at(d.path().join("t.fvm"));
        let mut cfg = super::VmConfig::new("t");
        // Ni disque, ni ISO : firmware « shell » (VM jetable) ...
        assert!(!super::NativeBackend::wants_production_firmware(
            &bundle, &cfg
        ));
        // ... sauf avec Secure Boot : seul le firmware de production vérifie les clés enrôlées.
        cfg.firmware.secure_boot = true;
        assert!(super::NativeBackend::wants_production_firmware(
            &bundle, &cfg
        ));
    }

    #[test]
    fn rotation_du_journal() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("vmm.log");
        std::fs::write(&p, vec![b'x'; 100]).unwrap();
        super::rotate_log(&p, 100);
        assert!(p.exists(), "pas au-delà de la limite");
        std::fs::write(&p, vec![b'x'; 101]).unwrap();
        super::rotate_log(&p, 100);
        assert!(!p.exists());
        assert_eq!(
            std::fs::metadata(d.path().join("vmm.log.1")).unwrap().len(),
            101
        );
    }

    use super::*;
    use fv_config::{GuestOs, VmConfig};

    #[test]
    fn instantane_a_chaud_accepte_en_2d_refuse_en_3d_avec_un_message_clair() {
        let d = tempfile::tempdir().unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        let mut cfg = VmConfig::new("t");
        cfg.os = GuestOs::Windows11Arm;
        cfg.display.gpu = fv_config::GpuMode::Virtio;
        fs::create_dir_all(bundle.root()).unwrap();
        fs::write(bundle.raw_disk_path(), b"x").unwrap();
        bundle.save(&cfg).unwrap();
        let be = NativeBackend::new();
        assert!(be.live_snapshot_support(&bundle).is_ok());
        cfg.display.gpu = fv_config::GpuMode::Virgl;
        bundle.save(&cfg).unwrap();
        let why = be.live_snapshot_support(&bundle).unwrap_err();
        assert!(why.contains("3D est active"), "{why}");
    }

    #[test]
    fn instantane_a_chaud_linux_refuse_la_3d_et_accepte_le_cdrom() {
        let d = tempfile::tempdir().unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        let cfg = VmConfig::new_linux("t", fv_config::LinuxConfig::default());
        fs::create_dir_all(bundle.run_dir()).unwrap();
        fs::write(bundle.raw_disk_path(), b"x").unwrap();
        bundle.save(&cfg).unwrap();
        let be = NativeBackend::new();
        // Média cidata branché (premier démarrage) : sauvegardable.
        fs::write(bundle.cidata_iso(), b"iso").unwrap();
        assert!(be.live_support(&bundle, false).is_ok());
        // VM arrêtée : l'environnement décide (prochain démarrage).
        let why = be.live_support(&bundle, true).unwrap_err();
        assert!(why.contains("3D est active"), "{why}");
        assert!(be.live_support(&bundle, false).is_ok());
        // VM en marche : le marqueur du démarrage décide, pas l'environnement.
        fs::write(bundle.vmm_pid_file(), std::process::id().to_string()).unwrap();
        assert_eq!(be.status(&bundle), VmState::Running);
        assert!(be.live_support(&bundle, true).is_ok(), "démarrée en 2D");
        fs::write(bundle.linux_3d_marker(), b"").unwrap();
        assert!(be.live_support(&bundle, false).is_err(), "démarrée en 3D");
    }

    #[test]
    fn instantane_a_chaud_windows_refuse_un_iso_d_installation() {
        let d = tempfile::tempdir().unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        let mut cfg = VmConfig::new("t");
        cfg.os = GuestOs::Windows11Arm;
        cfg.install_iso = Some(PathBuf::from("/tmp/win.iso"));
        fs::create_dir_all(bundle.root()).unwrap();
        bundle.save(&cfg).unwrap();
        let be = NativeBackend::new();
        let why = be.live_snapshot_support(&bundle).unwrap_err();
        assert!(why.contains("ISO d'installation"), "{why}");
        // Le média des outils, lui, reste branché en temps normal : il ne gêne pas.
        cfg.install_iso = None;
        cfg.tools_media = true;
        bundle.save(&cfg).unwrap();
        assert!(be.live_snapshot_support(&bundle).is_ok());
    }

    #[test]
    fn guestfwd_du_dossier_partage_pour_windows_seulement() {
        let d = tempfile::tempdir().unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        let mut cfg = VmConfig::new("t");
        cfg.os = GuestOs::Windows11Arm;
        let share = ShareLaunch {
            smbd_command: "'/opt/smbd' -l '/l' -s '/c'".into(),
        };
        let args = build_vmm_args(
            &cfg,
            &bundle,
            Path::new("/c"),
            Path::new("/v"),
            Some(&share),
        );
        let i = args.iter().position(|a| a == "--guestfwd").unwrap();
        assert_eq!(args[i + 1], "10.0.2.4:445='/opt/smbd' -l '/l' -s '/c'");
        assert!(
            !build_vmm_args(&cfg, &bundle, Path::new("/c"), Path::new("/v"), None)
                .contains(&"--guestfwd".to_string())
        );
    }

    #[test]
    fn gpu_3d_selon_le_mode() {
        let d = tempfile::tempdir().unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        std::fs::create_dir_all(bundle.root()).unwrap();
        std::fs::write(bundle.raw_disk_path(), b"x").unwrap();
        let mut cfg = VmConfig::new("t");
        cfg.os = GuestOs::Windows11Arm;
        cfg.memory_mib = 8192;
        let args =
            |c: &VmConfig| build_vmm_args(c, &bundle, Path::new("/c"), Path::new("/v"), None);
        let a = args(&cfg);
        let i = a.iter().position(|x| x == "--gpu").unwrap();
        assert_eq!(a[i + 1], "virtio");
        // Windows garde sa carte telle quelle : le firmware ne la pilote pas.
        assert!(!a.contains(&"--gpu-boot-screen".to_string()));
        assert!(!a.contains(&"--hostmem".to_string()));
        cfg.display.gpu = fv_config::GpuMode::Virgl;
        let a = args(&cfg);
        let i = a.iter().position(|x| x == "--gpu").unwrap();
        assert_eq!(a[i + 1], "virgl");
        let j = a.iter().position(|x| x == "--hostmem").unwrap();
        assert_eq!(a[j + 1], crate::common::HOSTMEM_MIB.to_string());
    }

    #[test]
    fn resolution_fixe_taille_de_depart_du_gpu() {
        let d = tempfile::tempdir().unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        std::fs::create_dir_all(bundle.root()).unwrap();
        std::fs::write(bundle.raw_disk_path(), b"x").unwrap();
        let args =
            |c: &VmConfig| build_vmm_args(c, &bundle, Path::new("/c"), Path::new("/v"), None);
        // Windows : rien par défaut (3840x2400 du moteur), la résolution imposée sinon.
        let mut cfg = VmConfig::new("t");
        cfg.os = GuestOs::Windows11Arm;
        assert!(!args(&cfg).contains(&"--gpu-size".to_string()));
        cfg.display.fixed_resolution = Some(fv_config::Resolution {
            width: 1280,
            height: 800,
        });
        assert!(
            !args(&cfg).contains(&"--gpu-size".to_string()),
            "mode ajusté : résolution ignorée"
        );
        cfg.display.resize = fv_config::ResizeMode::Fixed;
        let a = args(&cfg);
        let i = a.iter().position(|x| x == "--gpu-size").unwrap();
        assert_eq!(a[i + 1], "1280x800");
        // Linux : toujours une taille ; la résolution imposée prime sur width x height.
        let mut cfg = VmConfig::new("t");
        cfg.os = GuestOs::Linux;
        assert_eq!(boot_gpu_size(&cfg), None);
        assert!(linux_gpu_args(&cfg, false).contains(&"1920x1080".to_string()));
        cfg.display.resize = fv_config::ResizeMode::Fixed;
        cfg.display.fixed_resolution = Some(fv_config::Resolution {
            width: 1920,
            height: 1200,
        });
        assert!(linux_gpu_args(&cfg, false).contains(&"1920x1200".to_string()));
    }

    #[test]
    fn gpu_linux_2d_par_defaut_3d_seulement_en_essai() {
        let mut cfg = VmConfig::new("t");
        cfg.os = GuestOs::Linux;
        cfg.memory_mib = 8192;
        cfg.display.width = 1920;
        cfg.display.height = 1080;
        let a = linux_gpu_args(&cfg, false);
        assert_eq!(a[..2], ["--gpu", "virtio"]);
        assert!(!a.contains(&"--hostmem".to_string()));
        assert!(
            !a.contains(&"--gl-engine".to_string()),
            "2D : pas de moteur GL"
        );
        assert!(a.contains(&"--gpu-boot-screen".to_string()), "GRUB visible");
        assert!(a.contains(&"--rng".to_string()));
        let a = linux_gpu_args(&cfg, true);
        assert_eq!(a[..2], ["--gpu", "virgl"]);
        assert!(
            a.contains(&"--gl-engine".to_string()),
            "3D Linux : moteur OpenGL"
        );
        let j = a.iter().position(|x| x == "--hostmem").unwrap();
        assert_eq!(a[j + 1], crate::common::HOSTMEM_MIB.to_string());
        assert!(a.contains(&"1920x1080".to_string()));
        assert!(a.contains(&"--rng".to_string()));
    }

    #[test]
    fn la_3d_linux_suit_le_reglage_de_la_vm_et_reste_desactivee_par_defaut() {
        let mut cfg = VmConfig::new("t");
        cfg.os = GuestOs::Linux;
        // Défaut : 2D (sauf variable d'environnement d'essai, absente des tests par défaut).
        if !linux_3d_requested() {
            assert!(!linux_3d_wanted(&cfg));
        }
        cfg.display.gpu = fv_config::GpuMode::Virgl;
        assert!(linux_3d_wanted(&cfg), "fvctl gpu VM virgl active la 3D");
        cfg.display.gpu = fv_config::GpuMode::Virtio;
        if !linux_3d_requested() {
            assert!(!linux_3d_wanted(&cfg));
        }
    }

    #[test]
    fn arguments_du_vmm() {
        let d = tempfile::tempdir().unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        let mut cfg = VmConfig::new("t");
        cfg.cpus = 2;
        cfg.memory_mib = 512;
        let args = build_vmm_args(
            &cfg,
            &bundle,
            Path::new("/fw/code.fd"),
            Path::new("/b/efi-vars.fd"),
            None,
        );
        let get = |k: &str| {
            let i = args.iter().position(|a| a == k).unwrap();
            args[i + 1].clone()
        };
        assert_eq!(get("--code"), "/fw/code.fd");
        assert_eq!(get("--vars"), "/b/efi-vars.fd");
        assert_eq!(get("--memory"), "512");
        assert_eq!(get("--cpus"), "2");
        assert!(get("--serial").starts_with("unix:") && get("--serial").ends_with("serial.sock"));
        assert!(get("--pid-file").ends_with("run/vmm.pid"));
    }

    #[test]
    fn arguments_ecran_controle_et_disque() {
        let d = tempfile::tempdir().unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        let mut cfg = VmConfig::new("t");
        let (code, vars) = (Path::new("/fw/code.fd"), Path::new("/b/efi-vars.fd"));
        // Sans disque brut : ramfb (écran du firmware), mais VNC, contrôle et entrées sont là.
        let args = build_vmm_args(&cfg, &bundle, code, vars, None);
        let get = |args: &[String], k: &str| {
            let i = args.iter().position(|a| a == k).unwrap();
            args[i + 1].clone()
        };
        assert_eq!(
            get(&args, "--vnc"),
            format!("unix:{}", bundle.vnc_socket().display())
        );
        assert_eq!(get(&args, "--qmp"), bundle.qmp_socket().to_string_lossy());
        assert!(args.contains(&"--input".to_string()));
        assert!(!args.contains(&"--nvme".to_string()));
        assert!(!args.contains(&"--gpu".to_string()));
        // Disque brut + ISO : NVMe, lecteur de CD-ROM AHCI, ramfb tant que l'ISO est là.
        fs::create_dir_all(bundle.root()).unwrap();
        fs::write(bundle.raw_disk_path(), b"").unwrap();
        cfg.install_iso = Some(PathBuf::from("/iso/win.iso"));
        cfg.os = GuestOs::Windows11Arm;
        let args = build_vmm_args(&cfg, &bundle, code, vars, None);
        assert_eq!(
            get(&args, "--nvme"),
            bundle.raw_disk_path().to_string_lossy()
        );
        assert_eq!(get(&args, "--cdrom"), "/iso/win.iso");
        assert!(
            !args.contains(&"--iso".to_string()),
            "plus de NVMe pour l'ISO"
        );
        assert!(
            !args.contains(&"--gpu".to_string()),
            "ramfb pendant l'installation"
        );
        // ISO éjectée : virtio-gpu pour Windows.
        cfg.install_iso = None;
        let args = build_vmm_args(&cfg, &bundle, code, vars, None);
        assert_eq!(get(&args, "--gpu"), "virtio");
        assert!(!args.contains(&"--cdrom".to_string()));
        // Linux : virtio-gpu même avec une ISO, virtio-rng, réseau, canal d'agent (16c) mais pas
        // de TPM (facultatif) ni d'heure locale.
        cfg.os = GuestOs::Linux;
        cfg.install_iso = Some(PathBuf::from("/iso/alpine.iso"));
        let args = build_vmm_args(&cfg, &bundle, code, vars, None);
        assert_eq!(get(&args, "--gpu"), "virtio");
        assert_eq!(get(&args, "--gpu-size"), "1920x1080");
        assert!(args.contains(&"--rng".to_string()));
        assert_eq!(get(&args, "--cdrom"), "/iso/alpine.iso");
        assert!(args.contains(&"--net".to_string()), "réseau pour Linux");
        assert_eq!(get(&args, "--agent-port"), crate::common::AGENT_PORT_NAME);
        for absent in ["--tpm", "--rtc-localtime"] {
            assert!(!args.contains(&absent.to_string()), "{absent}");
        }
    }

    #[test]
    fn linux_virtiofs_ajoute_les_peripheriques_et_pas_samba() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("VMs/l.fvm"));
        let share = d.path().join("dossier");
        fs::create_dir_all(&share).unwrap();
        let code = Path::new("/c");
        let vars = Path::new("/v");
        let mut cfg = VmConfig::new_linux("l", fv_config::LinuxConfig::default());
        cfg.sharing.folders = vec![fv_config::SharedFolder {
            name: "Mac".into(),
            path: share.clone(),
            read_only: false,
            letter: None,
        }];
        let shares = |a: &[String]| -> Vec<String> {
            a.windows(2)
                .filter(|w| w[0] == "--share")
                .map(|w| w[1].clone())
                .collect()
        };
        // Pile imposée à CIFS (ou VM existante sans agent à jour) : aucun périphérique.
        cfg.sharing.linux_backend = fv_config::LinuxShareBackend::Cifs;
        assert!(shares(&build_vmm_args(&cfg, &b, code, vars, None)).is_empty());
        cfg.sharing.linux_backend = fv_config::LinuxShareBackend::Auto;
        assert!(shares(&build_vmm_args(&cfg, &b, code, vars, None)).is_empty());
        // virtio-fs : dossier, transfert, boîte d'envoi ; propriétaire configuré ; jamais de smbd.
        cfg.sharing.linux_backend = fv_config::LinuxShareBackend::Virtiofs;
        cfg.sharing.guest_uid = 1234;
        let args = build_vmm_args(&cfg, &b, code, vars, None);
        let v = shares(&args);
        assert_eq!(v.len(), 3, "{v:?}");
        assert_eq!(
            v[0],
            format!("fvshare={},uid=1234,gid=1000", share.display())
        );
        assert!(v[1].starts_with("fvtransfer=") && v[1].contains(",ro,"));
        assert!(v[2].starts_with("fvoutbox=") && !v[2].contains(",ro"));
        assert!(!args.iter().any(|a| a.contains("guestfwd")));
    }

    #[test]
    fn linux_attache_le_media_des_outils_linux() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("VMs/l.fvm"));
        let mut cfg = VmConfig::new_linux("l", fv_config::LinuxConfig::default());
        let tools = d.path().join("tools/ferrovisor-tools-linux.iso");
        assert_eq!(tools_iso_for(&b, &cfg).unwrap(), tools);
        cfg.tools_media = true;
        assert_eq!(
            cdrom_images(&cfg, &b, Some(&tools)),
            std::slice::from_ref(&tools)
        );
        cfg.tools_media = false;
        assert!(cdrom_images(&cfg, &b, Some(&tools)).is_empty());
    }

    #[test]
    fn linux_unattended_attache_le_media_de_reponses_avant_l_iso() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path());
        let mut cfg = VmConfig::new_linux("l", fv_config::LinuxConfig::default());
        cfg.install_iso = Some(PathBuf::from("/iso/debian.iso"));
        // Sans installation automatique : l'ISO seule.
        assert_eq!(
            cdrom_images(&cfg, &b, None),
            [PathBuf::from("/iso/debian.iso")]
        );
        cfg.unattended = true;
        // Média absent : l'ISO seule (jamais un lecteur fantôme).
        assert_eq!(
            cdrom_images(&cfg, &b, None),
            [PathBuf::from("/iso/debian.iso")]
        );
        fs::write(b.answers_iso(), b"x").unwrap();
        // Le firmware démarre le premier lecteur : le média d'amorçage passe avant l'ISO.
        assert_eq!(
            cdrom_images(&cfg, &b, None),
            [b.answers_iso(), PathBuf::from("/iso/debian.iso")]
        );
        // Windows n'est pas concerné.
        let mut w = VmConfig::new("w");
        w.install_iso = Some(PathBuf::from("/iso/w.iso"));
        w.unattended = true;
        assert!(!cdrom_images(&w, &b, None).contains(&b.answers_iso()));
    }

    #[test]
    fn linux_cloud_attache_cidata_apres_l_iso() {
        let bundle = VmBundle::at("/d/VMs/l.fvm");
        let cfg = VmConfig::new_linux("l", fv_config::LinuxConfig::default());
        // `cidata.iso` n'existe pas sur ce chemin fictif : pas de lecteur.
        assert!(cdrom_images(&cfg, &bundle, None).is_empty());
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("l.fvm"));
        fs::create_dir_all(b.root()).unwrap();
        fs::write(b.cidata_iso(), b"x").unwrap();
        assert_eq!(cdrom_images(&cfg, &b, None), [b.cidata_iso()]);
        // Windows n'attache jamais cidata.
        let w = VmConfig::new("w");
        assert!(cdrom_images(&w, &b, None).is_empty());
    }

    #[test]
    fn lecteurs_de_cd_dans_l_ordre_des_ports() {
        let bundle = VmBundle::at("/d/VMs/w.fvm");
        let mut cfg = VmConfig::new("w");
        cfg.install_iso = Some(PathBuf::from("/iso/win.iso"));
        let tools = Path::new("/d/tools/t.iso");
        // ISO d'installation (démarrée par le firmware), autounattend, outils.
        cfg.tools_media = true;
        let v = cdrom_images(&cfg, &bundle, Some(tools));
        assert_eq!(
            v,
            [
                PathBuf::from("/iso/win.iso"),
                bundle.unattend_iso(),
                PathBuf::from("/d/tools/t.iso")
            ]
        );
        // Outils seuls (VM installée) : un seul lecteur.
        cfg.install_iso = None;
        assert_eq!(
            cdrom_images(&cfg, &bundle, Some(tools)),
            [tools.to_path_buf()]
        );
        cfg.tools_media = false;
        assert!(cdrom_images(&cfg, &bundle, Some(tools)).is_empty());
        assert_eq!(
            tools_iso_for(&bundle, &cfg).unwrap().parent().unwrap(),
            Path::new("/d/tools")
        );
    }

    #[test]
    fn firmware_avec_ou_sans_pile_ahci() {
        let d = tempfile::tempdir().unwrap();
        assert!(!firmware_has_cdrom(d.path()));
        fs::write(d.path().join("manifest.json"), r#"{"flavor":"secure"}"#).unwrap();
        assert!(!firmware_has_cdrom(d.path()));
        fs::write(d.path().join("manifest.json"), r#"{"cdrom_ahci": true}"#).unwrap();
        assert!(firmware_has_cdrom(d.path()));
    }

    #[test]
    fn controle_qmp_envoi_de_touches_capture_et_etat() {
        use std::io::{BufRead, BufReader};
        let d = tempfile::tempdir().unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        fs::create_dir_all(bundle.run_dir()).unwrap();
        fs::write(bundle.vmm_pid_file(), format!("{}\n", std::process::id())).unwrap();
        let l = std::os::unix::net::UnixListener::bind(bundle.qmp_socket()).unwrap();
        let srv = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..3 {
                let (mut s, _) = l.accept().unwrap();
                s.write_all(b"{\"QMP\":{}}\n").unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                for _ in 0..2 {
                    let mut line = String::new();
                    r.read_line(&mut line).unwrap();
                    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
                    seen.push(v);
                    let reply = if seen.last().unwrap()["execute"] == "query-status" {
                        "{\"return\":{\"status\":\"running\",\"running\":true}}\n"
                    } else {
                        "{\"return\":{}}\n"
                    };
                    s.write_all(reply.as_bytes()).unwrap();
                }
            }
            seen
        });
        let b = NativeBackend::new();
        b.send_keys(&bundle, &["ctrl".into(), "alt".into(), "delete".into()])
            .unwrap();
        b.screendump(&bundle, Path::new("/tmp/x.png")).unwrap();
        let st = b.vm_run_state(&bundle).unwrap();
        assert!(st.running && st.status == "running");
        let seen = srv.join().unwrap();
        let cmds: Vec<_> = seen
            .iter()
            .map(|v| v["execute"].as_str().unwrap())
            .collect();
        assert_eq!(
            cmds,
            [
                "qmp_capabilities",
                "send-key",
                "qmp_capabilities",
                "screendump",
                "qmp_capabilities",
                "query-status"
            ]
        );
        assert_eq!(seen[1]["arguments"]["keys"][2]["data"], "delete");
        assert_eq!(seen[3]["arguments"]["format"], "png");
    }

    #[test]
    fn vt100() {
        let raw = b"\x1b[2J\x1b[001;001H\x1b[=3hShell\x1b(B> ";
        assert_eq!(strip_vt100(raw), "Shell> ");
        assert_eq!(strip_vt100(b"a\x1b[1;2mb"), "ab");
    }

    #[test]
    fn etat_sans_pid_arrete() {
        let d = tempfile::tempdir().unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        let b = NativeBackend::new();
        assert_eq!(b.status(&bundle), VmState::Stopped);
        assert!(matches!(
            b.stop(&bundle, true),
            Err(BackendError::NotRunning)
        ));
        fs::create_dir_all(bundle.run_dir()).unwrap();
        fs::write(bundle.vmm_pid_file(), format!("{}\n", std::process::id())).unwrap();
        assert_eq!(b.status(&bundle), VmState::Running);
    }

    #[test]
    fn firmware_et_binaire_absents_donnent_une_erreur_claire() {
        let d = tempfile::tempdir().unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        bundle.create(&VmConfig::new("t")).unwrap();
        let b = NativeBackend::new()
            .with_vmm(d.path().join("absent-vmm"))
            .with_firmware_dir(d.path().join("absent-fw"));
        // Le firmware est cherché d'abord par prepare : message sur les variables UEFI.
        let e = b.prepare(&bundle).unwrap_err();
        assert!(
            e.to_string().contains("efi-vars") || e.to_string().contains("copie"),
            "{e}"
        );
    }

    #[test]
    fn dry_run_donne_la_ligne_de_commande() {
        let d = tempfile::tempdir().unwrap();
        let fw = d.path().join("fw");
        fs::create_dir_all(&fw).unwrap();
        fs::write(fw.join(FIRMWARE_CODE), b"").unwrap();
        fs::write(fw.join(FIRMWARE_VARS), b"").unwrap();
        let bundle = VmBundle::at(d.path().join("t.fvm"));
        bundle.create(&VmConfig::new("t")).unwrap();
        let b = NativeBackend::new()
            .with_vmm(PathBuf::from("/x/fv-vmm"))
            .with_firmware_dir(fw);
        let lines = b.dry_run(&bundle, &StartOptions::default()).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("/x/fv-vmm --code "), "{}", lines[0]);
        assert!(lines[0].contains("--serial-log"));
    }

    #[test]
    fn cartes_fv_netd_donnent_net_socket_sans_guestfwd() {
        let d = tempfile::tempdir().unwrap();
        let bundle = VmBundle::at(d.path().join("VMs").join("t.fvm"));
        let mut cfg = VmConfig::new("t");
        cfg.os = GuestOs::Windows11Arm;
        cfg.network.adapters = vec![
            fv_config::NetAdapter {
                network: "partage".into(),
                mac: "52:54:00:bb:00:01".into(),
                link_down: false,
                firewall: Default::default(),
                shaping: Default::default(),
                egress: Default::default(),
            },
            fv_config::NetAdapter {
                network: "lab".into(),
                mac: "52:54:00:bb:00:02".into(),
                link_down: true,
                firewall: Default::default(),
                shaping: Default::default(),
                egress: Default::default(),
            },
        ];
        let share = ShareLaunch {
            smbd_command: "'/opt/smbd'".into(),
        };
        let args = build_vmm_args(
            &cfg,
            &bundle,
            Path::new("/c"),
            Path::new("/v"),
            Some(&share),
        );
        let nets: Vec<&String> = args
            .iter()
            .zip(args.iter().skip(1))
            .filter(|(a, _)| *a == "--net")
            .map(|(_, v)| v)
            .collect();
        assert_eq!(nets.len(), 2);
        assert!(
            nets[0].starts_with("socket=") && nets[0].contains(",mac=52:54:00:bb:00:01,local=")
        );
        assert!(nets[0].ends_with(",id=net0"));
        assert!(nets[1].ends_with(",id=net1,link=down"), "{}", nets[1]);
        assert!(!args.contains(&"user".to_string()));
        assert!(!args.contains(&"--guestfwd".to_string()));
        // Sans cartes : `--net user` et guestfwd, comme avant.
        let mut c0 = cfg.clone();
        c0.network.adapters.clear();
        let a0 = build_vmm_args(&c0, &bundle, Path::new("/c"), Path::new("/v"), Some(&share));
        assert!(a0.windows(2).any(|w| w[0] == "--net" && w[1] == "user"));
        assert!(a0.contains(&"--guestfwd".to_string()));
    }
}
