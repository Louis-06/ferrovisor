//! La machine virtuelle : mémoire, GICv3, périphériques, threads de vCPU et PSCI.

use std::fs::OpenOptions;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::acpi::{self, AcpiParams};
use crate::bus::{Bus, IrqLine, MmioDevice};
use crate::console::Console as DisplayConsole;
use crate::ctl::Control;
use crate::dev::ahci::{Ahci, Cd};
use crate::dev::fwcfg::{FwCfg, FW_CFG_NB_CPUS, FW_CFG_RAM_SIZE};
use crate::dev::ged::{Ged, GedHandle};
use crate::dev::nvme::{Namespace, Nvme};
use crate::dev::pflash::Pflash;
use crate::dev::pl011::Pl011;
use crate::dev::pl031::{host_clock, host_local_clock, Pl031};
use crate::dev::ramfb::{Ramfb, RAMFB_CFG_SIZE};
use crate::dev::tpm_crb::{SwtpmLink, TpmCrb};
use crate::dev::virtio_blk::VirtioBlk;
use crate::dev::virtio_console::{new_console, ConsoleHandle};
use crate::dev::virtio_gpu::{new_gpu, new_multi_gpu, new_screen};
use crate::dev::virtio_gpu3d::new_gpu3d;
use crate::dev::virtio_input::{new_input, InputKind, LedSink};
use crate::dev::virtio_net::{new_net, new_net_socket, NetHandle};
use crate::esr::{self, DataAbort};
use crate::fdt::{self, DtSpec};
use crate::hostmem::HvfMapper;
use crate::hvf::{self, ExitReason, HvVm, Vcpu};
use crate::machine::*;
use crate::mem::{GuestMemory, HostRegion};
use crate::msi::MsiSink;
use crate::pci::{EcamWindow, MmioWindow, PciHost};
use crate::psci::{self, Action, PsciHost};
use crate::serial::Console;
use crate::snap;
use crate::vmconsole::{ExtraConsole, Inputs, VmConsole};

/// Paramètres d'une machine.
#[derive(Clone)]
pub struct VmSpec {
    pub cpus: u32,
    pub ram_mib: u64,
    /// Image du firmware (flash CODE, lecture seule).
    pub code: PathBuf,
    /// Variables UEFI (flash VARS, modifiée).
    pub vars: PathBuf,
    pub console: Arc<Console>,
    pub bootargs: Option<String>,
    /// Disque virtio-blk (image brute) : `(chemin, lecture seule)`.
    pub disk: Option<(PathBuf, bool)>,
    /// Contrôleurs NVMe (un par entrée, un espace de noms chacun).
    pub nvme: Vec<NvmeSpec>,
    /// Lecteurs de CD-ROM ATAPI derrière un contrôleur AHCI (images ISO, lecture seule).
    pub cdroms: Vec<PathBuf>,
    /// Fournit les tables ACPI par fw_cfg (sinon le firmware n'expose que le device tree).
    pub acpi: bool,
    /// Carte graphique : framebuffer ramfb (firmware, installation) ou virtio-gpu 2D.
    pub gpu: GpuSpec,
    /// Clavier et tablette virtio-input (entrées de l'invité).
    pub input: bool,
    /// Port virtio-série de l'agent invité : `(nom du port, socket Unix à joindre en client)`.
    pub agent: Option<(String, PathBuf)>,
    /// Carte réseau virtio-net sur le réseau utilisateur (NAT sans privilège, voir `slirp`).
    pub net: bool,
    /// Cartes virtio-net reliées à `fv-netd` (une par `--net socket=…`).
    pub socket_nets: Vec<crate::dev::virtio_net::SocketNet>,
    /// Redirections invité → commande de l'hôte du réseau utilisateur (dossier partagé SMB).
    pub guestfwd: Vec<crate::slirp::GuestFwd>,
    /// Liaison avec swtpm : active le TPM 2.0 CRB (ACPI `MSFT0101`, nœud device tree).
    pub tpm: Option<Arc<SwtpmLink>>,
    /// Pile 3D imposée pour `GpuSpec::Virgl` (sinon recherche habituelle).
    pub gl_prefix: Option<PathBuf>,
    /// Taille de la fenêtre de mémoire partagée du GPU 3D, en Mio (puissance de 2).
    pub gl_hostmem_mib: u64,
    /// Moteur OpenGL (`vrend`, capsets virgl) en plus de Venus : 3D d'un invité **Linux**
    /// (étape 20c, `--gl-engine`). Faux : Venus et Neptune seulement (Windows).
    pub gl_opengl: bool,
    /// virtio-gpu 2D : écran utilisable par le firmware (`--gpu-boot-screen`, invités Linux).
    pub gpu_boot_screen: bool,
    /// Écrans en plus du principal (voir `screens`).
    pub extra_screens: u32,
    /// Souris relative pour ces écrans (Windows).
    pub screen_mouse: bool,
    /// Trace des sorties inattendues vers stderr.
    pub trace: bool,
    /// Démarre figée (vCPU garés, portail fermé) : attend `cont` ou `fv-load-state`.
    pub paused: bool,
    /// RTC à l'heure locale de l'hôte (Windows), sinon en UTC.
    pub rtc_localtime: bool,
    /// Générateur aléatoire virtio-rng (Linux : `/dev/hwrng`, entropie dès le démarrage).
    pub rng: bool,
    /// Carte son Intel HD Audio (sortie vers les haut-parleurs du Mac).
    pub audio: bool,
    /// La carte son a aussi un micro (celui du Mac).
    pub mic: bool,
    /// Contrôleur USB (prises pour les appareils du Mac).
    pub usb: bool,
    /// Virtualisation imbriquée : l'invité dispose du niveau hyperviseur (EL2).
    pub nested: bool,
    /// Dossiers partagés virtio-fs (Linux) : un périphérique par entrée.
    pub shares: Vec<crate::dev::virtio_fs::ShareSpec>,
}

/// Carte graphique de la machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuSpec {
    /// Framebuffer simple décrit au firmware par fw_cfg : taille fixe, pas de pilote Windows.
    Ramfb,
    /// virtio-gpu 2D (pilote `viogpudo` de Windows) : taille de démarrage annoncée, puis libre.
    Virtio { width: u32, height: u32 },
    /// virtio-gpu 3D (jalon 10h) : Venus et Neptune par `virglrenderer`, pilote `viogpu3d`.
    Virgl { width: u32, height: u32 },
}

/// Un contrôleur NVMe et son support.
#[derive(Clone, Debug)]
pub struct NvmeSpec {
    pub path: PathBuf,
    pub readonly: bool,
    /// Taille de bloc présentée : 512 (disque), 2048 (image ISO), 4096.
    pub block_size: u32,
}

/// Raison de l'arrêt de la machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmExit {
    /// Extinction demandée (PSCI `SYSTEM_OFF`, signal).
    Off,
    /// Redémarrage demandé (PSCI `SYSTEM_RESET`).
    Reset,
    /// Erreur fatale (message déjà formaté).
    Error(String),
}

/// Ligne d'interruption SPI du GIC.
struct SpiLine(u32);

/// Les quatre lignes INTx du pont PCI : plusieurs périphériques peuvent partager la même ligne
/// (emplacement mod 4) ; elle reste haute tant qu'un seul d'entre eux la maintient (OU câblé).
///
/// Un chien de garde ré-émet la montée d'une ligne restée haute sans acquittement : sous
/// Hypervisor.framework, un front montant qui survient pendant que l'invité traite encore la
/// précédente interruption de la même ligne (état actif, avant EOI) peut être perdu ; l'invité
/// attend alors à jamais un événement déjà prêt (arrêt ACPI bloqué sur « Arrêt en cours »).
/// Une interruption en trop est sans danger : l'ISR virtio relu à 0 la rend sans objet.
#[derive(Default)]
struct IntxLines {
    state: Mutex<IntxState>,
    /// Une ligne vient de monter : le chien de garde a du travail.
    raised: Condvar,
}

#[derive(Default)]
struct IntxState {
    /// Pour chaque ligne, masque des emplacements qui la maintiennent haute.
    asserted: [u32; 4],
    /// Instant de la dernière montée (ou ré-émission) de chaque ligne haute.
    since: [Option<Instant>; 4],
    /// Ré-émissions faites (diagnostic).
    repulses: u64,
}

/// Délai sans acquittement après lequel une ligne haute est ré-émise.
const INTX_REPULSE_AFTER: Duration = Duration::from_millis(5);

