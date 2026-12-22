//! Liaison avec `libtpms` 0.10 (TPM 2.0, statique, compilée par `cargo xtask tpm`) : les mêmes
//! appels que swtpm (`tpmlib.c`) et les mêmes rappels de stockage (`swtpm_nvstore*.c`), pour que
//! l'état lu et écrit soit celui de swtpm.
//!
//! C'est le seul module avec du code non sûr (appels de la bibliothèque C). Règles :
//! - un seul `LibTpms` par processus (libtpms a un état global) ;
//! - les rappels C ne paniquent jamais (tout est dans `catch_unwind`) ;
//! - les tampons rendus par libtpms (`malloc`) sont copiés puis libérés ici ;
//! - le tampon de réponse de `TPMLIB_Process` est réutilisé d'un appel à l'autre, comme swtpm.

use std::ffi::{c_char, c_int, CStr};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;

use crate::consts::*;
use crate::engine::{Engine, StateKind};
use crate::nvstore::{valid_name, NvDir};

const TPMLIB_TPM_VERSION_2: c_int = 1;
const TPMLIB_STATE_PERMANENT: c_int = 1 << 0;
const TPMLIB_STATE_VOLATILE: c_int = 1 << 1;
const TPMLIB_STATE_SAVE_STATE: c_int = 1 << 2;

#[repr(C)]
struct Callbacks {
    size_of_struct: c_int,
    nvram_init: Option<extern "C" fn() -> u32>,
    nvram_loaddata: Option<extern "C" fn(*mut *mut u8, *mut u32, u32, *const c_char) -> u32>,
    nvram_storedata: Option<extern "C" fn(*const u8, u32, u32, *const c_char) -> u32>,
    nvram_deletename: Option<extern "C" fn(u32, *const c_char, u8) -> u32>,
    io_init: Option<extern "C" fn() -> u32>,
    io_getlocality: Option<extern "C" fn(*mut u32, u32) -> u32>,
    io_getphysicalpresence: Option<extern "C" fn(*mut u8, u32) -> u32>,
}

extern "C" {
    fn TPMLIB_GetVersion() -> u32;
    fn TPMLIB_ChooseTPMVersion(v: c_int) -> u32;
    fn TPMLIB_RegisterCallbacks(cb: *mut Callbacks) -> u32;
    fn TPMLIB_MainInit() -> u32;
    fn TPMLIB_Terminate();
    fn TPMLIB_Process(
        resp: *mut *mut u8,
        size: *mut u32,
        total: *mut u32,
        cmd: *mut u8,
        cmd_size: u32,
    ) -> u32;
    fn TPMLIB_VolatileAll_Store(buf: *mut *mut u8, len: *mut u32) -> u32;
    fn TPMLIB_CancelCommand() -> u32;
    fn TPMLIB_SetBufferSize(wanted: u32, min: *mut u32, max: *mut u32) -> u32;
    fn TPMLIB_SetState(st: c_int, buf: *const u8, len: u32) -> u32;
    fn TPM_IO_TpmEstablished_Get(bit: *mut u8) -> u32;
    fn TPM_IO_TpmEstablished_Reset() -> u32;
}

/// Version de libtpms liée (« 0.10.3 »).
pub fn version() -> String {
    // SAFETY: fonction pure de libtpms, sans argument.
    let v = unsafe { TPMLIB_GetVersion() };
    format!("{}.{}.{}", (v >> 16) & 0xff, (v >> 8) & 0xff, v & 0xff)
}

// ----- rappels de stockage et d'E/S ------------------------------------------------------------

/// Dossier d'état vu par les rappels (libtpms n'a pas de pointeur de contexte).
static NV: Mutex<Option<NvDir>> = Mutex::new(None);
static LOCALITY: AtomicU32 = AtomicU32::new(0);
static CLAIMED: AtomicBool = AtomicBool::new(false);

fn with_nv<T>(f: impl FnOnce(&NvDir) -> T) -> Option<T> {
    let g = NV.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref().map(f)
}

fn name_of<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: libtpms passe un nom C terminé par zéro, valide pendant l'appel.
    let s = unsafe { CStr::from_ptr(p) }.to_str().ok()?;
    valid_name(s).then_some(s)
}

fn guarded(f: impl FnOnce() -> u32) -> u32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(TPM_FAIL)
}

extern "C" fn cb_nvram_init() -> u32 {
    if with_nv(|_| ()).is_some() {
        TPM_SUCCESS
    } else {
        TPM_FAIL
    }
}

