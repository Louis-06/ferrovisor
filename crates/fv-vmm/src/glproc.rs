//! Moteur OpenGL des VM Linux dans son propre processus. `vrend` (virglrenderer) traduit en OpenGL des commandes et des
//! shaders écrits par l'invité : c'est une grande bibliothèque C, et elle tournait dans le processus de la machine. Elle
//! tourne ici dans un processus fils (`fv-vmm --gl-server`), dans un bac à sable sans réseau, sans programmes et sans
//! accès aux fichiers de l'utilisateur. Un moteur 3D détourné ne tient plus que la carte graphique et la RAM de sa VM.
//!
//! - commandes : une prise Unix, messages de mots de 32 bits `[opération, nombre de mots, mots…]`. Les commandes sans
//!   résultat ne sont pas attendues ; celles dont dépend la mémoire de l'invité le sont (support détaché, transferts) ;
//! - RAM de l'invité et pixels de l'écran : mémoire partagée ; descripteurs : une seconde prise (`SCM_RIGHTS`).
//!
//! Windows n'en a pas besoin : sans OpenGL, la bibliothèque ne fait que relayer vers ses processus de rendu, déjà isolés.

use std::collections::{HashMap, HashSet};
use std::ffi::c_int;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::mem::{GuestMemory, HostRegion};
use crate::virgl::{self, CreateArgs, CreateBlobArgs, FenceEvent, VBox, Virgl};

const OP_RAM: u32 = 1;
const OP_FILL_CAPS: u32 = 2;
const OP_RESET: u32 = 3;
const OP_CTX_CREATE: u32 = 4;
const OP_CTX_DESTROY: u32 = 5;
const OP_SUBMIT: u32 = 6;
const OP_CREATE_BLOB: u32 = 7;
const OP_UNREF: u32 = 8;
const OP_ATTACH_IOV: u32 = 9;
const OP_DETACH_IOV: u32 = 10;
const OP_MAP_INFO: u32 = 11;
const OP_SHARE: u32 = 12;
const OP_CTX_ATTACH: u32 = 13;
const OP_CTX_DETACH: u32 = 14;
const OP_CTX_FENCE: u32 = 15;
const OP_POLL: u32 = 16;
const OP_RESOURCE_CREATE: u32 = 17;
const OP_TO_HOST: u32 = 18;
const OP_FROM_HOST: u32 = 19;
const OP_READ_PIXELS: u32 = 20;
const OP_FENCE: u32 = 21;

/// Réponse : état, descripteur envoyé (0 ou 1), puis données.
const EV_REPLY: u32 = 100;
const EV_FENCE: u32 = 101;
const EV_POLLED: u32 = 102;

/// Le plus gros message : un tampon de commandes (`MAX_SUBMIT`, 64 Mio) et son en-tête.
const MAX_WORDS: usize = (64 << 20) / 4 + 16;
/// La plus grosse réponse : un capset.
const MAX_REPLY_WORDS: usize = 64 << 10;
const SOCKET_BUFFER: c_int = 1 << 20;

/// Capsets que le moteur OpenGL peut offrir.
const CAPSETS: [u32; 3] = [
    virgl::CAPSET_VIRGL,
    virgl::CAPSET_VIRGL2,
    virgl::CAPSET_VENUS,
];

fn lo_hi(v: u64) -> [u32; 2] {
    [v as u32, (v >> 32) as u32]
}

fn join(lo: u32, hi: u32) -> u64 {
    u64::from(lo) | u64::from(hi) << 32
}

fn as_bytes(w: &[u32]) -> &[u8] {
    // SAFETY: un tableau d'entiers se lit comme des octets (les deux processus ont le même boutisme).
    unsafe { std::slice::from_raw_parts(w.as_ptr().cast(), w.len() * 4) }
}

fn as_bytes_mut(w: &mut [u32]) -> &mut [u8] {
    // SAFETY: tout octet est valide dans un entier.
    unsafe { std::slice::from_raw_parts_mut(w.as_mut_ptr().cast(), w.len() * 4) }
}

fn write_msg(s: &mut UnixStream, op: u32, words: &[u32]) -> io::Result<()> {
    if words.len() <= 1024 {
        let mut m = Vec::with_capacity(words.len() + 2);
        m.extend_from_slice(&[op, words.len() as u32]);
        m.extend_from_slice(words);
        return s.write_all(as_bytes(&m));
    }
    s.write_all(as_bytes(&[op, words.len() as u32]))?;
    s.write_all(as_bytes(words))
}

/// Lit un message d'au plus `max` mots.
fn read_msg(s: &mut impl Read, max: usize) -> io::Result<(u32, Vec<u32>)> {
    let mut h = [0u32; 2];
    s.read_exact(as_bytes_mut(&mut h))?;
    let n = h[1] as usize;
    if n > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "message trop long",
        ));
    }
    let mut w = vec![0u32; n];
    s.read_exact(as_bytes_mut(&mut w))?;
    Ok((h[0], w))
}

const CMSG_SPACE: usize = 32;

/// Zone de contrôle d'un message, alignée comme l'exige `cmsghdr`.
#[repr(C, align(8))]
struct Control([u8; CMSG_SPACE]);

