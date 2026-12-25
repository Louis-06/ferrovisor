//! vmnet.framework appelé directement depuis Rust (étape 19i : remplace `csrc/shim.c`).
//!
//! Même comportement que l'ancien shim : mêmes paramètres vmnet (mode, interface, plage
//! d'adresses), mêmes codes d'erreur (`-1` ressources, `-2` délai dépassé, `-3` démarrage refusé
//! tout de suite, sinon le code `vmnet_return_t`), même tube de réveil pour les événements de
//! paquets, même arrêt (`vmnet_stop_interface`, 5 s d'attente). Les appels à vmnet passent par le
//! trait [`Api`] : le vrai ([`RealApi`]) appelle le système, les tests en fournissent un faux qui
//! rappelle les blocs depuis un autre fil, comme le fait vmnet.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Mutex};

use crate::blocks::{state_of, Block, Queue, Semaphore};

/// `VMNET_SUCCESS`.
pub const VMNET_SUCCESS: i32 = 1000;
/// `VMNET_INVALID_ARGUMENT`.
pub const VMNET_INVALID_ARGUMENT: i32 = 1003;
const VMNET_HOST_MODE: u64 = 1000;
const VMNET_BRIDGED_MODE: u64 = 1002;
/// `VMNET_INTERFACE_PACKETS_AVAILABLE`.
const PACKETS_AVAILABLE: u32 = 1;
/// Codes propres à l'assistant (hors `vmnet_return_t`).
pub const ERR_RESOURCES: i32 = -1;
pub const ERR_TIMEOUT: i32 = -2;
pub const ERR_REFUSED: i32 = -3;
/// Longueur maximale (octets, sans le zéro final) des textes recopiés depuis vmnet.
const STR_MAX: usize = 63;
const STOP_WAIT_SECS: u64 = 5;

#[repr(C)]
pub struct IoVec {
    pub base: *mut c_void,
    pub len: usize,
}

/// `struct vmpktdesc`.
#[repr(C)]
pub struct PktDesc {
    pub size: usize,
    pub iov: *mut IoVec,
    pub iovcnt: u32,
    pub flags: u32,
}

#[link(name = "vmnet", kind = "framework")]
extern "C" {
    static vmnet_operation_mode_key: *const c_char;
    static vmnet_shared_interface_name_key: *const c_char;
    static vmnet_start_address_key: *const c_char;
    static vmnet_end_address_key: *const c_char;
    static vmnet_subnet_mask_key: *const c_char;
    static vmnet_mac_address_key: *const c_char;
    static vmnet_mtu_key: *const c_char;
    static vmnet_max_packet_size_key: *const c_char;

    fn vmnet_start_interface(
        desc: *mut c_void,
        queue: *mut c_void,
        handler: *mut c_void,
    ) -> *mut c_void;
    fn vmnet_interface_set_event_callback(
        ifc: *mut c_void,
        mask: u32,
        queue: *mut c_void,
        block: *mut c_void,
    ) -> u32;
    fn vmnet_stop_interface(ifc: *mut c_void, queue: *mut c_void, handler: *mut c_void) -> u32;
    fn vmnet_read(ifc: *mut c_void, pkts: *mut PktDesc, cnt: *mut c_int) -> u32;
    fn vmnet_write(ifc: *mut c_void, pkts: *mut PktDesc, cnt: *mut c_int) -> u32;
}

// XPC fait partie de libSystem.
extern "C" {
    fn xpc_dictionary_create(
        keys: *const *const c_char,
        values: *mut *mut c_void,
        count: usize,
    ) -> *mut c_void;
    fn xpc_dictionary_set_uint64(dict: *mut c_void, key: *const c_char, value: u64);
    fn xpc_dictionary_set_string(dict: *mut c_void, key: *const c_char, value: *const c_char);
    fn xpc_dictionary_get_string(dict: *mut c_void, key: *const c_char) -> *const c_char;
    fn xpc_dictionary_get_uint64(dict: *mut c_void, key: *const c_char) -> u64;
    fn xpc_release(obj: *mut c_void);
}

