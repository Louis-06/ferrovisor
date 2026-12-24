//! Liaison FFI minimale avec Hypervisor.framework (Apple Silicon, GICv3 : macOS 15 et plus).
//!
//! Les déclarations suivent les en-têtes du SDK (`Hypervisor/hv_*.h`). Tout `unsafe` du crate qui
//! touche au framework est ici ; le reste du VMM n'utilise que les enveloppes sûres.

use std::ffi::c_void;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

type HvReturn = i32;
type HvIpa = u64;

pub const HV_MEMORY_READ: u64 = 1 << 0;
pub const HV_MEMORY_WRITE: u64 = 1 << 1;
pub const HV_MEMORY_EXEC: u64 = 1 << 2;

/// `hv_reg_t`.
pub const REG_X0: u32 = 0;
pub const REG_PC: u32 = 31;
pub const REG_CPSR: u32 = 34;

/// `hv_sys_reg_t`.
pub const SYS_MPIDR_EL1: u16 = 0xc005;
pub const SYS_SCTLR_EL1: u16 = 0xc080;
pub const SYS_CPACR_EL1: u16 = 0xc082;
pub const SYS_TTBR0_EL1: u16 = 0xc100;
pub const SYS_TTBR1_EL1: u16 = 0xc101;
pub const SYS_TCR_EL1: u16 = 0xc102;
pub const SYS_ID_AA64PFR0_EL1: u16 = 0xc020;
pub const SYS_ID_AA64PFR1_EL1: u16 = 0xc021;
pub const SYS_ID_AA64DFR0_EL1: u16 = 0xc028;
pub const SYS_ID_AA64ISAR0_EL1: u16 = 0xc030;
pub const SYS_ID_AA64ISAR1_EL1: u16 = 0xc031;
pub const SYS_ID_AA64MMFR0_EL1: u16 = 0xc038;
pub const SYS_ID_AA64MMFR1_EL1: u16 = 0xc039;
/// Registres EL2 montrés par `--trace`.
pub const EL2_DIAG: [(&str, u16); 9] = [
    ("esr", 0xe290),
    ("elr", 0xe201),
    ("far", 0xe300),
    ("spsr", 0xe200),
    ("hcr", 0xe088),
    ("vbar", 0xe600),
    ("sctlr", 0xe080),
    ("tcr", 0xe102),
    ("ttbr0", 0xe100),
];
pub const SYS_SCTLR_EL2: u16 = 0xe080;
pub const SYS_TTBR0_EL2: u16 = 0xe100;
pub const SYS_TTBR1_EL2: u16 = 0xe101;
pub const SYS_TCR_EL2: u16 = 0xe102;
pub const SYS_CNTHCTL_EL2: u16 = 0xe708;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawException {
    syndrome: u64,
    virtual_address: u64,
    physical_address: u64,
}

#[repr(C)]
struct RawExit {
    reason: u32,
    exception: RawException,
}

