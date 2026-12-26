//! Accès direct aux images de la carte 3D d'une VM (étape 29) : client de `image.sock`, décrit dans
//! `fv-vmm/src/direct.rs`. L'app reçoit la mémoire où la carte dessine et la fait recopier par la carte graphique.
//!
//! Le moteur traite les données d'un invité : ce qu'il annonce est vérifié avant usage.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::cadence::{horloge, Cadence};

const MAGIC: u32 = 0x4d49_5646;
const MESSAGE: usize = 64;
const PAGE: usize = 16384;
/// Côté maximal d'une image, et nombre d'images gardées.
const MAX_SIDE: u32 = 16384;
const MAX_IMAGES: usize = 32;

/// Projection d'un segment de mémoire partagée.
struct Map {
    ptr: *mut libc::c_void,
    len: usize,
}

// SAFETY: simple projection ; les accès passent par des atomiques ou par la carte graphique.
unsafe impl Send for Map {}
// SAFETY: idem.
unsafe impl Sync for Map {}

impl Map {
    fn new(fd: &OwnedFd) -> io::Result<Self> {
        // SAFETY: structure C remplie par fstat.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: descripteur valide.
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // Un fichier ordinaire pourrait rétrécir pendant la lecture ; un segment partagé, non.
        let kind = st.st_mode & libc::S_IFMT;
        let len = usize::try_from(st.st_size).unwrap_or(0);
        if kind == libc::S_IFREG || len == 0 || len % PAGE != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // SAFETY: nouvelle projection de tout le segment. L'écriture n'est demandée que parce que Metal refuse
        // une mémoire en lecture seule : rien n'y est jamais écrit.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { ptr, len })
    }

    fn word(&self, at: usize) -> &AtomicU64 {
        assert!(at % 8 == 0 && at + 8 <= self.len);
        // SAFETY: dans la projection et aligné, vérifié ci-dessus.
        unsafe { &*self.ptr.cast::<u8>().add(at).cast() }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: projection obtenue par mmap avec cette longueur.
        unsafe { libc::munmap(self.ptr, self.len) };
    }
}

/// Une image de la carte 3D. La mémoire reste projetée tant que l'objet vit.
pub struct DirectImage {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// Numérotation virgl.
    pub format: u32,
    pub offset: u64,
    sync: Option<usize>,
    map: Map,
}

impl DirectImage {
    fn new(id: u64, m: &[u8; MESSAGE], fd: &OwnedFd) -> io::Result<Self> {
        let w = |i: usize| u32::from_le_bytes(m[i..i + 4].try_into().unwrap());
        let q = |i: usize| u64::from_le_bytes(m[i..i + 8].try_into().unwrap());
        let (width, height, stride, format, offset) = (w(16), w(20), w(24), w(28), q(32));
        let map = Map::new(fd)?;
        let bad = || io::Error::from(io::ErrorKind::InvalidData);
        let pixel = pixel_size(format).ok_or_else(bad)?;
        let sides = 1..=MAX_SIDE;
        if !sides.contains(&width) || !sides.contains(&height) {
            return Err(bad());
        }
        let row = u64::from(width) * pixel;
        let end = (u64::from(stride) * u64::from(height.saturating_sub(1)) + row)
            .checked_add(offset)
            .ok_or_else(bad)?;
        if u64::from(stride) < row || end > map.len as u64 {
            return Err(bad());
        }
        let sync = usize::try_from(q(40)).ok().filter(|&s| {
            s >= PAGE && s % PAGE == 0 && s.checked_add(PAGE).is_some_and(|e| e <= map.len)
        });
        Ok(Self {
            id,
            width,
            height,
            stride,
            format,
            offset,
            sync,
            map,
        })
    }

    /// Mémoire de l'image : adresse et longueur, multiples de la taille d'une page.
    pub fn memory(&self) -> (u64, u64) {
        (self.map.ptr as u64, self.map.len as u64)
    }

    /// Aucun rendu en cours ? (toujours vrai sans page d'ordre de rendu)
    pub fn settled(&self) -> bool {
        self.sync.map_or(true, |s| {
            let begun = self.map.word(s + 16).load(Ordering::Acquire);
            self.map.word(s + 24).load(Ordering::Acquire) >= begun
        })
    }
}

