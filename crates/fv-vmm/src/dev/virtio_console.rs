//! virtio-console « multiport » (type 3), comme `virtio-serial-pci` + `virtserialport` de QEMU : le
//! pilote `vioserial` de Windows y expose des ports nommés (`\\.\Global\<nom>`), dont celui de
//! l'agent invité (`io.github.ferrovisor.agent.0`).
//!
//! Files : 0/1 = réception/émission du port 0 (inutilisé, comme sous QEMU qui réserve le port 0 à
//! la console), 2/3 = contrôle (réception/émission), puis 2n+2 / 2n+3 pour le port n ≥ 1.
//!
//! Le port est relié à un **socket Unix dont le VMM est le client** (comme `-chardev socket,...,
//! reconnect-ms=1000` de QEMU) : le relais `fv-agent-relay` du backend l'écoute. Tant que le
//! socket n'est pas connecté, le port est « fermé côté hôte » (`PORT_OPEN` à 0) et les octets
//! émis par l'invité sont ignorés.
//!
//! Protocole de contrôle (§5.3.6 de la norme) : le pilote envoie `DEVICE_READY`, l'hôte répond
//! `DEVICE_ADD` par port ; le pilote répond `PORT_READY`, l'hôte envoie `PORT_NAME` puis
//! `PORT_OPEN` (état de la connexion hôte) ; le pilote signale par `PORT_OPEN` l'ouverture du
//! port par l'application invitée.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::virtio::{Io, VirtioBackend, VirtioCore, VirtioHandle, VirtioPci};
use crate::bus::IrqLine;
use crate::mem::GuestMemory;
use crate::msi::MsiSink;
use crate::snap::{SnapReader, SnapResult, SnapWriter};

pub const DEVICE_TYPE_CONSOLE: u16 = 3;
const F_MULTIPORT: u64 = 1 << 1;

const EV_DEVICE_READY: u16 = 0;
const EV_DEVICE_ADD: u16 = 1;
const EV_PORT_READY: u16 = 3;
const EV_PORT_OPEN: u16 = 6;
const EV_PORT_NAME: u16 = 7;

/// Numéro du port de l'agent (le 0 est réservé à la console, absente ici).
const PORT_ID: u32 = 1;
/// Ports annoncés (0 et 1) : 2 × (1 + 2) = 6 files avec le contrôle.
const MAX_PORTS: u32 = 2;

const Q_CTRL_RX: usize = 2;
const Q_CTRL_TX: usize = 3;
const Q_PORT_RX: usize = 2 * PORT_ID as usize + 2;
const Q_PORT_TX: usize = 2 * PORT_ID as usize + 3;

/// Octets lus du socket et pas encore remis à l'invité avant de cesser de lire (contre-pression).
const MAX_INCOMING: usize = 1 << 20;
/// Octets et messages de l'invité pas encore écrits sur le socket : au-delà, les chaînes restent
/// dans la file d'émission (la dernière chaîne acceptée peut dépasser le plafond d'elle-même).
const MAX_OUTGOING: usize = 4 << 20;
const MAX_OUTGOING_MSGS: usize = 1024;
/// Messages de contrôle en attente d'un tampon de l'invité.
const MAX_CONTROL: usize = 64;

/// État partagé entre le périphérique et le fil du socket.
struct Shared {
    path: PathBuf,
    reconnect: Duration,
    /// Octets reçus de l'hôte, à remettre à l'invité.
    incoming: Mutex<VecDeque<u8>>,
    /// Socket connecté (= « connecté côté hôte »).
    connected: AtomicBool,
    /// Envoi vers le fil d'écriture.
    out: Mutex<Sender<Vec<u8>>>,
    /// Octets et messages confiés au fil d'écriture et pas encore écrits.
    out_bytes: AtomicUsize,
    out_msgs: AtomicUsize,
    /// Des chaînes attendent dans la file d'émission du port.
    stalled: AtomicBool,
    /// Flux courant (pour l'arrêt de l'écriture à la déconnexion).
    stream: Mutex<Option<UnixStream>>,
    stop: AtomicBool,
}

impl Shared {
    fn out_full(&self) -> bool {
        self.out_bytes.load(Ordering::SeqCst) >= MAX_OUTGOING
            || self.out_msgs.load(Ordering::SeqCst) >= MAX_OUTGOING_MSGS
    }