#[link(name = "Hypervisor", kind = "framework")]
extern "C" {
    fn hv_vm_create(config: *mut c_void) -> HvReturn;
    fn hv_vm_destroy() -> HvReturn;
    fn hv_vm_map(addr: *mut c_void, ipa: HvIpa, size: usize, flags: u64) -> HvReturn;
    fn hv_vm_unmap(ipa: HvIpa, size: usize) -> HvReturn;
    fn hv_vm_config_create() -> *mut c_void;
    fn hv_vm_config_set_ipa_size(config: *mut c_void, bits: u32) -> HvReturn;
    fn hv_vm_config_get_el2_supported(supported: *mut bool) -> HvReturn;
    fn hv_vm_config_set_el2_enabled(config: *mut c_void, enabled: bool) -> HvReturn;
    fn hv_vm_config_get_max_ipa_size(bits: *mut u32) -> HvReturn;

    fn hv_vcpu_create(vcpu: *mut u64, exit: *mut *mut RawExit, config: *mut c_void) -> HvReturn;
    fn hv_vcpu_destroy(vcpu: u64) -> HvReturn;
    fn hv_vcpu_run(vcpu: u64) -> HvReturn;
    fn hv_vcpus_exit(vcpus: *mut u64, count: u32) -> HvReturn;
    fn hv_vcpu_get_reg(vcpu: u64, reg: u32, value: *mut u64) -> HvReturn;
    fn hv_vcpu_set_reg(vcpu: u64, reg: u32, value: u64) -> HvReturn;
    fn hv_vcpu_get_sys_reg(vcpu: u64, reg: u16, value: *mut u64) -> HvReturn;
    fn hv_vcpu_set_sys_reg(vcpu: u64, reg: u16, value: u64) -> HvReturn;

    fn hv_gic_config_create() -> *mut c_void;
    fn hv_gic_config_set_distributor_base(config: *mut c_void, base: HvIpa) -> HvReturn;
    fn hv_gic_config_set_redistributor_base(config: *mut c_void, base: HvIpa) -> HvReturn;
    fn hv_gic_config_set_msi_region_base(config: *mut c_void, base: HvIpa) -> HvReturn;
    fn hv_gic_config_set_msi_interrupt_range(
        config: *mut c_void,
        base: u32,
        count: u32,
    ) -> HvReturn;
    fn hv_gic_create(config: *mut c_void) -> HvReturn;
    fn hv_gic_set_spi(intid: u32, level: bool) -> HvReturn;
    fn hv_gic_send_msi(address: HvIpa, intid: u32) -> HvReturn;
    fn hv_gic_get_redistributor_region_size(size: *mut usize) -> HvReturn;
    fn hv_gic_get_spi_interrupt_range(base: *mut u32, count: *mut u32) -> HvReturn;

    // État (instantanés à chaud).
    fn hv_vcpu_get_simd_fp_reg(vcpu: u64, reg: u32, value: *mut [u8; 16]) -> HvReturn;
    // Le registre SIMD est passé par valeur dans v0 (type vectoriel : non exprimable en FFI
    // stable) ; la déclaration n'est utilisée que pour son adresse, voir `set_simd_fp`.
    fn hv_vcpu_set_simd_fp_reg();
    fn hv_vcpu_get_vtimer_offset(vcpu: u64, offset: *mut u64) -> HvReturn;
    fn hv_vcpu_set_vtimer_offset(vcpu: u64, offset: u64) -> HvReturn;
    fn hv_vcpu_get_vtimer_mask(vcpu: u64, masked: *mut bool) -> HvReturn;
    fn hv_vcpu_set_vtimer_mask(vcpu: u64, masked: bool) -> HvReturn;
    fn hv_gic_get_icc_reg(vcpu: u64, reg: u16, value: *mut u64) -> HvReturn;
    fn hv_gic_set_icc_reg(vcpu: u64, reg: u16, value: u64) -> HvReturn;
    fn hv_gic_state_create() -> *mut c_void;
    fn hv_gic_state_get_size(state: *mut c_void, size: *mut usize) -> HvReturn;
    fn hv_gic_state_get_data(state: *mut c_void, data: *mut c_void) -> HvReturn;
    fn hv_gic_set_state(data: *const c_void, size: usize) -> HvReturn;
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut [u32; 2]) -> i32;
}

extern "C" {
    fn os_release(object: *mut c_void);
}

/// Erreur renvoyée par le framework.
#[derive(Debug, Clone)]
pub struct HvError {
    pub what: &'static str,
    pub code: i32,
}