/// Les appels à vmnet.framework (remplaçable dans les tests).
pub trait Api: Send + Sync {
    fn start_interface(
        &self,
        desc: *mut c_void,
        queue: *mut c_void,
        block: *mut c_void,
    ) -> *mut c_void;
    fn set_event_callback(&self, ifc: *mut c_void, queue: *mut c_void, block: *mut c_void) -> u32;
    fn stop_interface(&self, ifc: *mut c_void, queue: *mut c_void, block: *mut c_void) -> u32;
    fn read(&self, ifc: *mut c_void, pkts: *mut PktDesc, cnt: *mut c_int) -> u32;
    fn write(&self, ifc: *mut c_void, pkts: *mut PktDesc, cnt: *mut c_int) -> u32;
}

/// Le vrai vmnet.
pub struct RealApi;

// SAFETY (tout l'impl) : les pointeurs viennent de `Session`, qui les tient valides ; vmnet
// accepte les appels depuis n'importe quel fil. Ils sont seulement transmis à vmnet (jamais
// déréférencés ici), d'où l'exception à la règle de Clippy sur les pointeurs bruts.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
impl Api for RealApi {
    fn start_interface(&self, d: *mut c_void, q: *mut c_void, b: *mut c_void) -> *mut c_void {
        unsafe { vmnet_start_interface(d, q, b) }
    }
    fn set_event_callback(&self, i: *mut c_void, q: *mut c_void, b: *mut c_void) -> u32 {
        unsafe { vmnet_interface_set_event_callback(i, PACKETS_AVAILABLE, q, b) }
    }
    fn stop_interface(&self, i: *mut c_void, q: *mut c_void, b: *mut c_void) -> u32 {
        unsafe { vmnet_stop_interface(i, q, b) }
    }
    fn read(&self, i: *mut c_void, p: *mut PktDesc, c: *mut c_int) -> u32 {
        unsafe { vmnet_read(i, p, c) }
    }
    fn write(&self, i: *mut c_void, p: *mut PktDesc, c: *mut c_int) -> u32 {
        unsafe { vmnet_write(i, p, c) }
    }
}

/// Ce que l'on demande à vmnet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Pont sur l'interface du Mac.
    Bridged { iface: String },
    /// Hôte seul ; `range` = adresse de début, de fin, masque (sinon vmnet choisit).
    HostOnly {
        range: Option<(String, String, String)>,
    },
}

/// Ce que vmnet apprend à l'ouverture.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartInfo {
    pub mac: String,
    pub start: String,
    pub end: String,
    pub mask: String,
    pub mtu: u32,
    pub max_packet: u32,
}

/// Objet XPC libéré à la destruction.
struct Xpc(*mut c_void);

impl Drop for Xpc {
    fn drop(&mut self) {
        // SAFETY: référence créée par xpc_dictionary_create, rendue une seule fois.
        unsafe { xpc_release(self.0) };
    }
}

fn cstring(s: &str) -> Result<CString, i32> {
    CString::new(s).map_err(|_| VMNET_INVALID_ARGUMENT)
}

/// Le dictionnaire de description envoyé à `vmnet_start_interface`. Une chaîne qui contient un
/// zéro est refusée (`VMNET_INVALID_ARGUMENT`) sans rien appeler.
fn description(mode: &Mode) -> Result<Xpc, i32> {
    let iface = match mode {
        Mode::Bridged { iface } => Some(cstring(iface)?),
        Mode::HostOnly { .. } => None,
    };
    let range = match mode {
        Mode::HostOnly {
            range: Some((s, e, m)),
        } => Some((cstring(s)?, cstring(e)?, cstring(m)?)),
        _ => None,
    };
    // SAFETY: dictionnaire neuf et vide ; les clés vmnet sont des chaînes C statiques ; les
    // valeurs sont copiées par XPC, nos CString peuvent donc être libérées après.
    unsafe {
        let d = xpc_dictionary_create(std::ptr::null(), std::ptr::null_mut(), 0);
        if d.is_null() {
            return Err(ERR_RESOURCES);
        }
        let d = Xpc(d);
        let m = match mode {
            Mode::Bridged { .. } => VMNET_BRIDGED_MODE,
            Mode::HostOnly { .. } => VMNET_HOST_MODE,
        };
        xpc_dictionary_set_uint64(d.0, vmnet_operation_mode_key, m);
        if let Some(i) = &iface {
            xpc_dictionary_set_string(d.0, vmnet_shared_interface_name_key, i.as_ptr());
        }
        if let Some((s, e, m)) = &range {
            xpc_dictionary_set_string(d.0, vmnet_start_address_key, s.as_ptr());
            xpc_dictionary_set_string(d.0, vmnet_end_address_key, e.as_ptr());
            xpc_dictionary_set_string(d.0, vmnet_subnet_mask_key, m.as_ptr());
        }
        Ok(d)
    }
}