    /// Un message a été écrit (ou abandonné) ; vrai s'il faut réveiller le périphérique.
    fn written(&self, len: usize) -> bool {
        self.out_bytes.fetch_sub(len, Ordering::SeqCst);
        self.out_msgs.fetch_sub(1, Ordering::SeqCst);
        !self.out_full() && self.stalled.swap(false, Ordering::SeqCst)
    }
}

pub struct VirtioConsole {
    shared: Arc<Shared>,
    name: String,
    /// Messages de contrôle à remettre à l'invité (file de réception de contrôle).
    control: VecDeque<Vec<u8>>,
    port_ready: bool,
    guest_open: bool,
    /// Dernier état hôte annoncé à l'invité par `PORT_OPEN`.
    announced_host: bool,
}

fn control_msg(id: u32, event: u16, value: u16, extra: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + extra.len());
    v.extend_from_slice(&id.to_le_bytes());
    v.extend_from_slice(&event.to_le_bytes());
    v.extend_from_slice(&value.to_le_bytes());
    v.extend_from_slice(extra);
    v
}

impl VirtioConsole {
    fn queue_control(&mut self, id: u32, event: u16, value: u16, extra: &[u8]) {
        self.control.push_back(control_msg(id, event, value, extra));
    }

    fn handle_control(&mut self, msg: &[u8]) {
        if msg.len() < 8 {
            return;
        }
        let id = u32::from_le_bytes(msg[0..4].try_into().unwrap());
        let event = u16::from_le_bytes(msg[4..6].try_into().unwrap());
        let value = u16::from_le_bytes(msg[6..8].try_into().unwrap());
        match event {
            EV_DEVICE_READY if value == 1 => {
                self.queue_control(PORT_ID, EV_DEVICE_ADD, 1, &[]);
            }
            EV_PORT_READY if id == PORT_ID && value == 1 => {
                self.port_ready = true;
                let name = self.name.clone();
                self.queue_control(PORT_ID, EV_PORT_NAME, 1, name.as_bytes());
                // L'état hôte est (re)annoncé : l'invité n'a encore rien reçu.
                self.announced_host = false;
            }
            EV_PORT_OPEN if id == PORT_ID => {
                self.guest_open = value != 0;
            }
            _ => {}
        }
    }

    /// Annonce à l'invité un changement de l'état de connexion hôte.
    fn sync_host_state(&mut self) {
        let host = self.shared.connected.load(Ordering::Acquire);
        if self.port_ready && host != self.announced_host {
            self.announced_host = host;
            self.queue_control(PORT_ID, EV_PORT_OPEN, u16::from(host), &[]);
        }
    }

    fn flush_control(&mut self, io: &mut Io) {
        while !self.control.is_empty() {
            let Some(chain) = io.pop(Q_CTRL_RX) else {
                break;
            };
            let msg = self.control.pop_front().unwrap();
            let n = io.write_chain(&chain, &msg);
            io.complete(Q_CTRL_RX, &chain, n as u32);
        }
    }

    fn deliver_data(&mut self, io: &mut Io) {
        if !self.guest_open {
            return;
        }
        loop {
            let mut inc = self.shared.incoming.lock().unwrap();
            if inc.is_empty() {
                break;
            }
            let Some(chain) = io.pop(Q_PORT_RX) else {
                break;
            };
            let room = chain.writable_len();
            let n = room.min(inc.len());
            let data: Vec<u8> = inc.drain(..n).collect();
            drop(inc);
            let w = io.write_chain(&chain, &data);
            io.complete(Q_PORT_RX, &chain, w as u32);
        }
    }

    fn pump(&mut self, io: &mut Io) {
        self.sync_host_state();
        self.flush_control(io);
        // Des tampons viennent peut-être de libérer de la place pour les commandes en attente.
        self.drain_control_tx(io);
        self.flush_control(io);
        self.deliver_data(io);
        // Reprise après contre-pression (ou après restauration d'un instantané).
        self.drain_tx(io);
    }

