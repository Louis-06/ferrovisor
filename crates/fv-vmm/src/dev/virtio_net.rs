//! virtio-net (type 1) : carte réseau de l'invité (pilote NetKVM de Windows), reliée au réseau
//! utilisateur [`crate::slirp`] (NAT sans privilège).
//!
//! Deux files : réception (0) et émission (1) ; pas de file de contrôle ni de déchargements
//! (ni somme de contrôle, ni segmentation) : toutes les trames sont complètes. Chaque tampon
//! porte l'en-tête virtio de 12 octets (`virtio_net_hdr_v1`) devant la trame Ethernet.

use std::collections::VecDeque;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

use super::virtio::{Io, VirtioBackend, VirtioCore, VirtioHandle, VirtioPci};
use crate::bus::IrqLine;
use crate::mem::GuestMemory;
use crate::msi::MsiSink;
use crate::slirp::{self, FrameQueue, Slirp, GUEST_MAC};

pub const DEVICE_TYPE_NET: u16 = 1;
const F_MAC: u64 = 1 << 5;
const F_STATUS: u64 = 1 << 16;
const STATUS_LINK_UP: u16 = 1;
/// `virtio_net_hdr_v1` : flags, gso_type, hdr_len, gso_size, csum_start, csum_offset, num_buffers.
const HDR_LEN: usize = 12;

pub struct VirtioNet {
    /// Trames à remettre à l'invité.
    rx: FrameQueue,
    /// Trames émises par l'invité vers le NAT.
    tx: Sender<Vec<u8>>,
    wake: Mutex<UnixStream>,
}

impl VirtioNet {
    fn deliver(&mut self, io: &mut Io) {
        loop {
            let mut q = self.rx.lock().unwrap();
            let Some(frame) = q.front() else { break };
            let Some(chain) = io.pop(0) else { break };
            let mut buf = vec![0u8; HDR_LEN];
            buf[10..12].copy_from_slice(&1u16.to_le_bytes()); // num_buffers
            buf.extend_from_slice(frame);
            if chain.writable_len() < buf.len() {
                // Tampon trop petit : la trame est abandonnée, le tampon rendu vide.
                q.pop_front();
                drop(q);
                io.complete(0, &chain, 0);
                continue;
            }
            q.pop_front();
            drop(q);
            let n = io.write_chain(&chain, &buf);
            io.complete(0, &chain, n as u32);
        }
    }

    fn drain_tx(&mut self, io: &mut Io) {
        let mut sent = false;
        while let Some(chain) = io.pop(1) {
            let data = io.read_chain(&chain);
            if data.len() > HDR_LEN {
                let _ = self.tx.send(data[HDR_LEN..].to_vec());
                sent = true;
            }
            io.complete(1, &chain, 0);
        }
        if sent {
            let _ = self.wake.lock().unwrap().write(&[1]);
        }
    }
}

impl VirtioBackend for VirtioNet {
    fn features(&self) -> u64 {
        F_MAC | F_STATUS
    }
    fn num_queues(&self) -> usize {
        2
    }

    fn config_read(&self, off: u64, size: usize) -> u64 {
        // mac[6], status u16.
        let mut c = [0u8; 8];
        c[..6].copy_from_slice(&GUEST_MAC);
        c[6..8].copy_from_slice(&STATUS_LINK_UP.to_le_bytes());
        let mut out = [0u8; 8];
        for (k, b) in out.iter_mut().enumerate().take(size.min(8)) {
            *b = c.get(off as usize + k).copied().unwrap_or(0);
        }
        u64::from_le_bytes(out)
    }

    fn notify(&mut self, io: &mut Io, q: usize) {
        match q {
            0 => self.deliver(io),
            1 => self.drain_tx(io),
            _ => {}
        }
    }

    fn poll(&mut self, io: &mut Io) {
        self.deliver(io);
    }
}

/// Poignée de la carte (arrêt du fil réseau à la destruction de la machine).
pub struct NetHandle {
    _wake: UnixStream,
}

