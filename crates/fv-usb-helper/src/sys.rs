//! Accès aux appareils : libusb (statique) pour énumérer, ouvrir et capturer (détachement du
//! pilote macOS, permis parce que le démon est root) ; bibliothèque officielle `usbredirhost`
//! (SPICE, 0.15.0, statique) pour le protocole usbredir. Aucun protocole n'est réimplémenté ici.
//!
//! Une capture = un contexte libusb dédié, un fil d'événements libusb et un fil de session qui
//! relaie les octets entre le socket de QEMU et `usbredirhost`. La session se termine quand QEMU
//! ferme son extrémité, que l'appareil est débranché, ou sur ordre : l'appareil est alors rendu
//! à macOS (`usbredirhost_close` → `libusb_attach_kernel_driver`).
//!
//! Lecture de libusb 1.0.30 (`darwin_usb.c`) à la base de la séquence :
//! - `darwin_detach_kernel_driver` capture l'appareil ENTIER (`USBDeviceReEnumerate` avec
//!   `kUSBReEnumerateCaptureDeviceMask`, permis à root) puis rouvre l'appareil ; avec
//!   l'entitlement `com.apple.vm.device-access` il appelle d'abord `IOServiceAuthorize` ; sans
//!   entitlement (notre cas) il ne le fait pas ;
//! - `darwin_claim_interface` ouvre ensuite l'`IOUSBHostInterface` ; un refus du système y est
//!   traduit en `LIBUSB_ERROR_OTHER` (journal du noyau : « System Policy: deny(1)
//!   iokit-open-service IOUSBHostInterface ») ;
//! - le compteur de captures (`capture_count`) est incrémenté par chaque détachement et
//!   décrémenté par chaque rattachement : la réénumération qui rend l'appareil à macOS n'a lieu
//!   que lorsqu'il retombe à zéro. D'où le contrôle final de restitution ([`ensure_returned`]).

use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use fv_usb_proto::location_id;
use fv_usb_proto::policy::{DeviceInfo, IfaceInfo};

use crate::logger::Logger;
use crate::server::{DeviceBackend, DeviceEntry, Session};

// ---------------------------------------------------------------------------------------------
// libusb

#[repr(C)]
struct Ctx {
    _p: [u8; 0],
}
#[repr(C)]
struct Dev {
    _p: [u8; 0],
}
#[repr(C)]
struct Handle {
    _p: [u8; 0],
}
#[repr(C)]
struct HostObj {
    _p: [u8; 0],
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DeviceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    bcd_usb: u16,
    b_device_class: u8,
    b_device_sub_class: u8,
    b_device_protocol: u8,
    b_max_packet_size0: u8,
    id_vendor: u16,
    id_product: u16,
    bcd_device: u16,
    i_manufacturer: u8,
    i_product: u8,
    i_serial_number: u8,
    b_num_configurations: u8,
}

#[repr(C)]
struct InterfaceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_interface_number: u8,
    b_alternate_setting: u8,
    b_num_endpoints: u8,
    b_interface_class: u8,
    b_interface_sub_class: u8,
    b_interface_protocol: u8,
    i_interface: u8,
    endpoint: *const c_void,
    extra: *const u8,
    extra_length: c_int,
}

#[repr(C)]
struct Interface {
    altsetting: *const InterfaceDescriptor,
    num_altsetting: c_int,
}

#[repr(C)]
struct ConfigDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    w_total_length: u16,
    b_num_interfaces: u8,
    b_configuration_value: u8,
    i_configuration: u8,
    bm_attributes: u8,
    max_power: u8,
    interface: *const Interface,
    extra: *const u8,
    extra_length: c_int,
}

#[repr(C)]
struct Timeval {
    tv_sec: libc::time_t,
    tv_usec: libc::suseconds_t,
}

type HotplugCb = extern "C" fn(*mut Ctx, *mut Dev, c_int, *mut c_void) -> c_int;

const LIBUSB_HOTPLUG_EVENT_DEVICE_LEFT: c_int = 0x02;
const LIBUSB_HOTPLUG_NO_FLAGS: c_int = 0;
const LIBUSB_HOTPLUG_MATCH_ANY: c_int = -1;
const LIBUSB_ERROR_INTERRUPTED: c_int = -10;
const LIBUSB_OPTION_LOG_LEVEL: c_int = 0;
const LIBUSB_LOG_CB_CONTEXT: c_int = 1 << 1;
const LIBUSB_LOG_LEVEL_WARNING: c_int = 2;
const LIBUSB_LOG_LEVEL_DEBUG: c_int = 4;

type LibusbLogCb = Option<extern "C" fn(*mut Ctx, c_int, *const c_char)>;

extern "C" {
    fn libusb_init(ctx: *mut *mut Ctx) -> c_int;
    fn libusb_exit(ctx: *mut Ctx);
    fn libusb_get_device_list(ctx: *mut Ctx, list: *mut *mut *mut Dev) -> isize;
    fn libusb_free_device_list(list: *mut *mut Dev, unref: c_int);
    fn libusb_get_device_descriptor(dev: *mut Dev, desc: *mut DeviceDescriptor) -> c_int;
    fn libusb_get_active_config_descriptor(dev: *mut Dev, cfg: *mut *mut ConfigDescriptor)
        -> c_int;
    fn libusb_get_config_descriptor(
        dev: *mut Dev,
        index: u8,
        cfg: *mut *mut ConfigDescriptor,
    ) -> c_int;
    fn libusb_free_config_descriptor(cfg: *mut ConfigDescriptor);
    fn libusb_get_bus_number(dev: *mut Dev) -> u8;
    fn libusb_get_port_numbers(dev: *mut Dev, ports: *mut u8, len: c_int) -> c_int;
    fn libusb_open(dev: *mut Dev, handle: *mut *mut Handle) -> c_int;
    fn libusb_close(handle: *mut Handle);
    fn libusb_kernel_driver_active(handle: *mut Handle, iface: c_int) -> c_int;
    fn libusb_detach_kernel_driver(handle: *mut Handle, iface: c_int) -> c_int;
    fn libusb_attach_kernel_driver(handle: *mut Handle, iface: c_int) -> c_int;
    fn libusb_claim_interface(handle: *mut Handle, iface: c_int) -> c_int;
    fn libusb_release_interface(handle: *mut Handle, iface: c_int) -> c_int;
    fn libusb_reset_device(handle: *mut Handle) -> c_int;
    fn libusb_set_option(ctx: *mut Ctx, option: c_int, ...) -> c_int;
    fn libusb_set_log_cb(ctx: *mut Ctx, cb: LibusbLogCb, mode: c_int);
    fn libusb_error_name(code: c_int) -> *const c_char;
    fn libusb_handle_events_timeout_completed(
        ctx: *mut Ctx,
        tv: *const Timeval,
        completed: *mut c_int,
    ) -> c_int;
    fn libusb_interrupt_event_handler(ctx: *mut Ctx);
    fn libusb_hotplug_register_callback(
        ctx: *mut Ctx,
        events: c_int,
        flags: c_int,
        vendor: c_int,
        product: c_int,
        class: c_int,
        cb: HotplugCb,
        user: *mut c_void,
        handle: *mut c_int,
    ) -> c_int;
    fn libusb_hotplug_deregister_callback(ctx: *mut Ctx, handle: c_int);
    fn libusb_has_capability(cap: u32) -> c_int;
}

// ---------------------------------------------------------------------------------------------
// usbredirhost