    fn drain_tx(&mut self, io: &mut Io) {
        loop {
            let connected = self.shared.connected.load(Ordering::Acquire);
            if connected && self.shared.out_full() {
                // Drapeau posé avant de relire les comptes : pas de réveil perdu.
                self.shared.stalled.store(true, Ordering::SeqCst);
                if self.shared.out_full() {
                    break;
                }
            }
            let Some(chain) = io.pop(Q_PORT_TX) else {
                break;
            };
            if connected {
                let data = io.read_chain(&chain);
                if !data.is_empty() {
                    self.shared
                        .out_bytes
                        .fetch_add(data.len(), Ordering::SeqCst);
                    self.shared.out_msgs.fetch_add(1, Ordering::SeqCst);
                    let _ = self.shared.out.lock().unwrap().send(data);
                }
            }
            io.complete(Q_PORT_TX, &chain, 0);
        }
    }

    /// Tant que l'invité ne fournit pas de tampons pour les réponses, ses commandes attendent
    /// dans leur file.
    fn drain_control_tx(&mut self, io: &mut Io) {
        while self.control.len() < MAX_CONTROL {
            let Some(chain) = io.pop(Q_CTRL_TX) else {
                break;
            };
            let msg = io.read_chain_max(&chain, 16);
            self.handle_control(&msg);
            io.complete(Q_CTRL_TX, &chain, 0);
        }
    }
}

impl VirtioBackend for VirtioConsole {
    fn features(&self) -> u64 {
        F_MULTIPORT
    }
    fn num_queues(&self) -> usize {
        2 * (MAX_PORTS as usize + 1)
    }

    fn config_read(&self, off: u64, size: usize) -> u64 {
        // cols u16, rows u16, max_nr_ports u32, emerg_wr u32.
        let mut c = [0u8; 12];
        c[4..8].copy_from_slice(&MAX_PORTS.to_le_bytes());
        let mut out = [0u8; 8];
        for (k, b) in out.iter_mut().enumerate().take(size.min(8)) {
            *b = c.get(off as usize + k).copied().unwrap_or(0);
        }
        u64::from_le_bytes(out)
    }

    fn notify(&mut self, io: &mut Io, q: usize) {
        match q {
            Q_CTRL_TX => self.pump(io),
            Q_CTRL_RX | Q_PORT_RX => self.pump(io),
            Q_PORT_TX => self.drain_tx(io),
            _ => {
                // Port 0 : jamais utilisé, on rend les tampons.
                if q == 1 {
                    while let Some(c) = io.pop(1) {
                        io.complete(1, &c, 0);
                    }
                }
            }
        }
    }

    fn poll(&mut self, io: &mut Io) {
        self.pump(io);
    }

    fn reset(&mut self) {
        self.control.clear();
        self.port_ready = false;
        self.guest_open = false;
        self.announced_host = false;
    }

    fn save_state(&self, w: &mut SnapWriter) {
        w.u32(self.control.len() as u32);
        for m in &self.control {
            w.bytes(m);
        }
        w.bool(self.port_ready);
        w.bool(self.guest_open);
        w.bool(self.announced_host);
    }

    fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        let n = r.u32()? as usize;
        self.control.clear();
        if n > 4 * MAX_CONTROL {
            return crate::snap::err("virtio-console : trop de messages de contrôle");
        }
        for _ in 0..n {
            self.control.push_back(r.bytes()?.to_vec());
        }
        self.port_ready = r.bool()?;
        self.guest_open = r.bool()?;
        // Le socket hôte du nouveau processus n'est pas encore joint : `sync_host_state` annonce
        // « fermé » à l'invité puis « ouvert » à la connexion (l'agent se reconnecte).
        self.announced_host = r.bool()?;
        Ok(())
    }
}

/// Poignée : réveille le périphérique et arrête le fil du socket.
pub struct ConsoleHandle {
    shared: Arc<Shared>,
}

