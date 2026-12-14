//! Liaison FFI minimale avec Hypervisor.framework (Apple Silicon, GICv3 : macOS 15 et plus).
//!
//! Les déclarations suivent les en-têtes du SDK (`Hypervisor/hv_*.h`). Tout `unsafe` du crate qui
//! touche au framework est ici ; le reste du VMM n'utilise que les enveloppes sûres.

use std::ffi::c_void;
use std::fmt;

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
pub const SYS_ID_AA64PFR0_EL1: u16 = 0xc020;
pub const SYS_ID_AA64PFR1_EL1: u16 = 0xc021;
pub const SYS_ID_AA64DFR0_EL1: u16 = 0xc028;
pub const SYS_ID_AA64ISAR0_EL1: u16 = 0xc030;
pub const SYS_ID_AA64ISAR1_EL1: u16 = 0xc031;
pub const SYS_ID_AA64MMFR0_EL1: u16 = 0xc038;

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

impl HvVm {
    /// Crée la VM avec un espace d'adresses physiques de `ipa_bits` bits.
    pub fn create(ipa_bits: u32) -> Result<Self, HvError> {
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

/// Force la sortie de `hv_vcpu_run` pour ces vCPU (utilisable depuis n'importe quel thread).
pub fn vcpus_exit(ids: &[u64]) {
    if ids.is_empty() {
        return;
    }
    let mut v = ids.to_vec();
    // SAFETY: tableau valide de `len` identifiants.
    unsafe { hv_vcpus_exit(v.as_mut_ptr(), v.len() as u32) };
}