impl IntxLines {
    /// Lance le chien de garde (s'arrête quand les lignes disparaissent avec la machine).
    fn watchdog(lines: &Arc<IntxLines>) {
        let weak = Arc::downgrade(lines);
        let _ = std::thread::Builder::new()
            .name("intx-watchdog".into())
            .spawn(move || {
                let trace = std::env::var_os("FV_VMM_TRACE_IRQ").is_some();
                while let Some(l) = weak.upgrade() {
                    {
                        let mut st = l.state.lock().unwrap();
                        if st.asserted == [0; 4] {
                            // Aucune ligne haute (cas normal avec MSI-X) : pas de réveils à vide.
                            // Délai court : la machine peut disparaître entre-temps.
                            let limit = Duration::from_millis(500);
                            st = l.raised.wait_timeout(st, limit).unwrap().0;
                        }
                        let now = Instant::now();
                        for line in 0..4 {
                            let stale = st.asserted[line] != 0
                                && st.since[line]
                                    .is_some_and(|t| now.duration_since(t) >= INTX_REPULSE_AFTER);
                            if stale {
                                let intid = SPI_BASE + SPI_PCI_INTX + line as u32;
                                hvf::gic_set_spi(intid, false);
                                hvf::gic_set_spi(intid, true);
                                st.since[line] = Some(now);
                                st.repulses += 1;
                                if trace {
                                    eprintln!(
                                        "[fv-vmm] INTx {line} : ré-émission ({})",
                                        st.repulses
                                    );
                                }
                            }
                        }
                    }
                    drop(l);
                    std::thread::sleep(Duration::from_millis(2));
                }
            });
    }
}

/// INTx A d'un emplacement.
struct IntxLine {
    lines: Arc<IntxLines>,
    slot: usize,
}

impl IrqLine for IntxLine {
    fn set_level(&self, level: bool) {
        let line = self.slot % 4;
        let mut st = self.lines.state.lock().unwrap();
        let bit = 1u32 << self.slot;
        let before = st.asserted[line] != 0;
        if level {
            st.asserted[line] |= bit;
        } else {
            st.asserted[line] &= !bit;
        }
        let after = st.asserted[line] != 0;
        if before != after {
            hvf::gic_set_spi(SPI_BASE + SPI_PCI_INTX + line as u32, after);
            st.since[line] = after.then(Instant::now);
            if after {
                self.lines.raised.notify_one();
            }
        } else if level && after {
            // Nouvelle demande sur une ligne déjà haute : le délai d'acquittement repart.
            st.since[line] = Some(Instant::now());
        }
    }
}

impl IrqLine for SpiLine {
    fn set_level(&self, level: bool) {
        hvf::gic_set_spi(SPI_BASE + self.0, level);
    }
}

/// Envoi des MSI : écriture dans la trame GICv2m, gérée par le framework.
struct GicMsi;

impl MsiSink for GicMsi {
    fn send(&self, address: u64, data: u32) {
        hvf::gic_send_msi(address, data);
    }
}

/// Périphérique « ROM » : absorbe les écritures vers la flash CODE (mappée en lecture seule).
struct Rom;

impl MmioDevice for Rom {
    fn read(&mut self, _: u64, _: usize) -> u64 {
        0
    }
    fn write(&mut self, _: u64, _: usize, _: u64) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Power {
    Off,
    Start {
        entry: u64,
        context: u64,
    },
    Running,
    /// État restauré : le fil du vCPU applique les registres sauvegardés (chargement à chaud).
    Resume,
}

pub(crate) struct CpuSlot {
    pub(crate) power: Mutex<Power>,
    pub(crate) cv: Condvar,
}

/// Ce que la machine sait de ses instantanés à chaud.
pub(crate) struct SnapInfo {
    /// Raison pour laquelle cette configuration n'est pas sauvegardable (3D, virtio-blk).
    pub blocker: Option<String>,
    /// Empreinte lisible du matériel (en-tête du fichier d'état).
    pub desc: String,
    /// Disques NVMe inscriptibles (le premier est cloné à la sauvegarde).
    pub nvme_rw: Vec<PathBuf>,
}

fn snap_info(spec: &VmSpec) -> SnapInfo {
    // Les lecteurs de CD-ROM AHCI sont sauvegardés (état du HBA et des ports, étape 16h) : leurs
    // ISO sont des fichiers de l'hôte que `fv-core` ramène avec l'instantané.
    let blocker = if matches!(spec.gpu, GpuSpec::Virgl { .. }) {
        Some("instantanés à chaud indisponibles avec le GPU 3D (virtio-gpu 3D : état du moteur de rendu non sauvegardable) ; repassez l'écran en 2D".to_string())
    } else if spec.nested {
        Some("instantanés à chaud indisponibles avec la virtualisation imbriquée (l'état des VM de l'invité n'est pas sauvegardable)".to_string())
    } else if spec.disk.is_some() {
        Some("instantanés à chaud indisponibles avec un disque virtio-blk (seul NVMe est pris en charge)".to_string())
    } else {
        None
    };
    let gpu = match spec.gpu {
        GpuSpec::Ramfb => "ramfb".to_string(),
        GpuSpec::Virtio { width, height } => format!("virtio:{width}x{height}"),
        GpuSpec::Virgl { width, height } => format!("virgl:{width}x{height}"),
    };
    let nvme: Vec<String> = spec
        .nvme
        .iter()
        .map(|n| format!("{}{}", n.block_size, if n.readonly { "r" } else { "w" }))
        .collect();
    let desc = format!(
        "cpus={};ram={};acpi={};gpu={};input={};net={};agent={};tpm={};guestfwd={};nvme=[{}];cdroms={}",
        spec.cpus,
        spec.ram_mib,
        spec.acpi,
        gpu,
        spec.input,
        spec.net,
        spec.agent.as_ref().map_or("-", |a| a.0.as_str()),
        spec.tpm.is_some(),
        spec.guestfwd.len(),
        nvme.join(","),
        spec.cdroms.len()
    );
    // Matériel ajouté plus tard : mentionné seulement s'il est présent (VM historiques inchangées).
    let desc = if spec.rng {
        format!("{desc};rng=1")
    } else {
        desc
    };
    let desc = if spec.extra_screens > 0 {
        let mouse = if spec.screen_mouse { "m" } else { "" };
        format!("{desc};screens=+{}{mouse}", spec.extra_screens)
    } else {
        desc
    };
    let desc = if spec.audio {
        format!("{desc};audio=1{}", if spec.mic { ";mic=1" } else { "" })
    } else {
        desc
    };
    let desc = if spec.usb {
        format!("{desc};usb=1")
    } else {
        desc
    };
    // Dossiers partagés virtio-fs : étiquettes et modes (VM historiques inchangées).
    let desc = if spec.shares.is_empty() {
        desc
    } else {
        let v: Vec<String> = spec
            .shares
            .iter()
            .map(|s| format!("{}{}", s.tag, if s.readonly { ":ro" } else { ":rw" }))
            .collect();
        format!("{desc};shares=[{}]", v.join(","))
    };
    // Cartes `fv-netd` : ajoutées à la description seulement s'il y en a (VM historiques inchangées).
    let desc = if spec.socket_nets.is_empty() {
        desc
    } else {
        let macs: Vec<String> = spec
            .socket_nets
            .iter()
            .map(|n| n.mac.iter().map(|b| format!("{b:02x}")).collect::<String>())
            .collect();
        format!("{desc};nets=[{}]", macs.join(","))
    };
    SnapInfo {
        blocker,
        desc,
        nvme_rw: spec
            .nvme
            .iter()
            .filter(|n| !n.readonly)
            .map(|n| n.path.clone())
            .collect(),
    }
}

/// État partagé entre les threads (vCPU, coordinateur, signaux).
pub(crate) struct Shared {
    pub(crate) bus: Bus,
    pub(crate) mem: Arc<GuestMemory>,
    pub(crate) cpus: Vec<CpuSlot>,
    pub(crate) pci: Arc<Mutex<PciHost>>,
    pub(crate) pause: crate::vmsnap::Pause,
    pub(crate) snap: SnapInfo,
    stop: AtomicBool,
    /// Demande d'échantillonnage du compteur de programme (diagnostic `--trace`).
    sample: AtomicBool,
    exits: AtomicU64,
    event: Mutex<Option<VmExit>>,
    event_cv: Condvar,
    pub(crate) hv_ids: Mutex<Vec<u64>>,
    /// L'invité a le niveau hyperviseur.
    nested: bool,
    trace: bool,
    trace_mmio: bool,
    started: Instant,
    console: Arc<VmConsole>,
}

impl Shared {
    /// Demande l'arrêt de la machine (le premier motif l'emporte).
    fn request(&self, exit: VmExit) {
        {
            let mut ev = self.event.lock().unwrap();
            if ev.is_none() {
                *ev = Some(exit);
            }
        }
        self.stop.store(true, Ordering::SeqCst);
        // Arrêt pendant une pause : plus rien ne doit rester garé.
        self.pause.cancel();
        snap::gate().resume();
        for c in &self.cpus {
            // Prend le verrou pour ne pas perdre le réveil d'un thread sur le point d'attendre.
            drop(c.power.lock().unwrap());
            c.cv.notify_all();
        }
        let ids = self.hv_ids.lock().unwrap().clone();
        hvf::vcpus_exit(&ids);
        self.event_cv.notify_all();
    }

