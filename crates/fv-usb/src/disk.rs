//! Disque présenté comme une clé USB (stockage de masse « Bulk-Only », commandes SCSI).
//!
//! Le support est un disque USB du Mac, démonté puis ouvert en direct ; macOS demande lui-même
//! l'accord de l'utilisateur (`authopen`). Un simple fichier convient aussi, pour les essais.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{FileExt, FileTypeExt};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use crate::iokit;
use crate::{answer, text_descriptor, HostDevice, Kind, Speed, UsbDevice, UsbError};

const IN: u8 = 0x81;
const OUT: u8 = 0x02;
/// Bornes d'une commande SCSI, contre une demande absurde.
const MAX_IO: usize = 16 << 20;

#[derive(Default)]
enum Phase {
    #[default]
    Command,
    /// Données à envoyer à l'invité, puis position.
    Send(Vec<u8>, usize),
    /// Données attendues de l'invité : adresse de bloc, reçu, longueur.
    Receive(u64, Vec<u8>, usize),
    Status,
}

#[derive(Default)]
struct State {
    phase: Phase,
    tag: [u8; 4],
    residue: u32,
    failed: bool,
    /// Clé, code et qualificatif du dernier refus (REQUEST SENSE).
    sense: (u8, u8),
}

pub struct UsbDisk {
    file: File,
    block: u64,
    blocks: u64,
    speed: Speed,
    name: String,
    state: Mutex<State>,
}

/// Disque branché en USB.
pub(crate) fn is_usb(e: &iokit::Entry) -> bool {
    e.inherited_text_in("Protocol Characteristics", "Physical Interconnect")
        .as_deref()
        == Some("USB")
}

pub fn list() -> Vec<HostDevice> {
    iokit::services("IOMedia")
        .iter()
        .filter(|e| e.flag("Whole") && is_usb(e))
        .filter_map(|e| {
            let bytes = e.number("Size").filter(|n| *n > 0)?;
            Some(HostDevice {
                id: format!("disk:{}", e.text("BSD Name")?),
                name: e
                    .inherited_text("USB Product Name")
                    .or_else(|| e.inherited_text_in("Device Characteristics", "Product Name"))
                    .map_or_else(|| "Disque USB".into(), |n| n.trim().to_string()),
                vendor: e.inherited_number("idVendor").unwrap_or(0) as u16,
                product: e.inherited_number("idProduct").unwrap_or(0) as u16,
                kind: Kind::Disk,
                bytes: Some(bytes),
            })
        })
        .collect()
}

/// Volumes de `disk` (« disk4 ») encore montés sur le Mac.
fn mounted(disk: &str) -> bool {
    let mut p = std::ptr::null_mut();
    // SAFETY: `getmntinfo` remplit `p` avec un tableau statique de `n` éléments.
    let n = unsafe { libc::getmntinfo(&mut p, libc::MNT_NOWAIT) };
    if n <= 0 || p.is_null() {
        return false;
    }
    // SAFETY: voir ci-dessus ; le tableau n'est pas modifié pendant la lecture.
    let all = unsafe { std::slice::from_raw_parts(p, n as usize) };
    let mounts: Vec<&str> = all
        .iter()
        // SAFETY: chaîne C terminée, remplie par le noyau.
        .filter_map(|m| {
            unsafe { std::ffi::CStr::from_ptr(m.f_mntfromname.as_ptr()) }
                .to_str()
                .ok()
        })
        .collect();
    if mounts.iter().any(|f| belongs(f, disk)) {
        return true;
    }
    // APFS : les volumes montés sont ceux d'un disque virtuel (« disk5 ») qui dépend de celui-ci.
    iokit::services("IOMedia")
        .iter()
        .filter(|e| e.text("BSD Name").as_deref() == Some(disk))
        .any(|e| {
            e.any_below(&|c| {
                c.text("BSD Name").is_some_and(|n| {
                    mounts
                        .iter()
                        .any(|f| f.strip_prefix("/dev/") == Some(n.as_str()))
                })
            })
        })
}

/// `/dev/disk4s1` appartient à `disk4`, pas `/dev/disk42`.
fn belongs(device: &str, disk: &str) -> bool {
    device
        .strip_prefix("/dev/")
        .and_then(|d| d.strip_prefix(disk))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('s'))
}