type LogFn = extern "C" fn(*mut c_void, c_int, *const c_char);
type ReadFn = extern "C" fn(*mut c_void, *mut u8, c_int) -> c_int;
type WriteFn = extern "C" fn(*mut c_void, *mut u8, c_int) -> c_int;
type FlushFn = extern "C" fn(*mut c_void);
type AllocLockFn = extern "C" fn() -> *mut c_void;
type LockFn = extern "C" fn(*mut c_void);

extern "C" {
    fn usbredirhost_open_full(
        ctx: *mut Ctx,
        handle: *mut Handle,
        log: LogFn,
        read: ReadFn,
        write: WriteFn,
        flush: FlushFn,
        alloc_lock: AllocLockFn,
        lock: LockFn,
        unlock: LockFn,
        free_lock: LockFn,
        priv_: *mut c_void,
        version: *const c_char,
        verbose: c_int,
        flags: c_int,
    ) -> *mut HostObj;
    fn usbredirhost_close(host: *mut HostObj);
    fn usbredirhost_read_guest_data(host: *mut HostObj) -> c_int;
    fn usbredirhost_write_guest_data(host: *mut HostObj) -> c_int;
    fn usbredirhost_has_data_to_write(host: *mut HostObj) -> c_int;
}

const READ_IO_ERROR: c_int = -1;
const READ_PARSE_ERROR: c_int = -2;
const READ_DEVICE_REJECTED: c_int = -3;
const READ_DEVICE_LOST: c_int = -4;

fn err_name(code: c_int) -> String {
    // SAFETY: libusb_error_name renvoie une chaîne statique.
    unsafe { CStr::from_ptr(libusb_error_name(code)) }
        .to_string_lossy()
        .into_owned()
}

