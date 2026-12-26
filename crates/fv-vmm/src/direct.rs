//! Accès direct de l'app à l'image affichée (étape 29) : sans lui, chaque image d'un jeu passe par l'image du moteur,
//! une copie par client, la socket, puis deux copies dans l'app, toutes faites par le processeur.
//!
//! Sur `image.sock`, à côté de la socket RFB, l'app reçoit une page de contrôle (numéro de l'image affichée, compteur
//! d'activité) puis, une seule fois par image, le segment de mémoire où la carte 3D la dessine. À chaque
//! rafraîchissement de l'écran du Mac, elle lit la page et fait recopier l'image par la carte graphique.
//! RFB garde tout le reste : entrées, taille, curseur, et l'image elle-même quand il n'y a pas d'accès direct.
//!
//! Messages (64 octets, petit-boutiste, `encode`) : la page, une image, ou l'oubli d'une image.

use std::io::{self, IoSlice, Read};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::mem::HostRegion;

pub const MAGIC: u32 = 0x4d49_5646; // « FVIM »
const KIND_PAGE: u32 = 0;
const KIND_IMAGE: u32 = 1;
const KIND_FORGET: u32 = 2;
pub const MESSAGE: usize = 64;
/// Fenêtres d'app servies à la fois.
const MAX_CLIENTS: usize = 8;

/// Description d'une image, rectangle affiché compris dans `offset`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Desc {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// Numérotation virgl.
    pub format: u32,
    pub offset: u64,
    /// Place de la page d'ordre de rendu, 0 sans elle.
    pub sync: u64,
}

fn encode(kind: u32, id: u64, d: &Desc) -> [u8; MESSAGE] {
    let mut m = [0; MESSAGE];
    m[..4].copy_from_slice(&MAGIC.to_le_bytes());
    m[4..8].copy_from_slice(&kind.to_le_bytes());
    m[8..16].copy_from_slice(&id.to_le_bytes());
    for (i, v) in [d.width, d.height, d.stride, d.format].iter().enumerate() {
        m[16 + i * 4..20 + i * 4].copy_from_slice(&v.to_le_bytes());
    }
    m[32..40].copy_from_slice(&d.offset.to_le_bytes());
    m[40..48].copy_from_slice(&d.sync.to_le_bytes());
    m
}

struct Image {
    id: u64,
    desc: Desc,
    fd: OwnedFd,
}

#[derive(Default)]
struct Inner {
    clients: Vec<UnixStream>,
    images: Vec<Image>,
    socket: Option<PathBuf>,
}

/// Un par processus, comme la carte 3D : il survit aux redémarrages de l'invité.
pub struct Direct {
    page: HostRegion,
    page_fd: OwnedFd,
    inner: Mutex<Inner>,
    next: AtomicU64,
    /// Clients RFB qui ont besoin des pixels.
    watchers: AtomicUsize,
}

/// `None` si la page de contrôle n'a pas pu être créée : l'affichage passe alors par RFB.
pub fn direct() -> Option<&'static Direct> {
    static D: OnceLock<Option<Direct>> = OnceLock::new();
    D.get_or_init(|| {
        let (page, page_fd) = HostRegion::shared(16384).ok()?;
        let d = Direct {
            page,
            page_fd,
            inner: Mutex::default(),
            next: AtomicU64::new(1),
            watchers: AtomicUsize::new(0),
        };
        d.word32(0).store(MAGIC, Ordering::Release);
        Some(d)
    })
    .as_ref()
}

/// La même horloge que `fv_display::cadence::horloge`, en nanosecondes.
fn horloge() -> u64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: structure locale.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

/// Image annoncée aux apps ; oubliée quand elle disparaît.
pub struct Announced(u64);

impl Drop for Announced {
    fn drop(&mut self) {
        if let Some(d) = direct() {
            d.forget(self.0);
        }
    }
}

impl Direct {
    fn word32(&self, at: usize) -> &AtomicU32 {
        // SAFETY: page de 16 Kio projetée pour toute la vie de `self`, décalage constant et aligné.
        unsafe { &*self.page.as_ptr().add(at).cast() }
    }

    fn word64(&self, at: usize) -> &AtomicU64 {
        // SAFETY: comme `word32`.
        unsafe { &*self.page.as_ptr().add(at).cast() }
    }