impl fmt::Display for HvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self.code as u32 {
            0xfae9_4001 => "HV_ERROR",
            0xfae9_4002 => "HV_BUSY",
            0xfae9_4003 => "HV_BAD_ARGUMENT",
            0xfae9_4004 => "HV_ILLEGAL_GUEST_STATE",
            0xfae9_4005 => "HV_NO_RESOURCES",
            0xfae9_4006 => "HV_NO_DEVICE",
            0xfae9_4007 => "HV_DENIED",
            0xfae9_400f => "HV_UNSUPPORTED",
            _ => "inconnu",
        };
        write!(
            f,
            "{} : Hypervisor.framework a répondu {name} ({:#x})",
            self.what, self.code as u32
        )?;
        if self.code as u32 == 0xfae9_4007 {
            write!(
                f,
                " : le binaire doit être signé avec l'entitlement com.apple.security.hypervisor"
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for HvError {}

fn check(code: HvReturn, what: &'static str) -> Result<(), HvError> {
    if code == 0 {
        Ok(())
    } else {
        Err(HvError { what, code })
    }
}

/// Taille maximale d'adresse physique d'invité (bits) acceptée par l'hôte.
pub fn max_ipa_bits() -> Result<u32, HvError> {
    let mut bits = 0u32;
    // SAFETY: pointeur vers une variable locale valide.
    check(
        unsafe { hv_vm_config_get_max_ipa_size(&mut bits) },
        "hv_vm_config_get_max_ipa_size",
    )?;
    Ok(bits)
}

/// Machine virtuelle du processus (une seule par processus). Détruite à la libération.
pub struct HvVm(());

/// Granule des adresses physiques de l'invité : 16 Kio (défaut), ou 4 Kio (voir [`HvVm::create`]).
static IPA_PAGE: AtomicU64 = AtomicU64::new(16 * 1024);

/// Plus petit alignement accepté par [`vm_map`] pour la VM du processus.
pub fn ipa_page() -> u64 {
    IPA_PAGE.load(Ordering::Relaxed)
}

/// `hv_vm_config_set_ipa_granule(config, HV_IPA_GRANULE_4KB)` : macOS 26 ou plus récent, donc
/// cherchée à l'exécution. `false` : absente ou refusée (la VM garde le granule de 16 Kio).
fn set_4k_granule(cfg: *mut c_void) -> bool {
    type SetGranule = unsafe extern "C" fn(*mut c_void, u32) -> HvReturn;
    // SAFETY: nom terminé par un zéro ; la signature est celle de `hv_vm_config.h`.
    unsafe {
        let f = libc::dlsym(libc::RTLD_DEFAULT, c"hv_vm_config_set_ipa_granule".as_ptr());
        !f.is_null() && std::mem::transmute::<*mut c_void, SetGranule>(f)(cfg, 0) == 0
    }
}

impl HvVm {
    /// Ce Mac sait donner à une VM le niveau hyperviseur (EL2) : puce M3 ou plus récente.
    pub fn el2_supported() -> bool {
        let mut ok = false;
        // SAFETY: écrit un booléen.
        unsafe { hv_vm_config_get_el2_supported(&mut ok) == 0 && ok }
    }

    /// Crée la VM avec un espace d'adresses physiques de `ipa_bits` bits. `small_pages` : granule
    /// de 4 Kio si macOS le permet (pilote 3D de Windows, qui place ses blobs à 4 Kio près) ; un
    /// peu moins rapide pour les traductions d'adresses, donc jamais par défaut.
    /// `el2` : l'invité démarre au niveau hyperviseur et peut lancer ses propres VM.
    pub fn create(ipa_bits: u32, small_pages: bool, el2: bool) -> Result<Self, HvError> {
        // SAFETY: la configuration est un objet OS retenu, libéré juste après la création.
        unsafe {
            let cfg = hv_vm_config_create();
            if cfg.is_null() {
                return Err(HvError {
                    what: "hv_vm_config_create",
                    code: 0xfae9_4001_u32 as i32,
                });
            }
            let r = check(
                hv_vm_config_set_ipa_size(cfg, ipa_bits),
                "hv_vm_config_set_ipa_size",
            )
            .map(|()| {
                if small_pages {
                    if set_4k_granule(cfg) {
                        IPA_PAGE.store(4096, Ordering::Relaxed);
                    } else {
                        eprintln!(
                            "fv-vmm: granule de 4 Kio indisponible (macOS 26 requis) : \
                             le pilote 3D de Windows peut échouer"
                        );
                    }
                }
            })
            .and_then(|()| {
                if el2 {
                    check(
                        hv_vm_config_set_el2_enabled(cfg, true),
                        "hv_vm_config_set_el2_enabled",
                    )
                } else {
                    Ok(())
                }
            })
            .and_then(|()| check(hv_vm_create(cfg), "hv_vm_create"));
            os_release(cfg);
            r?;
        }
        Ok(Self(()))
    }
}

impl Drop for HvVm {
    fn drop(&mut self) {
        // SAFETY: détruit la VM du processus ; les vCPU ont déjà été détruits par leurs threads.
        unsafe { hv_vm_destroy() };
    }
}

/// Mappe de la mémoire hôte (alignée sur 16 Kio) dans l'espace d'adresses de l'invité.
///
/// # Safety
/// `host` doit pointer vers `size` octets valides pendant toute la durée du mappage.
pub unsafe fn vm_map(host: *mut u8, ipa: u64, size: usize, flags: u64) -> Result<(), HvError> {
    check(hv_vm_map(host.cast(), ipa, size, flags), "hv_vm_map")
}

/// Retire un mappage.
pub fn vm_unmap(ipa: u64, size: usize) -> Result<(), HvError> {
    // SAFETY: aucun pointeur ; l'IPA et la taille sont vérifiées par le framework.
    check(unsafe { hv_vm_unmap(ipa, size) }, "hv_vm_unmap")
}

/// Disposition du GICv3 géré par le framework.
#[derive(Debug, Clone, Copy)]
pub struct GicLayout {
    pub distributor: u64,
    pub redistributor: u64,
    pub msi_region: u64,
    pub msi_base: u32,
    pub msi_count: u32,
}

/// Crée le GICv3 (après la VM, avant les vCPU).
pub fn gic_create(layout: &GicLayout) -> Result<(), HvError> {
    // SAFETY: objet de configuration retenu puis libéré ; tous les arguments sont des valeurs.
    unsafe {
        let cfg = hv_gic_config_create();
        if cfg.is_null() {
            return Err(HvError {
                what: "hv_gic_config_create",
                code: 0xfae9_4001_u32 as i32,
            });
        }
        let r = check(
            hv_gic_config_set_distributor_base(cfg, layout.distributor),
            "hv_gic_config_set_distributor_base",
        )
        .and_then(|()| {
            check(
                hv_gic_config_set_redistributor_base(cfg, layout.redistributor),
                "hv_gic_config_set_redistributor_base",
            )
        })
        .and_then(|()| {
            check(
                hv_gic_config_set_msi_region_base(cfg, layout.msi_region),
                "hv_gic_config_set_msi_region_base",
            )
        })
        .and_then(|()| {
            check(
                hv_gic_config_set_msi_interrupt_range(cfg, layout.msi_base, layout.msi_count),
                "hv_gic_config_set_msi_interrupt_range",
            )
        })
        .and_then(|()| check(hv_gic_create(cfg), "hv_gic_create"));
        os_release(cfg);
        r
    }
}

/// Taille de la région des redistributeurs (tous les vCPU possibles).
pub fn gic_redistributor_region_size() -> Result<u64, HvError> {
    let mut s = 0usize;
    // SAFETY: pointeur vers une variable locale.
    check(
        unsafe { hv_gic_get_redistributor_region_size(&mut s) },
        "hv_gic_get_redistributor_region_size",
    )?;
    Ok(s as u64)
}

/// Plage des interruptions SPI : `(premier numéro, nombre)`.
pub fn gic_spi_range() -> Result<(u32, u32), HvError> {
    let (mut b, mut c) = (0u32, 0u32);
    // SAFETY: pointeurs vers des variables locales.
    check(
        unsafe { hv_gic_get_spi_interrupt_range(&mut b, &mut c) },
        "hv_gic_get_spi_interrupt_range",
    )?;
    Ok((b, c))
}

/// Monte ou baisse une ligne SPI du GIC.
pub fn gic_set_spi(intid: u32, level: bool) {
    // SAFETY: valeurs seulement.
    let r = unsafe { hv_gic_set_spi(intid, level) };
    if r != 0 && std::env::var_os("FV_VMM_TRACE_IRQ").is_some() {
        eprintln!("[fv-vmm] hv_gic_set_spi({intid}, {level}) -> {r:#x}");
    }
}

/// Envoie une interruption par message (MSI) à l'adresse de la trame MSI.
pub fn gic_send_msi(address: u64, intid: u32) {
    // SAFETY: valeurs seulement.
    unsafe { hv_gic_send_msi(address, intid) };
}

/// Cause de sortie de `hv_vcpu_run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitReason {
    Canceled,
    Exception {
        syndrome: u64,
        virtual_address: u64,
        physical_address: u64,
    },
    VtimerActivated,
    Unknown(u32),
}

/// vCPU du thread courant (créé et utilisé dans le même thread : `!Send`).
pub struct Vcpu {
    id: u64,
    exit: *mut RawExit,
}

/// Appelle `hv_vcpu_set_simd_fp_reg(vcpu, reg, value)` : `value` (`hv_simd_fp_uchar16_t`) est
/// passé dans le registre vectoriel v0 selon l'AAPCS64.
fn set_simd_fp(vcpu: u64, reg: u32, value: [u8; 16]) -> HvReturn {
    use std::arch::aarch64::{uint8x16_t, vld1q_u8};
    // SAFETY: lecture de 16 octets d'un tableau local.
    let v: uint8x16_t = unsafe { vld1q_u8(value.as_ptr()) };
    let ret: u64;
    // SAFETY: appel C ordinaire ; `clobber_abi("C")` déclare tous les registres que l'appelé
    // peut modifier (dont x30 par `blr`).
    unsafe {
        std::arch::asm!(
            "blr {f}",
            f = in(reg) hv_vcpu_set_simd_fp_reg as *const () as usize,
            inlateout("x0") vcpu => ret,
            in("w1") reg,
            in("v0") v,
            clobber_abi("C"),
        );
    }
    ret as u32 as i32
}

impl Vcpu {
    pub fn create() -> Result<Self, HvError> {
        let mut id = 0u64;
        let mut exit: *mut RawExit = std::ptr::null_mut();
        // SAFETY: pointeurs vers des variables locales ; configuration par défaut (NULL).
        check(
            unsafe { hv_vcpu_create(&mut id, &mut exit, std::ptr::null_mut()) },
            "hv_vcpu_create",
        )?;
        Ok(Self { id, exit })
    }

    /// Identifiant du vCPU (pour `cancel`).
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn reg(&self, reg: u32) -> u64 {
        let mut v = 0u64;
        // SAFETY: pointeur vers une variable locale ; vCPU du thread courant.
        unsafe { hv_vcpu_get_reg(self.id, reg, &mut v) };
        v
    }

    pub fn set_reg(&self, reg: u32, value: u64) {
        // SAFETY: valeurs seulement ; vCPU du thread courant.
        unsafe { hv_vcpu_set_reg(self.id, reg, value) };
    }

    /// Registre SIMD/FP `Vreg` (16 octets).
    pub fn simd_reg(&self, reg: u32) -> [u8; 16] {
        let mut v = [0u8; 16];
        // SAFETY: pointeur vers un tableau local de 16 octets ; vCPU du thread courant.
        unsafe { hv_vcpu_get_simd_fp_reg(self.id, reg, &mut v) };
        v
    }

    pub fn set_simd_reg(&self, reg: u32, value: [u8; 16]) {
        set_simd_fp(self.id, reg, value);
    }

    pub fn sys_reg(&self, reg: u16) -> u64 {
        let mut v = 0u64;
        // SAFETY: pointeur vers une variable locale.
        unsafe { hv_vcpu_get_sys_reg(self.id, reg, &mut v) };
        v
    }

    pub fn set_sys_reg(&self, reg: u16, value: u64) -> Result<(), HvError> {
        // SAFETY: valeurs seulement.
        check(
            unsafe { hv_vcpu_set_sys_reg(self.id, reg, value) },
            "hv_vcpu_set_sys_reg",
        )
    }

    /// Copie complète de l'état du vCPU (registres, SIMD/FP, système EL1, minuteur virtuel, ICC).
    pub fn save_state(&self) -> Result<VcpuState, HvError> {
        let mut st = VcpuState::default();
        for r in 0..31u32 {
            st.x[r as usize] = self.reg(r);
        }
        st.pc = self.reg(REG_PC);
        st.fpcr = self.reg(REG_FPCR);
        st.fpsr = self.reg(REG_FPSR);
        st.cpsr = self.reg(REG_CPSR);
        for q in 0..32u32 {
            let mut v = [0u8; 16];
            // SAFETY: pointeur vers un tableau local de 16 octets ; vCPU du thread courant.
            check(
                unsafe { hv_vcpu_get_simd_fp_reg(self.id, q, &mut v) },
                "hv_vcpu_get_simd_fp_reg",
            )?;
            st.q[q as usize] = v;
        }
        for &r in SAVED_SYS_REGS {
            let mut v = 0u64;
            // SAFETY: pointeur vers une variable locale. Un registre absent sur ce matériel
            // (pointeurs authentifiés, SCXTNUM…) est simplement omis.
            if unsafe { hv_vcpu_get_sys_reg(self.id, r, &mut v) } == 0 {
                st.sys.push((r, v));
            }
        }
        let mut off = 0u64;
        // SAFETY: pointeur vers une variable locale.
        check(
            unsafe { hv_vcpu_get_vtimer_offset(self.id, &mut off) },
            "hv_vcpu_get_vtimer_offset",
        )?;
        st.vtimer_offset = off;
        let mut m = false;
        // SAFETY: idem.
        check(
            unsafe { hv_vcpu_get_vtimer_mask(self.id, &mut m) },
            "hv_vcpu_get_vtimer_mask",
        )?;
        st.vtimer_masked = m;
        // Valeur du compteur virtuel (CNTVCT = temps hôte - décalage) au moment de la lecture.
        // SAFETY: appel sans argument.
        st.cntvct = unsafe { mach_absolute_time() }.wrapping_sub(off);
        for &r in ICC_REGS {
            let mut v = 0u64;
            // SAFETY: pointeur vers une variable locale.
            check(
                unsafe { hv_gic_get_icc_reg(self.id, r, &mut v) },
                "hv_gic_get_icc_reg",
            )?;
            st.icc.push((r, v));
        }
        Ok(st)
    }

    pub fn set_vtimer_offset(&self, offset: u64) -> Result<(), HvError> {
        check(
            // SAFETY: valeurs seulement.
            unsafe { hv_vcpu_set_vtimer_offset(self.id, offset) },
            "hv_vcpu_set_vtimer_offset",
        )
    }

    /// Restaure l'état d'un vCPU neuf (identification et MPIDR déjà positionnés par la création).
    /// `vtimer_offset` : décalage du compteur virtuel, le même pour tous les vCPU
    /// ([`common_vtimer_offset`]).
    pub fn restore_state(&self, st: &VcpuState, vtimer_offset: u64) -> Result<(), HvError> {
        for &(r, v) in &st.sys {
            // Les registres d'identification ne sont pas dans la liste ; une erreur ici
            // (registre en lecture seule sur ce matériel) n'est pas fatale pour le reste.
            let _ = self.set_sys_reg(r, v);
        }
        for r in 0..31u32 {
            self.set_reg(r, st.x[r as usize]);
        }
        self.set_reg(REG_PC, st.pc);
        self.set_reg(REG_FPCR, st.fpcr);
        self.set_reg(REG_FPSR, st.fpsr);
        self.set_reg(REG_CPSR, st.cpsr);
        for q in 0..32u32 {
            check(
                set_simd_fp(self.id, q, st.q[q as usize]),
                "hv_vcpu_set_simd_fp_reg",
            )?;
        }
        self.set_vtimer_offset(vtimer_offset)?;
        // CNTV_CVAL avant CNTV_CTL : l'activation ne doit pas voir une échéance périmée. Ils
        // sont aussi dans `sys` (réécrits ici dans le bon ordre).
        for id in [SYS_CNTV_CVAL_EL0, SYS_CNTV_CTL_EL0] {
            if let Some(&(_, v)) = st.sys.iter().find(|(r, _)| *r == id) {
                self.set_sys_reg(id, v)?;
            }
        }
        check(
            unsafe { hv_vcpu_set_vtimer_mask(self.id, st.vtimer_masked) },
            "hv_vcpu_set_vtimer_mask",
        )?;
        for &(r, v) in &st.icc {
            check(
                unsafe { hv_gic_set_icc_reg(self.id, r, v) },
                "hv_gic_set_icc_reg",
            )?;
        }
        Ok(())
    }

    /// Exécute l'invité jusqu'à la prochaine sortie.
    pub fn run(&self) -> Result<ExitReason, HvError> {
        // SAFETY: `exit` est la structure du framework, valide tant que le vCPU existe.
        unsafe {
            check(hv_vcpu_run(self.id), "hv_vcpu_run")?;
            let e = &*self.exit;
            Ok(match e.reason {
                0 => ExitReason::Canceled,
                1 => ExitReason::Exception {
                    syndrome: e.exception.syndrome,
                    virtual_address: e.exception.virtual_address,
                    physical_address: e.exception.physical_address,
                },
                2 => ExitReason::VtimerActivated,
                n => ExitReason::Unknown(n),
            })
        }
    }
}

impl Drop for Vcpu {
    fn drop(&mut self) {
        // SAFETY: appelé par le thread propriétaire.
        unsafe { hv_vcpu_destroy(self.id) };
    }
}

pub const REG_FPCR: u32 = 32;
pub const REG_FPSR: u32 = 33;
pub const SYS_CNTV_CTL_EL0: u16 = 0xdf19;
pub const SYS_CNTV_CVAL_EL0: u16 = 0xdf1a;

/// Registres système EL1 sauvegardés (identification exclue : forcée à la création du vCPU).
const SAVED_SYS_REGS: &[u16] = &[
    0xc080, // SCTLR_EL1
    0xc081, // ACTLR_EL1
    0xc082, // CPACR_EL1
    0xc100, // TTBR0_EL1
    0xc101, // TTBR1_EL1
    0xc102, // TCR_EL1
    0xc108, 0xc109, 0xc10a, 0xc10b, // APIA/APIB
    0xc110, 0xc111, 0xc112, 0xc113, // APDA/APDB
    0xc118, 0xc119, // APGA
    0xc200, // SPSR_EL1
    0xc201, // ELR_EL1
    0xc208, // SP_EL0
    0xe208, // SP_EL1
    0xc288, // AFSR0_EL1
    0xc289, // AFSR1_EL1
    0xc290, // ESR_EL1
    0xc300, // FAR_EL1
    0xc3a0, // PAR_EL1
    0xc510, // MAIR_EL1
    0xc518, // AMAIR_EL1
    0xc600, // VBAR_EL1
    0xc681, // CONTEXTIDR_EL1
    0xc684, // TPIDR_EL1
    0xc687, // SCXTNUM_EL1
    0xc708, // CNTKCTL_EL1
    0xd000, // CSSELR_EL1
    0xde82, // TPIDR_EL0
    0xde83, // TPIDRRO_EL0
    0xde85, // TPIDR2_EL0
    0xde87, // SCXTNUM_EL0
    0x8010, // MDCCINT_EL1
    0x8012, // MDSCR_EL1
    0xdf1a, // CNTV_CVAL_EL0
    0xdf19, // CNTV_CTL_EL0
];

/// Registres ICC du GIC (interface CPU) : PMR, BPR0/1, AP0R0, AP1R0, CTLR, IGRPEN0/1.
const ICC_REGS: &[u16] = &[
    0xc230, 0xc643, 0xc644, 0xc648, 0xc663, 0xc664, 0xc666, 0xc667,
];

/// État complet d'un vCPU.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct VcpuState {
    pub x: [u64; 31],
    pub pc: u64,
    pub fpcr: u64,
    pub fpsr: u64,
    pub cpsr: u64,
    pub q: [[u8; 16]; 32],
    pub sys: Vec<(u16, u64)>,
    pub vtimer_offset: u64,
    pub vtimer_masked: bool,
    /// Compteur virtuel (CNTVCT) lu à la sauvegarde.
    pub cntvct: u64,
    pub icc: Vec<(u16, u64)>,
}

