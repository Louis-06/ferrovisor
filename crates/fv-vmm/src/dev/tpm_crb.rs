//! TPM 2.0 à interface CRB (Command Response Buffer, TCG PC Client Platform TPM Profile), relayé
//! vers un `swtpm` par son canal de contrôle Unix : la même chaîne que `-tpmdev emulator` de QEMU.
//!
//! - Registres de la localité 0 aux décalages `0x00..0x80`, tampon commande/réponse à `0x80` ;
//! - `CTRL_START` lance la commande dans un fil dédié (certaines commandes TPM durent des
//!   centaines de ms : le vCPU n'attend jamais) ; la fin se voit par `CTRL_START` revenu à 0
//!   (pas d'interruption : le pilote interroge) ;
//! - protocole swtpm (§ `tpm_ioctl.h`, entiers en gros-boutiste) : `CMD_SET_DATAFD` (un socketpair
//!   passé par `SCM_RIGHTS`, canal des commandes brutes), `CMD_SET_BUFFERSIZE`, `CMD_INIT`.
//!
//! La liaison ([`SwtpmLink`]) survit aux redémarrages de la machine : la fermer arrêterait swtpm
//! (`--terminate`). À chaque (re)création de l'appareil, le TPM est remis sous tension.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

use crate::bus::MmioDevice;
use crate::snap::{self, SnapReader, SnapResult, SnapWriter};

pub const CRB_SIZE: u64 = 0x1000;
const BUF_OFF: usize = 0x80;
const BUF_SIZE: usize = 0x1000 - BUF_OFF;

const R_LOC_STATE: usize = 0x00;
const R_LOC_CTRL: usize = 0x08;
const R_LOC_STS: usize = 0x0c;
const R_INTF_ID: usize = 0x30;
const R_INTF_ID2: usize = 0x34;
const R_CTRL_REQ: usize = 0x40;
const R_CTRL_STS: usize = 0x44;
const R_CTRL_CANCEL: usize = 0x48;
const R_CTRL_START: usize = 0x4c;
const R_CMD_SIZE: usize = 0x58;
const R_CMD_ADDR: usize = 0x5c;
const R_RSP_SIZE: usize = 0x64;
const R_RSP_ADDR: usize = 0x68;

const STS_IDLE: u32 = 1 << 1;
const REQ_CMD_READY: u32 = 1;
const REQ_GO_IDLE: u32 = 1 << 1;
const LOC_REQUEST_ACCESS: u32 = 1;
const LOC_RELINQUISH: u32 = 1 << 1;

// Commandes du canal de contrôle de swtpm.
const CMD_INIT: u32 = 2;
/// Arrête le TPM (état volatil perdu, état permanent écrit) sans terminer swtpm : il peut être
/// relancé par `CMD_INIT` (remise sous tension lors du redémarrage de l'invité).
const CMD_STOP: u32 = 14;
const CMD_GET_STATEBLOB: u32 = 12;
const CMD_SET_STATEBLOB: u32 = 13;
const CMD_SET_DATAFD: u32 = 16;
/// Types de blobs d'état (`PTM_BLOB_TYPE_*`) et drapeau « état non chiffré ».
pub const BLOB_PERMANENT: u32 = 1;
pub const BLOB_VOLATILE: u32 = 2;
const STATE_FLAG_DECRYPTED: u32 = 1;

const CMD_SET_BUFFERSIZE: u32 = 17;

/// Liaison avec swtpm : canal de contrôle + canal de données.
pub struct SwtpmLink {
    ctrl: Mutex<UnixStream>,
    data: Mutex<UnixStream>,
    started: Mutex<bool>,
}

fn ctrl_exchange(s: &mut UnixStream, req: &[u8], resp_len: usize) -> std::io::Result<Vec<u8>> {
    s.write_all(req)?;
    let mut r = vec![0u8; resp_len];
    s.read_exact(&mut r)?;
    Ok(r)
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes(b[0..4].try_into().unwrap())
}