    fn trace(&self, msg: impl FnOnce() -> String) {
        if self.trace {
            eprintln!(
                "[fv-vmm {:>8.3}s] {}",
                self.started.elapsed().as_secs_f64(),
                msg()
            );
        }
    }
}

impl PsciHost for Shared {
    fn cpu_count(&self) -> u32 {
        self.cpus.len() as u32
    }
    fn cpu_is_on(&self, index: u32) -> bool {
        !matches!(*self.cpus[index as usize].power.lock().unwrap(), Power::Off)
    }
}

/// Poignée pour arrêter la machine depuis un autre thread (signal, délai).
#[derive(Clone)]
pub struct StopHandle(Arc<Shared>);

impl StopHandle {
    pub fn power_off(&self) {
        self.0.request(VmExit::Off);
    }

    /// Écrit l'écran courant (ramfb ou virtio-gpu) en PNG.
    pub fn screenshot(&self, path: &std::path::Path) -> Result<(), String> {
        let mut frame = None;
        DisplayConsole::with_frame(self.0.console.as_ref(), &mut |f| {
            frame = Some(crate::dev::ramfb::Frame {
                width: f.width,
                height: f.height,
                rgb: crate::console::bgrx_to_rgb(&f),
            });
        });
        let frame = frame.ok_or_else(|| "aucun écran actif".to_string())?;
        crate::dev::ramfb::write_png(path, &frame)
    }

    /// Console de la machine (image, entrées) pour le serveur VNC et le contrôle.
    pub fn console(&self) -> Arc<dyn DisplayConsole> {
        self.0.console.clone()
    }

    /// Consoles des écrans supplémentaires.
    pub fn extra_consoles(&self) -> Vec<Arc<dyn DisplayConsole>> {
        (1..=self.0.console.extra.len())
            .map(|screen| {
                Arc::new(ExtraConsole {
                    vm: self.0.console.clone(),
                    screen,
                }) as Arc<dyn DisplayConsole>
            })
            .collect()
    }

    /// Redémarre la machine (la VM est recréée par le programme principal).
    pub fn reset(&self) {
        self.0.request(VmExit::Reset);
    }

    /// Écrit dans `dir` les tables ACPI installées par le firmware (diagnostic) ; renvoie les
    /// noms de fichiers créés.
    pub fn dump_acpi(&self, dir: &std::path::Path) -> Result<Vec<String>, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{} : {e}", dir.display()))?;
        let tables = acpi::dump_from_memory(&self.0.mem)
            .ok_or_else(|| "RSDP introuvable en mémoire invité".to_string())?;
        let mut names = Vec::new();
        for (name, data) in tables {
            std::fs::write(dir.join(&name), data).map_err(|e| format!("{name} : {e}"))?;
            names.push(name);
        }
        Ok(names)
    }

    /// Fait afficher (trace) le compteur de programme de chaque vCPU en marche.
    pub fn sample_pc(&self) {
        self.0.sample.store(true, Ordering::SeqCst);
        let ids = self.0.hv_ids.lock().unwrap().clone();
        hvf::vcpus_exit(&ids);
    }
}

impl Control for StopHandle {
    fn powerdown(&self) -> Result<(), String> {
        self.0.console.ged.power_button();
        Ok(())
    }
    fn reset(&self) {
        StopHandle::reset(self);
    }
    fn quit(&self) {
        self.power_off();
    }
    fn running(&self) -> bool {
        !self.0.stop.load(Ordering::SeqCst)
    }
    fn pause(&self) -> Result<(), String> {
        crate::vmsnap::pause_all(&self.0)
    }
    fn resume(&self) -> Result<(), String> {
        crate::vmsnap::resume_all(&self.0);
        Ok(())
    }
    fn paused(&self) -> bool {
        self.0.pause.wanted()
    }
    fn save_state(&self, req: &crate::ctl::SaveRequest) -> Result<crate::ctl::SaveInfo, String> {
        crate::vmsnap::save(&self.0, req)
    }
    fn load_state(&self, req: &crate::ctl::LoadRequest) -> Result<(), String> {
        crate::vmsnap::load(&self.0, req)
    }
}

/// Contrôle permanent de la machine courante (la VM est recréée à chaque redémarrage).
#[derive(Default)]
pub struct ControlHub {
    cur: Mutex<Option<StopHandle>>,
    attached: std::sync::Condvar,
    quit: AtomicBool,
}

/// Délai laissé à la création de la machine (Mac très chargé compris).
const MACHINE_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

impl ControlHub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    pub fn attach(&self, h: StopHandle) {
        *self.cur.lock().unwrap() = Some(h.clone());
        self.attached.notify_all();
        // `quit` reçu pendant un redémarrage, quand aucune machine n'était là pour l'entendre.
        if self.quit_requested() {
            h.power_off();
        }
    }
    /// La machine courante, attendue si elle est en cours de création : le canal de contrôle
    /// s'ouvre avant elle, et une reprise s'y connecte aussitôt.
    fn wait_machine(&self, limit: std::time::Duration) -> Option<StopHandle> {
        let cur = self.cur.lock().unwrap();
        let (cur, _) = self
            .attached
            .wait_timeout_while(cur, limit, |c| c.is_none() && !self.quit_requested())
            .unwrap();
        cur.clone()
    }
    pub fn detach(&self) {
        *self.cur.lock().unwrap() = None;
    }
    /// Un client a demandé `quit` : le programme principal ne doit pas relancer la machine.
    pub fn quit_requested(&self) -> bool {
        self.quit.load(Ordering::SeqCst)
    }
    fn get(&self) -> Option<StopHandle> {
        self.cur.lock().unwrap().clone()
    }
}

impl Control for ControlHub {
    fn powerdown(&self) -> Result<(), String> {
        self.get()
            .ok_or_else(|| "la machine n'est pas en marche".to_string())?
            .powerdown()
    }
    fn reset(&self) {
        if let Some(h) = self.get() {
            h.reset();
        }
    }
    fn quit(&self) {
        self.quit.store(true, Ordering::SeqCst);
        // Sous le verrou : une attente en train de commencer ne doit pas manquer ce réveil.
        drop(self.cur.lock().unwrap());
        self.attached.notify_all();
        if let Some(h) = self.get() {
            h.power_off();
        }
    }
    fn running(&self) -> bool {
        self.get().is_some_and(|h| Control::running(&h))
    }
    fn pause(&self) -> Result<(), String> {
        self.get()
            .ok_or_else(|| "la machine n'est pas en marche".to_string())?
            .pause()
    }
    fn resume(&self) -> Result<(), String> {
        self.get()
            .ok_or_else(|| "la machine n'est pas en marche".to_string())?
            .resume()
    }
    fn paused(&self) -> bool {
        self.get().is_some_and(|h| h.paused())
    }
    fn save_state(&self, req: &crate::ctl::SaveRequest) -> Result<crate::ctl::SaveInfo, String> {
        self.get()
            .ok_or_else(|| "la machine n'est pas en marche".to_string())?
            .save_state(req)
    }
    fn load_state(&self, req: &crate::ctl::LoadRequest) -> Result<(), String> {
        self.wait_machine(MACHINE_WAIT)
            .ok_or_else(|| "la machine n'est pas en marche".to_string())?
            .load_state(req)
    }
}

pub struct Vm {
    shared: Arc<Shared>,
    // Les champs suivants vivent aussi longtemps que la machine (ordre de destruction : la VM HVF
    // en dernier).
    _mem: Arc<GuestMemory>,
    _regions: Vec<HostRegion>,
    _agent: Option<ConsoleHandle>,
    _net: Vec<NetHandle>,
    _hv: HvVm,
}