impl VcpuState {
    pub fn write(&self, w: &mut crate::snap::SnapWriter) {
        for v in &self.x {
            w.u64(*v);
        }
        for v in [self.pc, self.fpcr, self.fpsr, self.cpsr] {
            w.u64(v);
        }
        for q in &self.q {
            w.raw(q);
        }
        w.u32(self.sys.len() as u32);
        for (r, v) in &self.sys {
            w.u16(*r);
            w.u64(*v);
        }
        w.u64(self.vtimer_offset);
        w.bool(self.vtimer_masked);
        w.u64(self.cntvct);
        w.u32(self.icc.len() as u32);
        for (r, v) in &self.icc {
            w.u16(*r);
            w.u64(*v);
        }
    }

    pub fn read(r: &mut crate::snap::SnapReader) -> crate::snap::SnapResult<Self> {
        let mut st = Self::default();
        for v in &mut st.x {
            *v = r.u64()?;
        }
        st.pc = r.u64()?;
        st.fpcr = r.u64()?;
        st.fpsr = r.u64()?;
        st.cpsr = r.u64()?;
        for q in &mut st.q {
            r.raw_into(q)?;
        }
        let n = r.u32()? as usize;
        for _ in 0..n.min(1024) {
            st.sys.push((r.u16()?, r.u64()?));
        }
        st.vtimer_offset = r.u64()?;
        st.vtimer_masked = r.bool()?;
        st.cntvct = r.u64()?;
        let n = r.u32()? as usize;
        for _ in 0..n.min(64) {
            st.icc.push((r.u16()?, r.u64()?));
        }
        Ok(st)
    }
}