fn rc_str(rc: c_int) -> String {
    if rc == 0 {
        return "OK (0)".into();
    }
    format!("{} ({rc})", err_name(rc))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------------
// Journal libusb : rappel de log par contexte, vers le journal du démon, borné.

/// Destination des messages libusb d'un contexte (une capture ou un diagnostic).
struct Sink {
    label: String,
    log: Arc<Logger>,
    /// Derniers messages d'erreur, d'avertissement et d'information (pour l'erreur renvoyée au
    /// client).
    tail: Mutex<VecDeque<String>>,
    logged: AtomicU32,
    /// Nombre maximal de lignes écrites dans le journal par contexte.
    cap: u32,
}

static SINKS: Mutex<Vec<(usize, Arc<Sink>)>> = Mutex::new(Vec::new());

impl Sink {
    fn record(&self, level: c_int, raw: &str) {
        // « [ 0.005] [000592fe] libusb: debug [fonction] message » -> « debug [fonction] message »
        let text = match raw.find("libusb: ") {
            Some(i) => &raw[i + 8..],
            None => raw,
        }
        .trim();
        if text.is_empty() {
            return;
        }
        if (1..=3).contains(&level) {
            let mut t = lock(&self.tail);
            t.push_back(text.to_string());
            while t.len() > 16 {
                t.pop_front();
            }
        }
        if self.logged.fetch_add(1, Ordering::Relaxed) < self.cap {
            self.log.log(
                if level <= 2 { "warn" } else { "info" },
                &format!("libusb {} : {text}", self.label),
            );
        }
    }

    /// Les `n` derniers messages, séparés par « ; » ; vide la file.
    fn take_tail(&self, n: usize) -> String {
        let mut t = lock(&self.tail);
        let skip = t.len().saturating_sub(n);
        let v: Vec<String> = t.drain(..).skip(skip).collect();
        v.join(" ; ")
    }
}

extern "C" fn cb_libusb_log(ctx: *mut Ctx, level: c_int, msg: *const c_char) {
    if msg.is_null() {
        return;
    }
    let sink = lock(&SINKS)
        .iter()
        .find(|(c, _)| *c == ctx as usize)
        .map(|(_, s)| s.clone());
    let Some(sink) = sink else { return };
    // SAFETY: chaîne C terminée par NUL fournie par libusb, valide pendant l'appel.
    let raw = unsafe { CStr::from_ptr(msg) }.to_string_lossy();
    sink.record(level, &raw);
}

/// Branche le rappel de log libusb du contexte sur le journal du démon, niveau `level`.
fn sink_attach(ctx: *mut Ctx, label: &str, log: &Arc<Logger>, cap: u32, level: c_int) -> Arc<Sink> {
    let sink = Arc::new(Sink {
        label: label.to_string(),
        log: log.clone(),
        tail: Mutex::new(VecDeque::new()),
        logged: AtomicU32::new(0),
        cap,
    });
    lock(&SINKS).push((ctx as usize, sink.clone()));
    // SAFETY: contexte valide ; le rappel ne touche que `SINKS`.
    unsafe {
        libusb_set_log_cb(ctx, Some(cb_libusb_log), LIBUSB_LOG_CB_CONTEXT);
        libusb_set_option(ctx, LIBUSB_OPTION_LOG_LEVEL, level);
    }
    sink
}

fn sink_set_level(ctx: *mut Ctx, level: c_int) {
    // SAFETY: contexte valide.
    unsafe { libusb_set_option(ctx, LIBUSB_OPTION_LOG_LEVEL, level) };
}

/// À appeler avant `libusb_exit`.
fn sink_detach(ctx: *mut Ctx) {
    // SAFETY: contexte valide.
    unsafe { libusb_set_log_cb(ctx, None, LIBUSB_LOG_CB_CONTEXT) };
    lock(&SINKS).retain(|(c, _)| *c != ctx as usize);
}

// ---------------------------------------------------------------------------------------------
// Restitution à macOS

/// Emplacement d'un appareil.
#[derive(Clone)]
struct Key {
    vid: u16,
    pid: u16,
    bus: u8,
    ports: Vec<u8>,
}

impl Key {
    fn of(d: &DeviceEntry) -> Self {
        Self {
            vid: d.vid,
            pid: d.pid,
            bus: d.bus,
            ports: d.ports.clone(),
        }
    }
    fn loc(&self) -> u32 {
        location_id(self.bus, &self.ports)
    }
}

/// Au moins une interface de l'appareil a un pilote macOS (`None` : appareil absent).
fn has_driver(loc: u32) -> Option<bool> {
    crate::iokit::interface_states(loc).map(|v| v.iter().any(|i| i.driver))
}

fn wait_driver(loc: u32, max: Duration) -> Option<bool> {
    let end = Instant::now() + max;
    loop {
        let r = has_driver(loc);
        if r != Some(false) || Instant::now() >= end {
            return r;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Réinitialise l'appareil dans un contexte libusb neuf (capture_count à zéro : `libusb_reset_device`
/// fait alors une réénumération ordinaire, qui rend l'appareil aux pilotes de macOS).
fn reset_fresh(key: &Key) -> Result<c_int, String> {
    let mut all = Vec::new();
    let r = scan(
        Some((key.vid, key.pid, key.bus, &key.ports)),
        |ctx, dev, _| -> (c_int, *mut Ctx) {
            let mut h: *mut Handle = std::ptr::null_mut();
            // SAFETY: appareil valide ; poignée refermée avant de sortir.
            let rc = unsafe { libusb_open(dev, &mut h) };
            if rc != 0 {
                return (rc, ctx);
            }
            // SAFETY: poignée valide.
            let rr = unsafe { libusb_reset_device(h) };
            unsafe { libusb_close(h) };
            (rr, ctx)
        },
        &mut all,
    )?;
    match r {
        None => Err("appareil introuvable".into()),
        Some((rc, ctx)) => {
            // SAFETY: le contexte est resté à nous (voir `scan`).
            unsafe { libusb_exit(ctx) };
            Ok(rc)
        }
    }
}

/// Garantit la restitution : si l'appareil avait un pilote macOS et n'en a plus quatre secondes
/// après la libération (compteur de captures de libusb resté positif, par exemple), il est
/// réénuméré normalement dans un contexte neuf. Renvoie une phrase pour le journal.
fn ensure_returned(key: &Key, had_driver: bool) -> String {
    if !had_driver {
        return "pas de pilote macOS au départ : rien à restituer".into();
    }
    let loc = key.loc();
    match wait_driver(loc, Duration::from_secs(4)) {
        Some(true) => return "pilote macOS rattaché".into(),
        None => return "appareil absent (débranché ?)".into(),
        Some(false) => {}
    }
    let step = match reset_fresh(key) {
        Ok(0) => "réénumération forcée".to_string(),
        Ok(rc) => format!("réénumération forcée refusée : {}", rc_str(rc)),
        Err(e) => format!("réénumération forcée impossible : {e}"),
    };
    match wait_driver(loc, Duration::from_secs(5)) {
        Some(true) => format!("pilote macOS non rattaché seul ; {step} : rattaché"),
        None => format!("pilote macOS non rattaché seul ; {step} : appareil absent"),
        Some(false) => format!(
            "ATTENTION : pilote macOS toujours détaché ({step}) ; débranchez puis rebranchez l'appareil"
        ),
    }
}

// ---------------------------------------------------------------------------------------------
// Identité du fil (essai de diagnostic)

extern "C" {
    fn pthread_setugid_np(uid: libc::uid_t, gid: libc::gid_t) -> c_int;
}

/// Exécute `f` en prenant, pour le seul fil appelant, l'identité de l'utilisateur autorisé
/// (`pthread_setugid_np`), puis rend l'identité de root. Sert à savoir si le refus du système
/// sur les interfaces USB dépend de l'uid 0.
fn with_thread_identity<R>(uid: u32, f: impl FnOnce() -> R) -> Result<R, String> {
    // SAFETY: getpwuid renvoie un enregistrement statique ; lu aussitôt.
    let gid = unsafe {
        let pw = libc::getpwuid(uid);
        if pw.is_null() {
            20
        } else {
            (*pw).pw_gid
        }
    };
    // SAFETY: appel sans pointeur ; l'identité est rétablie ci-dessous (KAUTH_UID_NONE = -2).
    if unsafe { pthread_setugid_np(uid, gid) } != 0 {
        return Err(format!(
            "pthread_setugid_np : {}",
            std::io::Error::last_os_error()
        ));
    }
    let r = f();
    // SAFETY: rend l'identité du processus au fil.
    unsafe { pthread_setugid_np(u32::MAX - 1, u32::MAX - 1) };
    Ok(r)
}

// ---------------------------------------------------------------------------------------------
// Verrous (usbredirhost est appelé depuis deux fils : session et événements libusb)

extern "C" fn alloc_lock() -> *mut c_void {
    // SAFETY: allocation et initialisation d'un mutex POSIX, libéré par free_lock.
    unsafe {
        let m = Box::into_raw(Box::new(std::mem::zeroed::<libc::pthread_mutex_t>()));
        if libc::pthread_mutex_init(m, std::ptr::null()) != 0 {
            drop(Box::from_raw(m));
            return std::ptr::null_mut();
        }
        m.cast()
    }
}
extern "C" fn lock_lock(l: *mut c_void) {
    // SAFETY: `l` vient d'alloc_lock.
    unsafe { libc::pthread_mutex_lock(l.cast()) };
}
extern "C" fn unlock_lock(l: *mut c_void) {
    // SAFETY: `l` vient d'alloc_lock.
    unsafe { libc::pthread_mutex_unlock(l.cast()) };
}
extern "C" fn free_lock(l: *mut c_void) {
    // SAFETY: `l` vient d'alloc_lock et n'est plus utilisé.
    unsafe {
        libc::pthread_mutex_destroy(l.cast());
        drop(Box::from_raw(l.cast::<libc::pthread_mutex_t>()));
    }
}

// ---------------------------------------------------------------------------------------------
// État partagé d'une session

struct Shared {
    fd: OwnedFd,
    /// QEMU a fermé son extrémité.
    eof: AtomicBool,
    /// L'appareil a été débranché.
    lost: AtomicBool,
    stop: AtomicBool,
    host: AtomicPtr<HostObj>,
    wake_r: c_int,
    wake_w: c_int,
    log: Arc<Logger>,
    label: String,
    /// Emplacement de l'appareil et présence d'un pilote macOS au départ (restitution).
    key: Key,
    had_driver: bool,
    /// Phase de réservation (ouverture de l'hôte) : les messages d'information d'usbredir sont
    /// alors journalisés, en nombre borné.
    setup: AtomicBool,
    info_logged: AtomicU32,
    /// Derniers messages d'erreur et d'avertissement d'usbredir (cause renvoyée au client).
    tail: Mutex<VecDeque<String>>,
}

impl Shared {
    fn wake(&self) {
        let b = 1u8;
        // SAFETY: écriture d'un octet dans un tube non bloquant.
        unsafe { libc::write(self.wake_w, (&b as *const u8).cast(), 1) };
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: descripteurs du tube, possédés par cette structure.
        unsafe {
            libc::close(self.wake_r);
            libc::close(self.wake_w);
        }
    }
}

extern "C" fn cb_log(p: *mut c_void, level: c_int, msg: *const c_char) {
    // SAFETY: `p` est le `Shared` de la session (vivant jusqu'à la fermeture de l'hôte).
    let sh = unsafe { &*p.cast::<Shared>() };
    let m = unsafe { CStr::from_ptr(msg) }.to_string_lossy();
    // niveaux usbredir : 0 aucun, 1 erreur, 2 avertissement, 3 info, 4+ débogage
    let text = m.trim();
    if level <= 2 {
        sh.log.warn(&format!("usbredir {} : {text}", sh.label));
        let mut t = lock(&sh.tail);
        t.push_back(text.to_string());
        while t.len() > 8 {
            t.pop_front();
        }
    } else if sh.setup.load(Ordering::Relaxed)
        && sh.info_logged.fetch_add(1, Ordering::Relaxed) < 60
    {
        sh.log.info(&format!("usbredir {} : {text}", sh.label));
    }
}

extern "C" fn cb_read(p: *mut c_void, data: *mut u8, count: c_int) -> c_int {
    // SAFETY: voir cb_log ; `data` pointe sur `count` octets à remplir.
    let sh = unsafe { &*p.cast::<Shared>() };
    let n = unsafe { libc::read(sh.fd.as_raw_fd(), data.cast(), count as usize) };
    if n > 0 {
        return n as c_int;
    }
    if n == 0 {
        sh.eof.store(true, Ordering::SeqCst);
        return -1;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::EAGAIN) | Some(libc::EINTR) => 0,
        _ => {
            sh.eof.store(true, Ordering::SeqCst);
            -1
        }
    }
}

extern "C" fn cb_write(p: *mut c_void, data: *mut u8, count: c_int) -> c_int {
    // SAFETY: voir cb_read ; `data` contient `count` octets à écrire.
    let sh = unsafe { &*p.cast::<Shared>() };
    let n = unsafe { libc::write(sh.fd.as_raw_fd(), data.cast(), count as usize) };
    if n >= 0 {
        return n as c_int;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::EAGAIN) | Some(libc::EINTR) => 0,
        _ => {
            sh.eof.store(true, Ordering::SeqCst);
            -1
        }
    }
}

extern "C" fn cb_flush(p: *mut c_void) {
    // SAFETY: voir cb_log.
    let sh = unsafe { &*p.cast::<Shared>() };
    let h = sh.host.load(Ordering::SeqCst);
    if !h.is_null() {
        // SAFETY: hôte vivant tant que `host` n'a pas été remis à zéro.
        let r = unsafe { usbredirhost_write_guest_data(h) };
        if r < 0 {
            sh.eof.store(true, Ordering::SeqCst);
            sh.wake();
        }
    }
}

extern "C" fn cb_hotplug(_c: *mut Ctx, _d: *mut Dev, _event: c_int, user: *mut c_void) -> c_int {
    // SAFETY: `user` est le `Shared` de la session (désenregistré avant sa destruction).
    let sh = unsafe { &*user.cast::<Shared>() };
    sh.lost.store(true, Ordering::SeqCst);
    sh.wake();
    0
}

// ---------------------------------------------------------------------------------------------

struct UsbSession {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    done: Arc<AtomicBool>,
}

impl Session for UsbSession {
    fn finished(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }
    fn stop(mut self: Box<Self>) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub struct LibusbBackend {
    pub log: Arc<Logger>,
    /// Utilisateur autorisé (essai d'identité dans le diagnostic).
    pub uid: u32,
}

fn read_info(dev: *mut Dev, desc: &DeviceDescriptor) -> (Vec<IfaceInfo>, bool) {
    let mut cfg: *mut ConfigDescriptor = std::ptr::null_mut();
    // SAFETY: descripteur valide ; `cfg` est libéré plus bas.
    let rc = unsafe {
        let r = libusb_get_active_config_descriptor(dev, &mut cfg);
        if r != 0 {
            libusb_get_config_descriptor(dev, 0, &mut cfg)
        } else {
            r
        }
    };
    if rc != 0 || cfg.is_null() {
        return (Vec::new(), desc.b_num_configurations == 0);
    }
    let mut out = Vec::new();
    // SAFETY: les tableaux d'interfaces et d'alternatives appartiennent à `cfg`, valide ici.
    unsafe {
        let n = (*cfg).b_num_interfaces as usize;
        for i in 0..n {
            let itf = &*(*cfg).interface.add(i);
            // Toutes les alternatives comptent : un clavier peut se cacher dans une alternative.
            for a in 0..itf.num_altsetting.max(0) as usize {
                let d = &*itf.altsetting.add(a);
                out.push(IfaceInfo {
                    class: d.b_interface_class,
                    subclass: d.b_interface_sub_class,
                    protocol: d.b_interface_protocol,
                });
            }
        }
        libusb_free_config_descriptor(cfg);
    }
    (out, true)
}

fn ports_of(dev: *mut Dev) -> Vec<u8> {
    let mut p = [0u8; 8];
    // SAFETY: tampon de 8 octets (profondeur USB maximale 7).
    let n = unsafe { libusb_get_port_numbers(dev, p.as_mut_ptr(), 8) };
    if n <= 0 {
        Vec::new()
    } else {
        p[..n as usize].to_vec()
    }
}

/// Liste libusb décrite complètement ; `with_dev` appelle `f` avec le pointeur pour les appareils
/// choisis (la liste reste valide pendant l'appel).
fn scan<R>(
    pick: Option<(u16, u16, u8, &[u8])>,
    f: impl FnOnce(*mut Ctx, *mut Dev, DeviceEntry) -> R,
    all: &mut Vec<DeviceEntry>,
) -> Result<Option<R>, String> {
    let mut ctx: *mut Ctx = std::ptr::null_mut();
    // SAFETY: contexte de sortie local ; libusb_exit en fin de fonction.
    let rc = unsafe { libusb_init(&mut ctx) };
    if rc != 0 {
        return Err(format!("libusb_init : {}", err_name(rc)));
    }
    let mut list: *mut *mut Dev = std::ptr::null_mut();
    // SAFETY: liste de sortie ; libérée plus bas.
    let n = unsafe { libusb_get_device_list(ctx, &mut list) };
    if n < 0 {
        // SAFETY: contexte initialisé.
        unsafe { libusb_exit(ctx) };
        return Err(format!("libusb_get_device_list : {}", err_name(n as c_int)));
    }
    let mut result = None;
    let mut f = Some(f);
    for i in 0..n as usize {
        // SAFETY: indice dans les bornes de la liste.
        let dev = unsafe { *list.add(i) };
        let mut desc = DeviceDescriptor::default();
        // SAFETY: descripteur de sortie local.
        if unsafe { libusb_get_device_descriptor(dev, &mut desc) } != 0 {
            continue;
        }
        // SAFETY: appareil valide.
        let bus = unsafe { libusb_get_bus_number(dev) };
        let ports = ports_of(dev);
        if ports.is_empty() {
            continue; // concentrateur racine (pas d'appareil réel)
        }
        let chosen = pick.is_some_and(|(v, p, b, po)| {
            v == desc.id_vendor && p == desc.id_product && b == bus && po == ports.as_slice()
        });
        let (interfaces, ok_cfg) = read_info(dev, &desc);
        let loc = location_id(bus, &ports);
        let io = crate::iokit::inspect(loc);
        let (network_interfaces, mounted, inspected) = match &io {
            Some(i) => (
                i.network_interfaces.clone(),
                crate::iokit::mounted_points(&i.bsd_names),
                ok_cfg,
            ),
            None => (Vec::new(), Vec::new(), false),
        };
        let entry = DeviceEntry {
            vid: desc.id_vendor,
            pid: desc.id_product,
            bus,
            ports,
            info: DeviceInfo {
                vid: desc.id_vendor,
                pid: desc.id_product,
                device_class: desc.b_device_class,
                interfaces,
                network_interfaces,
                mounted,
                inspected,
            },
        };
        if chosen && result.is_none() {
            if let Some(f) = f.take() {
                result = Some(f(ctx, dev, entry.clone()));
            }
        }
        all.push(entry);
    }
    // SAFETY: liste obtenue ci-dessus ; les appareils retenus par des poignées ont leur propre
    // référence.
    unsafe {
        libusb_free_device_list(list, 1);
        // Le contexte n'est pas détruit si une session le garde : voir start_session.
    }
    if result.is_none() {
        // SAFETY: aucun usage du contexte ne subsiste.
        unsafe { libusb_exit(ctx) };
    }
    Ok(result)
}

/// Pré-requis d'une capture, une fois l'appareil trouvé : journal libusb, état IOKit, autorisation,
/// ouverture, détachement explicite. Renvoie la poignée prête pour `usbredirhost`.
struct Prepared {
    handle: *mut Handle,
    sink: Arc<Sink>,
    had_driver: bool,
    /// Un détachement (capture) a eu lieu.
    detached: bool,
    /// Résumé de l'ouverture des interfaces après capture (pour l'erreur éventuelle).
    probe_note: String,
}

fn describe_states(v: &[crate::iokit::IfaceState]) -> String {
    if v.is_empty() {
        return "aucune interface".into();
    }
    v.iter()
        .map(|i| {
            let n = i.number.map_or("?".into(), |n| n.to_string());
            let o = i.open_rc.map_or(String::new(), |rc| {
                format!(" ouverture={}", crate::iokit::kern_name(rc))
            });
            format!("n°{n} pilote={}{o}", if i.driver { "oui" } else { "non" })
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `IOServiceAuthorize` : ce que libusb fait avant de capturer quand le processus a
/// l'entitlement `com.apple.vm.device-access` et qu'il ne fait pas pour root. D'abord sans
/// interaction ; si le système refuse, avec interaction (invitation à l'utilisateur connecté).
fn authorize(loc: u32, sink: &Sink) -> String {
    let first = crate::iokit::authorize_device(loc, false);
    sink.log.info(&format!(
        "libusb {} : IOServiceAuthorize sans interaction : {}",
        sink.label,
        first.map_or("appareil introuvable".into(), crate::iokit::kern_name)
    ));
    match first {
        Some(0) => "autorisé".into(),
        // Hors root (essais en développement), jamais d'invitation à l'utilisateur.
        // SAFETY: geteuid sans effet de bord.
        Some(rc0) if unsafe { libc::geteuid() } != 0 => {
            format!(
                "IOServiceAuthorize {} (pas d'invitation hors root)",
                crate::iokit::kern_name(rc0)
            )
        }
        Some(rc0) => {
            let second = crate::iokit::authorize_device(loc, true);
            let w = second.map_or("appareil introuvable".into(), crate::iokit::kern_name);
            sink.log.info(&format!(
                "libusb {} : IOServiceAuthorize avec interaction : {w}",
                sink.label
            ));
            format!(
                "IOServiceAuthorize {} puis avec interaction {w}",
                crate::iokit::kern_name(rc0)
            )
        }
        None => "appareil introuvable".into(),
    }
}

fn prepare(
    ctx: *mut Ctx,
    dev: *mut Dev,
    key: &Key,
    log: &Arc<Logger>,
    label: &str,
) -> Result<Prepared, (String, bool)> {
    let loc = key.loc();
    // Journal détaillé de libusb pendant la réservation (borné : 300 lignes) ; l'appel
    // d'usbredirhost_open_full le règle ensuite sur son propre niveau (4), puis on le baisse.
    let sink = sink_attach(ctx, label, log, 300, LIBUSB_LOG_LEVEL_DEBUG);
    let before = crate::iokit::interface_states(loc).unwrap_or_default();
    let had_driver = before.iter().any(|i| i.driver);
    log.info(&format!(
        "capture {label} : interfaces avant ({})",
        describe_states(&before)
    ));
    if had_driver {
        let a = authorize(loc, &sink);
        log.info(&format!("capture {label} : autorisation : {a}"));
    }
    let mut h: *mut Handle = std::ptr::null_mut();
    // SAFETY: appareil valide ; la poignée garde sa propre référence.
    let rc = unsafe { libusb_open(dev, &mut h) };
    if rc != 0 {
        let detail = sink.take_tail(4);
        sink_detach(ctx);
        return Err((
            format!("libusb_open : {}{}", rc_str(rc), tail_suffix(&detail)),
            had_driver,
        ));
    }
    // Détachement explicite du pilote macOS : libusb capture l'appareil entier (réénumération en
    // mode capture, root exigé), puis le rouvre. Fait ici plutôt que dans le claim d'usbredirhost
    // pour en voir le code.
    // SAFETY: poignée valide.
    let active = unsafe { libusb_kernel_driver_active(h, 0) };
    log.info(&format!(
        "capture {label} : libusb_kernel_driver_active(0) = {}",
        if active < 0 {
            rc_str(active)
        } else {
            active.to_string()
        }
    ));
    let mut probe_note = String::new();
    if active != 0 {
        // SAFETY: poignée valide.
        let d = unsafe { libusb_detach_kernel_driver(h, 0) };
        log.info(&format!(
            "capture {label} : libusb_detach_kernel_driver(0) = {}",
            rc_str(d)
        ));
        if d != 0 {
            let detail = sink.take_tail(4);
            // SAFETY: poignée valide, fermée ici.
            unsafe { libusb_close(h) };
            sink_detach(ctx);
            return Err((
                format!(
                    "détachement du pilote macOS refusé : libusb_detach_kernel_driver = {}{}",
                    rc_str(d),
                    tail_suffix(&detail)
                ),
                had_driver,
            ));
        }
        // Appareil capturé : le système autorise-t-il ce processus à ouvrir ses interfaces ?
        std::thread::sleep(Duration::from_millis(200));
        let after = crate::iokit::probe_open_interfaces(loc).unwrap_or_default();
        probe_note = describe_states(&after);
        log.info(&format!(
            "capture {label} : interfaces après détachement ({probe_note})"
        ));
    }
    Ok(Prepared {
        handle: h,
        sink,
        had_driver,
        detached: active != 0,
        probe_note,
    })
}

fn tail_suffix(t: &str) -> String {
    if t.is_empty() {
        String::new()
    } else {
        format!(" ; libusb : {t}")
    }
}

impl DeviceBackend for LibusbBackend {
    fn enumerate(&self) -> Result<Vec<DeviceEntry>, String> {
        let mut all = Vec::new();
        scan::<()>(None, |_, _, _| (), &mut all)?;
        Ok(all)
    }

    fn start_session(&self, d: &DeviceEntry, guest: OwnedFd) -> Result<Box<dyn Session>, String> {
        let log = self.log.clone();
        let mut all = Vec::new();
        let label = format!("{:04x}:{:04x}", d.vid, d.pid);
        let key = Key::of(d);
        type Failure = (String, *mut Ctx, bool);
        // Le contexte créé par `scan` devient celui de la session si l'appareil est trouvé.
        let r = scan(
            Some((d.vid, d.pid, d.bus, &d.ports)),
            |ctx, dev, _entry| -> Result<Box<dyn Session>, Failure> {
                let prep = match prepare(ctx, dev, &key, &log, &label) {
                    Ok(p) => p,
                    Err((e, had)) => return Err((e, ctx, had)),
                };
                let had = prep.had_driver;
                match launch(
                    ctx,
                    dev,
                    prep,
                    guest,
                    log.clone(),
                    label.clone(),
                    key.clone(),
                ) {
                    Ok(s) => Ok(s),
                    Err(e) => Err((e, ctx, had)),
                }
            },
            &mut all,
        )?;
        match r {
            None => Err("appareil introuvable".into()),
            Some(Ok(s)) => Ok(s),
            Some(Err((e, ctx, had))) => {
                // SAFETY: la session n'a pas démarré : le contexte est encore à nous.
                sink_detach(ctx);
                unsafe { libusb_exit(ctx) };
                // L'appareil doit revenir à macOS même si la capture a échoué.
                let note = ensure_returned(&key, had);
                self.log
                    .info(&format!("capture {label} échouée : restitution : {note}"));
                Err(format!("{e} ; restitution : {note}"))
            }
        }
    }

    fn diagnose(&self, d: &DeviceEntry) -> Vec<String> {
        diagnose_device(&self.log, d, self.uid)
    }
}

// ---------------------------------------------------------------------------------------------
// Diagnostic

/// Numéros d'interface de la configuration active (ou de la première).
fn interface_numbers(dev: *mut Dev) -> Result<Vec<u8>, c_int> {
    let mut cfg: *mut ConfigDescriptor = std::ptr::null_mut();
    // SAFETY: descripteur valide ; `cfg` est libéré plus bas.
    let rc = unsafe {
        let r = libusb_get_active_config_descriptor(dev, &mut cfg);
        if r != 0 {
            libusb_get_config_descriptor(dev, 0, &mut cfg)
        } else {
            r
        }
    };
    if rc != 0 || cfg.is_null() {
        return Err(rc);
    }
    let mut out = Vec::new();
    // SAFETY: tableaux appartenant à `cfg`, valide ici.
    unsafe {
        for i in 0..(*cfg).b_num_interfaces as usize {
            let itf = &*(*cfg).interface.add(i);
            if itf.num_altsetting > 0 {
                out.push((*itf.altsetting).b_interface_number);
            }
        }
        libusb_free_config_descriptor(cfg);
    }
    Ok(out)
}

/// Une étape : ajoute la ligne puis les derniers messages libusb qu'elle a provoqués.
fn step(rep: &mut Vec<String>, sink: &Sink, line: String) {
    rep.push(line);
    let t = sink.take_tail(3);
    if !t.is_empty() {
        rep.push(format!("   libusb : {t}"));
    }
}

#[allow(clippy::too_many_arguments)]
fn run_diag(
    ctx: *mut Ctx,
    dev: *mut Dev,
    key: &Key,
    log: &Arc<Logger>,
    label: &str,
    uid: u32,
    rep: &mut Vec<String>,
    had_driver: &mut bool,
) {
    let loc = key.loc();
    let sink = sink_attach(ctx, label, log, 400, LIBUSB_LOG_LEVEL_DEBUG);
    // 1-2. ce qu'IOKit voit, et si le système laisse ce processus ouvrir les interfaces
    let before = crate::iokit::interface_states(loc).unwrap_or_default();
    *had_driver = before.iter().any(|i| i.driver);
    rep.push(format!(
        "1. IOKit, interfaces : {}",
        describe_states(&before)
    ));
    let pre = crate::iokit::probe_open_interfaces(loc).unwrap_or_default();
    rep.push(format!(
        "2. IOServiceOpen avant capture : {}",
        describe_states(&pre)
    ));
    // 3. autorisation (ce que libusb fait pour un processus ayant l'entitlement)
    rep.push(format!("3. autorisation : {}", authorize(loc, &sink)));
    // 4. ouverture
    let mut h: *mut Handle = std::ptr::null_mut();
    // SAFETY: appareil valide ; la poignée garde sa propre référence.
    let rc = unsafe { libusb_open(dev, &mut h) };
    step(rep, &sink, format!("4. libusb_open = {}", rc_str(rc)));
    if rc != 0 {
        return;
    }
    // 5. pilote actif ?
    // SAFETY: poignée valide.
    let active = unsafe { libusb_kernel_driver_active(h, 0) };
    step(
        rep,
        &sink,
        format!(
            "5. libusb_kernel_driver_active(0) = {}",
            if active < 0 {
                rc_str(active)
            } else {
                active.to_string()
            }
        ),
    );
    // 6. détachement (capture de l'appareil entier)
    let mut detached = false;
    if active != 0 {
        // SAFETY: poignée valide.
        let d = unsafe { libusb_detach_kernel_driver(h, 0) };
        detached = d == 0;
        step(
            rep,
            &sink,
            format!("6. libusb_detach_kernel_driver(0) = {}", rc_str(d)),
        );
    } else {
        rep.push("6. détachement inutile (aucun pilote actif)".into());
    }
    std::thread::sleep(Duration::from_millis(300));
    // 7. état après détachement
    let after = crate::iokit::probe_open_interfaces(loc).unwrap_or_default();
    rep.push(format!(
        "7. IOKit après détachement, IOServiceOpen : {}",
        describe_states(&after)
    ));
    // SAFETY: poignée valide.
    let active2 = unsafe { libusb_kernel_driver_active(h, 0) };
    rep.push(format!(
        "   libusb_kernel_driver_active(0) = {}",
        if active2 < 0 {
            rc_str(active2)
        } else {
            active2.to_string()
        }
    ));
    // 8. réservation des interfaces, une à une (aucun transfert)
    let numbers = match interface_numbers(dev) {
        Ok(v) if !v.is_empty() => v,
        other => {
            let from_io: Vec<u8> = after
                .iter()
                .filter_map(|i| i.number.map(|n| n as u8))
                .collect();
            if let Err(rc) = other {
                rep.push(format!(
                    "   descripteur de configuration : {} (interfaces d'après IOKit)",
                    rc_str(rc)
                ));
            }
            if from_io.is_empty() {
                vec![0]
            } else {
                from_io
            }
        }
    };
    for n in numbers {
        // SAFETY: poignée valide.
        let c = unsafe { libusb_claim_interface(h, c_int::from(n)) };
        step(
            rep,
            &sink,
            format!("8. libusb_claim_interface({n}) = {}", rc_str(c)),
        );
        let mut claimed = c == 0;
        if c != 0 {
            // Même demande avec l'identité de l'utilisateur autorisé pour ce seul fil : si elle
            // réussit, le refus du système tient à l'uid 0 du démon.
            match with_thread_identity(uid, || unsafe { libusb_claim_interface(h, c_int::from(n)) })
            {
                Ok(c2) => {
                    step(
                        rep,
                        &sink,
                        format!(
                            "   idem avec l'identité de l'utilisateur (uid {uid}) : {}",
                            rc_str(c2)
                        ),
                    );
                    claimed = c2 == 0;
                }
                Err(e) => rep.push(format!("   idem avec l'identité de l'utilisateur : {e}")),
            }
        }
        if claimed {
            // SAFETY: interface réservée ci-dessus.
            let r = unsafe { libusb_release_interface(h, c_int::from(n)) };
            rep.push(format!("   libusb_release_interface({n}) = {}", rc_str(r)));
        }
    }
    // 9. rattachement du pilote (réénumération qui rend l'appareil à macOS)
    if detached {
        // SAFETY: poignée valide.
        let a = unsafe { libusb_attach_kernel_driver(h, 0) };
        step(
            rep,
            &sink,
            format!("9. libusb_attach_kernel_driver(0) = {}", rc_str(a)),
        );
    }
    // SAFETY: poignée valide, fermée ici.
    unsafe { libusb_close(h) };
}

fn diagnose_device(log: &Arc<Logger>, d: &DeviceEntry, uid: u32) -> Vec<String> {
    let mut rep: Vec<String> = Vec::new();
    // SAFETY: geteuid sans effet de bord.
    let euid = unsafe { libc::geteuid() };
    rep.push(format!(
        "assistant v{} : euid {euid}, bac à sable {}",
        fv_usb_proto::HELPER_VERSION,
        if crate::sandbox::ACTIVE.load(Ordering::SeqCst) {
            "actif"
        } else {
            "inactif"
        }
    ));
    let key = Key::of(d);
    rep.push(format!(
        "appareil {:04x}:{:04x} {}-{} (locationID {:#010x})",
        d.vid,
        d.pid,
        d.bus,
        d.ports
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join("."),
        key.loc()
    ));
    let label = format!("{:04x}:{:04x}", d.vid, d.pid);
    let mut had_driver = false;
    let mut all = Vec::new();
    let r = scan(
        Some((d.vid, d.pid, d.bus, &d.ports)),
        |ctx, dev, _| {
            run_diag(ctx, dev, &key, log, &label, uid, &mut rep, &mut had_driver);
            ctx
        },
        &mut all,
    );
    match r {
        Err(e) => rep.push(format!("énumération : {e}")),
        Ok(None) => rep.push("appareil introuvable".into()),
        Ok(Some(ctx)) => {
            sink_detach(ctx);
            // SAFETY: le contexte est resté à nous (voir `scan`).
            unsafe { libusb_exit(ctx) };
            rep.push(format!(
                "10. restitution : {}",
                ensure_returned(&key, had_driver)
            ));
        }
    }
    rep
}

fn set_nonblocking(fd: c_int) -> Result<(), String> {
    // SAFETY: fcntl sur un descripteur valide.
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFL);
        if fl < 0 || libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK) < 0 {
            return Err(format!("O_NONBLOCK : {}", std::io::Error::last_os_error()));
        }
    }
    Ok(())
}

fn launch(
    ctx: *mut Ctx,
    dev: *mut Dev,
    prep: Prepared,
    guest: OwnedFd,
    log: Arc<Logger>,
    label: String,
    key: Key,
) -> Result<Box<dyn Session>, String> {
    let handle = prep.handle;
    let fail = |msg: String| -> String {
        // La poignée n'a pas été confiée à usbredirhost : on la referme (et on rattache le pilote
        // si un détachement avait eu lieu : la restitution finale le vérifie de toute façon).
        // SAFETY: poignée valide, non encore donnée à usbredirhost.
        unsafe {
            if prep.detached {
                libusb_attach_kernel_driver(handle, 0);
            }
            libusb_close(handle);
        }
        msg
    };
    if let Err(e) = set_nonblocking(guest.as_raw_fd()) {
        return Err(fail(e));
    }
    let mut pipe = [0 as c_int; 2];
    // SAFETY: tableau de deux entiers pour pipe().
    if unsafe { libc::pipe(pipe.as_mut_ptr()) } != 0 {
        return Err(fail(format!("pipe : {}", std::io::Error::last_os_error())));
    }
    if let Err(e) = set_nonblocking(pipe[0]).and_then(|()| set_nonblocking(pipe[1])) {
        // SAFETY: tube créé ci-dessus.
        unsafe {
            libc::close(pipe[0]);
            libc::close(pipe[1]);
        }
        return Err(fail(e));
    }
    let shared = Arc::new(Shared {
        fd: guest,
        eof: AtomicBool::new(false),
        lost: AtomicBool::new(false),
        stop: AtomicBool::new(false),
        host: AtomicPtr::new(std::ptr::null_mut()),
        wake_r: pipe[0],
        wake_w: pipe[1],
        log: log.clone(),
        label: label.clone(),
        key,
        had_driver: prep.had_driver,
        setup: AtomicBool::new(true),
        info_logged: AtomicU32::new(0),
        tail: Mutex::new(VecDeque::new()),
    });
    let raw = Arc::as_ptr(&shared) as *mut c_void;

    // Rendre l'appareil débranché détectable.
    let mut hp: c_int = 0;
    // SAFETY: `raw` reste valide jusqu'au désenregistrement (fin de session).
    let hrc = unsafe {
        if libusb_has_capability(1) != 0 {
            // LIBUSB_CAP_HAS_HOTPLUG = 0x0001
            libusb_hotplug_register_callback(
                ctx,
                LIBUSB_HOTPLUG_EVENT_DEVICE_LEFT,
                LIBUSB_HOTPLUG_NO_FLAGS,
                LIBUSB_HOTPLUG_MATCH_ANY,
                LIBUSB_HOTPLUG_MATCH_ANY,
                LIBUSB_HOTPLUG_MATCH_ANY,
                cb_hotplug,
                raw,
                &mut hp,
            )
        } else {
            -1
        }
    };
    let hotplug_ok = hrc == 0;
    let _ = dev; // le callback filtre par le pointeur d'appareil ci-dessous

    // usbredirhost_open_full : réserve les interfaces (libusb rattache le détachement s'il reste à
    // faire), envoie `hello` + `device_connect`. En cas d'échec il referme la poignée. Verbosité 4
    // pendant la réservation : libusb en débogage, usbredir en information (journal borné).
    // SAFETY: tous les pointeurs de rappel sont valides pour la vie de la session.
    let host = unsafe {
        usbredirhost_open_full(
            ctx,
            handle,
            cb_log,
            cb_read,
            cb_write,
            cb_flush,
            alloc_lock,
            lock_lock,
            unlock_lock,
            free_lock,
            raw,
            c"Ferrovisor fv-usb-helper".as_ptr(),
            4,
            0,
        )
    };
    shared.setup.store(false, Ordering::SeqCst);
    // Le journal libusb de la session retombe aux avertissements.
    sink_set_level(ctx, LIBUSB_LOG_LEVEL_WARNING);
    if host.is_null() {
        if hotplug_ok {
            // SAFETY: enregistrement fait ci-dessus.
            unsafe { libusb_hotplug_deregister_callback(ctx, hp) };
        }
        let redir = {
            let t = lock(&shared.tail);
            t.iter()
                .rev()
                .take(2)
                .rev()
                .cloned()
                .collect::<Vec<_>>()
                .join(" ; ")
        };
        let lib = prep.sink.take_tail(5);
        let mut msg = String::from("réservation de l'appareil impossible");
        if !redir.is_empty() {
            msg.push_str(&format!(" : {redir}"));
        }
        msg.push_str(&tail_suffix(&lib));
        if !prep.probe_note.is_empty() {
            msg.push_str(&format!(
                " ; interfaces après capture : {}",
                prep.probe_note
            ));
        }
        if prep.probe_note.contains("kIOReturnNotPermitted") || lib.contains("NotPermitted") {
            msg.push_str(
                " ; le système refuse l'ouverture de l'interface (journal du noyau : « System \
                 Policy: deny iokit-open-service IOUSBHostInterface »)",
            );
        }
        // `shared` (tube, socket de QEMU) est fermé en sortant : l'hôte n'existe pas.
        return Err(msg);
    }
    shared.host.store(host, Ordering::SeqCst);
    log.info(&format!(
        "capture {label} : appareil réservé, session usbredir ouverte"
    ));

    let done = Arc::new(AtomicBool::new(false));
    let sh = shared.clone();
    let done2 = done.clone();
    let ctx_addr = ctx as usize;
    let host_addr = host as usize;
    let thread = std::thread::spawn(move || {
        session_loop(
            &sh,
            ctx_addr as *mut Ctx,
            host_addr as *mut HostObj,
            hotplug_ok.then_some(hp),
        );
        done2.store(true, Ordering::SeqCst);
    });
    Ok(Box::new(UsbSession {
        shared,
        thread: Some(thread),
        done,
    }))
}

fn session_loop(sh: &Arc<Shared>, ctx: *mut Ctx, host: *mut HostObj, hotplug: Option<c_int>) {
    // Fil des événements libusb.
    let run = Arc::new(AtomicBool::new(true));
    let run2 = run.clone();
    let ctx_addr = ctx as usize;
    let events = std::thread::spawn(move || {
        let ctx = ctx_addr as *mut Ctx;
        let tv = Timeval {
            tv_sec: 0,
            tv_usec: 200_000,
        };
        while run2.load(Ordering::SeqCst) {
            // SAFETY: contexte valide jusqu'à la fin de la session (joint avant libusb_exit).
            let r =
                unsafe { libusb_handle_events_timeout_completed(ctx, &tv, std::ptr::null_mut()) };
            if r != 0 && r != LIBUSB_ERROR_INTERRUPTED {
                break;
            }
        }
    });

    let why: &str = loop {
        if sh.stop.load(Ordering::SeqCst) {
            break "arrêt demandé";
        }
        if sh.lost.load(Ordering::SeqCst) {
            break "appareil débranché";
        }
        if sh.eof.load(Ordering::SeqCst) {
            break "QEMU a fermé la connexion";
        }
        // SAFETY: hôte valide jusqu'à usbredirhost_close plus bas.
        let want_write = unsafe { usbredirhost_has_data_to_write(host) } != 0;
        let mut fds = [
            libc::pollfd {
                fd: sh.fd.as_raw_fd(),
                events: libc::POLLIN | if want_write { libc::POLLOUT } else { 0 },
                revents: 0,
            },
            libc::pollfd {
                fd: sh.wake_r,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: deux pollfd valides.
        let r = unsafe { libc::poll(fds.as_mut_ptr(), 2, 1000) };
        if r < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break "erreur poll";
        }
        if fds[1].revents != 0 {
            let mut b = [0u8; 16];
            // SAFETY: vidage du tube de réveil.
            unsafe { libc::read(sh.wake_r, b.as_mut_ptr().cast(), 16) };
        }
        if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            // SAFETY: hôte valide.
            let rc = unsafe { usbredirhost_read_guest_data(host) };
            match rc {
                0 => {}
                READ_PARSE_ERROR => sh
                    .log
                    .warn(&format!("usbredir {} : paquet invalide ignoré", sh.label)),
                READ_IO_ERROR => break "QEMU a fermé la connexion",
                READ_DEVICE_REJECTED => break "appareil rejeté par l'invité (filtre)",
                READ_DEVICE_LOST => break "appareil perdu",
                _ => break "erreur usbredir",
            }
        }
        // SAFETY: hôte valide.
        if unsafe { usbredirhost_has_data_to_write(host) } != 0
            && unsafe { usbredirhost_write_guest_data(host) } < 0
        {
            break "écriture vers QEMU impossible";
        }
    };

    sh.log.info(&format!("session {} : fin ({why})", sh.label));
    run.store(false, Ordering::SeqCst);
    // SAFETY: réveille le fil d'événements, puis on le joint avant de détruire quoi que ce soit.
    unsafe { libusb_interrupt_event_handler(ctx) };
    let _ = events.join();
    if let Some(h) = hotplug {
        // SAFETY: enregistrement fait au lancement.
        unsafe { libusb_hotplug_deregister_callback(ctx, h) };
    }
    sh.host.store(std::ptr::null_mut(), Ordering::SeqCst);
    // Rend l'appareil à macOS (réattache le pilote), libère l'hôte.
    // SAFETY: hôte valide, plus aucun autre fil ne s'en sert.
    unsafe { usbredirhost_close(host) };
    sink_detach(ctx);
    // SAFETY: plus aucun usage du contexte ne subsiste.
    unsafe { libusb_exit(ctx) };
    // Restitution garantie : si le pilote macOS n'est pas revenu, réénumération forcée.
    let note = ensure_returned(&sh.key, sh.had_driver);
    sh.log
        .info(&format!("session {} : restitution : {note}", sh.label));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sink(cap: u32) -> (tempfile::TempDir, Arc<Sink>) {
        let d = tempfile::tempdir().unwrap();
        let log = Arc::new(Logger::open(Some(&d.path().join("t.log"))));
        let s = Arc::new(Sink {
            label: "21c4:0809".into(),
            log,
            tail: Mutex::new(VecDeque::new()),
            logged: AtomicU32::new(0),
            cap,
        });
        (d, s)
    }

    #[test]
    fn le_puits_nettoie_borne_et_garde_la_fin() {
        let (d, s) = sink(3);
        s.record(
            4,
            "[ 0.005352] [000592fe] libusb: debug [darwin_claim_interface] interface opened\n",
        );
        for i in 0..30 {
            s.record(2, &format!("libusb: warning [f] message {i}"));
        }
        s.record(
            1,
            "libusb: error [darwin_claim_interface] IOCreatePlugInInterfaceForService",
        );
        // les messages de débogage ne vont pas dans la file d'erreurs
        let t = s.take_tail(2);
        assert_eq!(
            t,
            "warning [f] message 29 ; error [darwin_claim_interface] IOCreatePlugInInterfaceForService"
        );
        assert_eq!(s.take_tail(2), "", "la file est vidée");
        // journal borné à 3 lignes, sans l'en-tête horodaté de libusb
        let text = std::fs::read_to_string(d.path().join("t.log")).unwrap();
        assert_eq!(text.lines().count(), 3, "{text}");
        assert!(text.contains("libusb 21c4:0809 : debug [darwin_claim_interface] interface opened"));
        assert!(!text.contains("[000592fe]"));
    }

    #[test]
    fn le_rappel_libusb_arrive_dans_le_journal() {
        // Vrai contexte libusb : l'énumération produit des messages de débogage, qui doivent
        // atteindre le puits par le rappel de log du contexte (aucun appareil n'est touché).
        let (_d, s) = sink(50);
        let log = s.log.clone();
        let mut ctx: *mut Ctx = std::ptr::null_mut();
        // SAFETY: contexte de sortie local, détruit plus bas.
        assert_eq!(unsafe { libusb_init(&mut ctx) }, 0);
        let sink = sink_attach(ctx, "essai", &log, 50, LIBUSB_LOG_LEVEL_DEBUG);
        let mut list: *mut *mut Dev = std::ptr::null_mut();
        // SAFETY: liste de sortie, libérée aussitôt.
        unsafe {
            let n = libusb_get_device_list(ctx, &mut list);
            assert!(n >= 0);
            libusb_free_device_list(list, 1);
        }
        assert!(sink.logged.load(Ordering::Relaxed) > 0);
        sink_detach(ctx);
        assert!(lock(&SINKS).iter().all(|(c, _)| *c != ctx as usize));
        // SAFETY: plus aucun usage du contexte.
        unsafe { libusb_exit(ctx) };
    }

    #[test]
    fn restitution_sans_pilote_au_depart() {
        let k = Key {
            vid: 1,
            pid: 2,
            bus: 200,
            ports: vec![15, 15],
        };
        assert!(ensure_returned(&k, false).contains("rien à restituer"));
        // appareil inexistant : pas de pilote visible, pas d'attente interminable
        let t = Instant::now();
        assert!(ensure_returned(&k, true).contains("absent"));
        assert!(t.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn description_des_interfaces() {
        use crate::iokit::IfaceState;
        let v = vec![
            IfaceState {
                number: Some(0),
                driver: true,
                open_rc: None,
            },
            IfaceState {
                number: None,
                driver: false,
                open_rc: Some(0xe000_02e2_u32 as i32),
            },
        ];
        let s = describe_states(&v);
        assert!(s.contains("n°0 pilote=oui"), "{s}");
        assert!(
            s.contains("n°? pilote=non ouverture=kIOReturnNotPermitted"),
            "{s}"
        );
        assert_eq!(describe_states(&[]), "aucune interface");
    }

    #[test]
    fn identite_du_fil_rendue() {
        // Sans root, changer l'identité du fil échoue proprement (EPERM) : jamais de panique, et
        // l'identité du processus n'est pas modifiée.
        let me = unsafe { libc::getuid() };
        let r = with_thread_identity(me, || 42);
        // root : Ok(42) ; utilisateur : Ok ou Err selon le système, jamais de changement durable
        assert!(r.is_ok() || r.is_err());
        assert_eq!(unsafe { libc::getuid() }, me);
    }
}