/// Texte d'une clé du dictionnaire, tronqué à 63 octets comme l'ancien shim ; vide si absent.
///
/// # Safety
/// `params` est un dictionnaire XPC valide ou nul.
unsafe fn get_str(params: *mut c_void, key: *const c_char) -> String {
    if params.is_null() {
        return String::new();
    }
    let s = xpc_dictionary_get_string(params, key);
    if s.is_null() {
        return String::new();
    }
    let b = CStr::from_ptr(s).to_bytes();
    String::from_utf8_lossy(&b[..b.len().min(STR_MAX)]).into_owned()
}

/// Lit les paramètres rendus par vmnet au démarrage.
///
/// # Safety
/// `params` est un dictionnaire XPC valide ou nul.
unsafe fn parse_params(params: *mut c_void) -> StartInfo {
    if params.is_null() {
        return StartInfo::default();
    }
    StartInfo {
        mac: get_str(params, vmnet_mac_address_key),
        start: get_str(params, vmnet_start_address_key),
        end: get_str(params, vmnet_end_address_key),
        mask: get_str(params, vmnet_subnet_mask_key),
        mtu: xpc_dictionary_get_uint64(params, vmnet_mtu_key) as u32,
        max_packet: xpc_dictionary_get_uint64(params, vmnet_max_packet_size_key) as u32,
    }
}

/// Résultat du démarrage, sur le tas : si vmnet répond après le délai, le callback écrit encore
/// dans un état vivant (porté par le bloc), jamais dans une pile morte.
struct StartState {
    sem: Semaphore,
    result: Mutex<(i32, StartInfo)>,
}

unsafe extern "C" fn start_invoke(block: *const c_void, status: u32, params: *mut c_void) {
    let st: &StartState = state_of(block);
    let mut r = st.result.lock().unwrap_or_else(|e| e.into_inner());
    r.0 = status as i32;
    if status as i32 == VMNET_SUCCESS && !params.is_null() {
        r.1 = parse_params(params);
    }
    drop(r);
    st.sem.signal();
}

/// Tube de réveil : écrit par le callback d'événements, lu par le fil de relais.
struct Wake {
    w: Mutex<Option<OwnedFd>>,
}

unsafe extern "C" fn event_invoke(block: *const c_void, _ev: u32, _info: *mut c_void) {
    let w: &Wake = state_of(block);
    if let Some(fd) = w.w.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        // Tube non bloquant : s'il est plein, un réveil est déjà en attente.
        let b = 1u8;
        // SAFETY: descripteur ouvert (tenu sous le verrou), un octet lu depuis la pile.
        let _ = libc::write(fd.as_raw_fd(), (&b as *const u8).cast(), 1);
    }
}

unsafe extern "C" fn stop_invoke(block: *const c_void, _status: u32) {
    let s: &Semaphore = state_of(block);
    s.signal();
}

fn pipe_nonblocking() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut p = [0 as c_int; 2];
    // SAFETY: tableau de deux entiers ; les descripteurs sont aussitôt possédés.
    unsafe {
        if libc::pipe(p.as_mut_ptr()) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let (r, w) = (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1]));
        for fd in [r.as_raw_fd(), w.as_raw_fd()] {
            libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK);
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        Ok((r, w))
    }
}

/// Une interface vmnet démarrée (l'ancien `fvv_t`).
pub struct Session {
    api: Arc<dyn Api>,
    ifc: *mut c_void,
    queue: Queue,
    wake_r: OwnedFd,
    wake: Arc<Wake>,
}

// SAFETY: l'objet n'est utilisé que par un fil à la fois (le fil de relais) ; vmnet accepte les
// appels depuis n'importe quel fil.
unsafe impl Send for Session {}

impl Session {
    /// Ouvre l'interface avec le vrai vmnet.
    pub fn open(mode: &Mode, timeout_s: u64) -> Result<(Session, StartInfo), i32> {
        Self::open_with(Arc::new(RealApi), mode, timeout_s)
    }