/// État du GIC pour un instantané (octets opaques du framework).
pub fn gic_save_state() -> Result<Vec<u8>, HvError> {
    // SAFETY: l'objet d'état est créé, lu puis libéré ici ; le tampon a la taille annoncée.
    unsafe {
        let st = hv_gic_state_create();
        if st.is_null() {
            return Err(HvError {
                what: "hv_gic_state_create",
                code: 0xfae9_4001_u32 as i32,
            });
        }
        let mut size = 0usize;
        let r = check(
            hv_gic_state_get_size(st, &mut size),
            "hv_gic_state_get_size",
        )
        .and_then(|()| {
            let mut buf = vec![0u8; size];
            check(
                hv_gic_state_get_data(st, buf.as_mut_ptr().cast()),
                "hv_gic_state_get_data",
            )
            .map(|()| buf)
        });
        os_release(st);
        r
    }
}

/// Restaure le GIC (après la création des vCPU, avant leur première exécution).
pub fn gic_restore_state(data: &[u8]) -> Result<(), HvError> {
    // SAFETY: tampon valide de `len` octets, copié par le framework.
    check(
        unsafe { hv_gic_set_state(data.as_ptr().cast(), data.len()) },
        "hv_gic_set_state",
    )
}

/// Compteur de temps hôte (`mach_absolute_time`) et sa période : `(ticks, numer, denom)`.
pub fn host_ticks() -> u64 {
    // SAFETY: appel sans argument.
    unsafe { mach_absolute_time() }
}

