//! La machine virtuelle : mémoire, GICv3, périphériques, threads de vCPU et PSCI.

use std::fs::OpenOptions;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex};
use std::time::Instant;

use crate::bus::{Bus, IrqLine, MmioDevice};
use crate::dev::fwcfg::{FwCfg, FW_CFG_NB_CPUS, FW_CFG_RAM_SIZE};
use crate::dev::pflash::Pflash;
use crate::dev::pl011::Pl011;
use crate::dev::pl031::{host_clock, Pl031};
use crate::dev::virtio_blk::VirtioBlk;
use crate::esr::{self, DataAbort};
use crate::fdt::{self, DtSpec};
use crate::hvf::{self, ExitReason, HvVm, Vcpu};
use crate::machine::*;
use crate::mem::{GuestMemory, HostRegion};
use crate::pci::{EcamWindow, MmioWindow, PciHost};
use crate::psci::{self, Action, PsciHost};
use crate::serial::Console;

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
    /// Trace des sorties inattendues vers stderr.
    pub trace: bool,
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

impl IrqLine for SpiLine {
    fn set_level(&self, level: bool) {
        hvf::gic_set_spi(SPI_BASE + self.0, level);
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
enum Power {
    Off,
    Start { entry: u64, context: u64 },
    Running,
}

struct CpuSlot {
    power: Mutex<Power>,
    cv: Condvar,
}

/// État partagé entre les threads (vCPU, coordinateur, signaux).
struct Shared {
    bus: Bus,
    mem: Arc<GuestMemory>,
    cpus: Vec<CpuSlot>,
    stop: AtomicBool,
    /// Demande d'échantillonnage du compteur de programme (diagnostic `--trace`).
    sample: AtomicBool,
    exits: AtomicU64,
    event: Mutex<Option<VmExit>>,
    event_cv: Condvar,
    hv_ids: Mutex<Vec<u64>>,
    trace: bool,
    trace_mmio: bool,
    started: Instant,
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

    /// Fait afficher (trace) le compteur de programme de chaque vCPU en marche.
    pub fn sample_pc(&self) {
        self.0.sample.store(true, Ordering::SeqCst);
        let ids = self.0.hv_ids.lock().unwrap().clone();
        hvf::vcpus_exit(&ids);
    }
}

pub struct Vm {
    shared: Arc<Shared>,
    // Les champs suivants vivent aussi longtemps que la machine (ordre de destruction : la VM HVF
    // en dernier).
    _mem: Arc<GuestMemory>,
    _regions: Vec<HostRegion>,
    _hv: HvVm,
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
        let bits = hvf::max_ipa_bits().map_err(|e| e.to_string())?;
        if bits < IPA_BITS {
            return Err(format!(
                "l'hôte n'offre que {bits} bits d'adresse physique invité ({IPA_BITS} requis)"
            ));
        }
        let hv = HvVm::create(IPA_BITS).map_err(|e| e.to_string())?;

        // RAM
        let ram_size = spec.ram_mib * 1024 * 1024;
        let mem = Arc::new(
            GuestMemory::new(RAM_BASE, ram_size as usize).map_err(|e| format!("RAM : {e}"))?,
        );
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
                host_clock(),
                Arc::new(SpiLine(SPI_RTC)),
            ))),
        );

        // fw_cfg
        let mut fw = FwCfg::new(mem.clone());
        fw.add_item(FW_CFG_RAM_SIZE, ram_size.to_le_bytes().to_vec());
        fw.add_item(FW_CFG_NB_CPUS, (spec.cpus as u16).to_le_bytes().to_vec());
        bus.add("fw-cfg", FWCFG_BASE, 0x1000, Arc::new(Mutex::new(fw)));

        // PCI : pont hôte, ECAM et fenêtres MMIO ; un disque virtio-blk si demandé.
        let pci_enabled = spec.disk.is_some();
        if pci_enabled {
            let host = Arc::new(Mutex::new(PciHost::new()));
            if let Some((path, readonly)) = &spec.disk {
                let file = OpenOptions::new()
                    .read(true)
                    .write(!*readonly)
                    .open(path)
                    .map_err(|e| format!("disque {} : {e}", path.display()))?;
                // Un seul périphérique pour l'instant : emplacement 1, INTx A (SPI 3 + 1 mod 4).
                let irq = Arc::new(SpiLine(SPI_PCI_INTX + 1));
                let blk = VirtioBlk::new(file, *readonly, mem.clone(), irq)
                    .map_err(|e| format!("disque {} : {e}", path.display()))?;
                host.lock().unwrap().add_device(Box::new(blk));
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
            cpus: spec.cpus,
            ram_size,
            gicr_size,
            bootargs: spec.bootargs.clone(),
            rng_seed: None,
            pci: pci_enabled,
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
            bus,
            mem: mem.clone(),
            cpus,
            stop: AtomicBool::new(false),
            sample: AtomicBool::new(false),
            exits: AtomicU64::new(0),
            event: Mutex::new(None),
            event_cv: Condvar::new(),
            hv_ids: Mutex::new(Vec::new()),
            trace: spec.trace,
            trace_mmio: std::env::var_os("FV_VMM_TRACE_MMIO").is_some(),
            started: Instant::now(),
        });
        Ok(Self {
            shared,
            _mem: mem,
            _regions: regions,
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
    'life: loop {
        // Attente de la mise sous tension (CPU_ON), sauf pour le processeur de démarrage.
        let (entry, context) = {
            let slot = &sh.cpus[idx];
            let mut p = slot.power.lock().unwrap();
            loop {
                if sh.stop.load(Ordering::SeqCst) {
                    break 'life;
                }
                if let Power::Start { entry, context } = *p {
                    *p = Power::Running;
                    break (entry, context);
                }
                p = slot.cv.wait(p).unwrap();
            }
        };
        for r in 0..31 {
            vcpu.set_reg(hvf::REG_X0 + r, 0);
        }
        vcpu.set_reg(hvf::REG_X0, context);
        vcpu.set_reg(hvf::REG_PC, entry);
        vcpu.set_reg(hvf::REG_CPSR, RESET_CPSR);
        let _ = vcpu.set_sys_reg(hvf::SYS_SCTLR_EL1, RESET_SCTLR_EL1);
        sh.trace(|| format!("vCPU {idx} démarre en {entry:#x} (x0={context:#x})"));
        loop {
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

fn fatal(sh: &Shared, idx: usize, vcpu: &Vcpu, what: &str, syn: u64, va: u64, pa: u64) -> Flow {
    sh.request(VmExit::Error(format!(
        "vCPU {idx} : {what} (pc={:#x} esr={syn:#x} ec={:#x} far={va:#x} ipa={pa:#x})",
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
            let Some(a) = esr::decode_data_abort(syn) else {
                return fatal(
                    sh,
                    idx,
                    vcpu,
                    "abandon de données non décodable (ISV=0)",
                    syn,
                    va,
                    pa,
                );
            };
            mmio_access(sh, idx, vcpu, &a, pa);
            advance(4);
            Flow::Continue
        }
        esr::EC_SYSREG => {
            let s = esr::decode_sysreg(syn);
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