/// Un disque inscriptible n'a qu'un moteur à la fois : deux VM sur le même fichier le détruiraient.
/// Le verrou tombe avec le fichier ; au redémarrage de la machine, l'ancien peut mettre un instant.
fn lock_disk(file: &std::fs::File, path: &std::path::Path) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    let start = Instant::now();
    loop {
        // SAFETY: descripteur ouvert, valide pendant l'appel.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EWOULDBLOCK) {
            // Volume sans verrous (réseau) : comme avant.
            eprintln!("fv-vmm : disque {} non verrouillé : {e}", path.display());
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(3) {
            return Err(format!(
                "le disque {} est déjà utilisé par une autre machine",
                path.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn map_flash(ptr: usize, ipa: u64, size: usize, write_trap: bool) -> impl FnMut(bool) + Send {
    move |map| {
        let r = if map {
            // Lecture et exécution seulement : toute écriture sort vers le périphérique.
            // SAFETY: la région hôte (`ptr`, `size`) appartient au Pflash et survit au mappage.
            unsafe {
                hvf::vm_map(
                    ptr as *mut u8,
                    ipa,
                    size,
                    hvf::HV_MEMORY_READ | hvf::HV_MEMORY_EXEC,
                )
            }
        } else {
            hvf::vm_unmap(ipa, size)
        };
        if let Err(e) = r {
            eprintln!(
                "fv-vmm: flash @{ipa:#x} ({}): {e}",
                if map { "map" } else { "unmap" }
            );
        }
        let _ = write_trap;
    }
}

impl Vm {
    /// Construit la machine (rien ne s'exécute avant [`Vm::run`]).
    pub fn new(spec: &VmSpec) -> Result<Self, String> {
        // Sans moteur OpenGL (Linux), la 3D sert le pilote de Windows, qui ignore `blob_alignment`.
        let windows_3d = matches!(spec.gpu, GpuSpec::Virgl { .. }) && !spec.gl_opengl;
        let bits = hvf::max_ipa_bits().map_err(|e| e.to_string())?;
        if bits < IPA_BITS {
            return Err(format!(
                "l'hôte n'offre que {bits} bits d'adresse physique invité ({IPA_BITS} requis)"
            ));
        }
        let hv = {
            if spec.nested && !HvVm::el2_supported() {
                return Err(
                    "la virtualisation imbriquée demande une puce M3 ou plus récente".into(),
                );
            }
            HvVm::create(IPA_BITS, windows_3d, spec.nested).map_err(|e| e.to_string())?
        };

        // RAM
        let ram_size = spec.ram_mib * 1024 * 1024;
        let opengl = matches!(spec.gpu, GpuSpec::Virgl { .. }) && spec.gl_opengl;
        let mem = if opengl {
            GuestMemory::new_shared(RAM_BASE, ram_size as usize)
        } else {
            GuestMemory::new(RAM_BASE, ram_size as usize)
        };
        let mem = Arc::new(mem.map_err(|e| format!("RAM : {e}"))?);
        // SAFETY: la RAM vit autant que la VM (`_mem`), taille alignée sur la page.
        unsafe {
            hvf::vm_map(
                mem.host_ptr(),
                RAM_BASE,
                mem.size() as usize,
                hvf::HV_MEMORY_READ | hvf::HV_MEMORY_WRITE | hvf::HV_MEMORY_EXEC,
            )
        }
        .map_err(|e| e.to_string())?;

        // GICv3
        let gicr_size = hvf::gic_redistributor_region_size().map_err(|e| e.to_string())?;
        let (spi_base, spi_count) = hvf::gic_spi_range().map_err(|e| e.to_string())?;
        if MSI_INTID_BASE < spi_base || MSI_INTID_BASE + MSI_INTID_COUNT > spi_base + spi_count {
            return Err(format!(
                "plage MSI {MSI_INTID_BASE}+{MSI_INTID_COUNT} hors des SPI {spi_base}+{spi_count}"
            ));
        }
        hvf::gic_create(&hvf::GicLayout {
            distributor: GICD_BASE,
            redistributor: GICR_BASE,
            msi_region: GICM_BASE,
            msi_base: MSI_INTID_BASE,
            msi_count: MSI_INTID_COUNT,
        })
        .map_err(|e| e.to_string())?;

        let mut bus = Bus::new();
        let mut regions = Vec::new();

        // Flash CODE : lecture seule.
        let code_file = std::fs::File::open(&spec.code)
            .map_err(|e| format!("firmware {} : {e}", spec.code.display()))?;
        let code = HostRegion::from_file(&code_file, FLASH_SIZE as usize, true)
            .map_err(|e| format!("firmware : {e}"))?;
        // SAFETY: région conservée dans `regions` jusqu'à la fin de la VM.
        unsafe {
            hvf::vm_map(
                code.as_ptr(),
                FLASH_CODE_BASE,
                FLASH_SIZE as usize,
                hvf::HV_MEMORY_READ | hvf::HV_MEMORY_EXEC,
            )
        }
        .map_err(|e| e.to_string())?;
        regions.push(code);
        bus.add(
            "flash-code",
            FLASH_CODE_BASE,
            FLASH_SIZE,
            Arc::new(Mutex::new(Rom)),
        );

        // Flash VARS : lecture/écriture, écritures répercutées dans le fichier.
        let vars_file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&spec.vars)
            .map_err(|e| format!("variables UEFI {} : {e}", spec.vars.display()))?;
        let vars = HostRegion::from_file(&vars_file, FLASH_SIZE as usize, true)
            .map_err(|e| format!("variables UEFI : {e}"))?;
        let vars_ptr = vars.as_ptr() as usize;
        // Le Pflash possède sa région (le pointeur capturé par le mappeur reste valide).
        let flash = Pflash::new(
            vars,
            FLASH_SIZE as usize,
            Some(vars_file),
            Box::new(map_flash(
                vars_ptr,
                FLASH_VARS_BASE,
                FLASH_SIZE as usize,
                true,
            )),
        );
        bus.add(
            "flash-vars",
            FLASH_VARS_BASE,
            FLASH_SIZE,
            Arc::new(Mutex::new(flash)),
        );

        // UART
        let console = spec.console.clone();
        let uart = Arc::new(Mutex::new(Pl011::new(
            Box::new(move |b| console.put(b)),
            Arc::new(SpiLine(SPI_UART)),
        )));
        spec.console.attach_uart(uart.clone());
        bus.add("pl011", UART_BASE, UART_SIZE, uart);

        // RTC
        bus.add(
            "pl031",
            RTC_BASE,
            RTC_SIZE,
            Arc::new(Mutex::new(Pl031::new(
                if spec.rtc_localtime {
                    host_local_clock()
                } else {
                    host_clock()
                },
                Arc::new(SpiLine(SPI_RTC)),
            ))),
        );

        // fw_cfg
        let mut fw = FwCfg::new(mem.clone());
        fw.add_item(FW_CFG_RAM_SIZE, ram_size.to_le_bytes().to_vec());
        fw.add_item(FW_CFG_NB_CPUS, (spec.cpus as u16).to_le_bytes().to_vec());
        // Tables ACPI (le firmware les installe quand etc/table-loader existe).
        if spec.acpi {
            let mut ap = AcpiParams::new(spec.cpus);
            ap.tpm = spec.tpm.is_some();
            ap.psci_smc = spec.nested;
            let blobs = acpi::build(&ap);
            fw.add_file(acpi::FILE_RSDP, blobs.rsdp);
            fw.add_file(acpi::FILE_TABLES, blobs.tables);
            fw.add_file(acpi::FILE_LOADER, blobs.loader);
        }
        // Framebuffer ramfb : le firmware y écrit la description de l'écran (seulement sans GPU
        // virtio : avec les deux, Windows verrait deux cartes graphiques).
        let ramfb = Ramfb::new(mem.clone());
        if spec.gpu == GpuSpec::Ramfb || std::env::var_os("FV_VMM_RAMFB_ALSO").is_some() {
            fw.add_writable_file("etc/ramfb", vec![0; RAMFB_CFG_SIZE], ramfb.writer());
        }
        bus.add("fw-cfg", FWCFG_BASE, 0x1000, Arc::new(Mutex::new(fw)));

        // TPM 2.0 CRB relayé vers swtpm.
        if let Some(link) = &spec.tpm {
            let crb = TpmCrb::new(TPM_BASE, link.clone()).map_err(|e| format!("TPM : {e}"))?;
            bus.add("tpm-crb", TPM_BASE, TPM_SIZE, Arc::new(Mutex::new(crb)));
        }

        // Événements ACPI (bouton d'alimentation) : GED lu par la méthode `_EVT` du DSDT.
        let ged = Arc::new(Mutex::new(Ged::new(Arc::new(SpiLine(SPI_GED)))));
        bus.add("ged", GED_BASE, GED_SIZE, ged.clone());
        let intx = Arc::new(IntxLines::default());
        IntxLines::watchdog(&intx);
        let mut gpu = None;
        let mut extra = Vec::new();
        let extra_screens = spec.extra_screens.min(crate::screens::MAX_EXTRA);
        // Linux : une seule carte à plusieurs sorties (Xorg ne sait pas réunir plusieurs cartes virtio). Windows, dont le pilote
        // n'a qu'une sortie : une carte par écran.
        let one_card = extra_screens > 0 && !spec.screen_mouse;
        let mut agent = None;
        let mut net: Vec<NetHandle> = Vec::new();
        let mut inputs = Inputs::default();
        let leds = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let leds_known = Arc::new(AtomicBool::new(false));

        // PCI : pont hôte, ECAM et fenêtres MMIO (toujours présents : l'ACPI et le firmware les
        // attendent) ; disques virtio-blk et NVMe si demandés. Chaque périphérique reçoit
        // l'INTx A de son emplacement (SPI 3 + emplacement mod 4).
        let host = Arc::new(Mutex::new(PciHost::new()));
        {
            if let Some((path, readonly)) = &spec.disk {
                let file = OpenOptions::new()
                    .read(true)
                    .write(!*readonly)
                    .open(path)
                    .map_err(|e| format!("disque {} : {e}", path.display()))?;
                if !*readonly {
                    lock_disk(&file, path)?;
                }
                let mut h = host.lock().unwrap();
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                let blk = VirtioBlk::new(file, *readonly, mem.clone(), irq)
                    .map_err(|e| format!("disque {} : {e}", path.display()))?;
                h.add_device(Box::new(blk));
            }
            for (i, n) in spec.nvme.iter().enumerate() {
                let file = OpenOptions::new()
                    .read(true)
                    .write(!n.readonly)
                    .open(&n.path)
                    .map_err(|e| format!("NVMe {} : {e}", n.path.display()))?;
                if !n.readonly {
                    lock_disk(&file, &n.path)?;
                }
                let ns = Namespace::new(file, n.readonly, n.block_size)
                    .map_err(|e| format!("NVMe {} : {e}", n.path.display()))?;
                let mut h = host.lock().unwrap();
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                let dev = Nvme::new(
                    ns,
                    mem.clone(),
                    irq,
                    Arc::new(GicMsi),
                    &format!("FVNVME{:04}", i + 1),
                );
                h.add_device(Box::new(dev));
            }
            // Lecteurs de CD-ROM : un seul HBA AHCI, un port par ISO.
            if !spec.cdroms.is_empty() {
                let mut cds = Vec::new();
                for p in &spec.cdroms {
                    let file = OpenOptions::new()
                        .read(true)
                        .open(p)
                        .map_err(|e| format!("CD-ROM {} : {e}", p.display()))?;
                    cds.push(Cd::new(file).map_err(|e| format!("CD-ROM {} : {e}", p.display()))?);
                }
                if cds.len() > crate::dev::ahci::MAX_PORTS {
                    return Err(format!(
                        "au plus {} lecteurs de CD-ROM",
                        crate::dev::ahci::MAX_PORTS
                    ));
                }
                let mut h = host.lock().unwrap();
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                h.add_device(Box::new(Ahci::new(cds, mem.clone(), irq)));
            }
            // virtio-gpu 2D, clavier et tablette virtio-input.
            if let GpuSpec::Virtio { width, height } = spec.gpu {
                let mut h = host.lock().unwrap();
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                let msi = Arc::new(GicMsi);
                let dev = if one_card {
                    let n = extra_screens as u16;
                    let (dev, mut all) = new_multi_gpu(mem.clone(), irq, msi, (width, height), n);
                    extra = all.split_off(1);
                    gpu = all.pop();
                    dev
                } else {
                    let boot = spec.gpu_boot_screen;
                    let (dev, handle) = new_gpu(mem.clone(), irq, msi, width, height, boot);
                    gpu = Some(handle);
                    dev
                };
                h.add_device(Box::new(dev));
            }
            if let GpuSpec::Virgl { width, height } = spec.gpu {
                let mut h = host.lock().unwrap();
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                let n = if one_card { extra_screens as u16 } else { 0 };
                let (dev, mut all) = new_gpu3d(
                    mem.clone(),
                    irq,
                    Arc::new(GicMsi),
                    (width, height),
                    spec.gl_hostmem_mib << 20,
                    Box::new(HvfMapper),
                    spec.gl_prefix.as_deref(),
                    spec.gl_opengl,
                    n,
                )
                .map_err(|e| format!("GPU 3D : {e}"))?;
                h.add_device(Box::new(dev));
                extra = all.split_off(1);
                gpu = all.pop();
            }
            if spec.rng {
                let mut h = host.lock().unwrap();
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                h.add_device(Box::new(crate::dev::virtio_rng::new_rng(
                    mem.clone(),
                    irq,
                    Arc::new(GicMsi),
                )));
            }
            for share in &spec.shares {
                let mut h = host.lock().unwrap();
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                let dev = crate::dev::virtio_fs::new_virtio_fs(
                    mem.clone(),
                    irq,
                    Arc::new(GicMsi),
                    share,
                )?;
                h.add_device(Box::new(dev));
            }
            if spec.net {
                let mut h = host.lock().unwrap();
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                let (dev, handle) =
                    new_net(mem.clone(), irq, Arc::new(GicMsi), spec.guestfwd.clone());
                h.add_device(Box::new(dev));
                net.push(handle);
            }
            for sn in &spec.socket_nets {
                let mut h = host.lock().unwrap();
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                let (dev, handle) = new_net_socket(mem.clone(), irq, Arc::new(GicMsi), sn)
                    .map_err(|e| format!("réseau {} : {e}", sn.socket.display()))?;
                h.add_device(Box::new(dev));
                net.push(handle);
            }
            if let Some((name, path)) = &spec.agent {
                let mut h = host.lock().unwrap();
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                let (dev, handle) = new_console(
                    mem.clone(),
                    irq,
                    Arc::new(GicMsi),
                    name,
                    path.clone(),
                    Duration::from_millis(1000),
                );
                h.add_device(Box::new(dev));
                agent = Some(handle);
            }
            if spec.input {
                let mut h = host.lock().unwrap();
                let on_leds: LedSink = {
                    let (bits, known) = (leds.clone(), leds_known.clone());
                    Arc::new(move |b| {
                        bits.store(b, Ordering::Release);
                        known.store(true, Ordering::Release);
                    })
                };
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                let (dev, kbd) = new_input(
                    InputKind::Keyboard,
                    mem.clone(),
                    irq,
                    Arc::new(GicMsi),
                    Some(on_leds),
                );
                h.add_device(Box::new(dev));
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                let (dev, tab) =
                    new_input(InputKind::Tablet, mem.clone(), irq, Arc::new(GicMsi), None);
                h.add_device(Box::new(dev));
                inputs = Inputs {
                    keyboard: Some(kbd),
                    tablet: Some(tab),
                    mouse: None,
                };
            }
            // Carte son : en dernier, pour ne déplacer aucun périphérique existant.
            if spec.audio {
                let mut h = host.lock().unwrap();
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                h.add_device(Box::new(crate::dev::hda::Hda::new(
                    mem.clone(),
                    irq,
                    Arc::new(GicMsi),
                    crate::audio::default_sink(),
                    spec.mic.then(crate::audio::default_source),
                )));
            }
            if spec.usb {
                let mut h = host.lock().unwrap();
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                let dev = crate::dev::xhci::Xhci::new(mem.clone(), irq, Arc::new(GicMsi));
                // Essais : clé USB simulée sur un fichier.
                if let Some(p) = std::env::var_os("FV_VMM_USB_DISK") {
                    use fv_usb::Speed;
                    let slow = std::env::var_os("FV_VMM_USB2").is_some();
                    let disk = std::fs::File::options()
                        .read(true)
                        .write(true)
                        .open(p)
                        .and_then(|f| {
                            let speed = if slow { Speed::High } else { Speed::Super };
                            fv_usb::disk::UsbDisk::new(f, speed, "Cle d'essai")
                        })
                        .map_err(|e| e.to_string())?;
                    dev.hub().attach(Arc::new(disk));
                }
                crate::usbhub::set_hub(dev.hub());
                h.add_device(Box::new(dev));
            }
            // Écrans supplémentaires : en dernier, pour la même raison.
            for n in 0..if one_card { 0 } else { extra_screens as u16 } {
                let mut h = host.lock().unwrap();
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                let (mut dev, handle) = new_screen(
                    mem.clone(),
                    irq,
                    Arc::new(GicMsi),
                    (1920, 1080),
                    false,
                    n + 1,
                );
                dev.set_subsystem(crate::screens::SUBSYSTEM + n);
                h.add_device(Box::new(dev));
                extra.push(handle);
            }
            if spec.screen_mouse && !extra.is_empty() {
                let mut h = host.lock().unwrap();
                let irq = Arc::new(IntxLine {
                    lines: intx.clone(),
                    slot: h.next_slot(),
                });
                let (dev, mouse) =
                    new_input(InputKind::Mouse, mem.clone(), irq, Arc::new(GicMsi), None);
                h.add_device(Box::new(dev));
                inputs.mouse = Some(mouse);
            }
            bus.add(
                "pci-ecam",
                PCI_ECAM_BASE,
                PCI_ECAM_SIZE,
                Arc::new(Mutex::new(EcamWindow(host.clone()))),
            );
            for (name, base, size) in [
                ("pci-mmio32", PCI_MMIO32_BASE, PCI_MMIO32_SIZE),
                ("pci-mmio64", PCI_MMIO64_BASE, PCI_MMIO64_SIZE),
            ] {
                bus.add(
                    name,
                    base,
                    size,
                    Arc::new(Mutex::new(MmioWindow {
                        host: host.clone(),
                        base,
                    })),
                );
            }
        }

        // Device tree au début de la RAM
        let dtb = fdt::build(&DtSpec {
            psci_smc: spec.nested,
            cpus: spec.cpus,
            ram_size,
            gicr_size,
            bootargs: spec.bootargs.clone(),
            rng_seed: None,
            pci: true,
            tpm: spec.tpm.is_some(),
        })
        .map_err(|e| format!("device tree : {e}"))?;
        if !mem.write(DTB_ADDR, &dtb) {
            return Err("device tree hors de la RAM".into());
        }

        let cpus = (0..spec.cpus)
            .map(|i| CpuSlot {
                power: Mutex::new(if i == 0 {
                    Power::Start {
                        entry: FLASH_CODE_BASE,
                        context: DTB_ADDR,
                    }
                } else {
                    Power::Off
                }),
                cv: Condvar::new(),
            })
            .collect();
        let shared = Arc::new(Shared {
            nested: spec.nested,
            bus,
            mem: mem.clone(),
            cpus,
            pci: host,
            pause: crate::vmsnap::Pause::new(spec.cpus as usize, spec.paused),
            snap: snap_info(spec),
            stop: AtomicBool::new(false),
            sample: AtomicBool::new(false),
            exits: AtomicU64::new(0),
            event: Mutex::new(None),
            event_cv: Condvar::new(),
            hv_ids: Mutex::new(Vec::new()),
            trace: spec.trace,
            trace_mmio: std::env::var_os("FV_VMM_TRACE_MMIO").is_some(),
            started: Instant::now(),
            console: Arc::new(VmConsole::new(
                ramfb,
                gpu,
                extra,
                inputs,
                GedHandle(ged),
                leds,
                leds_known,
            )),
        });
        if spec.paused {
            // Démarrage figé : les acteurs asynchrones n'agissent pas avant `cont`.
            snap::gate().pause(Duration::from_secs(5))?;
        }
        Ok(Self {
            shared,
            _mem: mem,
            _regions: regions,
            _agent: agent,
            _net: net,
            _hv: hv,
        })
    }

    pub fn stop_handle(&self) -> StopHandle {
        StopHandle(self.shared.clone())
    }

    /// Exécute la machine jusqu'à son arrêt.
    pub fn run(self) -> VmExit {
        let n = self.shared.cpus.len();
        let ready = Arc::new(Barrier::new(n));
        let threads: Vec<_> = (0..n)
            .map(|i| {
                let sh = self.shared.clone();
                let ready = ready.clone();
                std::thread::Builder::new()
                    .name(format!("vcpu{i}"))
                    .spawn(move || vcpu_main(&sh, i, &ready))
                    .expect("création du thread vCPU")
            })
            .collect();
        let exit = {
            let mut ev = self.shared.event.lock().unwrap();
            while ev.is_none() {
                ev = self.shared.event_cv.wait(ev).unwrap();
            }
            ev.clone().unwrap()
        };
        for t in threads {
            let _ = t.join();
        }
        exit
    }
}

/// `ID_AA64DFR0_EL1` avec PMUVer (bits 11:8) à 1 (PMUv3) s'il valait 0 ; l'existant est conservé.
fn with_pmuv3(dfr0: u64) -> u64 {
    if dfr0 & 0xf00 == 0 {
        dfr0 | 0x100
    } else {
        dfr0
    }
}

/// Suite à donner après le traitement d'une sortie.
enum Flow {
    Continue,
    CpuOff,
    Halt,
}

fn vcpu_main(sh: &Arc<Shared>, idx: usize, ready: &Barrier) {
    let created = Vcpu::create().map_err(|e| e.to_string()).and_then(|v| {
        v.set_sys_reg(hvf::SYS_MPIDR_EL1, mpidr(idx as u32))
            .map_err(|e| e.to_string())?;
        // Windows exige un compteur de cycles (PMCCNTR_EL0) : sans PMUVer = 1, l'accès est
        // indéfini (le framework émule ce compteur avec son GIC intégré).
        let dfr0 = v.sys_reg(hvf::SYS_ID_AA64DFR0_EL1);
        v.set_sys_reg(hvf::SYS_ID_AA64DFR0_EL1, with_pmuv3(dfr0))
            .map_err(|e| e.to_string())?;
        if sh.nested {
            // Extensions d'hôte (VH) laissées absentes, comme le framework les annonce : il ignore
            // HCR_EL2.E2H, et Linux se perdrait en croyant l'avoir activé.
            // SME (bits 27:24) : annoncé, mais SMCR_EL2 est refusé à l'invité ; Linux s'y arrête.
            let pfr1 = v.sys_reg(hvf::SYS_ID_AA64PFR1_EL1);
            v.set_sys_reg(hvf::SYS_ID_AA64PFR1_EL1, pfr1 & !0xf00_0000)
                .map_err(|e| e.to_string())?;
        }
        Ok(v)
    });
    let vcpu = match created {
        Ok(v) => {
            sh.hv_ids.lock().unwrap().push(v.id());
            Some(v)
        }
        Err(e) => {
            sh.request(VmExit::Error(format!("vCPU {idx} : {e}")));
            None
        }
    };
    ready.wait();
    let Some(vcpu) = vcpu else { return };
    if idx == 0 {
        sh.trace(|| {
            format!(
                "registres d'identification : PFR0={:#x} PFR1={:#x} DFR0={:#x} ISAR0={:#x} ISAR1={:#x} MMFR0={:#x}",
                vcpu.sys_reg(hvf::SYS_ID_AA64PFR0_EL1),
                vcpu.sys_reg(hvf::SYS_ID_AA64PFR1_EL1),
                vcpu.sys_reg(hvf::SYS_ID_AA64DFR0_EL1),
                vcpu.sys_reg(hvf::SYS_ID_AA64ISAR0_EL1),
                vcpu.sys_reg(hvf::SYS_ID_AA64ISAR1_EL1),
                vcpu.sys_reg(hvf::SYS_ID_AA64MMFR0_EL1),
            )
        });
    }
    'life: loop {
        // Attente de la mise sous tension (CPU_ON), sauf pour le processeur de démarrage.
        let start = {
            let slot = &sh.cpus[idx];
            let mut p = slot.power.lock().unwrap();
            loop {
                if sh.stop.load(Ordering::SeqCst) {
                    break 'life;
                }
                match *p {
                    // Chargement à chaud : le fil propriétaire applique l'état sauvegardé.
                    Power::Resume => {
                        if let Some((st, offset)) = sh.pause.take_load(idx) {
                            let r = vcpu.restore_state(&st, offset).map_err(|e| e.to_string());
                            sh.pause.mark_applied(idx, r);
                        }
                        *p = Power::Running;
                        break None;
                    }
                    // Pendant une pause, un démarrage demandé attend la reprise.
                    Power::Start { entry, context } if !sh.pause.wanted() => {
                        *p = Power::Running;
                        break Some((entry, context));
                    }
                    _ => {}
                }
                p = slot.cv.wait(p).unwrap();
            }
        };
        if let Some((entry, context)) = start {
            if let Some(Err(e)) = sh.pause.vtimer_offset().map(|o| vcpu.set_vtimer_offset(o)) {
                eprintln!("fv-vmm : vCPU {idx} : {e}");
            }
            for r in 0..31 {
                vcpu.set_reg(hvf::REG_X0 + r, 0);
            }
            vcpu.set_reg(hvf::REG_X0, context);
            vcpu.set_reg(hvf::REG_PC, entry);
            if sh.nested {
                vcpu.set_reg(hvf::REG_CPSR, RESET_CPSR_EL2);
                let _ = vcpu.set_sys_reg(hvf::SYS_SCTLR_EL2, RESET_SCTLR_EL2);
            } else {
                vcpu.set_reg(hvf::REG_CPSR, RESET_CPSR);
            }
            let _ = vcpu.set_sys_reg(hvf::SYS_SCTLR_EL1, RESET_SCTLR_EL1);
            sh.trace(|| format!("vCPU {idx} démarre en {entry:#x} (x0={context:#x})"));
        } else {
            sh.trace(|| format!("vCPU {idx} reprend l'état restauré"));
        }
        loop {
            if sh.stop.load(Ordering::SeqCst) {
                break 'life;
            }
            // Point de garage des instantanés : entre deux sorties, état cohérent.
            sh.pause.park_point(idx, &vcpu);
            if sh.stop.load(Ordering::SeqCst) {
                break 'life;
            }
            sh.exits.fetch_add(1, Ordering::Relaxed);
            let exit = match vcpu.run() {
                Ok(e) => e,
                Err(e) => {
                    sh.request(VmExit::Error(format!("vCPU {idx} : {e}")));
                    break 'life;
                }
            };
            match exit {
                ExitReason::Canceled => {
                    if sh.sample.load(Ordering::SeqCst) {
                        sh.trace(|| {
                            format!(
                                "vCPU {idx} pc={:#x} sctlr={:#x} cpsr={:#x} lr={:#x} sorties={}",
                                vcpu.reg(hvf::REG_PC),
                                vcpu.sys_reg(hvf::SYS_SCTLR_EL1),
                                vcpu.reg(hvf::REG_CPSR),
                                vcpu.reg(hvf::REG_X0 + 30),
                                sh.exits.load(Ordering::Relaxed)
                            )
                        });
                        if sh.nested {
                            sh.trace(|| {
                                let r: Vec<String> = hvf::EL2_DIAG
                                    .iter()
                                    .map(|(n, r)| format!("{n}={:#x}", vcpu.sys_reg(*r)))
                                    .collect();
                                format!("vCPU {idx} EL2 {}", r.join(" "))
                            });
                        }
                        if let Ok(path) = std::env::var("FV_VMM_DUMP_PC") {
                            let pc = vcpu.reg(hvf::REG_PC);
                            let mut buf = vec![0u8; 0x400];
                            if sh.mem.read((pc & !0xff).saturating_sub(0x100), &mut buf) {
                                let _ = std::fs::write(
                                    format!("{path}.{:x}", (pc & !0xff).saturating_sub(0x100)),
                                    &buf,
                                );
                            }
                        }
                    }
                }
                ExitReason::Exception {
                    syndrome,
                    virtual_address,
                    physical_address,
                } => match handle_exception(
                    sh,
                    idx,
                    &vcpu,
                    syndrome,
                    virtual_address,
                    physical_address,
                ) {
                    Flow::Continue => {}
                    Flow::CpuOff => {
                        *sh.cpus[idx].power.lock().unwrap() = Power::Off;
                        sh.trace(|| format!("vCPU {idx} arrêté (CPU_OFF)"));
                        continue 'life;
                    }
                    Flow::Halt => break 'life,
                },
                ExitReason::VtimerActivated => {
                    sh.trace(|| {
                        format!("vCPU {idx} : VTIMER_ACTIVATED inattendu avec le GIC du framework")
                    });
                }
                ExitReason::Unknown(n) => {
                    sh.request(VmExit::Error(format!("vCPU {idx} : sortie inconnue {n}")));
                    break 'life;
                }
            }
        }
    }
}

/// L'adresse physique est-elle dans une fenêtre mémoire PCI (32 ou 64 bits) ?
fn in_pci_window(pa: u64) -> bool {
    (PCI_MMIO32_BASE..PCI_MMIO32_BASE + PCI_MMIO32_SIZE).contains(&pa)
        || (PCI_MMIO64_BASE..PCI_MMIO64_BASE + PCI_MMIO64_SIZE).contains(&pa)
}

/// Journal (les premières fois) d'une instruction inconnue sautée sur une adresse PCI sans BAR.
fn log_skipped(vcpu: &Vcpu, pa: u64) {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if n < 20 {
        eprintln!(
            "fv-vmm: pci {} : instruction non décodable à pc={:#x} sur {pa:#x} (aucun BAR) : sautée",
            crate::logguard::stamp(),
            vcpu.reg(hvf::REG_PC)
        );
    }
}

fn fatal(sh: &Shared, idx: usize, vcpu: &Vcpu, what: &str, syn: u64, va: u64, pa: u64) -> Flow {
    // Faute de données : l'adresse tombe-t-elle dans la fenêtre PCI ? Alors on dit quel BAR la
    // sert (ou aucun) et où est la fenêtre de blobs du GPU 3D.
    let ctx = if esr::exception_class(syn) == esr::EC_DABT_LOWER {
        let in_pci = in_pci_window(pa);
        let kind = if esr::is_translation_fault(syn) {
            "faute de traduction"
        } else {
            "autre faute"
        };
        if in_pci {
            let bar = sh
                .pci
                .try_lock()
                .map_or_else(|_| "verrou PCI occupé".to_string(), |p| p.describe_addr(pa));
            format!(
                " [{kind} ; fenêtre PCI : {bar} ; {}]",
                crate::hostmem::describe_active()
            )
        } else {
            format!(" [{kind}]")
        }
    } else {
        String::new()
    };
    sh.request(VmExit::Error(format!(
        "vCPU {idx} : {what} (pc={:#x} esr={syn:#x} ec={:#x} far={va:#x} ipa={pa:#x}){ctx}",
        vcpu.reg(hvf::REG_PC),
        esr::exception_class(syn)
    )));
    Flow::Halt
}

fn handle_exception(sh: &Shared, idx: usize, vcpu: &Vcpu, syn: u64, va: u64, pa: u64) -> Flow {
    let advance = |n: u64| vcpu.set_reg(hvf::REG_PC, vcpu.reg(hvf::REG_PC) + n);
    match esr::exception_class(syn) {
        esr::EC_WFX => {
            advance(4);
            Flow::Continue
        }
        esr::EC_HVC64 | esr::EC_SMC64 => {
            let is_smc = esr::exception_class(syn) == esr::EC_SMC64;
            let args = [
                vcpu.reg(hvf::REG_X0),
                vcpu.reg(hvf::REG_X0 + 1),
                vcpu.reg(hvf::REG_X0 + 2),
                vcpu.reg(hvf::REG_X0 + 3),
            ];
            let out = psci::handle(args, idx as u32, sh);
            sh.trace(|| {
                format!(
                    "vCPU {idx} PSCI {:#x} -> {} ({:?})",
                    args[0], out.ret, out.action
                )
            });
            vcpu.set_reg(hvf::REG_X0, out.ret as u64);
            if is_smc {
                advance(4);
            }
            match out.action {
                Action::None | Action::Suspend => Flow::Continue,
                Action::CpuOn {
                    target,
                    entry,
                    context,
                } => {
                    let slot = &sh.cpus[target as usize];
                    *slot.power.lock().unwrap() = Power::Start { entry, context };
                    slot.cv.notify_all();
                    Flow::Continue
                }
                Action::CpuOff => Flow::CpuOff,
                Action::SystemOff => {
                    sh.request(VmExit::Off);
                    Flow::Halt
                }
                Action::SystemReset => {
                    sh.request(VmExit::Reset);
                    Flow::Halt
                }
            }
        }
        esr::EC_DABT_LOWER => {
            // Faute de traduction dans la fenêtre de blobs du GPU 3D : page remappée, instruction
            // rejouée (pas d'avance du pc). Au plus quelques essais pour la même instruction.
            if esr::is_translation_fault(syn)
                && retry_budget(vcpu.reg(hvf::REG_PC), pa)
                && crate::hostmem::heal_fault(pa)
            {
                return Flow::Continue;
            }
            let Some(a) = esr::decode_data_abort(syn) else {
                // Paire `stp`/`ldp` ou écriture de la base : décodée à partir de l'instruction.
                return match emulate_undecoded(sh, vcpu, va, pa) {
                    Ok(()) => {
                        advance(4);
                        Flow::Continue
                    }
                    // Fenêtre PCI qu'aucun BAR ne sert (décodage coupé, BAR déplacé) : comme sur
                    // du vrai matériel, l'accès est absorbé (écriture perdue, lecture à 1) et
                    // l'instruction sautée, même si on ne sait pas la décoder.
                    Err(_) if in_pci_window(pa) && !sh.pci.lock().unwrap().serves(pa) => {
                        log_skipped(vcpu, pa);
                        advance(4);
                        Flow::Continue
                    }
                    Err(why) => fatal(
                        sh,
                        idx,
                        vcpu,
                        &format!("abandon de données non décodable (ISV=0) : {why}"),
                        syn,
                        va,
                        pa,
                    ),
                };
            };
            mmio_access(sh, idx, vcpu, &a, pa);
            advance(4);
            Flow::Continue
        }
        esr::EC_SYSREG => {
            let s = esr::decode_sysreg(syn);
            if sh.nested && s.is(3, 4, 14, 1, 0) {
                // CNTHCTL_EL2 : seul registre EL2 que le framework laisse sortir.
                if s.read {
                    let v = vcpu.sys_reg(hvf::SYS_CNTHCTL_EL2);
                    if s.reg != 31 {
                        vcpu.set_reg(hvf::REG_X0 + s.reg, v);
                    }
                } else {
                    let v = if s.reg == 31 {
                        0
                    } else {
                        vcpu.reg(hvf::REG_X0 + s.reg)
                    };
                    let _ = vcpu.set_sys_reg(hvf::SYS_CNTHCTL_EL2, v);
                }
                advance(4);
                return Flow::Continue;
            }
            sh.trace(|| format!("vCPU {idx} registre système intercepté {s:?} (lu comme zéro)"));
            if s.read && s.reg != 31 {
                vcpu.set_reg(hvf::REG_X0 + s.reg, 0);
            }
            advance(4);
            Flow::Continue
        }
        esr::EC_IABT_LOWER => fatal(sh, idx, vcpu, "exécution hors mémoire mappée", syn, va, pa),
        _ => fatal(sh, idx, vcpu, "exception inattendue", syn, va, pa),
    }
}

/// Nombre maximal de rejeux d'une même instruction fautive (même `pc`, même adresse) : au-delà, le
/// remappage n'a pas réglé la faute et elle est traitée comme avant (fatale si non décodable).
const MAX_FAULT_RETRIES: u32 = 8;

thread_local! {
    static LAST_FAULT: std::cell::Cell<Option<(u64, u64, u32, std::time::Instant)>> =
        const { std::cell::Cell::new(None) };
}

/// Autorise-t-on un rejeu de l'instruction fautive à `pc` sur `ipa` ? (par fil de vCPU ; le compte
/// repart de zéro si la dernière faute identique date de plus d'une seconde)
fn retry_budget(pc: u64, ipa: u64) -> bool {
    LAST_FAULT.with(|c| {
        let now = std::time::Instant::now();
        let n = match c.get() {
            Some((p, a, n, t)) if (p, a) == (pc, ipa) && now.duration_since(t).as_secs() < 1 => {
                n + 1
            }
            _ => 1,
        };
        c.set(Some((pc, ipa, n, now)));
        n <= MAX_FAULT_RETRIES
    })
}

/// Registres et accès MMIO d'un vCPU pour `insn::emulate`.
struct VcpuEnv<'a> {
    sh: &'a Shared,
    vcpu: &'a Vcpu,
}

impl crate::insn::Env for VcpuEnv<'_> {
    fn x(&self, reg: u32) -> u64 {
        self.vcpu.reg(hvf::REG_X0 + reg)
    }
    fn set_x(&mut self, reg: u32, v: u64) {
        self.vcpu.set_reg(hvf::REG_X0 + reg, v);
    }
    fn v(&self, reg: u32) -> [u8; 16] {
        self.vcpu.simd_reg(reg)
    }
    fn set_v(&mut self, reg: u32, v: [u8; 16]) {
        self.vcpu.set_simd_reg(reg, v);
    }
    fn read(&mut self, ipa: u64, size: usize) -> u64 {
        if let Some(v) = self.sh.bus.read(ipa, size) {
            return v;
        }
        let mut b = [0u8; 8];
        if self.sh.mem.read(ipa, &mut b[..size]) {
            return u64::from_le_bytes(b);
        }
        0
    }
    fn write(&mut self, ipa: u64, size: usize, v: u64) {
        if !self.sh.bus.write(ipa, size, v) {
            let _ = self.sh.mem.write(ipa, &v.to_le_bytes()[..size]);
        }
    }
}