    /// Annonce une image à toutes les apps.
    pub fn announce(&self, fd: OwnedFd, desc: Desc) -> Announced {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut g = self.inner.lock().unwrap();
        let m = encode(KIND_IMAGE, id, &desc);
        g.clients.retain(|c| send(c, &m, Some(&fd)));
        g.images.push(Image { id, desc, fd });
        Announced(id)
    }

    fn forget(&self, id: u64) {
        let mut g = self.inner.lock().unwrap();
        g.images.retain(|i| i.id != id);
        let m = encode(KIND_FORGET, id, &Desc::default());
        g.clients.retain(|c| send(c, &m, None));
    }

    /// Image affichée ; `None` : l'écran n'est plus une image de la carte 3D.
    pub fn show(&self, image: Option<&Announced>) {
        let id = image.map_or(0, |a| a.0);
        if self.word64(8).swap(id, Ordering::AcqRel) != id {
            // Instant d'arrivée : l'app s'en sert pour lire l'image au bon moment (`fv_display::cadence`).
            self.word64(24).store(horloge(), Ordering::Release);
        }
        self.poke();
    }

    /// L'image affichée a pu changer.
    pub fn poke(&self) {
        self.word64(16).fetch_add(1, Ordering::AcqRel);
    }

    /// Une image de la carte 3D est affichée : l'app peut se passer de RFB.
    pub fn showing(&self) -> bool {
        self.word64(8).load(Ordering::Acquire) != 0
    }