/// Décalage qui fait repartir le compteur virtuel des vCPU `saved` de la valeur enregistrée, plus
/// `advance`. Unique : les compteurs des vCPU doivent rester égaux au tic près. Un vCPU en retard
/// sur les autres donne à Linux (vDSO) une durée négative, lue comme un bond de plusieurs siècles :
/// `systemd` tue alors ses services.
pub fn common_vtimer_offset<'a>(saved: impl Iterator<Item = &'a VcpuState>, advance: u64) -> u64 {
    // Lus l'un après l'autre à l'enregistrement : le dernier lu fait foi.
    let target = saved.map(|s| s.cntvct).max().unwrap_or(0);
    // SAFETY: appel sans argument.
    unsafe { mach_absolute_time() }.wrapping_sub(target.wrapping_add(advance))
}

/// Convertit des nanosecondes en ticks du compteur hôte (= du compteur virtuel de l'invité).
pub fn ns_to_ticks(ns: u128) -> u64 {
    let mut tb = [0u32; 2];
    // SAFETY: pointeur vers un tableau local de deux u32 (mach_timebase_info_data_t).
    unsafe { mach_timebase_info(&mut tb) };
    let (numer, denom) = (u128::from(tb[0].max(1)), u128::from(tb[1].max(1)));
    (ns * denom / numer) as u64
}

