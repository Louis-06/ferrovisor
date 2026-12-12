//! Accès aux appareils : libusb (statique) pour énumérer, ouvrir et capturer (détachement du
//! pilote macOS, permis parce que le démon est root) ; bibliothèque officielle `usbredirhost`
//! (SPICE, 0.15.0, statique) pour le protocole usbredir. Aucun protocole n'est réimplémenté ici.
//!
//! Une capture = un contexte libusb dédié, un fil d'événements libusb et un fil de session qui
//! relaie les octets entre le socket de QEMU et `usbredirhost`. La session se termine quand QEMU
//! ferme son extrémité, que l'appareil est débranché, ou sur ordre : l'appareil est alors rendu
//! à macOS (`usbredirhost_close` → `libusb_attach_kernel_driver`).

use std::ffi::{c_char, c_int, c_void, CStr};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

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
    if level <= 2 {
        sh.log.warn(&format!("usbredir {} : {m}", sh.label));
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
        // Le contexte créé par `scan` devient celui de la session si l'appareil est trouvé.
        let r = scan(
            Some((d.vid, d.pid, d.bus, &d.ports)),
            |ctx, dev, _entry| -> Result<Box<dyn Session>, (String, *mut Ctx)> {
                let mut h: *mut Handle = std::ptr::null_mut();
                // SAFETY: appareil valide ; la poignée garde sa propre référence.
                let rc = unsafe { libusb_open(dev, &mut h) };
                if rc != 0 {
                    return Err((format!("libusb_open : {}", err_name(rc)), ctx));
                }
                match launch(ctx, dev, h, guest, log.clone(), label.clone()) {
                    Ok(s) => Ok(s),
                    Err(e) => Err((e, ctx)),
                }
            },
            &mut all,
        )?;
        match r {
            None => Err("appareil introuvable".into()),
            Some(Ok(s)) => Ok(s),
            Some(Err((e, ctx))) => {
                // SAFETY: la session n'a pas démarré : le contexte est encore à nous.
                unsafe { libusb_exit(ctx) };
                Err(e)
            }
        }
    }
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
    handle: *mut Handle,
    guest: OwnedFd,
    log: Arc<Logger>,
    label: String,
) -> Result<Box<dyn Session>, String> {
    set_nonblocking(guest.as_raw_fd())?;
    let mut pipe = [0 as c_int; 2];
    // SAFETY: tableau de deux entiers pour pipe().
    if unsafe { libc::pipe(pipe.as_mut_ptr()) } != 0 {
        return Err(format!("pipe : {}", std::io::Error::last_os_error()));
    }
    set_nonblocking(pipe[0])?;
    set_nonblocking(pipe[1])?;
    let shared = Arc::new(Shared {
        fd: guest,
        eof: AtomicBool::new(false),
        lost: AtomicBool::new(false),
        stop: AtomicBool::new(false),
        host: AtomicPtr::new(std::ptr::null_mut()),
        wake_r: pipe[0],
        wake_w: pipe[1],
        log: log.clone(),
        label,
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

    // usbredirhost_open_full : détache le pilote macOS (root), réserve les interfaces, envoie
    // `hello` + `device_connect`. En cas d'échec il referme la poignée.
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
            2,
            0,
        )
    };
    if host.is_null() {
        if hotplug_ok {
            // SAFETY: enregistrement fait ci-dessus.
            unsafe { libusb_hotplug_deregister_callback(ctx, hp) };
        }
        return Err(
            "libusb n'a pas pu réserver l'appareil (détachement du pilote macOS refusé \
                    ou appareil occupé)"
                .into(),
        );
    }
    shared.host.store(host, Ordering::SeqCst);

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
    unsafe {
        usbredirhost_close(host);
        libusb_exit(ctx);
    }
}