/// Envoie `payload` avec le descripteur `fd` joint (SCM_RIGHTS).
fn send_with_fd(sock: &UnixStream, payload: &[u8], fd: i32) -> std::io::Result<()> {
    // SAFETY: structures de `sendmsg` remplies localement ; le tampon de contrôle est aligné et
    // dimensionné par CMSG_SPACE.
    unsafe {
        let mut iov = libc::iovec {
            iov_base: payload.as_ptr() as *mut _,
            iov_len: payload.len(),
        };
        let space = libc::CMSG_SPACE(std::mem::size_of::<i32>() as u32) as usize;
        let mut ctl = vec![0u64; space.div_ceil(8)];
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = ctl.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<i32>() as u32) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(c).cast::<i32>(), fd);
        if libc::sendmsg(sock.as_raw_fd(), &msg, 0) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

impl SwtpmLink {
    /// Se connecte au canal de contrôle `path` et installe le canal de données.
    pub fn connect(path: &Path) -> Result<Arc<Self>, String> {
        let mut ctrl =
            UnixStream::connect(path).map_err(|e| format!("swtpm {} : {e}", path.display()))?;
        let (mine, theirs) = UnixStream::pair().map_err(|e| format!("socketpair : {e}"))?;
        send_with_fd(&ctrl, &CMD_SET_DATAFD.to_be_bytes(), theirs.as_raw_fd())
            .map_err(|e| format!("swtpm CMD_SET_DATAFD : {e}"))?;
        let mut r = [0u8; 4];
        ctrl.read_exact(&mut r)
            .map_err(|e| format!("swtpm CMD_SET_DATAFD : {e}"))?;
        if be32(&r) != 0 {
            return Err(format!("swtpm CMD_SET_DATAFD refusé ({:#x})", be32(&r)));
        }
        drop(theirs);
        Ok(Arc::new(Self {
            ctrl: Mutex::new(ctrl),
            data: Mutex::new(mine),
            started: Mutex::new(false),
        }))
    }

    /// Met le TPM sous tension (à chaque démarrage ou redémarrage de la machine).
    pub fn power_cycle(&self) -> Result<(), String> {
        let mut c = self.ctrl.lock().unwrap();
        let mut started = self.started.lock().unwrap();
        let io = |e: std::io::Error| format!("swtpm : {e}");
        if *started {
            // `CMD_SHUTDOWN` (3, comme `swtpm_ioctl -s`) terminerait swtpm (le redémarrage échouait alors par « Broken
            // pipe ») : `CMD_STOP` laisse le processus en vie et le TPM relançable par INIT.
            let r = ctrl_exchange(&mut c, &CMD_STOP.to_be_bytes(), 4).map_err(io)?;
            if be32(&r) != 0 {
                return Err(format!("swtpm CMD_STOP : {:#x}", be32(&r)));
            }
        }
        // Tampon aligné sur celui du CRB.
        let mut req = CMD_SET_BUFFERSIZE.to_be_bytes().to_vec();
        req.extend_from_slice(&(BUF_SIZE as u32).to_be_bytes());
        let r = ctrl_exchange(&mut c, &req, 16).map_err(io)?;
        if be32(&r) != 0 {
            return Err(format!("swtpm CMD_SET_BUFFERSIZE : {:#x}", be32(&r)));
        }
        let mut req = CMD_INIT.to_be_bytes().to_vec();
        req.extend_from_slice(&0u32.to_be_bytes());
        let r = ctrl_exchange(&mut c, &req, 4).map_err(io)?;
        if be32(&r) != 0 {
            return Err(format!("swtpm CMD_INIT : {:#x}", be32(&r)));
        }
        *started = true;
        Ok(())
    }