/// Relit l'instruction fautive (adresse virtuelle du `pc` traduite par les tables de pages de
/// l'invité), la décode et l'émule. Le message d'erreur contient le mot d'instruction.
fn emulate_undecoded(sh: &Shared, vcpu: &Vcpu, va: u64, pa: u64) -> Result<(), String> {
    let pc = vcpu.reg(hvf::REG_PC);
    // Niveau courant (bits 3:2) : l'hyperviseur de l'invité a ses propres tables de pages.
    let el2 = sh.nested && vcpu.reg(hvf::REG_CPSR) >> 2 & 3 == 2;
    let [sctlr, tcr, ttbr0, ttbr1] = if el2 {
        [
            hvf::SYS_SCTLR_EL2,
            hvf::SYS_TCR_EL2,
            hvf::SYS_TTBR0_EL2,
            hvf::SYS_TTBR1_EL2,
        ]
    } else {
        [
            hvf::SYS_SCTLR_EL1,
            hvf::SYS_TCR_EL1,
            hvf::SYS_TTBR0_EL1,
            hvf::SYS_TTBR1_EL1,
        ]
    }
    .map(|r| vcpu.sys_reg(r));
    let st = crate::insn::Stage1 {
        sctlr,
        tcr,
        ttbr0,
        ttbr1,
    };
    let ipa = crate::insn::translate(&st, pc, &|a| sh.mem.read_u64(a)).ok_or_else(|| {
        format!(
            "traduction du pc {pc:#x} impossible (sctlr={:#x} tcr={:#x} ttbr0={:#x} ttbr1={:#x})",
            st.sctlr, st.tcr, st.ttbr0, st.ttbr1
        )
    })?;
    let word = sh
        .mem
        .read_u32(ipa)
        .ok_or_else(|| format!("instruction à {ipa:#x} hors de la RAM"))?;
    let d = crate::insn::decode(word)
        .ok_or_else(|| format!("instruction {word:#010x} non prise en charge"))?;
    sh.trace(|| format!("MMIO sans ISV : instruction {word:#010x} émulée @{pa:#x}"));
    crate::insn::emulate(&mut VcpuEnv { sh, vcpu }, &d, va, pa);
    Ok(())
}

