//! Repli BPF : relais de trames par `/dev/bpfN` sur une interface Ethernet **filaire** (jamais le
//! Wi-Fi). Limites connues : le Mac lui-même ne voit pas les trames de ses VM (une trame écrite
//! sur l'interface part sur le câble, elle n'est pas rendue à la pile du Mac) ; la carte est mise
//! en mode promiscuité pour recevoir les réponses adressées aux adresses MAC des VM, mais le
//! démon **ne transmet que** les trames de diffusion, de multidiffusion, et celles adressées à
//! une adresse MAC locale vue en source d'une trame envoyée par une VM (voir `learn`) : fv-netd ne voit jamais le
//! reste du trafic du segment.

use std::collections::{HashSet, VecDeque};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

use crate::link::Link;

const BIOCSETIF: libc::c_ulong = 0x8020_426c;
const BIOCIMMEDIATE: libc::c_ulong = 0x8004_4270;
const BIOCGBLEN: libc::c_ulong = 0x4004_4266;
const BIOCPROMISC: libc::c_ulong = 0x2000_4269;
const BIOCSHDRCMPLT: libc::c_ulong = 0x8004_4275;
const BIOCSSEESENT: libc::c_ulong = 0x8004_4277;

/// Adresses MAC de VM mémorisées au plus (au-delà : les plus anciennes ne sont pas oubliées, les
/// nouvelles sont ignorées : un invité qui fabrique des adresses n'élargit pas le filtre).
const MAX_SPARE: usize = 256;
const MAX_KNOWN_MACS: usize = 64;

pub struct BpfLink {
    fd: OwnedFd,
    buf: Vec<u8>,
    queue: VecDeque<Vec<u8>>,
    /// Tampons des trames déjà remises, à réutiliser.
    spare: Vec<Vec<u8>>,
    known: HashSet<[u8; 6]>,
    /// Adresse MAC du Mac sur cette interface : jamais apprise d'une VM.
    host: Option<[u8; 6]>,
    max_packet: usize,
}