/// Crée la carte et le réseau utilisateur (un fil de NAT).
pub fn new_net(
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    msi: Arc<dyn MsiSink>,
    guestfwd: Vec<slirp::GuestFwd>,
) -> (VirtioPci, NetHandle) {
    let rx: FrameQueue = Arc::new(Mutex::new(VecDeque::new()));
    let (tx, tx_rx) = channel();
    let (wake_a, wake_b) = UnixStream::pair().expect("socketpair");
    let backend = VirtioNet {
        rx: rx.clone(),
        tx,
        wake: Mutex::new(wake_a.try_clone().expect("socketpair")),
    };
    // Classe PCI « contrôleur réseau Ethernet » (0x0200).
    let (pci, core) = VirtioPci::new(
        DEVICE_TYPE_NET,
        0x02_0000,
        VirtioCore::new(mem, irq, Box::new(backend)).with_msix(msi),
    );
    spawn_nat(rx, core, tx_rx, wake_b, guestfwd);
    (pci, NetHandle { _wake: wake_a })
}

fn spawn_nat(
    rx: FrameQueue,
    core: VirtioHandle,
    frames: std::sync::mpsc::Receiver<Vec<u8>>,
    wake: UnixStream,
    guestfwd: Vec<slirp::GuestFwd>,
) {
    let mut nat = Slirp::new(rx, Box::new(move || core.poll()), slirp::host_resolver());
    for f in guestfwd {
        nat.add_guestfwd(f);
    }
    let _ = std::thread::Builder::new()
        .name("slirp".into())
        .spawn(move || nat.run(frames, wake));
}

#[cfg(test)]
mod tests {
    use super::super::virtio::testutil::*;
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn configuration_emission_et_reception() {
        let rx: FrameQueue = Arc::new(Mutex::new(VecDeque::new()));
        let (tx, tx_rx) = channel();
        let (a, mut b) = UnixStream::pair().unwrap();
        b.set_nonblocking(true).unwrap();
        let backend = VirtioNet {
            rx: rx.clone(),
            tx,
            wake: Mutex::new(a),
        };
        let mut r = Rig::new(Box::new(backend));
        assert_eq!(r.device_features() & (F_MAC | F_STATUS), F_MAC | F_STATUS);
        assert_eq!(
            r.dev_read(0, 4) as u32,
            u32::from_le_bytes(GUEST_MAC[..4].try_into().unwrap())
        );
        assert_eq!(r.dev_read(6, 2), 1, "lien établi");
        // Émission : en-tête de 12 octets retiré, le réveil du NAT est écrit.
        let mut pkt = vec![0u8; HDR_LEN];
        pkt.extend_from_slice(b"TRAME-ETHERNET");
        r.mem.write(q_data(1), &pkt);
        r.post(1, &[(q_data(1), pkt.len() as u32, false)], 0);
        r.kick(1);
        assert_eq!(tx_rx.try_recv().unwrap(), b"TRAME-ETHERNET");
        let mut w = [0u8; 4];
        use std::io::Read;
        assert_eq!(b.read(&mut w).unwrap(), 1);
        assert_eq!(r.take_used(1), vec![(0, 0)]);
        // Réception : trame en file, tampon posté après coup, livrée au kick de la file 0.
        rx.lock().unwrap().push_back(b"REPONSE".to_vec());
        r.post(0, &[(q_data(0), 2048, true)], 0);
        r.kick(0);
        assert_eq!(r.take_used(0), vec![(0, (HDR_LEN + 7) as u32)]);
        let mut got = vec![0u8; HDR_LEN + 7];
        r.mem.read(q_data(0), &mut got);
        assert_eq!(&got[10..12], &1u16.to_le_bytes(), "num_buffers");
        assert_eq!(&got[HDR_LEN..], b"REPONSE");
        assert!(rx.lock().unwrap().is_empty());
    }
}