    /// Erreur : le code `vmnet_return_t`, ou `-1` (ressources), `-2` (délai dépassé), `-3`
    /// (démarrage refusé immédiatement).
    pub fn open_with(
        api: Arc<dyn Api>,
        mode: &Mode,
        timeout_s: u64,
    ) -> Result<(Session, StartInfo), i32> {
        let (wake_r, wake_w) = pipe_nonblocking().map_err(|_| ERR_RESOURCES)?;
        let queue = Queue::serial(c"io.github.ferrovisor.net-helper.vmnet");
        if queue.as_ptr().is_null() {
            return Err(ERR_RESOURCES);
        }
        let desc = description(mode)?;
        let state = Arc::new(StartState {
            sem: Semaphore::new(),
            result: Mutex::new((VMNET_FAILURE, StartInfo::default())),
        });
        let block = Block::new(state.clone(), start_invoke as *const c_void);
        let ifc = api.start_interface(desc.0, queue.as_ptr(), block.as_ptr());
        drop(block);
        if ifc.is_null() {
            return Err(ERR_REFUSED);
        }
        if !state.sem.wait(timeout_s) {
            // vmnet peut encore répondre et utilise ces objets : un fil les garde et referme
            // l'interface si elle finit par s'ouvrir.
            // Sans fil disponible, rien n'est libéré : vmnet s'en sert peut-être encore.
            let late = std::mem::ManuallyDrop::new(Late {
                api,
                ifc,
                queue,
                _desc: desc,
                state,
            });
            let _ = std::thread::Builder::new()
                .name("vmnet-tardif".into())
                .spawn(move || std::mem::ManuallyDrop::into_inner(late).close_when_started());
            return Err(ERR_TIMEOUT);
        }
        let (status, info) = {
            let r = state.result.lock().unwrap_or_else(|e| e.into_inner());
            (r.0, r.1.clone())
        };
        drop(desc);
        if status != VMNET_SUCCESS {
            return Err(status);
        }
        let wake = Arc::new(Wake {
            w: Mutex::new(Some(wake_w)),
        });
        let ev = Block::new(wake.clone(), event_invoke as *const c_void);
        let _ = api.set_event_callback(ifc, queue.as_ptr(), ev.as_ptr());
        drop(ev);
        Ok((
            Session {
                api,
                ifc,
                queue,
                wake_r,
                wake,
            },
            info,
        ))
    }

    /// Descripteur lisible quand des paquets sont peut-être disponibles.
    pub fn wake_fd(&self) -> RawFd {
        self.wake_r.as_raw_fd()
    }

    /// Vide le tube de réveil.
    pub fn drain(&self) {
        let mut b = [0u8; 256];
        loop {
            // SAFETY: tampon local de 256 octets, descripteur ouvert.
            let n = unsafe { libc::read(self.wake_r.as_raw_fd(), b.as_mut_ptr().cast(), b.len()) };
            if n <= 0 {
                break;
            }
        }
    }

    /// `Ok(Some(n))` : une trame de `n` octets ; `Ok(None)` : rien à lire ; `Err(code)` : code vmnet.
    pub fn read(&self, buf: &mut [u8]) -> Result<Option<usize>, i32> {
        let mut iov = IoVec {
            base: buf.as_mut_ptr().cast(),
            len: buf.len(),
        };
        let mut pd = PktDesc {
            size: buf.len(),
            iov: &mut iov,
            iovcnt: 1,
            flags: 0,
        };
        let mut cnt: c_int = 1;
        let r = self.api.read(self.ifc, &mut pd, &mut cnt) as i32;
        if r != VMNET_SUCCESS {
            return Err(r);
        }
        Ok((cnt >= 1).then_some(pd.size.min(buf.len())))
    }

    /// `Ok(true)` : trame écrite ; `Ok(false)` : refusée ; `Err(code)` : code vmnet.
    pub fn write(&self, frame: &[u8]) -> Result<bool, i32> {
        let mut iov = IoVec {
            base: frame.as_ptr() as *mut c_void,
            len: frame.len(),
        };
        let mut pd = PktDesc {
            size: frame.len(),
            iov: &mut iov,
            iovcnt: 1,
            flags: 0,
        };
        let mut cnt: c_int = 1;
        let r = self.api.write(self.ifc, &mut pd, &mut cnt) as i32;
        if r != VMNET_SUCCESS {
            return Err(r);
        }
        Ok(cnt >= 1)
    }
}

/// Démarrage abandonné après le délai.
struct Late<D> {
    api: Arc<dyn Api>,
    ifc: *mut c_void,
    queue: Queue,
    _desc: D,
    state: Arc<StartState>,
}

// SAFETY: déplacé une fois vers le fil qui l'attend, seul à s'en servir ensuite ; vmnet accepte les
// appels depuis n'importe quel fil.
unsafe impl<D> Send for Late<D> {}