impl ConsoleHandle {
    /// Le port est-il connecté côté hôte (socket joint) ?
    pub fn host_connected(&self) -> bool {
        self.shared.connected.load(Ordering::Acquire)
    }
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        // Message vide : réveille le fil d'écriture pour qu'il se termine et lâche le cœur.
        let _ = self.shared.out.lock().unwrap().send(Vec::new());
        if let Some(s) = self.shared.stream.lock().unwrap().take() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

impl Drop for ConsoleHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Écrit un message sur le flux courant (abandonné s'il n'y en a pas).
fn write_out(shared: &Shared, data: &[u8]) {
    let stream = shared
        .stream
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|s| s.try_clone().ok());
    let Some(mut s) = stream else { return };
    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
    if s.write_all(data).is_err() {
        // Client lent ou parti : on coupe, le fil de lecture se reconnecte.
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
}

fn writer_thread(shared: Arc<Shared>, rx: Receiver<Vec<u8>>, core: VirtioHandle) {
    for data in rx {
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        write_out(&shared, &data);
        // Aucun verrou tenu ici : `poll` prend celui du cœur.
        if shared.written(data.len()) {
            core.poll();
        }
    }
}

fn reader_thread(shared: Arc<Shared>, core: VirtioHandle) {
    let mut buf = vec![0u8; 16 * 1024];
    while !shared.stop.load(Ordering::SeqCst) {
        let Ok(mut s) = UnixStream::connect(&shared.path) else {
            std::thread::sleep(shared.reconnect);
            continue;
        };
        *shared.stream.lock().unwrap() = s.try_clone().ok();
        shared.connected.store(true, Ordering::Release);
        core.poll();
        loop {
            // Contre-pression : l'invité ne lit pas (ou lentement).
            while shared.incoming.lock().unwrap().len() >= MAX_INCOMING
                && !shared.stop.load(Ordering::SeqCst)
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            match s.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    shared.incoming.lock().unwrap().extend(&buf[..n]);
                    core.poll();
                }
            }
        }
        shared.connected.store(false, Ordering::Release);
        *shared.stream.lock().unwrap() = None;
        // Les octets d'une session précédente n'ont plus de sens pour la suivante.
        shared.incoming.lock().unwrap().clear();
        core.poll();
        if !shared.stop.load(Ordering::SeqCst) {
            std::thread::sleep(shared.reconnect);
        }
    }
}

/// Crée le périphérique PCI : le port `name` est relié (en client) au socket Unix `path`.
pub fn new_console(
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    msi: Arc<dyn MsiSink>,
    name: &str,
    path: PathBuf,
    reconnect: Duration,
) -> (VirtioPci, ConsoleHandle) {
    let (tx, rx) = channel();
    let shared = Arc::new(Shared {
        path,
        reconnect,
        incoming: Mutex::new(VecDeque::new()),
        connected: AtomicBool::new(false),
        out: Mutex::new(tx),
        out_bytes: AtomicUsize::new(0),
        out_msgs: AtomicUsize::new(0),
        stalled: AtomicBool::new(false),
        stream: Mutex::new(None),
        stop: AtomicBool::new(false),
    });
    let backend = VirtioConsole {
        shared: shared.clone(),
        name: name.to_string(),
        control: VecDeque::new(),
        port_ready: false,
        guest_open: false,
        announced_host: false,
    };
    // Classe PCI « contrôleur de communication, autre » (0x0780) comme `virtio-serial-pci`.
    let (pci, core) = VirtioPci::new(
        DEVICE_TYPE_CONSOLE,
        0x07_8000,
        VirtioCore::new(mem, irq, Box::new(backend)).with_msix(msi),
    );
    let (s, c) = (shared.clone(), core.clone());
    std::thread::Builder::new()
        .name("vconsole-write".into())
        .spawn(move || writer_thread(s, rx, c))
        .expect("fil d'écriture");
    let (s, c) = (shared.clone(), core);
    std::thread::Builder::new()
        .name("vconsole-read".into())
        .spawn(move || reader_thread(s, c))
        .expect("fil de lecture");
    (pci, ConsoleHandle { shared })
}

#[cfg(test)]
mod tests {
    use super::super::virtio::testutil::*;
    use super::*;
    use std::io::Write;
    use std::os::unix::net::UnixListener;