fn valid_name(disk: &str) -> bool {
    disk.strip_prefix("disk")
        .is_some_and(|n| !n.is_empty() && n.len() < 6 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Descripteur reçu par le socket `s`.
fn receive_fd(s: RawFd) -> io::Result<OwnedFd> {
    let mut byte = [0u8; 256];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: byte.len(),
    };
    let mut space = [0u64; 8];
    // SAFETY: structure entièrement initialisée ensuite ; tampons vivants pendant l'appel.
    let got = unsafe {
        let mut m: libc::msghdr = std::mem::zeroed();
        m.msg_iov = &mut iov;
        m.msg_iovlen = 1;
        m.msg_control = space.as_mut_ptr().cast();
        m.msg_controllen = size_of_val(&space) as u32;
        if libc::recvmsg(s, &mut m, 0) < 0 {
            return Err(io::Error::last_os_error());
        }
        let c = libc::CMSG_FIRSTHDR(&m);
        (!c.is_null()
            && (*c).cmsg_level == libc::SOL_SOCKET
            && (*c).cmsg_type == libc::SCM_RIGHTS
            && (*c).cmsg_len >= libc::CMSG_LEN(4))
        .then(|| std::ptr::read_unaligned(libc::CMSG_DATA(c).cast::<RawFd>()))
    };
    match got {
        // SAFETY: descripteur neuf, reçu par ce message.
        Some(fd) if fd >= 0 => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
        _ => Err(io::ErrorKind::PermissionDenied.into()),
    }
}

/// Ouvre `path` par l'outil de macOS, qui demande l'accord de l'utilisateur.
fn authopen(path: &str) -> Result<File, String> {
    let refused = || "accès au disque refusé".to_string();
    let mut pair = [0; 2];
    // SAFETY: tableau de deux descripteurs.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, pair.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    // SAFETY: descripteurs neufs, chacun pris une fois.
    let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(pair[0]), OwnedFd::from_raw_fd(pair[1])) };
    // SAFETY: descripteur valide. Le programme lancé ne doit pas hériter de notre bout.
    unsafe { libc::fcntl(ours.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    let mut child = Command::new("/usr/libexec/authopen")
        .args(["-stdoutpipe", "-o", &libc::O_RDWR.to_string(), path])
        .stdin(Stdio::null())
        .stdout(Stdio::from(theirs))
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let fd = receive_fd(ours.as_raw_fd());
    let _ = child.wait();
    fd.map(File::from).map_err(|_| refused())
}

/// Vide le cache d'écriture du disque. Un support sans cet ioctl (fichier image, certaines clés) se
/// contente de `fsync`.
fn flush(f: &File) -> io::Result<()> {
    // `_IO('d', 22)` de <sys/disk.h>.
    const DKIOCSYNCHRONIZECACHE: libc::c_ulong = 0x2000_6416;
    // SAFETY: requête sans argument sur un descripteur ouvert.
    if unsafe { libc::ioctl(f.as_raw_fd(), DKIOCSYNCHRONIZECACHE) } == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    if !matches!(e.raw_os_error(), Some(libc::ENOTTY | libc::ENOTSUP)) {
        return Err(e);
    }
    // SAFETY: descripteur ouvert.
    if unsafe { libc::fsync(f.as_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Taille de bloc et nombre de blocs d'un disque ouvert.
fn geometry(f: &File) -> io::Result<(u64, u64)> {
    const DKIOCGETBLOCKSIZE: libc::c_ulong = 0x4004_6418;
    const DKIOCGETBLOCKCOUNT: libc::c_ulong = 0x4008_6419;
    if !f.metadata()?.file_type().is_char_device() {
        return Ok((512, f.metadata()?.len() / 512));
    }
    let (mut size, mut count) = (0u32, 0u64);
    // SAFETY: requêtes documentées de <sys/disk.h> : u32 puis u64 écrits par le noyau.
    let ok = unsafe {
        libc::ioctl(f.as_raw_fd(), DKIOCGETBLOCKSIZE, &mut size) == 0
            && libc::ioctl(f.as_raw_fd(), DKIOCGETBLOCKCOUNT, &mut count) == 0
    };
    if !ok {
        return Err(io::Error::last_os_error());
    }
    Ok((u64::from(size), count))
}

impl UsbDisk {
    pub fn new(file: File, speed: Speed, name: &str) -> io::Result<Self> {
        let (block, blocks) = geometry(&file)?;
        if !matches!(block, 512 | 1024 | 2048 | 4096) || blocks == 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self {
            file,
            block,
            blocks,
            speed,
            name: name.chars().filter(char::is_ascii).take(16).collect(),
            state: Mutex::default(),
        })
    }

    /// Ouvre le disque USB `disk` (« disk4 ») du Mac. Refusé tant qu'un de ses volumes est monté.
    pub fn open_host(disk: &str) -> Result<Self, String> {
        // Seuls les disques USB de la liste : jamais le disque du Mac.
        let known = list().into_iter().find(|d| d.id == format!("disk:{disk}"));
        let Some(info) = known.filter(|_| valid_name(disk)) else {
            return Err("ce disque USB n'est plus branché".into());
        };
        if mounted(disk) {
            return Err("ce disque est encore utilisé par le Mac : éjectez-le d'abord".into());
        }
        let file = authopen(&format!("/dev/r{disk}"))?;
        Self::new(file, Speed::Super, &info.name).map_err(|e| e.to_string())
    }

    fn descriptor(&self, kind: u8, index: u8) -> Option<Vec<u8>> {
        let ss = self.speed == Speed::Super;
        Some(match (kind, index) {
            (1, _) => {
                let mut d = vec![18, 1, 0x00, 0x02, 0, 0, 0, 64];
                if ss {
                    (d[3], d[7]) = (0x03, 9);
                }
                // Identifiants réservés aux essais (pid.codes 1209:0001).
                d.extend([0x09, 0x12, 0x01, 0x00, 0x00, 0x01, 1, 2, 3, 1]);
                d
            }
            (2, _) => {
                let packet: u16 = if ss { 1024 } else { 512 };
                let mut d = vec![9, 2, 0, 0, 1, 1, 0, 0x80, 50];
                d.extend([9, 4, 0, 0, 2, 8, 6, 0x50, 0]);
                for ep in [IN, OUT] {
                    d.extend([7, 5, ep, 2, packet as u8, (packet >> 8) as u8, 0]);
                    if ss {
                        d.extend([6, 0x30, 0, 0, 0, 0]);
                    }
                }
                d[2] = d.len() as u8;
                d
            }
            (3, 0) => vec![4, 3, 0x09, 0x04],
            (3, 1) => text_descriptor("Ferrovisor"),
            (3, 2) => text_descriptor(&self.name),
            (3, 3) => text_descriptor("FV0000000001"),
            (6, _) if !ss => vec![10, 6, 0x00, 0x02, 0, 0, 0, 64, 1, 0],
            (15, _) if ss => {
                let mut d = vec![5, 15, 22, 0, 2];
                d.extend([7, 16, 2, 0, 0, 0, 0]);
                d.extend([10, 16, 3, 0, 0x0e, 0, 1, 10, 0xff, 0x07]);
                d
            }
            _ => return None,
        })
    }

    /// Exécute une commande SCSI et choisit la suite.
    fn command(&self, s: &mut State, cbw: &[u8]) -> Result<(), UsbError> {
        if cbw.len() != 31 || &cbw[..4] != b"USBC" {
            return Err(UsbError::Stall);
        }
        s.tag.copy_from_slice(&cbw[4..8]);
        let want = u32::from_le_bytes(cbw[8..12].try_into().unwrap()) as usize;
        let input = cbw[12] & 0x80 != 0;
        let c = &cbw[15..31];
        let be = |r: std::ops::Range<usize>| c[r].iter().fold(0u64, |a, b| a << 8 | u64::from(*b));
        s.failed = false;
        s.residue = want as u32;
        let mut reply = None;
        let refuse = |s: &mut State, key, code| {
            s.failed = true;
            s.sense = (key, code);
        };
        match c[0] {
            0x00 | 0x1b | 0x1e => {} // prêt, démarrage, verrou
            // SYNCHRONIZE CACHE (10) et (16) : l'invité compte sur ces données écrites.
            0x35 | 0x91 => {
                if flush(&self.file).is_err() {
                    refuse(s, 3, 0x0c);
                }
            }
            0x03 => {
                let mut d = vec![0u8; 18];
                (d[0], d[2], d[7], d[12]) = (0x70, s.sense.0, 10, s.sense.1);
                s.sense = (0, 0);
                reply = Some(d);
            }
            0x12 if c[1] & 1 == 0 => {
                let mut d = vec![0, 0x80, 6, 2, 31, 0, 0, 0];
                d.extend(b"Ferrovis");
                d.extend(format!("{:<16}", self.name).as_bytes());
                d.extend(b"1.0 ");
                reply = Some(d);
            }
            0x1a => reply = Some(vec![3, 0, 0, 0]),
            0x23 => {
                let mut d = vec![0, 0, 0, 8];
                d.extend((self.blocks.min(u64::from(u32::MAX)) as u32).to_be_bytes());
                d.extend((2u32 << 24 | self.block as u32).to_be_bytes());
                reply = Some(d);
            }
            0x25 => {
                let last = self.blocks.saturating_sub(1).min(u64::from(u32::MAX));
                let mut d = (last as u32).to_be_bytes().to_vec();
                d.extend((self.block as u32).to_be_bytes());
                reply = Some(d);
            }
            // READ CAPACITY (16) : disques de plus de 2^32 blocs.
            0x9e if c[1] & 0x1f == 0x10 => {
                let mut d = self.blocks.saturating_sub(1).to_be_bytes().to_vec();
                d.extend((self.block as u32).to_be_bytes());
                d.resize(32, 0);
                reply = Some(d);
            }
            0x28 | 0x2a | 0x88 | 0x8a => {
                let read = matches!(c[0], 0x28 | 0x88);
                let (lba, n) = if c[0] < 0x80 {
                    (be(2..6), be(7..9))
                } else {
                    (be(2..10), be(10..14))
                };
                let bytes = (n * self.block) as usize;
                if lba.checked_add(n).map_or(true, |end| end > self.blocks) {
                    refuse(s, 5, 0x21);
                } else if bytes > MAX_IO || bytes != want || input != read {
                    refuse(s, 5, 0x24);
                } else if read {
                    let mut d = vec![0; bytes];
                    match self.file.read_exact_at(&mut d, lba * self.block) {
                        Ok(()) => reply = Some(d),
                        Err(_) => refuse(s, 3, 0x11),
                    }
                } else if bytes > 0 {
                    s.phase = Phase::Receive(lba, Vec::with_capacity(bytes), bytes);
                    return Ok(());
                }
            }
            _ => refuse(s, 5, 0x20),
        }
        s.phase = if want == 0 {
            Phase::Status
        } else if input {
            // Une réponse plus courte (ou vide) se termine par un paquet court.
            let mut d = reply.unwrap_or_default();
            d.truncate(want);
            Phase::Send(d, 0)
        } else {
            Phase::Receive(u64::MAX, Vec::new(), want.min(MAX_IO))
        };
        Ok(())
    }
}

impl UsbDevice for UsbDisk {
    fn speed(&self) -> Speed {
        self.speed
    }

    fn control(&self, setup: [u8; 8], data: &mut [u8]) -> Result<usize, UsbError> {
        let mut answer = |d: &[u8]| answer(data, d);
        match (setup[0], setup[1]) {
            (0x80, 6) => answer(&self.descriptor(setup[3], setup[2]).ok_or(UsbError::Stall)?),
            (0x80..=0x82, 0) => answer(&[0, 0]),
            (0x80, 8) => answer(&[1]),
            (0x81, 10) | (0xa1, 0xfe) => answer(&[0]),
            (0x21, 0xff) => {
                *self.state.lock().unwrap() = State::default();
                Ok(0)
            }
            // Configuration, interface, options, délais de veille.
            (0x00..=0x02, 1 | 3 | 9 | 11 | 0x30 | 0x31) => Ok(data.len()),
            _ => Err(UsbError::Stall),
        }
    }

    fn transfer(&self, ep: u8, data: &mut [u8]) -> Result<usize, UsbError> {
        let mut s = self.state.lock().unwrap();
        match (ep, std::mem::take(&mut s.phase)) {
            (OUT, Phase::Command) => {
                self.command(&mut s, data)?;
                Ok(data.len())
            }
            (OUT, Phase::Receive(lba, mut got, len)) => {
                let n = data.len().min(len - got.len());
                got.extend(&data[..n]);
                s.residue = s.residue.saturating_sub(n as u32);
                if got.len() < len {
                    s.phase = Phase::Receive(lba, got, len);
                } else {
                    if lba != u64::MAX && self.file.write_all_at(&got, lba * self.block).is_err() {
                        s.failed = true;
                        s.sense = (3, 0x0c);
                    }
                    s.phase = Phase::Status;
                }
                Ok(n)
            }
            (IN, Phase::Send(d, at)) => {
                let n = data.len().min(d.len() - at);
                data[..n].copy_from_slice(&d[at..at + n]);
                s.residue = s.residue.saturating_sub(n as u32);
                // Fini si tout est parti, ou si ce transfert finit par un paquet court.
                s.phase = if at + n == d.len() && (n < data.len() || s.residue == 0) {
                    Phase::Status
                } else {
                    Phase::Send(d, at + n)
                };
                Ok(n)
            }
            (IN, Phase::Status) => {
                let mut csw = [0u8; 13];
                csw[..4].copy_from_slice(b"USBS");
                csw[4..8].copy_from_slice(&s.tag);
                csw[8..12].copy_from_slice(&s.residue.to_le_bytes());
                csw[12] = u8::from(s.failed);
                let n = data.len().min(13);
                data[..n].copy_from_slice(&csw[..n]);
                Ok(n)
            }
            (_, phase) => {
                s.phase = phase;
                Err(UsbError::Stall)
            }
        }
    }

    fn abort(&self, _ep: u8) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noms_de_disque() {
        assert!(belongs("/dev/disk4s1", "disk4") && belongs("/dev/disk4", "disk4"));
        assert!(!belongs("/dev/disk42s1", "disk4") && !belongs("disk4", "disk4"));
        // Le Mac démarre sur un volume APFS de son disque interne.
        assert!(mounted("disk0") && !mounted("disk99"));
        assert!(valid_name("disk4") && valid_name("disk12"));
        for bad in [
            "disk",
            "disk4s1",
            "rdisk4",
            "disk4/../x",
            "../disk4",
            "disk1234567",
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert!(
            UsbDisk::open_host("disk0").is_err(),
            "jamais le disque du Mac"
        );
    }

    #[test]
    fn grandes_adresses() {
        let f = tempfile::tempfile().unwrap();
        f.set_len(1 << 20).unwrap();
        let d = UsbDisk::new(f, Speed::Super, "Clé d'essai très longue").unwrap();
        let send = |cdb: &[u8], want: u32, data: &mut [u8]| {
            let mut cbw = [0u8; 31];
            cbw[..4].copy_from_slice(b"USBC");
            cbw[8..12].copy_from_slice(&want.to_le_bytes());
            cbw[12] = 0x80;
            cbw[15..15 + cdb.len()].copy_from_slice(cdb);
            d.transfer(OUT, &mut cbw).unwrap();
            let n = d.transfer(IN, data).unwrap();
            let mut csw = [0u8; 13];
            assert_eq!(d.transfer(IN, &mut csw), Ok(13));
            (n, csw[12])
        };
        let mut b = [0u8; 512];
        assert_eq!(
            send(
                &[0x9e, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32],
                32,
                &mut b[..32]
            ),
            (32, 0)
        );
        assert_eq!(b[..12], [0, 0, 0, 0, 0, 0, 7, 0xff, 0, 0, 2, 0]);
        assert_eq!(
            send(
                &[0x88, 0, 0, 0, 0, 0, 0, 0, 7, 0xff, 0, 0, 0, 1],
                512,
                &mut b
            ),
            (512, 0)
        );
        let far = [
            0x88, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 1,
        ];
        assert_eq!(send(&far, 512, &mut b), (0, 1));
        assert_eq!(send(&[0x12, 0, 0, 0, 36], 36, &mut b[..36]), (36, 0));
        // SYNCHRONIZE CACHE réussit sur un fichier image ; sans données, l'état suit la commande.
        let mut cbw = [0u8; 31];
        cbw[..4].copy_from_slice(b"USBC");
        cbw[15] = 0x35;
        d.transfer(OUT, &mut cbw).unwrap();
        let mut csw = [0u8; 13];
        assert_eq!(d.transfer(IN, &mut csw), Ok(13));
        assert_eq!(csw[12], 0);
    }

    #[test]
    fn vidage_du_cache() {
        // Fichier image : pas d'ioctl de disque, repli sur `fsync`.
        assert!(flush(&tempfile::tempfile().unwrap()).is_ok());
        // Un tube ne sait ni l'un ni l'autre : l'échec est remonté.
        let mut p = [0; 2];
        // SAFETY: tableau de deux descripteurs, chacun pris une fois.
        let (r, _w) = unsafe {
            assert_eq!(libc::pipe(p.as_mut_ptr()), 0);
            (File::from_raw_fd(p[0]), File::from_raw_fd(p[1]))
        };
        assert!(flush(&r).is_err());
    }

    /// Vrai disque : `hdiutil attach -nomount image`, puis `FV_USB_TEST_DISK=/dev/rdiskN`.
    #[test]
    #[ignore = "demande un disque d'essai"]
    fn disque_brut() {
        let path = std::env::var("FV_USB_TEST_DISK").unwrap();
        let f = File::options().read(true).write(true).open(path).unwrap();
        let d = UsbDisk::new(f, Speed::Super, "Essai").unwrap();
        assert!(d.block >= 512 && d.blocks > 0);
        // Tampon volontairement non aligné.
        let mut b = vec![0x5a; 8193];
        d.file.write_all_at(&b[1..], d.block * 8).unwrap();
        b.fill(0);
        d.file.read_exact_at(&mut b[1..], d.block * 8).unwrap();
        assert!(b[1..].iter().all(|x| *x == 0x5a));
    }
}