    /// Récupère un blob d'état de swtpm (`CMD_GET_STATEBLOB`, par morceaux). Le TPM doit être au
    /// calme (aucune commande en cours : portail d'instantané fermé).
    pub fn get_blob(&self, kind: u32) -> Result<Vec<u8>, String> {
        let io = |e: std::io::Error| format!("swtpm CMD_GET_STATEBLOB : {e}");
        let mut c = self.ctrl.lock().unwrap();
        let mut out: Vec<u8> = Vec::new();
        loop {
            let mut req = CMD_GET_STATEBLOB.to_be_bytes().to_vec();
            for v in [STATE_FLAG_DECRYPTED, kind, out.len() as u32] {
                req.extend_from_slice(&v.to_be_bytes());
            }
            c.write_all(&req).map_err(io)?;
            let mut hdr = [0u8; 16];
            c.read_exact(&mut hdr).map_err(io)?;
            let rc = be32(&hdr[0..4]);
            if rc != 0 {
                return Err(format!("swtpm CMD_GET_STATEBLOB (type {kind}) : {rc:#x}"));
            }
            let (total, len) = (be32(&hdr[8..12]) as usize, be32(&hdr[12..16]) as usize);
            if len > total || total > (64 << 20) {
                return Err(format!("swtpm : morceau d'état invalide ({len}/{total})"));
            }
            let mut chunk = vec![0u8; len];
            c.read_exact(&mut chunk).map_err(io)?;
            out.extend_from_slice(&chunk);
            if len == 0 || out.len() >= total {
                return Ok(out);
            }
        }
    }

    fn set_blob_locked(c: &mut UnixStream, kind: u32, data: &[u8]) -> Result<(), String> {
        let io = |e: std::io::Error| format!("swtpm CMD_SET_STATEBLOB : {e}");
        // Un seul message : l'en-tête annonce la longueur totale, suivie des données (swtpm
        // lit ce qui dépasse la structure de base, comme le fait QEMU).
        let mut req = CMD_SET_STATEBLOB.to_be_bytes().to_vec();
        for v in [STATE_FLAG_DECRYPTED, kind, data.len() as u32] {
            req.extend_from_slice(&v.to_be_bytes());
        }
        req.extend_from_slice(data);
        let r = ctrl_exchange(c, &req, 4).map_err(io)?;
        if be32(&r) != 0 {
            return Err(format!(
                "swtpm CMD_SET_STATEBLOB (type {kind}) : {:#x}",
                be32(&r)
            ));
        }
        Ok(())
    }

    /// Remet le TPM dans l'état sauvegardé : arrêt, blobs permanent et volatil, tampon, INIT
    /// (comme `post_load` du TPM émulé de QEMU).
    pub fn restore_blobs(&self, permanent: &[u8], volatile: &[u8]) -> Result<(), String> {
        let mut c = self.ctrl.lock().unwrap();
        let mut started = self.started.lock().unwrap();
        let io = |e: std::io::Error| format!("swtpm : {e}");
        if *started {
            let r = ctrl_exchange(&mut c, &CMD_STOP.to_be_bytes(), 4).map_err(io)?;
            if be32(&r) != 0 {
                return Err(format!("swtpm CMD_STOP : {:#x}", be32(&r)));
            }
        }
        if !permanent.is_empty() {
            Self::set_blob_locked(&mut c, BLOB_PERMANENT, permanent)?;
        }
        if !volatile.is_empty() {
            Self::set_blob_locked(&mut c, BLOB_VOLATILE, volatile)?;
        }
        let mut req = CMD_SET_BUFFERSIZE.to_be_bytes().to_vec();
        req.extend_from_slice(&(BUF_SIZE as u32).to_be_bytes());
        let r = ctrl_exchange(&mut c, &req, 16).map_err(io)?;
        if be32(&r) != 0 {
            return Err(format!("swtpm CMD_SET_BUFFERSIZE : {:#x}", be32(&r)));
        }
        let mut req = CMD_INIT.to_be_bytes().to_vec();
        req.extend_from_slice(&0u32.to_be_bytes());
        let r = ctrl_exchange(&mut c, &req, 4).map_err(io)?;
        if be32(&r) != 0 {
            return Err(format!("swtpm CMD_INIT : {:#x}", be32(&r)));
        }
        *started = true;
        Ok(())
    }