    fn setup(dir: &std::path::Path) -> (Rig, UnixListener, Arc<Shared>) {
        let path = dir.join("agent.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, _rx) = channel();
        let shared = Arc::new(Shared {
            path,
            reconnect: Duration::from_millis(50),
            incoming: Mutex::new(VecDeque::new()),
            connected: AtomicBool::new(false),
            out: Mutex::new(tx),
            out_bytes: AtomicUsize::new(0),
            out_msgs: AtomicUsize::new(0),
            stalled: AtomicBool::new(false),
            stream: Mutex::new(None),
            stop: AtomicBool::new(false),
        });
        let backend = VirtioConsole {
            shared: shared.clone(),
            name: "io.test.0".into(),
            control: VecDeque::new(),
            port_ready: false,
            guest_open: false,
            announced_host: false,
        };
        (Rig::new(Box::new(backend)), listener, shared)
    }

    #[test]
    fn configuration_et_files() {
        let d = tempfile::tempdir().unwrap();
        let (mut r, _l, _s) = setup(d.path());
        assert_eq!(
            r.device_features(),
            super::super::virtio::F_VERSION_1 | F_MULTIPORT
        );
        assert_eq!(r.read(0x10, 4) >> 16, 6, "files");
        assert_eq!(r.dev_read(4, 4), 2, "max_nr_ports");
    }

    #[test]
    fn controle_ajout_nom_ouverture_et_donnees() {
        let d = tempfile::tempdir().unwrap();
        let (mut r, listener, shared) = setup(d.path());
        // Tampons de réception de contrôle et de données.
        for i in 0..4u64 {
            r.post(
                Q_CTRL_RX,
                &[(q_data(Q_CTRL_RX) + 0x100 * i, 0x100, true)],
                i as u16,
            );
        }
        r.post(Q_PORT_RX, &[(q_data(Q_PORT_RX), 64, true)], 0);
        // DEVICE_READY -> DEVICE_ADD.
        r.mem
            .write(q_data(Q_CTRL_TX), &control_msg(0, EV_DEVICE_READY, 1, &[]));
        r.post(Q_CTRL_TX, &[(q_data(Q_CTRL_TX), 8, false)], 0);
        r.kick(Q_CTRL_TX);
        let used = r.take_used(Q_CTRL_RX);
        assert_eq!(used, vec![(0, 8)]);
        let mut b = [0u8; 8];
        r.mem.read(q_data(Q_CTRL_RX), &mut b);
        assert_eq!(b, control_msg(PORT_ID, EV_DEVICE_ADD, 1, &[])[..]);
        // PORT_READY -> PORT_NAME.
        r.mem.write(
            q_data(Q_CTRL_TX) + 0x40,
            &control_msg(PORT_ID, EV_PORT_READY, 1, &[]),
        );
        r.post(Q_CTRL_TX, &[(q_data(Q_CTRL_TX) + 0x40, 8, false)], 1);
        r.kick(Q_CTRL_TX);
        let used = r.take_used(Q_CTRL_RX);
        assert_eq!(used, vec![(1, 8 + 9)]);
        let mut b = [0u8; 17];
        r.mem.read(q_data(Q_CTRL_RX) + 0x100, &mut b);
        assert_eq!(&b[8..], b"io.test.0");
        assert_eq!(u16::from_le_bytes([b[4], b[5]]), EV_PORT_NAME);

        // Connexion hôte -> PORT_OPEN(1) à l'invité (via poll du cœur).
        let mut guard = r.core.lock().unwrap();
        let s = UnixStream::connect(&shared.path).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        shared.connected.store(true, Ordering::Release);
        *shared.stream.lock().unwrap() = Some(s);
        guard.poll();
        drop(guard);
        let used = r.take_used(Q_CTRL_RX);
        assert_eq!(used.len(), 1);
        let mut b = [0u8; 8];
        r.mem.read(q_data(Q_CTRL_RX) + 0x200, &mut b);
        assert_eq!(b, control_msg(PORT_ID, EV_PORT_OPEN, 1, &[])[..]);

        // L'invité ouvre le port, puis écrit : l'hôte reçoit (via le canal d'écriture).
        r.mem.write(
            q_data(Q_CTRL_TX) + 0x80,
            &control_msg(PORT_ID, EV_PORT_OPEN, 1, &[]),
        );
        r.post(Q_CTRL_TX, &[(q_data(Q_CTRL_TX) + 0x80, 8, false)], 2);
        r.kick(Q_CTRL_TX);
        let (otx, orx) = channel();
        *shared.out.lock().unwrap() = otx;
        r.mem.write(q_data(Q_PORT_TX), b"{\"hello\"}\n");
        r.post(Q_PORT_TX, &[(q_data(Q_PORT_TX), 10, false)], 0);
        r.kick(Q_PORT_TX);
        assert_eq!(orx.try_recv().unwrap(), b"{\"hello\"}\n");
        assert_eq!(r.take_used(Q_PORT_TX), vec![(0, 0)]);

        // L'hôte envoie : l'invité reçoit dans le tampon de réception du port.
        peer.write_all(b"ping\n").unwrap();
        shared.incoming.lock().unwrap().extend(b"ping\n");
        r.core.lock().unwrap().poll();
        assert_eq!(r.take_used(Q_PORT_RX), vec![(0, 5)]);
        let mut b = [0u8; 5];
        r.mem.read(q_data(Q_PORT_RX), &mut b);
        assert_eq!(&b, b"ping\n");
    }

    #[test]
    fn emission_en_contre_pression_puis_reprise() {
        let d = tempfile::tempdir().unwrap();
        let (mut r, _l, shared) = setup(d.path());
        let (otx, orx) = channel();
        *shared.out.lock().unwrap() = otx;
        shared.connected.store(true, Ordering::Release);
        // Le consommateur n'avance pas : au plafond, la chaîne reste dans la file.
        shared
            .out_msgs
            .store(MAX_OUTGOING_MSGS - 1, Ordering::SeqCst);
        r.mem.write(q_data(Q_PORT_TX), b"ab");
        r.post(Q_PORT_TX, &[(q_data(Q_PORT_TX), 1, false)], 0);
        r.post(Q_PORT_TX, &[(q_data(Q_PORT_TX) + 1, 1, false)], 1);
        r.kick(Q_PORT_TX);
        assert_eq!(orx.try_recv().unwrap(), b"a");
        assert!(orx.try_recv().is_err());
        assert_eq!(r.take_used(Q_PORT_TX), vec![(0, 0)]);
        // Il avance : le réveil reprend la chaîne laissée.
        assert!(shared.written(1));
        r.core.lock().unwrap().poll();
        assert_eq!(orx.try_recv().unwrap(), b"b");
        assert_eq!(r.take_used(Q_PORT_TX), vec![(1, 0)]);
        // Même chose en octets.
        shared.written(1);
        shared.out_bytes.store(MAX_OUTGOING, Ordering::SeqCst);
        r.post(Q_PORT_TX, &[(q_data(Q_PORT_TX), 1, false)], 2);
        r.kick(Q_PORT_TX);
        assert!(orx.try_recv().is_err());
        assert!(r.take_used(Q_PORT_TX).is_empty());
    }

    #[test]
    fn controle_borne_sans_tampon_de_reception() {
        let d = tempfile::tempdir().unwrap();
        let (mut r, _l, shared) = setup(d.path());
        r.mem
            .write(q_data(Q_CTRL_TX), &control_msg(0, EV_DEVICE_READY, 1, &[]));
        // 3 × 40 commandes, chacune appelant une réponse, sans jamais de tampon pour la lire.
        for _ in 0..3 {
            for i in 0..40u16 {
                r.post(Q_CTRL_TX, &[(q_data(Q_CTRL_TX), 8, false)], i);
            }
            r.kick(Q_CTRL_TX);
        }
        assert_eq!(r.take_used(Q_CTRL_TX).len(), MAX_CONTROL);
        let mut sw = SnapWriter::new();
        r.core.lock().unwrap().save_state(&mut sw);
        drop(shared);
    }

    #[test]
    fn ecriture_ignoree_hors_connexion() {
        let d = tempfile::tempdir().unwrap();
        let (mut r, _l, shared) = setup(d.path());
        let (otx, orx) = channel();
        *shared.out.lock().unwrap() = otx;
        r.mem.write(q_data(Q_PORT_TX), b"x");
        r.post(Q_PORT_TX, &[(q_data(Q_PORT_TX), 1, false)], 0);
        r.kick(Q_PORT_TX);
        assert!(orx.try_recv().is_err());
        assert_eq!(r.take_used(Q_PORT_TX), vec![(0, 0)]);
    }
}