extern "C" fn cb_loaddata(
    data: *mut *mut u8,
    length: *mut u32,
    _tpm: u32,
    name: *const c_char,
) -> u32 {
    guarded(|| {
        if data.is_null() || length.is_null() {
            return TPM_FAIL;
        }
        // SAFETY: pointeurs de sortie fournis par libtpms, vérifiés non nuls.
        unsafe {
            *data = std::ptr::null_mut();
            *length = 0;
        }
        let Some(name) = name_of(name) else {
            return TPM_FAIL;
        };
        let Some(r) = with_nv(|nv| nv.load(name)) else {
            return TPM_FAIL;
        };
        let bytes = match r {
            Ok(b) => b,
            Err(rc) => return rc,
        };
        if bytes.is_empty() {
            return TPM_SUCCESS;
        }
        // SAFETY: malloc d'un tampon que libtpms libérera avec free(), copie de `bytes`.
        unsafe {
            let p = libc::malloc(bytes.len()) as *mut u8;
            if p.is_null() {
                return TPM_FAIL;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            *data = p;
            *length = bytes.len() as u32;
        }
        TPM_SUCCESS
    })
}

extern "C" fn cb_storedata(data: *const u8, length: u32, _tpm: u32, name: *const c_char) -> u32 {
    guarded(|| {
        let Some(name) = name_of(name) else {
            return TPM_FAIL;
        };
        let slice: &[u8] = if length == 0 || data.is_null() {
            &[]
        } else {
            // SAFETY: libtpms garantit `length` octets valides à `data` pendant l'appel.
            unsafe { std::slice::from_raw_parts(data, length as usize) }
        };
        with_nv(|nv| nv.store(name, slice)).map_or(TPM_FAIL, |r| r.err().unwrap_or(TPM_SUCCESS))
    })
}

extern "C" fn cb_deletename(_tpm: u32, name: *const c_char, must_exist: u8) -> u32 {
    guarded(|| {
        let Some(name) = name_of(name) else {
            return TPM_FAIL;
        };
        with_nv(|nv| nv.delete(name, must_exist != 0))
            .map_or(TPM_FAIL, |r| r.err().unwrap_or(TPM_SUCCESS))
    })
}

extern "C" fn cb_io_init() -> u32 {
    TPM_SUCCESS
}

extern "C" fn cb_getlocality(loc: *mut u32, _tpm: u32) -> u32 {
    if loc.is_null() {
        return TPM_FAIL;
    }
    // SAFETY: pointeur de sortie fourni par libtpms, non nul.
    unsafe { *loc = LOCALITY.load(Ordering::SeqCst) };
    TPM_SUCCESS
}

// ----- le moteur ------------------------------------------------------------------------------

/// TPM 2.0 de libtpms.
pub struct LibTpms {
    nv: NvDir,
    rbuf: *mut u8,
    rlen: u32,
    rtotal: u32,
}

// SAFETY: le pointeur de réponse n'est utilisé que par le fil du démon qui possède le moteur.
unsafe impl Send for LibTpms {}

impl LibTpms {
    /// Choisit TPM 2.0 et enregistre les rappels (`tpmlib_choose_tpm_version` et
    /// `tpmlib_register_callbacks`). Une seule instance par processus.
    pub fn new(nv: NvDir) -> Result<Self, String> {
        if CLAIMED.swap(true, Ordering::SeqCst) {
            return Err("libtpms est déjà utilisée dans ce processus".into());
        }
        *NV.lock().unwrap_or_else(|e| e.into_inner()) = Some(nv.clone());
        LOCALITY.store(0, Ordering::SeqCst);
        // libtpms garde ce pointeur : la structure doit vivre autant que le processus.
        static CALLBACKS: Mutex<Option<Box<Callbacks>>> = Mutex::new(None);
        let mut cb = Box::new(Callbacks {
            size_of_struct: std::mem::size_of::<Callbacks>() as c_int,
            nvram_init: Some(cb_nvram_init),
            nvram_loaddata: Some(cb_loaddata),
            nvram_storedata: Some(cb_storedata),
            nvram_deletename: Some(cb_deletename),
            io_init: Some(cb_io_init),
            io_getlocality: Some(cb_getlocality),
            io_getphysicalpresence: None,
        });
        // SAFETY: appels d'initialisation de libtpms ; `cb` est valide (et conservé ci-dessous).
        let rc = unsafe {
            let rc = TPMLIB_ChooseTPMVersion(TPMLIB_TPM_VERSION_2);
            if rc != TPM_SUCCESS {
                rc
            } else {
                TPMLIB_RegisterCallbacks(&mut *cb)
            }
        };
        *CALLBACKS.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
        if rc != TPM_SUCCESS {
            return Err(format!("libtpms : initialisation refusée (code {rc:#x})"));
        }
        Ok(Self {
            nv,
            rbuf: std::ptr::null_mut(),
            rlen: 0,
            rtotal: 0,
        })
    }
}

impl Drop for LibTpms {
    fn drop(&mut self) {
        if !self.rbuf.is_null() {
            // SAFETY: tampon alloué par libtpms (malloc/realloc), libéré une seule fois.
            unsafe { libc::free(self.rbuf.cast()) };
            self.rbuf = std::ptr::null_mut();
        }
        *NV.lock().unwrap_or_else(|e| e.into_inner()) = None;
        CLAIMED.store(false, Ordering::SeqCst);
    }
}

impl Engine for LibTpms {
    fn start(&mut self) -> u32 {
        // SAFETY: libtpms est initialisée (`new`) ; appelée depuis le seul fil du démon.
        unsafe { TPMLIB_MainInit() }
    }

    fn terminate(&mut self) {
        // SAFETY: idem ; sans effet si le TPM n'est pas démarré.
        unsafe { TPMLIB_Terminate() }
    }

    fn process(&mut self, cmd: &[u8]) -> Result<Vec<u8>, u32> {
        let mut c = cmd.to_vec();
        let Ok(len) = u32::try_from(c.len()) else {
            return Err(TPM_SIZE);
        };
        self.rlen = 0;
        // SAFETY: `c` vit pendant l'appel ; `rbuf/rlen/rtotal` sont les champs que libtpms
        // alloue et agrandit (realloc) pour la réponse.
        let rc = unsafe {
            TPMLIB_Process(
                &mut self.rbuf,
                &mut self.rlen,
                &mut self.rtotal,
                c.as_mut_ptr(),
                len,
            )
        };
        if rc != TPM_SUCCESS {
            return Err(rc);
        }
        if self.rbuf.is_null() || self.rlen > self.rtotal {
            return Err(TPM_FAIL);
        }
        // SAFETY: libtpms annonce `rlen` octets valides dans `rbuf` (vérifié ≤ rtotal).
        Ok(unsafe { std::slice::from_raw_parts(self.rbuf, self.rlen as usize) }.to_vec())
    }

    fn cancel(&mut self) -> u32 {
        // SAFETY: appel sans argument.
        unsafe { TPMLIB_CancelCommand() }
    }

    fn set_buffer_size(&mut self, wanted: u32) -> (u32, u32, u32) {
        let (mut min, mut max) = (0u32, 0u32);
        // SAFETY: deux sorties locales valides.
        let size = unsafe { TPMLIB_SetBufferSize(wanted, &mut min, &mut max) };
        (size, min, max)
    }

    fn established(&mut self) -> Result<bool, u32> {
        let mut bit = 0u8;
        // SAFETY: une sortie locale valide.
        let rc = unsafe { TPM_IO_TpmEstablished_Get(&mut bit) };
        if rc == TPM_SUCCESS {
            Ok(bit != 0)
        } else {
            Err(rc)
        }
    }

    fn reset_established(&mut self) -> u32 {
        // SAFETY: appel sans argument.
        unsafe { TPM_IO_TpmEstablished_Reset() }
    }

    fn set_locality(&mut self, loc: u8) {
        LOCALITY.store(u32::from(loc), Ordering::SeqCst);
    }

    fn store_volatile(&mut self) -> u32 {
        let mut buf: *mut u8 = std::ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: sorties locales ; libtpms rend un tampon `malloc` de `len` octets.
        let rc = unsafe { TPMLIB_VolatileAll_Store(&mut buf, &mut len) };
        if rc != TPM_SUCCESS {
            if !buf.is_null() {
                // SAFETY: tampon de libtpms, libéré une fois.
                unsafe { libc::free(buf.cast()) };
            }
            return rc;
        }
        let data = if buf.is_null() || len == 0 {
            Vec::new()
        } else {
            // SAFETY: `len` octets valides à `buf`.
            unsafe { std::slice::from_raw_parts(buf, len as usize) }.to_vec()
        };
        if !buf.is_null() {
            // SAFETY: tampon de libtpms, libéré une fois.
            unsafe { libc::free(buf.cast()) };
        }
        self.nv
            .store(NAME_VOLATILE, &data)
            .err()
            .unwrap_or(TPM_SUCCESS)
    }

    fn set_state(&mut self, kind: StateKind, data: &[u8]) -> u32 {
        let st = match kind {
            StateKind::Permanent => TPMLIB_STATE_PERMANENT,
            StateKind::Volatile => TPMLIB_STATE_VOLATILE,
            StateKind::SaveState => TPMLIB_STATE_SAVE_STATE,
        };
        let Ok(len) = u32::try_from(data.len()) else {
            return TPM_SIZE;
        };
        let p = if data.is_empty() {
            std::ptr::null()
        } else {
            data.as_ptr()
        };
        // SAFETY: `p` désigne `len` octets valides (ou nul avec longueur 0) ; libtpms copie.
        unsafe { TPMLIB_SetState(st, p, if p.is_null() { 0 } else { len }) }
    }
}