/// Octets par pixel des formats que l'app sait afficher (numérotation virgl).
fn pixel_size(format: u32) -> Option<u64> {
    match format {
        1 | 2 | 67 | 134 | 8 | 308 | 131 | 233 => Some(4),
        94 | 236 => Some(8),
        _ => None,
    }
}

pub struct DirectView {
    page: Map,
    images: Mutex<Vec<Arc<DirectImage>>>,
    alive: AtomicBool,
    stream: UnixStream,
    cadence: Mutex<Cadence>,
}

impl DirectView {
    /// Se connecte ; échoue simplement si le moteur est plus ancien ou n'a pas de carte 3D.
    pub fn connect(path: &Path) -> io::Result<Arc<Self>> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(2)))?;
        let (m, fd) = recv(&stream)?;
        let (Some(fd), 0) = (fd, kind(&m)) else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        let page = Map::new(&fd)?;
        stream.set_read_timeout(None)?;
        let v = Arc::new(Self {
            page,
            images: Mutex::default(),
            alive: AtomicBool::new(true),
            stream: stream.try_clone()?,
            cadence: Mutex::default(),
        });
        let weak = Arc::downgrade(&v);
        std::thread::Builder::new()
            .name("fv-display-image".into())
            .spawn(move || {
                while let Ok((m, fd)) = recv(&stream) {
                    let Some(v) = weak.upgrade() else { return };
                    v.message(&m, fd);
                }
                if let Some(v) = weak.upgrade() {
                    v.alive.store(false, Ordering::Release);
                }
            })?;
        Ok(v)
    }

    fn message(&self, m: &[u8; MESSAGE], fd: Option<OwnedFd>) {
        let id = u64::from_le_bytes(m[8..16].try_into().unwrap());
        let mut images = self.images.lock().unwrap_or_else(|e| e.into_inner());
        match (kind(m), fd) {
            (1, Some(fd)) => match DirectImage::new(id, m, &fd) {
                Ok(i) => {
                    if images.len() >= MAX_IMAGES {
                        images.remove(0);
                    }
                    images.push(Arc::new(i));
                }
                Err(e) => tracing::debug!(%e, "image directe refusée"),
            },
            (2, _) => images.retain(|i| i.id != id),
            _ => {}
        }
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Image affichée par l'invité ; `None` si l'écran passe par RFB.
    pub fn current(&self) -> Option<Arc<DirectImage>> {
        let id = self.page.word(8).load(Ordering::Acquire);
        if id == 0 || !self.alive() {
            return None;
        }
        let images = self.images.lock().unwrap_or_else(|e| e.into_inner());
        images.iter().find(|i| i.id == id).cloned()
    }

    /// Numéro de l'image affichée, 0 sans image de la carte 3D.
    pub fn shown(&self) -> u64 {
        self.page.word(8).load(Ordering::Acquire)
    }

    /// Change dès que l'image a pu changer.
    pub fn ticks(&self) -> u64 {
        self.page.word(16).load(Ordering::Acquire)
    }

    /// À appeler à chaque rafraîchissement de l'écran, de période `periode_ns` : attente avant de lire l'image.
    pub fn attente(&self, periode_ns: u64) -> u64 {
        // 0 avec un moteur plus ancien.
        let arrivee = self.page.word(24).load(Ordering::Acquire);
        let mut c = self.cadence.lock().unwrap_or_else(|e| e.into_inner());
        c.attente(horloge(), arrivee, periode_ns)
    }

    pub fn close(&self) {
        self.alive.store(false, Ordering::Release);
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

impl Drop for DirectView {
    fn drop(&mut self) {
        self.close();
    }
}

fn kind(m: &[u8; MESSAGE]) -> u32 {
    u32::from_le_bytes(m[4..8].try_into().unwrap())
}

/// Lit un message entier et le descripteur qui l'accompagne.
fn recv(c: &UnixStream) -> io::Result<([u8; MESSAGE], Option<OwnedFd>)> {
    let mut m = [0u8; MESSAGE];
    let mut control = [0u64; 4];
    let mut iov = libc::iovec {
        iov_base: m.as_mut_ptr().cast(),
        iov_len: MESSAGE,
    };
    // SAFETY: structure C sans invariant.
    let mut h: libc::msghdr = unsafe { std::mem::zeroed() };
    h.msg_iov = &mut iov;
    h.msg_iovlen = 1;
    h.msg_control = control.as_mut_ptr().cast();
    h.msg_controllen = std::mem::size_of_val(&control) as u32;
    let n = loop {
        // SAFETY: `h` décrit des tampons vivants.
        let n = unsafe { libc::recvmsg(c.as_raw_fd(), &mut h, libc::MSG_WAITALL) };
        if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        break n;
    };
    // SAFETY: en-tête de contrôle écrit par le noyau dans `control` ; un descripteur reçu nous appartient.
    let fd = unsafe {
        let k = if n > 0 {
            libc::CMSG_FIRSTHDR(&h)
        } else {
            std::ptr::null_mut()
        };
        (!k.is_null()
            && (*k).cmsg_level == libc::SOL_SOCKET
            && (*k).cmsg_type == libc::SCM_RIGHTS
            && (*k).cmsg_len >= libc::CMSG_LEN(4))
        .then(|| {
            let fd = libc::CMSG_DATA(k).cast::<libc::c_int>().read_unaligned();
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            OwnedFd::from_raw_fd(fd)
        })
    };
    match n {
        n if n < 0 => Err(io::Error::last_os_error()),
        n if n != MESSAGE as isize => Err(io::ErrorKind::UnexpectedEof.into()),
        _ if m[..4] != MAGIC.to_le_bytes() => Err(io::ErrorKind::InvalidData.into()),
        _ => Ok((m, fd)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(len: usize) -> OwnedFd {
        let name = std::ffi::CString::new(format!("/fv-t-{}-{len}", std::process::id())).unwrap();
        // SAFETY: nom valide, retiré aussitôt.
        unsafe {
            let fd = libc::shm_open(
                name.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
                0o600,
            );
            assert!(fd >= 0);
            libc::shm_unlink(name.as_ptr());
            assert_eq!(libc::ftruncate(fd, len as libc::off_t), 0);
            OwnedFd::from_raw_fd(fd)
        }
    }

    fn message(v: [u32; 4], offset: u64, sync: u64) -> [u8; MESSAGE] {
        let mut m = [0; MESSAGE];
        for (i, v) in v.iter().enumerate() {
            m[16 + i * 4..20 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        m[32..40].copy_from_slice(&offset.to_le_bytes());
        m[40..48].copy_from_slice(&sync.to_le_bytes());
        m
    }

    #[test]
    fn une_annonce_fausse_est_refusee() {
        let fd = segment(PAGE * 2);
        let ok = |v, o, s| DirectImage::new(1, &message(v, o, s), &fd);
        let i = ok([64, 64, 256, 1], 0, PAGE as u64).ok().unwrap();
        assert!(i.settled());
        i.map.word(PAGE + 16).store(1, Ordering::Release);
        assert!(!i.settled());
        i.map.word(PAGE + 24).store(1, Ordering::Release);
        assert!(i.settled());
        // Trop grande, ligne trop courte, décalage qui déborde, format ou taille absurdes.
        assert!(ok([64, 129, 256, 1], 0, 0).is_err());
        assert!(ok([64, 64, 128, 1], 0, 0).is_err());
        assert!(ok([64, 64, 256, 1], u64::MAX, 0).is_err());
        assert!(ok([64, 64, 256, 94], 0, 0).is_err());
        assert!(ok([64, 64, 256, 9999], 0, 0).is_err());
        assert!(ok([0, 64, 256, 1], 0, 0).is_err());
        assert!(ok([u32::MAX, u32::MAX, u32::MAX, 1], 0, 0).is_err());
        // Page d'ordre hors du segment : ignorée.
        assert!(ok([64, 64, 256, 1], 0, PAGE as u64 * 2)
            .ok()
            .unwrap()
            .sync
            .is_none());
        // Un fichier ordinaire n'est pas accepté.
        let f = tempfile::tempfile().unwrap();
        f.set_len(PAGE as u64).unwrap();
        assert!(Map::new(&f.into()).is_err());
    }
}