fn ioctl_ptr<T>(fd: RawFd, req: libc::c_ulong, arg: &mut T) -> io::Result<()> {
    // SAFETY: requête BPF avec un pointeur vers une valeur locale de la taille attendue.
    if unsafe { libc::ioctl(fd, req, arg as *mut T) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl BpfLink {
    /// Ouvre un `/dev/bpfN` libre et le lie à `iface`.
    pub fn open(iface: &str, host: Option<[u8; 6]>, max_packet: usize) -> Result<Self, String> {
        let mut raw = -1;
        for i in 0..256 {
            let path = std::ffi::CString::new(format!("/dev/bpf{i}")).unwrap();
            // SAFETY: chemin C valide.
            let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
            if fd >= 0 {
                raw = fd;
                break;
            }
            if io::Error::last_os_error().raw_os_error() != Some(libc::EBUSY) {
                break;
            }
        }
        if raw < 0 {
            return Err(format!(
                "ouverture de /dev/bpf : {}",
                io::Error::last_os_error()
            ));
        }
        // SAFETY: descripteur tout juste ouvert, possédé par nous.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let mut ifr = [0u8; 32];
        let name = iface.as_bytes();
        if name.len() >= 16 {
            return Err("nom d'interface trop long".into());
        }
        ifr[..name.len()].copy_from_slice(name);
        ioctl_ptr(raw, BIOCSETIF, &mut ifr).map_err(|e| format!("BIOCSETIF {iface} : {e}"))?;
        let mut one: u32 = 1;
        ioctl_ptr(raw, BIOCIMMEDIATE, &mut one).map_err(|e| format!("BIOCIMMEDIATE : {e}"))?;
        // Nous fournissons l'en-tête Ethernet complet, adresse source comprise (celle de la VM).
        ioctl_ptr(raw, BIOCSHDRCMPLT, &mut one).map_err(|e| format!("BIOCSHDRCMPLT : {e}"))?;
        // Ne pas revoir nos propres écritures ni le trafic sortant du Mac.
        let mut zero: u32 = 0;
        ioctl_ptr(raw, BIOCSSEESENT, &mut zero).map_err(|e| format!("BIOCSSEESENT : {e}"))?;
        // SAFETY: requête sans argument.
        if unsafe { libc::ioctl(raw, BIOCPROMISC) } < 0 {
            return Err(format!("BIOCPROMISC : {}", io::Error::last_os_error()));
        }
        let mut blen: u32 = 0;
        ioctl_ptr(raw, BIOCGBLEN, &mut blen).map_err(|e| format!("BIOCGBLEN : {e}"))?;
        // SAFETY: drapeaux sur un descripteur valide.
        unsafe {
            let fl = libc::fcntl(raw, libc::F_GETFL);
            libc::fcntl(raw, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
        Ok(Self {
            fd,
            buf: vec![0u8; (blen as usize).clamp(4096, 1 << 20)],
            queue: VecDeque::new(),
            spare: Vec::new(),
            known: HashSet::new(),
            host,
            max_packet,
        })
    }

    /// Apprend l'adresse source d'une VM. Seules les adresses administrées localement (bit 1 :
    /// `52:54:00:…` et celles que fabrique un invité) comptent, jamais celle du Mac : une VM qui
    /// usurpe l'adresse d'une vraie carte ne reçoit pas le trafic destiné à celle-ci.
    fn learn(&mut self, src: [u8; 6]) {
        let ours = src[0] & 0b11 == 0b10 && self.host != Some(src);
        if ours && self.known.len() < MAX_KNOWN_MACS {
            self.known.insert(src);
        }
    }

    /// Une trame reçue doit-elle être transmise à fv-netd ?
    fn wanted(&self, frame: &[u8]) -> bool {
        if frame.len() < 14 {
            return false;
        }
        let dst = &frame[..6];
        // bit « groupe » : diffusion et multidiffusion
        dst[0] & 1 == 1 || self.known.contains(<&[u8; 6]>::try_from(dst).unwrap())
    }

    /// Découpe un tampon BPF (en-têtes `bpf_hdr`, alignés sur 4 octets) en trames voulues.
    fn parse(&mut self, n: usize) {
        let mut off = 0usize;
        while off + 18 <= n {
            let b = &self.buf[off..];
            let caplen = u32::from_ne_bytes([b[8], b[9], b[10], b[11]]) as usize;
            let hdrlen = u16::from_ne_bytes([b[16], b[17]]) as usize;
            if hdrlen < 18 || off + hdrlen + caplen > n {
                break;
            }
            let frame = &self.buf[off + hdrlen..off + hdrlen + caplen];
            if self.wanted(frame) {
                let mut f = self.spare.pop().unwrap_or_default();
                f.clear();
                f.extend_from_slice(&self.buf[off + hdrlen..off + hdrlen + caplen]);
                self.queue.push_back(f);
            }
            off += (hdrlen + caplen + 3) & !3;
        }
    }
}

impl Link for BpfLink {
    fn wake_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    fn max_packet(&self) -> usize {
        self.max_packet
    }

    fn read_frame(&mut self, out: &mut [u8]) -> io::Result<Option<usize>> {
        if self.queue.is_empty() {
            // SAFETY: lecture dans un tampon possédé, de taille connue.
            let n = unsafe {
                libc::read(
                    self.fd.as_raw_fd(),
                    self.buf.as_mut_ptr().cast(),
                    self.buf.len(),
                )
            };
            if n < 0 {
                let e = io::Error::last_os_error();
                return if e.kind() == io::ErrorKind::WouldBlock {
                    Ok(None)
                } else {
                    Err(e)
                };
            }
            self.parse(n as usize);
        }
        let Some(f) = self.queue.pop_front() else {
            return Ok(None);
        };
        let n = f.len();
        let fits = n <= out.len();
        if fits {
            out[..n].copy_from_slice(&f);
        }
        if self.spare.len() < MAX_SPARE {
            self.spare.push(f);
        }
        Ok(fits.then_some(n))
    }

    fn write_frame(&mut self, frame: &[u8]) -> io::Result<bool> {
        if frame.len() < 14 {
            return Ok(false);
        }
        // Source = adresse de VM : on accepte ses réponses unicast.
        let mut src = [0u8; 6];
        src.copy_from_slice(&frame[6..12]);
        self.learn(src);
        // SAFETY: écriture depuis un tampon valide.
        let n = unsafe { libc::write(self.fd.as_raw_fd(), frame.as_ptr().cast(), frame.len()) };
        if n < 0 {
            let e = io::Error::last_os_error();
            return if matches!(e.raw_os_error(), Some(libc::ENOBUFS | libc::EAGAIN)) {
                Ok(false)
            } else {
                Err(e)
            };
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link() -> BpfLink {
        let f = std::fs::File::open("/dev/null").unwrap();
        BpfLink {
            fd: f.into(),
            buf: vec![0; 4096],
            queue: VecDeque::new(),
            spare: Vec::new(),
            known: HashSet::new(),
            host: None,
            max_packet: 1518,
        }
    }

    fn record(frame: &[u8], out: &mut Vec<u8>) {
        let mut h = [0u8; 18];
        h[8..12].copy_from_slice(&(frame.len() as u32).to_ne_bytes());
        h[12..16].copy_from_slice(&(frame.len() as u32).to_ne_bytes());
        h[16..18].copy_from_slice(&18u16.to_ne_bytes());
        out.extend_from_slice(&h);
        out.extend_from_slice(frame);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }

    fn frame(dst: [u8; 6], src: [u8; 6]) -> Vec<u8> {
        let mut f = dst.to_vec();
        f.extend_from_slice(&src);
        f.extend_from_slice(&[8, 0, 1, 2, 3, 4]);
        f
    }

    #[test]
    fn filtre_unicast_aux_adresses_des_vm() {
        let mut l = link();
        let vm = [0x52, 0x54, 0, 1, 2, 3];
        let autre = [0x52, 0x54, 0, 9, 9, 9];
        let mut raw = Vec::new();
        record(&frame([0xff; 6], autre), &mut raw); // diffusion
        record(&frame([0x01, 0, 0x5e, 0, 0, 1], autre), &mut raw); // multidiffusion
        record(&frame(vm, autre), &mut raw); // unicast vers une VM encore inconnue
        record(&frame(autre, [1, 2, 3, 4, 5, 6]), &mut raw); // trafic d'un tiers
        l.buf[..raw.len()].copy_from_slice(&raw);
        l.parse(raw.len());
        assert_eq!(l.queue.len(), 2, "diffusion + multidiffusion seulement");
        // La VM émet : son adresse devient « connue ».
        l.queue.clear();
        l.learn(vm);
        l.buf[..raw.len()].copy_from_slice(&raw);
        l.parse(raw.len());
        assert_eq!(l.queue.len(), 3);
        assert!(l.queue.iter().all(|f| f[..6] != autre));
    }

    #[test]
    fn une_vm_ne_capte_pas_le_trafic_d_une_vraie_carte() {
        let mut l = link();
        let mac_local = [0x52, 0x54, 0, 7, 7, 7];
        l.host = Some(mac_local);
        l.learn(mac_local); // adresse du Mac, même administrée localement
        l.learn([0x3c, 0x22, 0xfb, 1, 2, 3]); // adresse d'un constructeur
        l.learn([0xff; 6]);
        assert!(l.known.is_empty());
        l.learn([0x52, 0x54, 0, 1, 2, 3]);
        assert_eq!(l.known.len(), 1);
    }

    #[test]
    fn tampon_tronque_ou_incoherent() {
        let mut l = link();
        let mut raw = Vec::new();
        record(&frame([0xff; 6], [2; 6]), &mut raw);
        // en-tête annonçant plus d'octets que reçus
        let cut = raw.len() - 8;
        l.buf[..raw.len()].copy_from_slice(&raw);
        l.parse(cut);
        assert!(l.queue.is_empty());
        // hdrlen absurde
        let mut bad = raw.clone();
        bad[16] = 2;
        bad[17] = 0;
        l.buf[..bad.len()].copy_from_slice(&bad);
        l.parse(bad.len());
        assert!(l.queue.is_empty());
    }
}