    /// Exécute une commande TPM brute ; renvoie la réponse (ou une réponse d'erreur TPM_RC_FAILURE).
    pub fn execute(&self, cmd: &[u8]) -> Vec<u8> {
        let mut d = self.data.lock().unwrap();
        let tag = if cmd.len() >= 2 {
            [cmd[0], cmd[1]]
        } else {
            [0x80, 0x01]
        };
        let fail = |tag: [u8; 2]| {
            let mut v = tag.to_vec();
            v.extend_from_slice(&10u32.to_be_bytes());
            v.extend_from_slice(&0x101u32.to_be_bytes()); // TPM_RC_FAILURE
            v
        };
        if d.write_all(cmd).is_err() {
            return fail(tag);
        }
        let mut hdr = [0u8; 10];
        if d.read_exact(&mut hdr).is_err() {
            return fail(tag);
        }
        let len = u32::from_be_bytes(hdr[2..6].try_into().unwrap()) as usize;
        let mut out = hdr.to_vec();
        if len > 10 {
            let mut rest = vec![0u8; (len - 10).min(BUF_SIZE)];
            if d.read_exact(&mut rest).is_err() {
                return fail(tag);
            }
            out.extend_from_slice(&rest);
        }
        out
    }
}

struct Inner {
    mem: [u8; 0x1000],
    link: Arc<SwtpmLink>,
}