fn mmio_access(sh: &Shared, idx: usize, vcpu: &Vcpu, a: &DataAbort, pa: u64) {
    if a.write {
        let raw = if a.reg == 31 {
            0
        } else {
            vcpu.reg(hvf::REG_X0 + a.reg)
        };
        let v = if a.size < 8 {
            raw & ((1u64 << (a.size * 8)) - 1)
        } else {
            raw
        };
        if sh.trace_mmio {
            sh.trace(|| {
                format!(
                    "MMIO W {pa:#x} ({} o) = {v:#x} [{}]",
                    a.size,
                    sh.bus.name_at(pa).unwrap_or("?")
                )
            });
        }
        if !sh.bus.write(pa, a.size, v) {
            sh.trace(|| {
                format!(
                    "vCPU {idx} écriture MMIO ignorée @{pa:#x} ({} o) = {v:#x}",
                    a.size
                )
            });
        }
    } else {
        let v = sh.bus.read(pa, a.size).unwrap_or_else(|| {
            sh.trace(|| {
                format!(
                    "vCPU {idx} lecture MMIO sans périphérique @{pa:#x} ({} o)",
                    a.size
                )
            });
            0
        });
        if sh.trace_mmio {
            sh.trace(|| {
                format!(
                    "MMIO R {pa:#x} ({} o) -> {v:#x} [{}]",
                    a.size,
                    sh.bus.name_at(pa).unwrap_or("?")
                )
            });
        }
        if a.reg != 31 {
            vcpu.set_reg(hvf::REG_X0 + a.reg, esr::load_result(v, a));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attente_de_la_machine_bornee_et_interrompue_par_quit() {
        let hub = ControlHub::new();
        assert!(hub
            .wait_machine(std::time::Duration::from_millis(20))
            .is_none());
        let h = hub.clone();
        let t = std::thread::spawn(move || {
            let start = std::time::Instant::now();
            assert!(h.wait_machine(std::time::Duration::from_secs(30)).is_none());
            start.elapsed()
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        Control::quit(&*hub);
        assert!(t.join().unwrap() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn pmuv3_annonce_si_absent() {
        assert_eq!(with_pmuv3(0x1030_5006), 0x1030_5106);
        // Déjà présent : inchangé (PMUv3 + 8 compteurs ... ou autre version).
        assert_eq!(with_pmuv3(0x1030_5406), 0x1030_5406);
        assert_eq!(with_pmuv3(0x1030_5106), 0x1030_5106);
    }
}