    pub fn watch(&self, on: bool) {
        if on {
            self.watchers.fetch_add(1, Ordering::AcqRel);
        } else {
            self.watchers.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Quelqu'un lit-il l'image du moteur en continu ?
    pub fn watched(&self) -> bool {
        self.watchers.load(Ordering::Acquire) > 0
    }

    fn admit(&self, c: UnixStream) {
        // Un client qui ne lit pas ne doit jamais retarder la carte 3D.
        if c.set_nonblocking(true).is_err() {
            return;
        }
        let mut g = self.inner.lock().unwrap();
        // Fenêtres refermées depuis.
        g.clients.retain(|c| {
            let mut b = [0u8; 1];
            matches!((&*c).read(&mut b), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
        });
        if g.clients.len() >= MAX_CLIENTS {
            return;
        }
        let page = encode(KIND_PAGE, 0, &Desc::default());
        let ok = send(&c, &page, Some(&self.page_fd))
            && g.images
                .iter()
                .all(|i| send(&c, &encode(KIND_IMAGE, i.id, &i.desc), Some(&i.fd)));
        if ok {
            g.clients.push(c);
        }
    }

    /// Sert `path` jusqu'à la fin du processus.
    pub fn serve(&'static self, path: &Path) -> io::Result<()> {
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        self.inner.lock().unwrap().socket = Some(path.into());
        std::thread::Builder::new()
            .name("image-accept".into())
            .spawn(move || {
                for c in listener.incoming() {
                    match c {
                        Ok(c) => self.admit(c),
                        // Plus de descripteur : on ne tourne pas à vide.
                        Err(_) => std::thread::sleep(std::time::Duration::from_millis(200)),
                    }
                }
            })?;
        Ok(())
    }

    /// Fin de la VM : retire la socket.
    pub fn close(&self) {
        let mut g = self.inner.lock().unwrap();
        g.clients.clear();
        if let Some(p) = g.socket.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Envoie un message entier et, au besoin, un descripteur ; `false` si le client est à abandonner.
fn send(c: &UnixStream, m: &[u8; MESSAGE], fd: Option<&OwnedFd>) -> bool {
    let iov = [IoSlice::new(m)];
    // Assez pour un en-tête et un descripteur, aligné comme `cmsghdr`.
    let mut control = [0u64; 4];
    // SAFETY: `msghdr` est une structure C sans invariant.
    let mut h: libc::msghdr = unsafe { std::mem::zeroed() };
    h.msg_iov = iov.as_ptr() as *mut libc::iovec;
    h.msg_iovlen = 1;
    if let Some(fd) = fd {
        // SAFETY: `control` contient `CMSG_SPACE(4)` octets, vérifié ci-dessous.
        unsafe {
            let n = std::mem::size_of::<libc::c_int>() as u32;
            assert!(libc::CMSG_SPACE(n) as usize <= std::mem::size_of_val(&control));
            h.msg_control = control.as_mut_ptr().cast();
            h.msg_controllen = libc::CMSG_SPACE(n);
            let k = libc::CMSG_FIRSTHDR(&h);
            (*k).cmsg_level = libc::SOL_SOCKET;
            (*k).cmsg_type = libc::SCM_RIGHTS;
            (*k).cmsg_len = libc::CMSG_LEN(n);
            libc::CMSG_DATA(k)
                .cast::<libc::c_int>()
                .write_unaligned(fd.as_raw_fd());
        }
    }
    // SAFETY: `h` décrit des tampons vivants. SIGPIPE est ignoré par la bibliothèque standard.
    let n = unsafe { libc::sendmsg(c.as_raw_fd(), &h, 0) };
    n == MESSAGE as isize
}

/// Raccourci : prévient l'app que l'image a pu changer.
pub fn poke() {
    if let Some(d) = direct() {
        d.poke();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;
    use std::time::Duration;

    /// Lit un message et le descripteur qui l'accompagne.
    fn recv(c: &UnixStream) -> Option<([u8; MESSAGE], Option<OwnedFd>)> {
        let mut m = [0u8; MESSAGE];
        let mut control = [0u64; 4];
        let mut iov = libc::iovec {
            iov_base: m.as_mut_ptr().cast(),
            iov_len: MESSAGE,
        };
        // SAFETY: structure C sans invariant, tampons vivants pendant l'appel.
        unsafe {
            let mut h: libc::msghdr = std::mem::zeroed();
            h.msg_iov = &mut iov;
            h.msg_iovlen = 1;
            h.msg_control = control.as_mut_ptr().cast();
            h.msg_controllen = std::mem::size_of_val(&control) as u32;
            if libc::recvmsg(c.as_raw_fd(), &mut h, libc::MSG_WAITALL) != MESSAGE as isize {
                return None;
            }
            let k = libc::CMSG_FIRSTHDR(&h);
            let fd = (!k.is_null()).then(|| {
                OwnedFd::from_raw_fd(libc::CMSG_DATA(k).cast::<libc::c_int>().read_unaligned())
            });
            Some((m, fd))
        }
    }

    #[test]
    fn image_annoncee_affichee_puis_oubliee() {
        // Un canal à part : celui du processus sert aux autres essais.
        let (page, page_fd) = HostRegion::shared(16384).unwrap();
        let d: &'static Direct = Box::leak(Box::new(Direct {
            page,
            page_fd,
            inner: Mutex::default(),
            next: AtomicU64::new(1),
            watchers: AtomicUsize::new(0),
        }));
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("image.sock");
        d.serve(&p).unwrap();
        let shot = |n: u8| {
            let (r, fd) = HostRegion::shared(16384).unwrap();
            assert!(r.write(0, &[n; 4]));
            fd
        };
        let desc = Desc {
            width: 2,
            height: 1,
            stride: 8,
            format: 1,
            offset: 0,
            sync: 0,
        };
        let a = d.announce(shot(7), desc);
        let c = UnixStream::connect(&p).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (m, fd) = recv(&c).unwrap();
        assert_eq!(m[4..8], KIND_PAGE.to_le_bytes());
        let page = HostRegion::from_shared(&fd.unwrap(), 16384).unwrap();
        // L'image d'avant la connexion, puis une nouvelle.
        let (m, fd) = recv(&c).unwrap();
        assert_eq!((m[4], m[8], m[16]), (1, 1, 2));
        let img = HostRegion::from_shared(&fd.unwrap(), 16384).unwrap();
        assert_eq!(img.as_slice()[..4], [7; 4]);
        let b = d.announce(shot(9), desc);
        assert_eq!(recv(&c).unwrap().0[8], 2);
        d.show(Some(&b));
        assert!(d.showing());
        // Instant d'arrivée : change avec l'image, pas à chaque annonce de la même.
        let arrivee = d.word64(24).load(Ordering::Acquire);
        assert!(arrivee != 0 && arrivee <= horloge());
        d.show(Some(&b));
        assert_eq!(d.word64(24).load(Ordering::Acquire), arrivee);
        assert_eq!(page.as_slice()[8], 2);
        let before = page.as_slice()[16];
        d.poke();
        assert_eq!(page.as_slice()[16], before + 1);
        d.show(None);
        assert!(!d.showing());
        d.forget(1);
        let (m, fd) = recv(&c).unwrap();
        assert!((m[4], m[8]) == (2, 1) && fd.is_none());
        // `Announced` parle au canal du processus, pas à celui-ci.
        std::mem::forget((a, b));
        d.close();
        assert!(!p.exists() && recv(&c).is_none());
    }
}