fn send_fd(s: &UnixStream, fd: RawFd) -> io::Result<()> {
    let mut byte = 1u8;
    let mut iov = libc::iovec {
        iov_base: (&mut byte as *mut u8).cast(),
        iov_len: 1,
    };
    let mut c = Control([0; CMSG_SPACE]);
    // SAFETY: structures locales vivantes pendant l'appel ; CMSG_SPACE(4) = 16 octets tiennent dans `Control`.
    unsafe {
        let mut m: libc::msghdr = std::mem::zeroed();
        m.msg_iov = &mut iov;
        m.msg_iovlen = 1;
        m.msg_control = c.0.as_mut_ptr().cast();
        m.msg_controllen = libc::CMSG_SPACE(4);
        let h = libc::CMSG_FIRSTHDR(&m);
        (*h).cmsg_level = libc::SOL_SOCKET;
        (*h).cmsg_type = libc::SCM_RIGHTS;
        (*h).cmsg_len = libc::CMSG_LEN(4);
        std::ptr::write_unaligned(libc::CMSG_DATA(h).cast::<c_int>(), fd);
        if libc::sendmsg(s.as_raw_fd(), &m, 0) != 1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn recv_fd(s: &UnixStream) -> io::Result<OwnedFd> {
    let mut byte = 0u8;
    let mut iov = libc::iovec {
        iov_base: (&mut byte as *mut u8).cast(),
        iov_len: 1,
    };
    let mut c = Control([0; CMSG_SPACE]);
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
    // SAFETY: structures locales vivantes pendant l'appel ; les descripteurs reçus nous appartiennent.
    unsafe {
        let mut m: libc::msghdr = std::mem::zeroed();
        m.msg_iov = &mut iov;
        m.msg_iovlen = 1;
        m.msg_control = c.0.as_mut_ptr().cast();
        m.msg_controllen = libc::CMSG_SPACE(4);
        let n = libc::recvmsg(s.as_raw_fd(), &mut m, 0);
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        let h = libc::CMSG_FIRSTHDR(&m);
        if n != 1
            || h.is_null()
            || (*h).cmsg_level != libc::SOL_SOCKET
            || (*h).cmsg_type != libc::SCM_RIGHTS
            || (*h).cmsg_len != libc::CMSG_LEN(4)
        {
            return Err(bad("descripteur attendu"));
        }
        let fd = std::ptr::read_unaligned(libc::CMSG_DATA(h).cast::<c_int>());
        if fd < 0 {
            return Err(bad("descripteur attendu"));
        }
        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

/// Une copie du descripteur, à l'appelant.
fn dup(fd: RawFd) -> Option<OwnedFd> {
    // SAFETY: nouveau descripteur, à nous s'il est valide.
    let n = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    // SAFETY: descripteur valide que personne d'autre ne possède.
    (n >= 0).then(|| unsafe { OwnedFd::from_raw_fd(n) })
}

fn box_words(b: &VBox) -> [u32; 6] {
    [b.x, b.y, b.z, b.w, b.h, b.d]
}

fn fence_words(e: FenceEvent) -> [u32; 4] {
    let [lo, hi] = lo_hi(e.fence_id);
    [e.ctx_id, e.ring_idx, lo, hi]
}

// ---- Côté machine -------------------------------------------------------------------------------

struct Reply {
    status: c_int,
    has_fd: bool,
    data: Vec<u32>,
}

/// Le processus du moteur OpenGL, vu de la machine. Un seul par processus, gardé au redémarrage de l'invité (le bac à
/// sable de la machine interdit d'en lancer un autre). Rien de ce qu'il répond n'est cru : ni tailles ni adresses.
pub struct Client {
    tx: Mutex<UnixStream>,
    replies: Mutex<Receiver<Reply>>,
    fds: UnixStream,
    dead: Arc<AtomicBool>,
    polling: Arc<AtomicBool>,
    capsets: Vec<(u32, u32, u32)>,
    /// RAM de l'invité partagée avec le moteur : adresse dans ce processus et taille.
    ram: Mutex<(usize, u64)>,
    /// Pixels relus par le moteur.
    staging: HostRegion,
    /// Blobs projetés ici : adresse et taille.
    maps: Mutex<HashMap<u32, HostRegion>>,
    /// Ressources qui ont un support dans la RAM de l'invité.
    backed: Mutex<HashSet<u32>>,
}

static CLIENT: Mutex<Option<Arc<Client>>> = Mutex::new(None);

impl Client {
    /// Le moteur de ce processus, lancé au besoin, avec la RAM de la machine courante.
    fn open(prefix: Option<&Path>, mem: &GuestMemory, staging: usize) -> Result<Arc<Self>, String> {
        let mut g = CLIENT.lock().unwrap();
        let c = match g.as_ref() {
            Some(c) => c.clone(),
            None => {
                let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                let c = Arc::new(Self::spawn(&exe, prefix, staging)?);
                *g = Some(c.clone());
                c
            }
        };
        if c.dead.load(Ordering::Acquire) {
            return Err("le moteur OpenGL s'est arrêté : démarrez la VM à nouveau".into());
        }
        c.share_ram(mem)?;
        Ok(c)
    }

    fn spawn(exe: &Path, prefix: Option<&Path>, staging: usize) -> Result<Self, String> {
        use std::os::unix::process::CommandExt;
        let err = |e: io::Error| format!("processus du moteur OpenGL : {e}");
        let prefix = virgl::find_prefix(prefix).ok_or("pile 3D introuvable")?;
        let (tx, tx_child) = UnixStream::pair().map_err(err)?;
        let (fds, fds_child) = UnixStream::pair().map_err(err)?;
        for s in [&tx, &tx_child] {
            for o in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
                // SAFETY: option entière d'une prise ouverte ; un refus ne change que le débit.
                unsafe {
                    libc::setsockopt(
                        s.as_raw_fd(),
                        libc::SOL_SOCKET,
                        o,
                        (&SOCKET_BUFFER as *const c_int).cast(),
                        4,
                    )
                };
            }
        }
        // Le moteur annonce le descripteur avant : une attente plus longue serait un mensonge de sa part.
        fds.set_read_timeout(Some(Duration::from_secs(2)))
            .map_err(err)?;
        let (staging, staging_fd) = HostRegion::shared(staging).map_err(err)?;
        let inherited = [
            tx_child.as_raw_fd(),
            fds_child.as_raw_fd(),
            staging_fd.as_raw_fd(),
        ];
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--gl-server")
            .args(inherited.map(|f| f.to_string()))
            .arg(staging.len().to_string())
            .arg(&prefix)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null());
        // SAFETY: seulement `fcntl` entre fork et exec.
        unsafe {
            cmd.pre_exec(move || {
                for f in inherited {
                    if libc::fcntl(f, libc::F_SETFD, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn().map_err(err)?;
        drop((tx_child, fds_child, staging_fd));

        let mut rx = io::BufReader::with_capacity(64 << 10, tx.try_clone().map_err(err)?);
        let (dead, polling) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let (reply_tx, replies) = sync_channel(4);
        let (d, p) = (dead.clone(), polling.clone());
        std::thread::Builder::new()
            .name("gl-engine".into())
            .spawn(move || {
                while let Ok((op, w)) = read_msg(&mut rx, MAX_REPLY_WORDS) {
                    match (op, w.as_slice()) {
                        (EV_REPLY, [status, has_fd, data @ ..]) => {
                            let r = Reply {
                                status: *status as c_int,
                                has_fd: *has_fd != 0,
                                data: data.to_vec(),
                            };
                            if reply_tx.send(r).is_err() {
                                break;
                            }
                        }
                        (EV_FENCE, &[ctx_id, ring_idx, lo, hi]) => virgl::emit_fence(FenceEvent {
                            ctx_id,
                            ring_idx,
                            fence_id: join(lo, hi),
                        }),
                        (EV_POLLED, _) => p.store(false, Ordering::Release),
                        _ => break,
                    }
                }
                d.store(true, Ordering::Release);
                drop(reply_tx);
                // Le temps qu'il écrive au journal ce qui l'arrête.
                for _ in 0..20 {
                    if !matches!(child.try_wait(), Ok(None)) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                let _ = child.kill();
                let why = child
                    .wait()
                    .map_or_else(|e| e.to_string(), |s| s.to_string());
                eprintln!("[fv-vmm] gpu3d : moteur OpenGL arrêté ({why}) : plus de 3D jusqu'au prochain démarrage de la VM");
            })
            .map_err(err)?;
        let mut c = Self {
            tx: Mutex::new(tx),
            replies: Mutex::new(replies),
            fds,
            dead,
            polling,
            capsets: Vec::new(),
            ram: Mutex::new((0, 0)),
            staging,
            maps: Mutex::default(),
            backed: Mutex::default(),
        };
        // Premier message du moteur, une fois prêt et confiné : ses capsets.
        let hello = c
            .wait()
            .filter(|r| r.status == 0)
            .ok_or("le moteur OpenGL n'a pas démarré")?;
        c.capsets = CAPSETS
            .iter()
            .zip(hello.data.chunks_exact(2))
            .map(|(id, v)| (*id, v[0], v[1]))
            .filter(|(_, _, size)| (1..=MAX_REPLY_WORDS as u32).contains(size))
            .collect();
        Ok(c)
    }

    fn wait(&self) -> Option<Reply> {
        self.replies.lock().unwrap().recv().ok()
    }

    /// Commande sans réponse. Un moteur mort se voit à `dead`.
    fn send(&self, op: u32, words: &[u32]) {
        if self.dead.load(Ordering::Acquire) {
            return;
        }
        if write_msg(&mut self.tx.lock().unwrap(), op, words).is_err() {
            self.dead.store(true, Ordering::Release);
        }
    }

    fn call(&self, op: u32, words: &[u32]) -> Result<Reply, c_int> {
        self.send(op, words);
        match self.wait() {
            Some(r) if r.status == 0 => Ok(r),
            Some(r) => Err(r.status),
            None => Err(-libc::EPIPE),
        }
    }

    fn status(&self, op: u32, words: &[u32]) -> c_int {
        self.call(op, words).map_or_else(|e| e, |_| 0)
    }

    fn share_ram(&self, mem: &GuestMemory) -> Result<(), String> {
        let fd = mem
            .shared_fd()
            .ok_or("la RAM de la VM n'est pas partageable avec le moteur OpenGL")?;
        send_fd(&self.fds, fd).map_err(|e| format!("RAM du moteur OpenGL : {e}"))?;
        self.call(OP_RAM, &lo_hi(mem.size()))
            .map_err(|e| format!("RAM du moteur OpenGL : {e}"))?;
        *self.ram.lock().unwrap() = (mem.host_ptr() as usize, mem.size());
        self.backed.lock().unwrap().clear();
        Ok(())
    }

    /// Adresses de ce processus vers positions dans la RAM partagée ; `None` : hors de la RAM.
    fn iov_words(&self, iov: &[libc::iovec], out: &mut Vec<u32>) -> Option<()> {
        let (base, size) = *self.ram.lock().unwrap();
        for v in iov {
            let off = (v.iov_base as usize).checked_sub(base)? as u64;
            off.checked_add(v.iov_len as u64).filter(|e| *e <= size)?;
            out.extend_from_slice(&lo_hi(off));
            out.push(u32::try_from(v.iov_len).ok()?);
        }
        Some(())
    }

    fn share(&self, id: u32) -> Option<OwnedFd> {
        self.call(OP_SHARE, &[id])
            .ok()
            .filter(|r| r.has_fd)
            .and_then(|_| recv_fd(&self.fds).ok())
    }
}

/// Bibliothèque de rendu : dans ce processus (Windows, sans OpenGL) ou dans le sien (Linux). Tous les appels viennent du
/// fil de travail de la carte graphique.
#[derive(Clone)]
pub enum Engine {
    Local(Virgl),
    Remote(Arc<Client>),
}

impl Engine {
    /// `gl` : moteur OpenGL (Linux). `max_pixels` : taille de la plus grande image relue, en octets.
    pub fn open(
        prefix: Option<&Path>,
        gl: bool,
        mem: &GuestMemory,
        max_pixels: usize,
    ) -> Result<Self, String> {
        if gl {
            return Client::open(prefix, mem, max_pixels).map(Self::Remote);
        }
        let api = virgl::api(prefix)?;
        api.init_once(false)?;
        Ok(Self::Local(api))
    }

    /// Le moteur s'est arrêté : plus aucune réponse ni clôture ne viendra.
    pub fn dead(&self) -> bool {
        matches!(self, Self::Remote(c) if c.dead.load(Ordering::Acquire))
    }

    pub fn reset(&self) {
        match self {
            Self::Local(a) => a.reset(),
            Self::Remote(c) => {
                let _ = c.call(OP_RESET, &[]);
                c.backed.lock().unwrap().clear();
                c.maps.lock().unwrap().clear();
            }
        }
    }

    pub fn cap_set(&self, id: u32) -> (u32, u32) {
        match self {
            Self::Local(a) => a.cap_set(id),
            Self::Remote(c) => c
                .capsets
                .iter()
                .find(|v| v.0 == id)
                .map_or((0, 0), |v| (v.1, v.2)),
        }
    }

    pub fn fill_caps(&self, id: u32, version: u32, buf: &mut [u8]) {
        match self {
            Self::Local(a) => a.fill_caps(id, version, buf),
            Self::Remote(c) => {
                if let Ok(r) = c.call(OP_FILL_CAPS, &[id, version, buf.len() as u32]) {
                    let data = as_bytes(&r.data);
                    let n = data.len().min(buf.len());
                    buf[..n].copy_from_slice(&data[..n]);
                }
            }
        }
    }

    pub fn context_create(&self, ctx: u32, flags: u32, name: &str) -> c_int {
        match self {
            Self::Local(a) => a.context_create(ctx, flags, name),
            Self::Remote(c) => {
                let mut w = vec![ctx, flags, name.len() as u32];
                w.resize(3 + name.len().div_ceil(4), 0);
                as_bytes_mut(&mut w[3..])[..name.len()].copy_from_slice(name.as_bytes());
                c.status(OP_CTX_CREATE, &w)
            }
        }
    }

    pub fn context_destroy(&self, ctx: u32) {
        match self {
            Self::Local(a) => a.context_destroy(ctx),
            Self::Remote(c) => c.send(OP_CTX_DESTROY, &[ctx]),
        }
    }

    /// Soumet des commandes. Dans l'autre processus, sans attendre : un échec y est écrit au journal.
    pub fn submit(&self, ctx: u32, mut words: Vec<u32>) -> c_int {
        match self {
            Self::Local(a) => a.submit(ctx, &mut words),
            Self::Remote(c) => {
                words.push(ctx);
                c.send(OP_SUBMIT, &words);
                0
            }
        }
    }

    /// # Safety
    /// Les `iov` doivent rester valides jusqu'à la destruction de la ressource.
    pub unsafe fn create_blob(&self, a: &CreateBlobArgs) -> c_int {
        let c = match self {
            Self::Local(api) => return api.create_blob(a),
            Self::Remote(c) => c,
        };
        let iov = if a.iovecs.is_null() {
            &[]
        } else {
            std::slice::from_raw_parts(a.iovecs, a.num_iovs as usize)
        };
        let ([b0, b1], [s0, s1]) = (lo_hi(a.blob_id), lo_hi(a.size));
        let mut w = vec![
            a.res_handle,
            a.ctx_id,
            a.blob_mem,
            a.blob_flags,
            b0,
            b1,
            s0,
            s1,
        ];
        if c.iov_words(iov, &mut w).is_none() {
            return -libc::EFAULT;
        }
        let r = c.status(OP_CREATE_BLOB, &w);
        if r == 0 && !iov.is_empty() {
            c.backed.lock().unwrap().insert(a.res_handle);
        }
        r
    }

    /// La ressource existe-t-elle ? (Dans l'autre processus, sa création l'a déjà vérifié.)
    pub fn exists(&self, id: u32) -> bool {
        match self {
            Self::Local(a) => a.info(id).is_some(),
            Self::Remote(_) => true,
        }
    }

    pub fn resource_unref(&self, id: u32) {
        match self {
            Self::Local(a) => a.resource_unref(id),
            Self::Remote(c) => c.send(OP_UNREF, &[id]),
        }
    }

    /// # Safety
    /// Les `iov` doivent rester valides, à la même place, jusqu'au détachement.
    pub unsafe fn attach_iov(&self, id: u32, iov: &mut [libc::iovec]) -> c_int {
        match self {
            Self::Local(a) => a.attach_iov(id, iov.as_mut_ptr(), iov.len() as c_int),
            Self::Remote(c) => {
                let mut w = vec![id];
                if c.iov_words(iov, &mut w).is_none() {
                    return -libc::EFAULT;
                }
                let r = c.status(OP_ATTACH_IOV, &w);
                if r == 0 {
                    c.backed.lock().unwrap().insert(id);
                }
                r
            }
        }
    }

    /// Au retour, le moteur ne touche plus au support : l'invité peut réutiliser ces pages.
    pub fn detach_iov(&self, id: u32) {
        match self {
            Self::Local(a) => a.detach_iov(id),
            Self::Remote(c) => {
                if c.backed.lock().unwrap().remove(&id) {
                    let _ = c.call(OP_DETACH_IOV, &[id]);
                }
            }
        }
    }

    /// Adresse et taille d'un blob de `size` octets dans ce processus.
    pub fn map(&self, id: u32, size: u64) -> Result<(*mut u8, u64), c_int> {
        let c = match self {
            Self::Local(a) => return a.map(id),
            Self::Remote(c) => c,
        };
        let fd = c.share(id).ok_or(-libc::EINVAL)?;
        let r = HostRegion::from_shared(&fd, size as usize).map_err(|_| -libc::EINVAL)?;
        let p = r.as_ptr();
        c.maps.lock().unwrap().insert(id, r);
        Ok((p, size))
    }

    pub fn unmap(&self, id: u32) {
        match self {
            Self::Local(a) => {
                a.unmap(id);
            }
            Self::Remote(c) => {
                c.maps.lock().unwrap().remove(&id);
            }
        }
    }

    pub fn map_info(&self, id: u32) -> u32 {
        match self {
            Self::Local(a) => a.map_info(id),
            Self::Remote(c) => c
                .call(OP_MAP_INFO, &[id])
                .ok()
                .and_then(|r| r.data.first().copied())
                .unwrap_or(0),
        }
    }

    /// Segment de mémoire partagée d'un blob.
    pub fn share(&self, id: u32) -> Option<OwnedFd> {
        match self {
            Self::Local(a) => dup(a.info(id)?.fd),
            Self::Remote(c) => c.share(id),
        }
    }

    pub fn ctx_attach(&self, ctx: u32, res: u32) {
        match self {
            Self::Local(a) => a.ctx_attach(ctx, res),
            Self::Remote(c) => c.send(OP_CTX_ATTACH, &[ctx, res]),
        }
    }

    pub fn ctx_detach(&self, ctx: u32, res: u32) {
        match self {
            Self::Local(a) => a.ctx_detach(ctx, res),
            Self::Remote(c) => c.send(OP_CTX_DETACH, &[ctx, res]),
        }
    }

    pub fn context_fence(&self, ctx: u32, flags: u32, ring: u32, fence: u64) -> c_int {
        match self {
            Self::Local(a) => a.context_fence(ctx, flags, ring, fence),
            Self::Remote(c) => {
                let [lo, hi] = lo_hi(fence);
                c.send(OP_CTX_FENCE, &[ctx, flags, ring, lo, hi]);
                0
            }
        }
    }

    /// Clôture « globale » de `vrend`.
    pub fn create_fence(&self, fence: u32, ctx: u32) -> c_int {
        match self {
            Self::Local(a) => a.create_fence(fence, ctx),
            Self::Remote(c) => {
                c.send(OP_FENCE, &[fence, ctx]);
                0
            }
        }
    }

    /// Fait avancer les clôtures. Au plus une demande en route vers l'autre processus.
    pub fn poll(&self) {
        match self {
            Self::Local(a) => a.poll(),
            Self::Remote(c) => {
                if !c.polling.swap(true, Ordering::AcqRel) {
                    c.send(OP_POLL, &[]);
                }
            }
        }
    }

    pub fn resource_create(&self, args: &mut CreateArgs) -> c_int {
        match self {
            Self::Local(a) => a.resource_create(args),
            Self::Remote(c) => c.status(OP_RESOURCE_CREATE, &create_words(args)),
        }
    }

    /// Copie entre le support de l'invité et la ressource (`to_host` : vers la ressource).
    #[allow(clippy::too_many_arguments)] // reflète l'API C (sens, id, contexte, niveau, pas, boîte, position)
    pub fn transfer(
        &self,
        to_host: bool,
        id: u32,
        ctx: u32,
        level: u32,
        stride: u32,
        layer_stride: u32,
        b: &mut VBox,
        offset: u64,
    ) -> c_int {
        match self {
            Self::Local(a) => transfer_local(
                a,
                to_host,
                &[id, ctx, level, stride, layer_stride],
                b,
                offset,
            ),
            Self::Remote(c) => {
                let mut w = vec![id, ctx, level, stride, layer_stride];
                w.extend_from_slice(&box_words(b));
                w.extend_from_slice(&lo_hi(offset));
                c.status(if to_host { OP_TO_HOST } else { OP_FROM_HOST }, &w)
            }
        }
    }

    /// Relit la boîte `b` (une couche, 4 octets par pixel, lignes serrées) d'une texture et passe les pixels à `f`.
    pub fn read_pixels<R>(
        &self,
        id: u32,
        b: &mut VBox,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Result<R, c_int> {
        let len = b.w as usize * b.h as usize * 4;
        match self {
            Self::Local(a) => {
                let mut buf = vec![0u8; len];
                match read_local(a, id, b, &mut buf) {
                    0 => Ok(f(&buf)),
                    r => Err(r),
                }
            }
            Self::Remote(c) => {
                if len > c.staging.len() {
                    return Err(-libc::EINVAL);
                }
                let mut w = vec![id];
                w.extend_from_slice(&box_words(b));
                c.call(OP_READ_PIXELS, &w)?;
                Ok(f(&c.staging.as_slice()[..len]))
            }
        }
    }
}

fn create_words(a: &CreateArgs) -> [u32; 11] {
    [
        a.handle,
        a.target,
        a.format,
        a.bind,
        a.width,
        a.height,
        a.depth,
        a.array_size,
        a.last_level,
        a.nr_samples,
        a.flags,
    ]
}

fn transfer_local(
    a: &Virgl,
    to_host: bool,
    &[id, ctx, level, stride, layer_stride]: &[u32; 5],
    b: &mut VBox,
    offset: u64,
) -> c_int {
    if to_host {
        return a.transfer_to_host(id, ctx, level, stride, layer_stride, b, offset);
    }
    // SAFETY: `iov` nul : la bibliothèque écrit dans le support attaché.
    unsafe {
        a.transfer_from_host(
            id,
            ctx,
            level,
            stride,
            layer_stride,
            b,
            offset,
            std::ptr::null_mut(),
            0,
        )
    }
}

fn read_local(a: &Virgl, id: u32, b: &mut VBox, buf: &mut [u8]) -> c_int {
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    };
    // SAFETY: `iov` couvre `buf`, vivant pendant l'appel ; la bibliothèque s'y borne.
    unsafe { a.transfer_from_host(id, 0, 0, b.w * 4, 0, b, 0, &mut iov, 1) }
}

// ---- Côté moteur --------------------------------------------------------------------------------

/// Point d'entrée de `fv-vmm --gl-server` : ne revient qu'à la fermeture de la prise par la machine, ou sur une erreur.
pub fn serve(args: &[std::ffi::OsString]) -> Result<(), String> {
    let num = |i: usize| -> Result<usize, String> {
        args.get(i)
            .and_then(|a| a.to_str()?.parse().ok())
            .ok_or_else(|| "réservé au moteur : arguments attendus".to_string())
    };
    let prefix = Path::new(args.get(4).ok_or("préfixe 3D attendu")?);
    let mut own = Vec::new();
    for i in 0..3 {
        let fd = num(i)? as RawFd;
        // SAFETY: simple question ; un numéro libre est refusé.
        if fd < 3 || unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err("descripteur hérité absent".into());
        }
        // SAFETY: descripteur hérité, que personne d'autre ne possède dans ce processus.
        own.push(unsafe { OwnedFd::from_raw_fd(fd) });
    }
    let err = |e: io::Error| e.to_string();
    let staging = HostRegion::from_shared(&own.pop().unwrap(), num(3)?).map_err(err)?;
    let fds = UnixStream::from(own.pop().unwrap());
    let main = UnixStream::from(own.pop().unwrap());

    let api = virgl::api(Some(prefix))?;
    api.init_once(true)?;
    crate::sandbox::enter_gl(&virgl::loaded_prefix().ok_or("pile 3D absente")?)?;

    let out = Arc::new(Mutex::new(main.try_clone().map_err(err)?));
    let o = out.clone();
    virgl::set_fence_sink(Some(Box::new(move |e| {
        let _ = write_msg(&mut o.lock().unwrap(), EV_FENCE, &fence_words(e));
    })));
    let mut s = Server {
        api,
        ram: None,
        staging,
        iovs: HashMap::new(),
        out,
        fds,
    };
    let caps: Vec<u32> = CAPSETS
        .iter()
        .flat_map(|id| {
            let (v, size) = api.cap_set(*id);
            [v, size]
        })
        .collect();
    s.reply(0, false, &caps).map_err(err)?;
    let mut rx = io::BufReader::with_capacity(256 << 10, main);
    // Fin de la prise : la machine est arrêtée.
    while let Ok((op, w)) = read_msg(&mut rx, MAX_WORDS) {
        s.command(op, w).map_err(err)?;
    }
    Ok(())
}

struct Server {
    api: Virgl,
    ram: Option<HostRegion>,
    staging: HostRegion,
    /// Supports attachés : la bibliothèque garde leur adresse.
    iovs: HashMap<u32, Vec<libc::iovec>>,
    out: Arc<Mutex<UnixStream>>,
    fds: UnixStream,
}

/// Déchiffre des `iovec` `(position sur 64 bits, taille)` dans une RAM de `len` octets projetée en `base`.
fn parse_iov(base: *mut u8, len: usize, w: &[u32]) -> Option<Vec<libc::iovec>> {
    if w.len() % 3 != 0 {
        return None;
    }
    w.chunks_exact(3)
        .map(|v| {
            let (off, n) = (join(v[0], v[1]), u64::from(v[2]));
            off.checked_add(n).filter(|e| *e <= len as u64)?;
            Some(libc::iovec {
                // SAFETY: position vérifiée dans la projection.
                iov_base: unsafe { base.add(off as usize) }.cast(),
                iov_len: n as usize,
            })
        })
        .collect()
}

impl Server {
    fn reply(&self, status: c_int, fd: bool, data: &[u32]) -> io::Result<()> {
        let mut w = vec![status as u32, u32::from(fd)];
        w.extend_from_slice(data);
        write_msg(&mut self.out.lock().unwrap(), EV_REPLY, &w)
    }

    fn iov(&self, w: &[u32]) -> Option<Vec<libc::iovec>> {
        if w.is_empty() {
            return Some(Vec::new());
        }
        let r = self.ram.as_ref()?;
        parse_iov(r.as_ptr(), r.len(), w)
    }

    fn command(&mut self, op: u32, mut w: Vec<u32>) -> io::Result<()> {
        const BAD: c_int = -libc::EINVAL;
        let status = match (op, w.as_slice()) {
            // Sans réponse.
            (OP_SUBMIT, [.., ctx]) => {
                let ctx = *ctx;
                w.pop();
                let r = self.api.submit(ctx, &mut w);
                if r != 0 && std::env::var_os("FV_VMM_TRACE_GPU3D").is_some() {
                    eprintln!("[fv-vmm] gpu3d : submit contexte {ctx} -> {r}");
                }
                return Ok(());
            }
            (OP_POLL, _) => {
                self.api.poll();
                return write_msg(&mut self.out.lock().unwrap(), EV_POLLED, &[]);
            }
            (OP_FENCE, &[fence, ctx]) => {
                if self.api.create_fence(fence, ctx) != 0 {
                    // Jamais posée : retirée aussitôt, sinon l'invité l'attendrait toujours.
                    virgl::emit_fence(FenceEvent {
                        ctx_id: 0,
                        ring_idx: u32::MAX,
                        fence_id: u64::from(fence),
                    });
                }
                return Ok(());
            }
            (OP_CTX_FENCE, &[ctx_id, flags, ring_idx, lo, hi]) => {
                let fence_id = join(lo, hi);
                if self.api.context_fence(ctx_id, flags, ring_idx, fence_id) != 0 {
                    virgl::emit_fence(FenceEvent {
                        ctx_id,
                        ring_idx,
                        fence_id,
                    });
                }
                return Ok(());
            }
            (OP_CTX_ATTACH, &[ctx, res]) => {
                self.api.ctx_attach(ctx, res);
                return Ok(());
            }
            (OP_CTX_DETACH, &[ctx, res]) => {
                self.api.ctx_detach(ctx, res);
                return Ok(());
            }
            (OP_CTX_DESTROY, &[ctx]) => {
                self.api.context_destroy(ctx);
                return Ok(());
            }
            (OP_UNREF, &[id]) => {
                self.api.resource_unref(id);
                self.iovs.remove(&id);
                return Ok(());
            }
            // Avec réponse.
            (OP_RAM, &[lo, hi]) => {
                let fd = recv_fd(&self.fds)?;
                self.iovs.clear();
                self.ram = None;
                self.ram = Some(HostRegion::from_shared(&fd, join(lo, hi) as usize)?);
                0
            }
            (OP_RESET, _) => {
                self.api.reset();
                self.iovs.clear();
                0
            }
            (OP_FILL_CAPS, &[id, version, size]) => {
                // La taille vient de la bibliothèque, pas du message.
                let real = self.api.cap_set(id).1;
                let mut data =
                    vec![0u32; (real.max(size) as usize).min(MAX_REPLY_WORDS).div_ceil(4)];
                if size > 0 && real > 0 && real as usize <= data.len() * 4 {
                    self.api.fill_caps(id, version, as_bytes_mut(&mut data));
                }
                return self.reply(0, false, &data);
            }
            (OP_CTX_CREATE, [ctx, flags, len, name @ ..]) => {
                let name = as_bytes(name);
                let name = &name[..(*len as usize).min(name.len())];
                self.api
                    .context_create(*ctx, *flags, &String::from_utf8_lossy(name))
            }
            (OP_CREATE_BLOB, [id, ctx, mem, flags, b0, b1, s0, s1, iov @ ..]) => {
                match self.iov(iov) {
                    Some(iov) => {
                        let a = CreateBlobArgs {
                            res_handle: *id,
                            ctx_id: *ctx,
                            blob_mem: *mem,
                            blob_flags: *flags,
                            blob_id: join(*b0, *b1),
                            size: join(*s0, *s1),
                            iovecs: if iov.is_empty() {
                                std::ptr::null()
                            } else {
                                iov.as_ptr()
                            },
                            num_iovs: iov.len() as u32,
                        };
                        // SAFETY: `iov` est gardé dans `iovs` jusqu'à la destruction de la ressource.
                        let r = unsafe { self.api.create_blob(&a) };
                        if r == 0 && self.api.info(*id).is_none() {
                            self.api.resource_unref(*id);
                            BAD
                        } else {
                            if r == 0 && !iov.is_empty() {
                                self.iovs.insert(*id, iov);
                            }
                            r
                        }
                    }
                    None => BAD,
                }
            }
            (OP_ATTACH_IOV, [id, iov @ ..]) => match self.iov(iov) {
                Some(mut iov) if !self.iovs.contains_key(id) => {
                    // SAFETY: gardé dans `iovs` (tampon à adresse fixe) jusqu'au détachement.
                    let r = unsafe {
                        self.api
                            .attach_iov(*id, iov.as_mut_ptr(), iov.len() as c_int)
                    };
                    if r == 0 {
                        self.iovs.insert(*id, iov);
                    }
                    r
                }
                _ => BAD,
            },
            (OP_DETACH_IOV, &[id]) => {
                self.api.detach_iov(id);
                self.iovs.remove(&id);
                0
            }
            (OP_MAP_INFO, &[id]) => return self.reply(0, false, &[self.api.map_info(id)]),
            (OP_SHARE, &[id]) => match self.api.info(id).map(|i| i.fd).filter(|f| *f >= 0) {
                Some(fd) => {
                    let sent = send_fd(&self.fds, fd).is_ok();
                    return self.reply(if sent { 0 } else { BAD }, sent, &[]);
                }
                None => BAD,
            },
            (
                OP_RESOURCE_CREATE,
                &[handle, target, format, bind, width, height, depth, array_size, last_level, nr_samples, flags],
            ) => self.api.resource_create(&mut CreateArgs {
                handle,
                target,
                format,
                bind,
                width,
                height,
                depth,
                array_size,
                last_level,
                nr_samples,
                flags,
            }),
            (
                OP_TO_HOST | OP_FROM_HOST,
                &[id, ctx, level, stride, layer, x, y, z, w, h, d, lo, hi],
            ) => transfer_local(
                &self.api,
                op == OP_TO_HOST,
                &[id, ctx, level, stride, layer],
                &mut VBox { x, y, z, w, h, d },
                join(lo, hi),
            ),
            (OP_READ_PIXELS, &[id, x, y, z, w, h, d]) => {
                let len = u64::from(w) * u64::from(h) * 4;
                if len > self.staging.len() as u64 {
                    BAD
                } else {
                    // SAFETY: projection partagée d'au moins `len` octets, écrite par ce seul fil.
                    let buf = unsafe {
                        std::slice::from_raw_parts_mut(self.staging.as_ptr(), len as usize)
                    };
                    read_local(&self.api, id, &mut VBox { x, y, z, w, h, d }, buf)
                }
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("opération {op} inconnue"),
                ))
            }
        };
        self.reply(status, false, &[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_et_descripteurs_passent_la_prise() {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        write_msg(&mut a, OP_POLL, &[]).unwrap();
        write_msg(&mut a, OP_SUBMIT, &[1, 2, 3]).unwrap();
        assert_eq!(read_msg(&mut b, 8).unwrap(), (OP_POLL, vec![]));
        assert_eq!(read_msg(&mut b, 8).unwrap(), (OP_SUBMIT, vec![1, 2, 3]));
        write_msg(&mut a, OP_SUBMIT, &[0; 9]).unwrap();
        assert!(read_msg(&mut b, 8).is_err());

        // Deux projections du même segment voient les mêmes octets.
        let (r, fd) = HostRegion::shared(3 * crate::mem::PAGE).unwrap();
        let (a, b) = UnixStream::pair().unwrap();
        send_fd(&a, fd.as_raw_fd()).unwrap();
        let got = recv_fd(&b).unwrap();
        let other = HostRegion::from_shared(&got, 3 * crate::mem::PAGE).unwrap();
        assert!(r.write(20_000, b"pixels"));
        assert_eq!(&other.as_slice()[20_000..20_006], b"pixels");
        // Un segment plus court que promis est refusé : le lire arrêterait la machine.
        assert!(HostRegion::from_shared(&got, 4 * crate::mem::PAGE).is_err());
        // Un message sans descripteur aussi.
        (&a).write_all(&[1]).unwrap();
        assert!(recv_fd(&b).is_err());
    }

    #[test]
    fn supports_hors_de_la_ram_refuses() {
        let base = 0x1_0000 as *mut u8;
        let ok = parse_iov(base, 0x4000, &[0x1000, 0, 0x3000]).unwrap();
        assert_eq!((ok[0].iov_base as usize, ok[0].iov_len), (0x1_1000, 0x3000));
        for bad in [
            &[0x1000, 0, 0x3001][..],
            &[0, 1, 1],
            &[u32::MAX, u32::MAX, 2],
            &[0, 0],
        ] {
            assert!(parse_iov(base, 0x4000, bad).is_none(), "{bad:?}");
        }
    }
}
