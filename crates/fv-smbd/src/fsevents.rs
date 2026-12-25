//! Changements d'un dossier du Mac, signalés par FSEvents (sous-dossiers compris).
//!
//! macOS appelle une fonction sur une file d'exécution à lui : elle ne fait que ranger les chemins et
//! écrire un octet dans un tube, que la boucle du serveur attend en même temps que le client.

use std::ffi::{c_char, c_void, CStr, CString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

pub const CREATED: u32 = 0x100;
pub const RENAMED: u32 = 0x800;
/// Seulement des attributs étendus ou des informations du Finder : invisible depuis Windows.
const INVISIBLE: u32 = 0x2000 | 0x8000;
const ITEM_CHANGES: u32 = 0x100 | 0x200 | 0x400 | 0x800 | 0x1000 | 0x4000 | INVISIBLE;
/// macOS a perdu des évènements : il faut relire.
const LOST: u32 = 0x1 | 0x2 | 0x4;
/// Au-delà, on demande une relecture plutôt que de garder les noms.
const MAX_QUEUED: usize = 4096;

/// Un chemin changé et ses drapeaux FSEvents.
pub type Change = (PathBuf, u32);

#[derive(Default)]
struct Queue {
    changes: Vec<Change>,
    lost: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: OwnedFd,
}

impl Shared {
    fn push(&self, path: &CStr, flags: u32) {
        let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        if flags & LOST != 0 || q.changes.len() >= MAX_QUEUED {
            q.lost = true;
            q.changes.clear();
        } else if flags & ITEM_CHANGES & !INVISIBLE != 0 && !q.lost {
            let p = PathBuf::from(std::ffi::OsStr::from_bytes(path.to_bytes()));
            q.changes.push((p, flags));
        }
    }

    fn wake(&self) {
        // SAFETY: tube non bloquant ouvert ; plein, il réveille déjà le lecteur.
        unsafe { libc::write(self.wake.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
    }
}

/// Surveillances d'une connexion : un flux par dossier racine, une seule file.
pub struct FsWatcher {
    shared: Arc<Shared>,
    pipe: OwnedFd,
    streams: Vec<(PathBuf, Stream)>,
}

impl FsWatcher {
    pub fn new() -> io::Result<Self> {
        let mut fds = [0; 2];
        // SAFETY: `fds` reçoit deux descripteurs neufs, aussitôt possédés.
        let (pipe, wake) = unsafe {
            if libc::pipe(fds.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            for f in fds {
                libc::fcntl(f, libc::F_SETFL, libc::O_NONBLOCK);
                libc::fcntl(f, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
        };
        let queue = Mutex::default();
        Ok(Self {
            shared: Arc::new(Shared { queue, wake }),
            pipe,
            streams: Vec::new(),
        })
    }

    /// Descripteur lisible quand des changements attendent.
    pub fn fd(&self) -> RawFd {
        self.pipe.as_raw_fd()
    }

    /// Surveille `root` (chemin réel) ; sans effet si c'est déjà le cas.
    pub fn watch(&mut self, root: &Path) -> io::Result<()> {
        if self.streams.iter().any(|(p, _)| p == root) {
            return Ok(());
        }
        let s = Stream::start(root, self.shared.clone())?;
        self.streams.push((root.to_path_buf(), s));
        Ok(())
    }

    /// Changements depuis le dernier appel, et `true` si macOS en a perdu.
    pub fn take(&mut self) -> (Vec<Change>, bool) {
        let mut b = [0u8; 64];
        // SAFETY: lecture non bloquante dans un tampon local.
        while unsafe { libc::read(self.fd(), b.as_mut_ptr().cast(), b.len()) } > 0 {}
        let mut q = self.shared.queue.lock();
        let q = std::mem::take(&mut **q.as_mut().unwrap_or_else(|e| e.get_mut()));
        (q.changes, q.lost)
    }
}

type Ref = *mut c_void;
type Callback =
    extern "C" fn(Ref, *mut c_void, usize, *const *const c_char, *const u32, *const u64);

#[repr(C)]
struct Context {
    version: isize,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    description: *const c_void,
}

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn FSEventStreamCreate(
        alloc: Ref,
        cb: Callback,
        ctx: *const Context,
        paths: Ref,
        since: u64,
        latency: f64,
        flags: u32,
    ) -> Ref;
    fn FSEventStreamSetDispatchQueue(s: Ref, q: Ref);
    fn FSEventStreamStart(s: Ref) -> u8;
    fn FSEventStreamStop(s: Ref);
    fn FSEventStreamInvalidate(s: Ref);
    fn FSEventStreamRelease(s: Ref);
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFTypeArrayCallBacks: c_void;
    fn CFStringCreateWithFileSystemRepresentation(alloc: Ref, s: *const c_char) -> Ref;
    fn CFArrayCreate(alloc: Ref, v: *const Ref, n: isize, cb: *const c_void) -> Ref;
    fn CFRelease(r: Ref);
}

extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: Ref) -> Ref;
    fn dispatch_sync_f(q: Ref, ctx: *mut c_void, f: extern "C" fn(*mut c_void));
    fn dispatch_release(q: Ref);
}

const SINCE_NOW: u64 = u64::MAX;
/// Premier évènement transmis tout de suite, détail par fichier.
const FLAGS: u32 = 0x2 | 0x10;
/// Regroupement des évènements suivants (secondes).
const LATENCY: f64 = 0.1;

extern "C" fn on_events(
    _s: Ref,
    info: *mut c_void,
    n: usize,
    paths: *const *const c_char,
    flags: *const u32,
    _ids: *const u64,
) {
    // SAFETY: `info` est le `Shared` gardé en vie par `Stream` ; macOS fournit `n` chemins et drapeaux.
    unsafe {
        let shared = &*info.cast::<Shared>();
        for i in 0..n {
            shared.push(CStr::from_ptr(*paths.add(i)), *flags.add(i));
        }
        shared.wake();
    }
}

extern "C" fn nothing(_: *mut c_void) {}

struct Stream {
    stream: Ref,
    queue: Ref,
    _shared: Arc<Shared>,
}

// SAFETY: un flux et sa file n'appartiennent pas au fil qui les crée ; un seul fil les manipule à la fois.
unsafe impl Send for Stream {}

impl Stream {
    fn start(root: &Path, shared: Arc<Shared>) -> io::Result<Self> {
        let c = CString::new(root.as_os_str().as_bytes())?;
        let fail = || io::Error::other("FSEvents indisponible");
        // SAFETY: objets créés ici et libérés ici ou dans `Drop` ; `info` vit autant que `_shared`.
        unsafe {
            let null = std::ptr::null_mut();
            let path = CFStringCreateWithFileSystemRepresentation(null, c.as_ptr());
            if path.is_null() {
                return Err(fail());
            }
            let list = CFArrayCreate(null, &path, 1, &raw const kCFTypeArrayCallBacks);
            CFRelease(path);
            if list.is_null() {
                return Err(fail());
            }
            let ctx = Context {
                version: 0,
                info: Arc::as_ptr(&shared).cast_mut().cast(),
                retain: std::ptr::null(),
                release: std::ptr::null(),
                description: std::ptr::null(),
            };
            let stream =
                FSEventStreamCreate(null, on_events, &ctx, list, SINCE_NOW, LATENCY, FLAGS);
            CFRelease(list);
            if stream.is_null() {
                return Err(fail());
            }
            let queue = dispatch_queue_create(c"io.github.ferrovisor.smbd.fsevents".as_ptr(), null);
            FSEventStreamSetDispatchQueue(stream, queue);
            let started = FSEventStreamStart(stream) != 0;
            let s = Self {
                stream,
                queue,
                _shared: shared,
            };
            if started {
                Ok(s)
            } else {
                Err(fail())
            }
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: flux et file valides. Le passage synchrone par la file attend la fin d'un appel en cours :
        // plus personne n'utilise `_shared` ensuite.
        unsafe {
            FSEventStreamStop(self.stream);
            FSEventStreamInvalidate(self.stream);
            FSEventStreamRelease(self.stream);
            dispatch_sync_f(self.queue, std::ptr::null_mut(), nothing);
            dispatch_release(self.queue);
        }
    }
}