impl Inner {
    fn rd(&self, off: usize) -> u32 {
        u32::from_le_bytes(self.mem[off..off + 4].try_into().unwrap())
    }
    fn wr(&mut self, off: usize, v: u32) {
        self.mem[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
}

/// L'appareil CRB mappé en mémoire.
pub struct TpmCrb {
    inner: Arc<Mutex<Inner>>,
    work: Sender<()>,
}

impl TpmCrb {
    /// `base` : adresse de la région (les registres d'adresse du tampon pointent dedans).
    pub fn new(base: u64, link: Arc<SwtpmLink>) -> Result<Self, String> {
        link.power_cycle()?;
        let mut m = [0u8; 0x1000];
        let mut put32 = |off: usize, v: u32| m[off..off + 4].copy_from_slice(&v.to_le_bytes());
        put32(R_LOC_STATE, 1 << 7); // tpmRegValidSts
                                    // Interface CRB v1, transfert 64 octets, CapCRB, sélecteur CRB, RID 1 (comme QEMU).
        put32(
            R_INTF_ID,
            1 | 1 << 4 | 3 << 11 | 1 << 14 | 1 << 17 | 1 << 24,
        );
        put32(R_INTF_ID2, 0x1014 | 1 << 16);
        put32(R_CTRL_STS, STS_IDLE);
        put32(R_CMD_SIZE, BUF_SIZE as u32);
        put32(R_CMD_ADDR, (base + BUF_OFF as u64) as u32);
        put32(R_CMD_ADDR + 4, ((base + BUF_OFF as u64) >> 32) as u32);
        put32(R_RSP_SIZE, BUF_SIZE as u32);
        put32(R_RSP_ADDR, (base + BUF_OFF as u64) as u32);
        put32(R_RSP_ADDR + 4, ((base + BUF_OFF as u64) >> 32) as u32);
        let inner = Arc::new(Mutex::new(Inner { mem: m, link }));
        let (tx, rx) = channel::<()>();
        let i = inner.clone();
        std::thread::Builder::new()
            .name("tpm-crb".into())
            .spawn(move || {
                for () in rx {
                    // Une commande TPM (lecture du tampon, swtpm, réponse) est un travail
                    // indivisible pour un instantané.
                    let _gate = snap::gate().enter();
                    let (link, cmd) = {
                        let g = i.lock().unwrap();
                        let len = if g.mem[BUF_OFF + 2..BUF_OFF + 6] != [0; 4] {
                            u32::from_be_bytes(g.mem[BUF_OFF + 2..BUF_OFF + 6].try_into().unwrap())
                                as usize
                        } else {
                            0
                        };
                        let len = len.clamp(10, BUF_SIZE);
                        (g.link.clone(), g.mem[BUF_OFF..BUF_OFF + len].to_vec())
                    };
                    let resp = link.execute(&cmd);
                    if std::env::var_os("FV_VMM_TRACE_TPM").is_some_and(|v| !v.is_empty()) {
                        let rc = |b: &[u8], o: usize| b.get(o..o + 4).map_or(0, be32);
                        eprintln!(
                            "tpm: commande {:#x} ({} o) -> rc {:#x} ({} o)",
                            rc(&cmd, 6),
                            cmd.len(),
                            rc(&resp, 6),
                            resp.len()
                        );
                    }
                    let mut g = i.lock().unwrap();
                    let n = resp.len().min(BUF_SIZE);
                    g.mem[BUF_OFF..BUF_OFF + n].copy_from_slice(&resp[..n]);
                    g.wr(R_CTRL_START, 0);
                }
            })
            .map_err(|e| format!("fil TPM : {e}"))?;
        Ok(Self { inner, work: tx })
    }
}

impl MmioDevice for TpmCrb {
    fn save_state(&self, w: &mut SnapWriter) -> SnapResult<()> {
        let g = self.inner.lock().unwrap();
        w.raw(&g.mem);
        let link = g.link.clone();
        drop(g);
        let perm = link.get_blob(BLOB_PERMANENT).map_err(snap::SnapError)?;
        // Le blob volatil peut être absent (TPM jamais initialisé par l'invité).
        let vol = link.get_blob(BLOB_VOLATILE).unwrap_or_default();
        w.bytes(&perm);
        w.bytes(&vol);
        Ok(())
    }

    fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        let mut mem = [0u8; 0x1000];
        r.raw_into(&mut mem)?;
        let perm = r.bytes()?.to_vec();
        let vol = r.bytes()?.to_vec();
        r.finish("tpm-crb")?;
        let link = {
            let mut g = self.inner.lock().unwrap();
            g.mem = mem;
            g.link.clone()
        };
        link.restore_blobs(&perm, &vol).map_err(snap::SnapError)?;
        // Une commande lancée avant l'instantané n'est pas terminée : on la relance.
        if self.inner.lock().unwrap().rd(R_CTRL_START) != 0 {
            let _ = self.work.send(());
        }
        Ok(())
    }

    fn read(&mut self, offset: u64, size: usize) -> u64 {
        let g = self.inner.lock().unwrap();
        let o = offset as usize;
        let mut b = [0u8; 8];
        let n = size.min(8);
        if o + n <= g.mem.len() {
            b[..n].copy_from_slice(&g.mem[o..o + n]);
        }
        u64::from_le_bytes(b)
    }

    fn write(&mut self, offset: u64, size: usize, value: u64) {
        let o = offset as usize;
        let mut g = self.inner.lock().unwrap();
        if o >= BUF_OFF {
            let n = size.min(8).min(g.mem.len() - o.min(g.mem.len()));
            let bytes = value.to_le_bytes();
            g.mem[o..o + n].copy_from_slice(&bytes[..n]);
            return;
        }
        let v = value as u32;
        match o & !3 {
            R_LOC_CTRL => {
                if v & LOC_REQUEST_ACCESS != 0 {
                    // Localité 0 attribuée.
                    let st = g.rd(R_LOC_STATE) | 1 << 1;
                    g.wr(R_LOC_STATE, st);
                    g.wr(R_LOC_STS, 1);
                } else if v & LOC_RELINQUISH != 0 {
                    let st = g.rd(R_LOC_STATE) & !(1 << 1);
                    g.wr(R_LOC_STATE, st);
                    g.wr(R_LOC_STS, 0);
                }
            }
            R_CTRL_REQ => {
                let sts = g.rd(R_CTRL_STS);
                if v == REQ_CMD_READY {
                    g.wr(R_CTRL_STS, sts & !STS_IDLE);
                } else if v == REQ_GO_IDLE {
                    g.wr(R_CTRL_STS, sts | STS_IDLE);
                }
            }
            R_CTRL_START => {
                if v == 1 && g.rd(R_CTRL_START) == 0 {
                    g.wr(R_CTRL_START, 1);
                    drop(g);
                    let _ = self.work.send(());
                }
            }
            R_CTRL_CANCEL => {}
            _ => {}
        }
        let _ = R_CMD_ADDR;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snap::{SnapReader, SnapWriter};
    use std::os::unix::net::UnixListener;

    /// swtpm factice : répond au canal de contrôle (SET_DATAFD avec descripteur, BUFFERSIZE, INIT)
    /// et écho de commande TPM avec code de réponse 0 sur le canal de données.
    fn fake_swtpm(path: std::path::PathBuf) -> std::thread::JoinHandle<Vec<u32>> {
        let l = UnixListener::bind(&path).unwrap();
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut seen = Vec::new();
            let mut data: Option<UnixStream> = None;
            loop {
                // Premier message : SET_DATAFD avec le descripteur.
                let mut buf = [0u8; 4];
                let mut cbuf = [0u64; 8];
                let n;
                if data.is_none() {
                    // SAFETY: recvmsg avec tampon de contrôle local.
                    unsafe {
                        let mut iov = libc::iovec {
                            iov_base: buf.as_mut_ptr().cast(),
                            iov_len: 4,
                        };
                        let mut msg: libc::msghdr = std::mem::zeroed();
                        msg.msg_iov = &mut iov;
                        msg.msg_iovlen = 1;
                        msg.msg_control = cbuf.as_mut_ptr().cast();
                        msg.msg_controllen = 64;
                        n = libc::recvmsg(c.as_raw_fd(), &mut msg, 0);
                        let h = libc::CMSG_FIRSTHDR(&msg);
                        assert!(!h.is_null());
                        let fd = std::ptr::read_unaligned(libc::CMSG_DATA(h).cast::<i32>());
                        use std::os::fd::FromRawFd;
                        data = Some(UnixStream::from_raw_fd(fd));
                    }
                    assert_eq!(n, 4);
                    seen.push(be32(&buf));
                    c.write_all(&0u32.to_be_bytes()).unwrap();
                    let mut d = data.take().unwrap();
                    // Fil du canal de données : répond « succès » à toute commande.
                    std::thread::spawn(move || {
                        let mut b = [0u8; 4096];
                        while let Ok(n) = d.read(&mut b) {
                            if n == 0 {
                                break;
                            }
                            let mut r = vec![0x80, 0x01];
                            r.extend_from_slice(&12u32.to_be_bytes());
                            r.extend_from_slice(&0u32.to_be_bytes());
                            r.extend_from_slice(&[0xaa, 0xbb]);
                            d.write_all(&r).unwrap();
                        }
                    });
                    data = Some(UnixStream::pair().unwrap().0);
                    continue;
                }
                if c.read_exact(&mut buf).is_err() {
                    return seen;
                }
                let cmd = be32(&buf);
                seen.push(cmd);
                match cmd {
                    CMD_SET_BUFFERSIZE => {
                        let mut sz = [0u8; 4];
                        c.read_exact(&mut sz).unwrap();
                        let mut r = vec![0u8; 4];
                        for v in [be32(&sz), 128, 4096] {
                            r.extend_from_slice(&v.to_be_bytes());
                        }
                        c.write_all(&r).unwrap();
                    }
                    CMD_INIT => {
                        let mut f = [0u8; 4];
                        c.read_exact(&mut f).unwrap();
                        c.write_all(&0u32.to_be_bytes()).unwrap();
                    }
                    CMD_GET_STATEBLOB => {
                        let mut a = [0u8; 12];
                        c.read_exact(&mut a).unwrap();
                        let kind = be32(&a[4..8]);
                        // Blob plus gros qu'un morceau de 3 Kio, renvoyé d'un seul bloc.
                        let blob: Vec<u8> = (0..5000u32).map(|i| (i as u8) ^ kind as u8).collect();
                        let mut r = vec![0u8; 4];
                        for v in [0, blob.len() as u32, blob.len() as u32] {
                            r.extend_from_slice(&v.to_be_bytes());
                        }
                        r.extend_from_slice(&blob);
                        c.write_all(&r).unwrap();
                    }
                    CMD_SET_STATEBLOB => {
                        let mut a = [0u8; 12];
                        c.read_exact(&mut a).unwrap();
                        let mut data = vec![0u8; be32(&a[8..12]) as usize];
                        c.read_exact(&mut data).unwrap();
                        assert_eq!(data.len(), 5000);
                        c.write_all(&0u32.to_be_bytes()).unwrap();
                    }
                    CMD_STOP => c.write_all(&0u32.to_be_bytes()).unwrap(),
                    _ => c.write_all(&0u32.to_be_bytes()).unwrap(),
                }
            }
        })
    }