/// Force la sortie de `hv_vcpu_run` pour ces vCPU (utilisable depuis n'importe quel thread).
pub fn vcpus_exit(ids: &[u64]) {
    if ids.is_empty() {
        return;
    }
    let mut v = ids.to_vec();
    // SAFETY: tableau valide de `len` identifiants.
    unsafe { hv_vcpus_exit(v.as_mut_ptr(), v.len() as u32) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snap::{SnapReader, SnapWriter};

    #[test]
    fn etat_de_vcpu_aller_retour_serialisation() {
        let mut st = VcpuState::default();
        for (i, x) in st.x.iter_mut().enumerate() {
            *x = 0x1000 + i as u64;
        }
        st.pc = 0xffff_8000_1234_5678;
        st.cpsr = 0x3c5;
        st.fpcr = 0x0100_0000;
        st.q[7] = [7; 16];
        st.q[31][15] = 0xaa;
        st.sys = vec![(0xc080, 0x30d0_0800), (0xdf1a, 42), (0xe208, u64::MAX)];
        st.vtimer_offset = 99;
        st.vtimer_masked = true;
        st.cntvct = 123_456_789;
        st.icc = vec![(0xc230, 0xf8), (0xc664, 2)];
        let mut w = SnapWriter::new();
        st.write(&mut w);
        let bytes = w.into_bytes();
        let mut r = SnapReader::new(&bytes);
        let back = VcpuState::read(&mut r).unwrap();
        r.finish("vcpu").unwrap();
        assert_eq!(back, st);
        // Tronqué : refus net, pas de panique.
        assert!(VcpuState::read(&mut SnapReader::new(&bytes[..bytes.len() - 3])).is_err());
    }
}