impl<D> Late<D> {
    fn close_when_started(self) {
        while !self.state.sem.wait(3600) {}
        let status = self
            .state
            .result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0;
        if status == VMNET_SUCCESS {
            stop(&*self.api, self.ifc, &self.queue);
        }
    }
}

/// Arrêt de l'interface, avec 5 s d'attente au plus. Les événements en attente sont sur la même file
/// série : ils sont passés avant que le bloc d'arrêt ne s'exécute.
fn stop(api: &dyn Api, ifc: *mut c_void, queue: &Queue) {
    let sem = Arc::new(Semaphore::new());
    let block = Block::new(sem.clone(), stop_invoke as *const c_void);
    let r = api.stop_interface(ifc, queue.as_ptr(), block.as_ptr()) as i32;
    drop(block);
    if r == VMNET_SUCCESS {
        sem.wait(STOP_WAIT_SECS);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        stop(&*self.api, self.ifc, &self.queue);
        // Plus aucun callback n'écrira dans le tube : on ferme le côté écriture ; `wake_r` et la
        // file sont fermés par leurs propres Drop.
        self.wake.w.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

/// `VMNET_FAILURE`.
const VMNET_FAILURE: i32 = 1001;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    extern "C" {
        fn _Block_copy(block: *const c_void) -> *mut c_void;
        fn _Block_release(block: *const c_void);
    }

    // --- dictionnaires XPC -------------------------------------------------------------------

    fn dict_str(d: &Xpc, key: *const c_char) -> Option<String> {
        // SAFETY: dictionnaire valide, clé statique.
        unsafe {
            let s = xpc_dictionary_get_string(d.0, key);
            (!s.is_null()).then(|| CStr::from_ptr(s).to_string_lossy().into_owned())
        }
    }

    fn dict_u64(d: &Xpc, key: *const c_char) -> u64 {
        // SAFETY: idem.
        unsafe { xpc_dictionary_get_uint64(d.0, key) }
    }

    #[test]
    fn cles_vmnet_attendues() {
        // SAFETY: lecture des variables exportées par vmnet.
        let keys = unsafe {
            [
                vmnet_operation_mode_key,
                vmnet_shared_interface_name_key,
                vmnet_start_address_key,
                vmnet_end_address_key,
                vmnet_subnet_mask_key,
                vmnet_mac_address_key,
                vmnet_mtu_key,
                vmnet_max_packet_size_key,
            ]
        };
        let txt: Vec<String> = keys
            .iter()
            .map(|k| unsafe { CStr::from_ptr(*k) }.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            txt,
            [
                "vmnet_operation_mode",
                "vmnet_shared_interface_name",
                "vmnet_start_address",
                "vmnet_end_address",
                "vmnet_subnet_mask",
                "vmnet_mac_address",
                "vmnet_mtu",
                "vmnet_max_packet_size"
            ]
        );
    }

    #[test]
    fn description_pont() {
        let d = description(&Mode::Bridged {
            iface: "en7".into(),
        })
        .unwrap();
        // SAFETY: lecture des clés statiques.
        unsafe {
            assert_eq!(dict_u64(&d, vmnet_operation_mode_key), 1002);
            assert_eq!(
                dict_str(&d, vmnet_shared_interface_name_key).as_deref(),
                Some("en7")
            );
            assert_eq!(dict_str(&d, vmnet_start_address_key), None);
            assert_eq!(dict_str(&d, vmnet_end_address_key), None);
            assert_eq!(dict_str(&d, vmnet_subnet_mask_key), None);
        }
    }

    #[test]
    fn description_hote_seul_avec_et_sans_plage() {
        let avec = description(&Mode::HostOnly {
            range: Some((
                "192.0.2.1".into(),
                "192.0.2.254".into(),
                "255.255.255.0".into(),
            )),
        })
        .unwrap();
        // SAFETY: lecture des clés statiques.
        unsafe {
            assert_eq!(dict_u64(&avec, vmnet_operation_mode_key), 1000);
            assert_eq!(
                dict_str(&avec, vmnet_start_address_key).as_deref(),
                Some("192.0.2.1")
            );
            assert_eq!(
                dict_str(&avec, vmnet_end_address_key).as_deref(),
                Some("192.0.2.254")
            );
            assert_eq!(
                dict_str(&avec, vmnet_subnet_mask_key).as_deref(),
                Some("255.255.255.0")
            );
            assert_eq!(dict_str(&avec, vmnet_shared_interface_name_key), None);
            let sans = description(&Mode::HostOnly { range: None }).unwrap();
            assert_eq!(dict_u64(&sans, vmnet_operation_mode_key), 1000);
            assert_eq!(dict_str(&sans, vmnet_start_address_key), None);
        }
    }

    #[test]
    fn chaine_avec_zero_refusee() {
        let e = description(&Mode::Bridged {
            iface: "en\0".into(),
        })
        .err();
        assert_eq!(e, Some(VMNET_INVALID_ARGUMENT));
        let e = description(&Mode::HostOnly {
            range: Some(("1\0".into(), "2".into(), "3".into())),
        })
        .err();
        assert_eq!(e, Some(VMNET_INVALID_ARGUMENT));
    }

    fn fake_params(mac: &str, mtu: u64, max: u64) -> Xpc {
        // SAFETY: dictionnaire neuf, clés statiques, valeurs copiées.
        unsafe {
            let d = Xpc(xpc_dictionary_create(
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
            ));
            let mac = CString::new(mac).unwrap();
            xpc_dictionary_set_string(d.0, vmnet_mac_address_key, mac.as_ptr());
            let s = CString::new("192.0.2.1").unwrap();
            xpc_dictionary_set_string(d.0, vmnet_start_address_key, s.as_ptr());
            let e = CString::new("192.0.2.254").unwrap();
            xpc_dictionary_set_string(d.0, vmnet_end_address_key, e.as_ptr());
            let m = CString::new("255.255.255.0").unwrap();
            xpc_dictionary_set_string(d.0, vmnet_subnet_mask_key, m.as_ptr());
            xpc_dictionary_set_uint64(d.0, vmnet_mtu_key, mtu);
            xpc_dictionary_set_uint64(d.0, vmnet_max_packet_size_key, max);
            d
        }
    }

    #[test]
    fn parametres_lus() {
        let p = fake_params("02:00:00:00:00:01", 1500, 1518);
        // SAFETY: dictionnaire valide.
        let i = unsafe { parse_params(p.0) };
        assert_eq!(i.mac, "02:00:00:00:00:01");
        assert_eq!(
            (i.start.as_str(), i.end.as_str()),
            ("192.0.2.1", "192.0.2.254")
        );
        assert_eq!(i.mask, "255.255.255.0");
        assert_eq!((i.mtu, i.max_packet), (1500, 1518));
        // SAFETY: dictionnaire nul accepté.
        assert_eq!(
            unsafe { parse_params(std::ptr::null_mut()) },
            StartInfo::default()
        );
    }

    #[test]
    fn texte_tronque_a_63_octets() {
        let long = "a".repeat(100);
        let p = fake_params(&long, 0, 0);
        // SAFETY: dictionnaire valide.
        let i = unsafe { parse_params(p.0) };
        assert_eq!(i.mac.len(), 63);
        assert_eq!((i.mtu, i.max_packet), (0, 0));
    }

    // --- faux vmnet : rappelle les blocs depuis un autre fil ----------------------------------

    /// Appelle un bloc `void (^)(uint32_t, xpc_object_t)` comme vmnet : copie du bloc, appel
    /// depuis un autre fil, libération de la copie.
    fn call_later(block: *mut c_void, status: u32, params: Option<Xpc>, delay_ms: u64) {
        // SAFETY: le bloc est valide pendant l'appel ; la copie est ensuite à nous.
        let heap = unsafe { _Block_copy(block) } as usize;
        // Le fil d'appel rendra l'objet XPC lui-même, après le callback.
        let params = params.map(|p| {
            let raw = p.0 as usize;
            std::mem::forget(p);
            raw
        });
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            let heap = heap as *mut c_void;
            // SAFETY: la copie du runtime garde l'ABI des blocs : le champ `invoke` est la
            // fonction que nous y avons mise, d'une signature à deux arguments.
            unsafe {
                let invoke = *(heap as *const *const c_void).add(2);
                let f: unsafe extern "C" fn(*const c_void, u32, *mut c_void) =
                    std::mem::transmute(invoke);
                f(
                    heap,
                    status,
                    params.map_or(std::ptr::null_mut(), |p| p as *mut c_void),
                );
                if let Some(p) = params {
                    xpc_release(p as *mut c_void);
                }
                _Block_release(heap);
            }
        });
    }

    struct Fake {
        start_status: u32,
        start_delay_ms: u64,
        refuse: bool,
        /// Copie du bloc d'événements, rappelée par le test.
        event_block: Mutex<usize>,
        stopped: AtomicBool,
        stop_calls: AtomicUsize,
        reads: Mutex<Vec<Vec<u8>>>,
        written: Mutex<Vec<Vec<u8>>>,
        read_err: AtomicUsize,
    }

    impl Fake {
        fn new(status: u32) -> Arc<Fake> {
            Arc::new(Fake {
                start_status: status,
                start_delay_ms: 0,
                refuse: false,
                event_block: Mutex::new(0),
                stopped: AtomicBool::new(false),
                stop_calls: AtomicUsize::new(0),
                reads: Mutex::new(vec![]),
                written: Mutex::new(vec![]),
                read_err: AtomicUsize::new(0),
            })
        }
    }

    struct FakeApi(Arc<Fake>);

    impl Api for FakeApi {
        fn start_interface(&self, d: *mut c_void, q: *mut c_void, b: *mut c_void) -> *mut c_void {
            assert!(!d.is_null() && !q.is_null());
            if self.0.refuse {
                return std::ptr::null_mut();
            }
            let params =
                (self.0.start_status == 1000).then(|| fake_params("02:aa:bb:cc:dd:ee", 1500, 1518));
            call_later(b, self.0.start_status, params, self.0.start_delay_ms);
            0x10 as *mut c_void
        }
        fn set_event_callback(&self, ifc: *mut c_void, _q: *mut c_void, b: *mut c_void) -> u32 {
            assert_eq!(ifc as usize, 0x10);
            // SAFETY: bloc valide ; copie conservée jusqu'à la fin du test.
            *self.0.event_block.lock().unwrap() = unsafe { _Block_copy(b) } as usize;
            1000
        }
        fn stop_interface(&self, ifc: *mut c_void, _q: *mut c_void, b: *mut c_void) -> u32 {
            assert_eq!(ifc as usize, 0x10);
            self.0.stop_calls.fetch_add(1, Ordering::SeqCst);
            self.0.stopped.store(true, Ordering::SeqCst);
            // Le bloc d'arrêt a un seul argument (le statut).
            // SAFETY: copie du bloc, appel depuis un autre fil, libération.
            let heap = unsafe { _Block_copy(b) } as usize;
            std::thread::spawn(move || unsafe {
                let h = heap as *mut c_void;
                let invoke = *(h as *const *const c_void).add(2);
                let f: unsafe extern "C" fn(*const c_void, u32) = std::mem::transmute(invoke);
                f(h, 1000);
                _Block_release(h);
            });
            1000
        }
        fn read(&self, _i: *mut c_void, pkts: *mut PktDesc, cnt: *mut c_int) -> u32 {
            let e = self.0.read_err.load(Ordering::SeqCst);
            if e != 0 {
                return e as u32;
            }
            let mut q = self.0.reads.lock().unwrap();
            // SAFETY: descripteur construit par Session::read (un tampon valide).
            unsafe {
                if q.is_empty() {
                    *cnt = 0;
                    return 1000;
                }
                let f = q.remove(0);
                let iov = &*(*pkts).iov;
                assert_eq!((*pkts).iovcnt, 1);
                assert!(f.len() <= iov.len);
                std::ptr::copy_nonoverlapping(f.as_ptr(), iov.base.cast(), f.len());
                (*pkts).size = f.len();
                *cnt = 1;
            }
            1000
        }
        fn write(&self, _i: *mut c_void, pkts: *mut PktDesc, cnt: *mut c_int) -> u32 {
            // SAFETY: idem.
            unsafe {
                let iov = &*(*pkts).iov;
                let v = std::slice::from_raw_parts(iov.base as *const u8, iov.len).to_vec();
                assert_eq!((*pkts).size, v.len());
                self.0.written.lock().unwrap().push(v);
                *cnt = 1;
            }
            1000
        }
    }

    fn open_fake(f: &Arc<Fake>, mode: &Mode, t: u64) -> Result<(Session, StartInfo), i32> {
        Session::open_with(Arc::new(FakeApi(f.clone())), mode, t)
    }

    fn bridged() -> Mode {
        Mode::Bridged {
            iface: "en7".into(),
        }
    }

    fn readable(fd: RawFd) -> bool {
        let mut p = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: un seul pollfd valide, sans attente.
        unsafe { libc::poll(&mut p, 1, 0) == 1 && p.revents & libc::POLLIN != 0 }
    }

    /// Rappelle le bloc d'événements comme vmnet : depuis un autre fil.
    fn fire_event(f: &Arc<Fake>) {
        let b = *f.event_block.lock().unwrap();
        assert_ne!(b, 0, "pas de callback d'événements enregistré");
        std::thread::spawn(move || {
            // SAFETY: copie valide gardée par le faux ; signature à deux arguments.
            unsafe {
                let h = b as *mut c_void;
                let invoke = *(h as *const *const c_void).add(2);
                let f: unsafe extern "C" fn(*const c_void, u32, *mut c_void) =
                    std::mem::transmute(invoke);
                f(h, 1, std::ptr::null_mut());
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn ouverture_reussie_lit_les_parametres() {
        let f = Fake::new(1000);
        let (s, info) = open_fake(&f, &bridged(), 5).unwrap();
        assert_eq!(info.mac, "02:aa:bb:cc:dd:ee");
        assert_eq!((info.mtu, info.max_packet), (1500, 1518));
        assert_eq!(info.start, "192.0.2.1");
        drop(s);
        assert!(f.stopped.load(Ordering::SeqCst));
    }

    #[test]
    fn statut_d_echec_renvoye_tel_quel() {
        for code in [1001u32, 1005, 1010] {
            let f = Fake::new(code);
            assert_eq!(open_fake(&f, &bridged(), 5).err(), Some(code as i32));
            // Un démarrage raté n'appelle pas l'arrêt.
            assert_eq!(f.stop_calls.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn demarrage_refuse_tout_de_suite() {
        let mut f = Fake::new(1000);
        Arc::get_mut(&mut f).unwrap().refuse = true;
        assert_eq!(open_fake(&f, &bridged(), 5).err(), Some(ERR_REFUSED));
    }

    #[test]
    fn delai_depasse_puis_reponse_tardive_sans_danger() {
        let mut f = Fake::new(1000);
        Arc::get_mut(&mut f).unwrap().start_delay_ms = 1500;
        assert_eq!(open_fake(&f, &bridged(), 1).err(), Some(ERR_TIMEOUT));
        assert_eq!(f.stop_calls.load(Ordering::SeqCst), 0);
        // La réponse tardive tombe dans un état toujours vivant, et l'interface est refermée.
        std::thread::sleep(std::time::Duration::from_millis(2000));
        assert_eq!(f.stop_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn evenement_reveille_le_tube_et_drain_le_vide() {
        let f = Fake::new(1000);
        let (s, _) = open_fake(&f, &bridged(), 5).unwrap();
        assert!(!readable(s.wake_fd()));
        fire_event(&f);
        fire_event(&f);
        assert!(readable(s.wake_fd()));
        s.drain();
        assert!(!readable(s.wake_fd()));
        // Après l'arrêt, plus rien n'est écrit (le côté écriture est fermé).
        let fd = s.wake_fd();
        drop(s);
        let _ = fd;
        fire_event(&f);
        // SAFETY: copie gardée par le faux, à libérer.
        unsafe { _Block_release(*f.event_block.lock().unwrap() as *const c_void) };
    }

    #[test]
    fn lecture_et_ecriture_de_trames() {
        let f = Fake::new(1000);
        let (s, _) = open_fake(&f, &bridged(), 5).unwrap();
        let mut buf = [0u8; 2048];
        assert_eq!(s.read(&mut buf), Ok(None));
        f.reads.lock().unwrap().push(vec![1, 2, 3, 4]);
        assert_eq!(s.read(&mut buf), Ok(Some(4)));
        assert_eq!(&buf[..4], &[1, 2, 3, 4]);
        assert_eq!(s.write(&[9, 8, 7]), Ok(true));
        assert_eq!(f.written.lock().unwrap().as_slice(), &[vec![9, 8, 7]]);
        // Les codes d'erreur de vmnet remontent tels quels.
        f.read_err.store(1007, Ordering::SeqCst);
        assert_eq!(s.read(&mut buf), Err(1007));
    }

    #[test]
    fn hote_seul_passe_par_le_meme_chemin() {
        let f = Fake::new(1000);
        let m = Mode::HostOnly {
            range: Some((
                "192.0.2.1".into(),
                "192.0.2.254".into(),
                "255.255.255.0".into(),
            )),
        };
        let (_s, info) = open_fake(&f, &m, 5).unwrap();
        assert_eq!(info.mask, "255.255.255.0");
    }
}