    #[test]
    fn etat_aller_retour_avec_blobs_swtpm() {
        let d = tempfile::tempdir().unwrap();
        let (p1, p2) = (d.path().join("a.sock"), d.path().join("b.sock"));
        let (s1, s2) = (fake_swtpm(p1.clone()), fake_swtpm(p2.clone()));
        let mut a = TpmCrb::new(0x0904_0000, SwtpmLink::connect(&p1).unwrap()).unwrap();
        a.write(R_LOC_CTRL as u64, 4, 1);
        a.write(R_CTRL_REQ as u64, 4, 1);
        for (i, b) in [0x80u8, 0x01, 0, 0, 0, 12, 0, 0, 1, 0x44, 0, 0]
            .iter()
            .enumerate()
        {
            a.write(0x80 + i as u64, 1, u64::from(*b));
        }
        let mut w = SnapWriter::new();
        a.save_state(&mut w).unwrap();
        let bytes = w.into_bytes();
        let mut b = TpmCrb::new(0x0904_0000, SwtpmLink::connect(&p2).unwrap()).unwrap();
        b.load_state(&mut SnapReader::new(&bytes)).unwrap();
        for off in [
            R_LOC_CTRL,
            R_CTRL_REQ,
            R_CTRL_STS,
            R_CTRL_START,
            R_CMD_ADDR,
            0x80,
            0x84,
        ] {
            assert_eq!(
                a.read(off as u64, 4),
                b.read(off as u64, 4),
                "registre {off:#x}"
            );
        }
        drop((a, b));
        let seen = s2.join().unwrap();
        assert!(
            seen.contains(&CMD_SET_STATEBLOB),
            "blobs renvoyés à swtpm : {seen:?}"
        );
        assert!(seen.contains(&CMD_STOP));
        let _ = s1;
    }

    #[test]
    fn registres_initiaux_et_commande_relayee() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("tpm.sock");
        let srv = fake_swtpm(p.clone());
        let link = SwtpmLink::connect(&p).unwrap();
        let mut crb = TpmCrb::new(0x0904_0000, link).unwrap();
        assert_eq!(crb.read(R_LOC_STATE as u64, 4) & 0x80, 0x80);
        assert_eq!(crb.read(R_INTF_ID as u64, 4) & 0xf, 1, "CRB");
        assert_eq!(
            crb.read(R_CTRL_STS as u64, 4) & STS_IDLE as u64,
            STS_IDLE as u64
        );
        assert_eq!(crb.read(R_CMD_ADDR as u64, 4), 0x0904_0080);
        assert_eq!(crb.read(R_CMD_SIZE as u64, 4), 0xf80);
        // Localité, prêt, commande TPM2_Startup.
        crb.write(R_LOC_CTRL as u64, 4, 1);
        assert_eq!(crb.read(R_LOC_STS as u64, 4) & 1, 1);
        crb.write(R_CTRL_REQ as u64, 4, 1);
        assert_eq!(crb.read(R_CTRL_STS as u64, 4) & 2, 0);
        let cmd: [u8; 12] = [0x80, 0x01, 0, 0, 0, 12, 0, 0, 1, 0x44, 0, 0];
        for (i, b) in cmd.iter().enumerate() {
            crb.write(0x80 + i as u64, 1, u64::from(*b));
        }
        crb.write(R_CTRL_START as u64, 4, 1);
        let t = std::time::Instant::now();
        while crb.read(R_CTRL_START as u64, 4) != 0 {
            assert!(t.elapsed().as_secs() < 5, "commande jamais terminée");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(crb.read(0x80, 2), 0x0180);
        assert_eq!(crb.read(0x80 + 10, 2), 0xbbaa);
        drop(crb);
        let _ = srv;
    }
}
