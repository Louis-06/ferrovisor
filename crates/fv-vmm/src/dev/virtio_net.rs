//! virtio-net (type 1) : carte réseau de l'invité (pilote NetKVM de Windows), reliée au réseau
//! utilisateur [`crate::slirp`] (NAT sans privilège).
//!
//! Deux files : réception (0) et émission (1) ; pas de file de contrôle ni de déchargements
//! (ni somme de contrôle, ni segmentation) : toutes les trames sont complètes. Chaque tampon
//! porte l'en-tête virtio de 12 octets (`virtio_net_hdr_v1`) devant la trame Ethernet.

use std::collections::VecDeque;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::virtio::{Io, VirtioBackend, VirtioCore, VirtioHandle, VirtioPci};
use crate::bus::IrqLine;
use crate::mem::GuestMemory;
use crate::msi::MsiSink;
use crate::slirp::{self, FrameQueue, Slirp, GUEST_MAC};

pub const DEVICE_TYPE_NET: u16 = 1;
const F_MAC: u64 = 1 << 5;
const F_STATUS: u64 = 1 << 16;
/// File de contrôle (commandes de filtrage de réception, acquittées sans effet : le commutateur
/// livre déjà toutes les trames). Le pilote réseau de Windows ne programme un vecteur de
/// configuration (donc ne voit pas le câble) que lorsqu'elle existe, comme avec QEMU.
const F_CTRL_VQ: u64 = 1 << 17;
const CTRL_OK: u8 = 0;
const STATUS_LINK_UP: u16 = 1;
/// `virtio_net_hdr_v1` : flags, gso_type, hdr_len, gso_size, csum_start, csum_offset, num_buffers.
const HDR_LEN: usize = 12;
/// Plus grande trame émise acceptée : 64 Kio et l'en-tête Ethernet (avec étiquette VLAN).
const MAX_FRAME: usize = 65536 + 18;
/// Trames de l'invité en attente du fil NAT (comme la file de réception) ; au-delà, perdues.
const TX_QUEUE: usize = 2048;

/// Où partent les trames émises par l'invité.
enum Tx {
    /// NAT utilisateur historique : canal + réveil du fil `slirp`.
    Nat(SyncSender<Vec<u8>>, Mutex<UnixStream>),
    /// Réseau `fv-netd` : socket datagramme Unix (une trame par datagramme).
    /// Socket connecté à `fv-netd`, et son chemin (reconnexion).
    Socket(UnixDatagram, PathBuf),
}

pub struct VirtioNet {
    /// Trames à remettre à l'invité.
    rx: FrameQueue,
    tx: Tx,
    mac: [u8; 6],
    /// Câble branché (champ `status` de la configuration, bit LINK_UP).
    link: Arc<AtomicBool>,
}

/// Cartes du processus par identifiant (`net0`, …) : l'état du câble survit au redémarrage de la
/// machine virtuelle (la VM est recréée à chaque `reset`) et se pilote à chaud (`set_link`).
struct LinkEntry {
    up: Arc<AtomicBool>,
    handle: Option<VirtioHandle>,
}

static LINKS: Mutex<Vec<(String, LinkEntry)>> = Mutex::new(Vec::new());

/// État de câble partagé de la carte `id` : créé à `up` la première fois, ensuite il garde sa
/// valeur courante (même après le redémarrage de la VM).
fn link_state(id: &str, up: bool) -> Arc<AtomicBool> {
    let mut l = LINKS.lock().unwrap();
    if let Some((_, e)) = l.iter().find(|(k, _)| k == id) {
        return e.up.clone();
    }
    let a = Arc::new(AtomicBool::new(up));
    l.push((
        id.to_string(),
        LinkEntry {
            up: a.clone(),
            handle: None,
        },
    ));
    a
}

fn bind_link_handle(id: &str, handle: VirtioHandle) {
    if let Some((_, e)) = LINKS.lock().unwrap().iter_mut().find(|(k, _)| k == id) {
        e.handle = Some(handle);
    }
}

/// Branche ou débranche le câble de la carte `id` (`QMP set_link`) : bascule le bit LINK_UP de
/// `status` et lève l'interruption de changement de configuration.
pub fn set_link(id: &str, up: bool) -> Result<(), String> {
    let l = LINKS.lock().unwrap();
    let (_, e) = l
        .iter()
        .find(|(k, _)| k == id)
        .ok_or_else(|| format!("carte réseau « {id} » inconnue"))?;
    let changed = e.up.swap(up, std::sync::atomic::Ordering::SeqCst) != up;
    if changed {
        if let Some(h) = &e.handle {
            h.config_changed();
        }
    }
    Ok(())
}

/// État du câble d'une carte.
pub fn link_is_up(id: &str) -> Option<bool> {
    LINKS
        .lock()
        .unwrap()
        .iter()
        .find(|(k, _)| k == id)
        .map(|(_, e)| e.up.load(std::sync::atomic::Ordering::SeqCst))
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
                if let Some(p) = std::env::var_os("FV_NAT_DEBUG") {
                    use std::io::Write as _;
                    if let Ok(mut f) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(p)
                    {
                        let _ = writeln!(
                            f,
                            "rx: trame de {} octets abandonnée (tampon de {})",
                            buf.len(),
                            chain.writable_len()
                        );
                    }
                }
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
            // Un octet de plus que le maximum, pour reconnaître les trames trop longues.
            let data = io.read_chain_max(&chain, HDR_LEN + MAX_FRAME + 1);
            if data.len() > HDR_LEN && data.len() <= HDR_LEN + MAX_FRAME {
                match &self.tx {
                    Tx::Nat(tx, _) => {
                        let _ = tx.try_send(data[HDR_LEN..].to_vec());
                        sent = true;
                    }
                    Tx::Socket(s, peer) => send_frame(s, peer, &data[HDR_LEN..]),
                }
            }
            io.complete(1, &chain, 0);
        }
        if sent {
            if let Tx::Nat(_, wake) = &self.tx {
                let _ = wake.lock().unwrap().write(&[1]);
            }
        }
    }
}

impl VirtioBackend for VirtioNet {
    fn features(&self) -> u64 {
        F_MAC | F_STATUS | F_CTRL_VQ
    }
    fn num_queues(&self) -> usize {
        3
    }

    fn config_read(&self, off: u64, size: usize) -> u64 {
        // mac[6], status u16.
        let mut c = [0u8; 8];
        c[..6].copy_from_slice(&self.mac);
        let st = if self.link.load(std::sync::atomic::Ordering::SeqCst) {
            STATUS_LINK_UP
        } else {
            0
        };
        c[6..8].copy_from_slice(&st.to_le_bytes());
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
            2 => {
                // Commande de contrôle : toujours acquittée (octet d'état final à 0).
                while let Some(chain) = io.pop(2) {
                    let n = io.write_chain(&chain, &[CTRL_OK]);
                    io.complete(2, &chain, n as u32);
                }
            }
            _ => {}
        }
    }

    fn poll(&mut self, io: &mut Io) {
        self.deliver(io);
    }

    /// Le système qui redémarre ne doit pas recevoir les trames destinées au précédent.
    fn reset(&mut self) {
        self.rx.lock().unwrap().clear();
    }
}

/// Poignée de la carte (arrêt du fil réseau à la destruction de la machine).
pub struct NetHandle {
    _wake: Option<UnixStream>,
    _sock: Option<SockGuard>,
}

/// Crée la carte et le réseau utilisateur (un fil de NAT).
pub fn new_net(
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    msi: Arc<dyn MsiSink>,
    guestfwd: Vec<slirp::GuestFwd>,
) -> (VirtioPci, NetHandle) {
    let rx: FrameQueue = Arc::new(Mutex::new(VecDeque::new()));
    let (tx, tx_rx) = sync_channel(TX_QUEUE);
    let (wake_a, wake_b) = UnixStream::pair().expect("socketpair");
    let backend = VirtioNet {
        rx: rx.clone(),
        tx: Tx::Nat(tx, Mutex::new(wake_a.try_clone().expect("socketpair"))),
        mac: GUEST_MAC,
        link: Arc::new(AtomicBool::new(true)),
    };
    // Classe PCI « contrôleur réseau Ethernet » (0x0200).
    let (pci, core) = VirtioPci::new(
        DEVICE_TYPE_NET,
        0x02_0000,
        VirtioCore::new(mem, irq, Box::new(backend)).with_msix(msi),
    );
    spawn_nat(rx, core, tx_rx, wake_b, guestfwd);
    (
        pci,
        NetHandle {
            _wake: Some(wake_a),
            _sock: None,
        },
    )
}

/// Carte reliée à `fv-netd` : `socket` est le socket de données du démon, `local` le nôtre (le
/// démon y renvoie les trames). Une trame Ethernet par datagramme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocketNet {
    pub socket: PathBuf,
    pub local: PathBuf,
    pub mac: [u8; 6],
    /// Identifiant de la carte pour `set_link` (`net0`, …).
    pub id: String,
    /// Câble branché au premier démarrage du processus.
    pub link_up: bool,
}

impl SocketNet {
    /// Analyse `socket=CHEMIN,mac=aa:bb:cc:dd:ee:ff[,local=CHEMIN][,id=net0][,link=up|down]`
    /// (option `--net`).
    pub fn parse(spec: &str) -> Result<Self, String> {
        let (mut socket, mut local, mut mac) = (None, None, None);
        let (mut id, mut link_up) = (None, true);
        for kv in spec.split(',') {
            let (k, v) = kv
                .split_once('=')
                .ok_or_else(|| format!("--net : « {kv} » (clé=valeur attendu)"))?;
            match k {
                "socket" => socket = Some(PathBuf::from(v)),
                "local" => local = Some(PathBuf::from(v)),
                "id" => id = Some(v.to_string()),
                "link" => {
                    link_up = match v {
                        "up" => true,
                        "down" => false,
                        _ => return Err(format!("--net : link=up ou link=down (reçu {v})")),
                    }
                }
                "mac" => {
                    let parts: Vec<&str> = v.split([':', '-']).collect();
                    if parts.len() != 6 {
                        return Err(format!("--net : adresse MAC invalide « {v} »"));
                    }
                    let mut m = [0u8; 6];
                    for (i, p) in parts.iter().enumerate() {
                        m[i] = u8::from_str_radix(p, 16)
                            .map_err(|_| format!("--net : adresse MAC invalide « {v} »"))?;
                    }
                    mac = Some(m);
                }
                _ => return Err(format!("--net : clé inconnue « {k} »")),
            }
        }
        let socket = socket.ok_or("--net socket=CHEMIN,mac=… : socket manquant")?;
        let mut l = socket.clone().into_os_string();
        l.push(".vm");
        Ok(Self {
            local: local.unwrap_or_else(|| PathBuf::from(l)),
            mac: mac.ok_or("--net socket=CHEMIN,mac=… : mac manquante")?,
            id: id.unwrap_or_else(|| format!("net-{}", socket.display())),
            link_up,
            socket,
        })
    }
}

/// Attente quand la file de réception est pleine : d'abord brève, puis de plus en plus longue.
const FULL_NAP: Duration = Duration::from_micros(300);
const FULL_NAP_MAX: Duration = Duration::from_millis(50);

/// Envoi non bloquant avec une courte attente si le tampon du socket est plein (comme une carte
/// dont la file d'émission est saturée : au-delà de 2 ms la trame est perdue).
///
/// `peer` : si `fv-netd` a redémarré, son socket est neuf au même chemin ; on s'y reconnecte, sinon
/// tout ce que la VM envoie serait perdu jusqu'à son redémarrage.
fn send_frame(s: &UnixDatagram, peer: &Path, frame: &[u8]) {
    for attempt in 0..2 {
        match s.send(frame) {
            Ok(_) => return,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && attempt == 0 => {
                let mut p = libc::pollfd {
                    fd: s.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                };
                // SAFETY: un seul pollfd valide.
                unsafe {
                    libc::poll(&mut p, 1, 2);
                }
            }
            Err(e)
                if attempt == 0
                    && matches!(
                        e.raw_os_error(),
                        Some(
                            libc::ECONNREFUSED
                                | libc::ENOTCONN
                                | libc::EDESTADDRREQ
                                | libc::ECONNRESET
                                | libc::EPIPE
                        )
                    ) =>
            {
                if s.connect(peer).is_err() {
                    return;
                }
            }
            Err(_) => return,
        }
    }
}

/// Crée une carte virtio-net reliée à `fv-netd` (fil de réception dédié).
pub fn new_net_socket(
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    msi: Arc<dyn MsiSink>,
    cfg: &SocketNet,
) -> Result<(VirtioPci, NetHandle), String> {
    let _ = std::fs::remove_file(&cfg.local);
    let sock = UnixDatagram::bind(&cfg.local)
        .map_err(|e| format!("socket {} : {e}", cfg.local.display()))?;
    sock.connect(&cfg.socket)
        .map_err(|e| format!("connexion à {} : {e}", cfg.socket.display()))?;
    let buf: libc::c_int = 4 * 1024 * 1024;
    for opt in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
        // SAFETY: option entière sur un descripteur valide.
        unsafe {
            libc::setsockopt(
                sock.as_raw_fd(),
                libc::SOL_SOCKET,
                opt,
                (&buf as *const libc::c_int).cast(),
                4,
            );
        }
    }
    sock.set_nonblocking(true).map_err(|e| e.to_string())?;
    let rx: FrameQueue = Arc::new(Mutex::new(VecDeque::new()));
    let link = link_state(&cfg.id, cfg.link_up);
    let backend = VirtioNet {
        rx: rx.clone(),
        tx: Tx::Socket(
            sock.try_clone().map_err(|e| e.to_string())?,
            cfg.socket.clone(),
        ),
        mac: cfg.mac,
        link: link.clone(),
    };
    let (pci, core) = VirtioPci::new(
        DEVICE_TYPE_NET,
        0x02_0000,
        VirtioCore::new(mem, irq, Box::new(backend)).with_msix(msi),
    );
    bind_link_handle(&cfg.id, core.clone());
    // Réception : un fil bloque sur le socket (poll 100 ms pour voir l'arrêt) et réveille la carte.
    let reader = sock.try_clone().map_err(|e| e.to_string())?;
    let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let a2 = alive.clone();
    std::thread::Builder::new()
        .name("net-sock".into())
        .spawn(move || {
            let mut buf = vec![0u8; 65536];
            let mut nap = FULL_NAP;
            while a2.load(std::sync::atomic::Ordering::Relaxed) {
                let mut p = libc::pollfd {
                    fd: reader.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: un seul pollfd valide.
                unsafe {
                    libc::poll(&mut p, 1, 100);
                }
                let mut got = false;
                // File de réception pleine (l'invité tarde à poster des tampons) : on laisse les
                // datagrammes dans le tampon du socket au lieu de les jeter ; le démon voit alors
                // le socket plein et suspend les flux au lieu de perdre des trames.
                let mut full = false;
                loop {
                    if rx.lock().unwrap().len() >= 2048 {
                        full = true;
                        break;
                    }
                    match reader.recv(&mut buf) {
                        Ok(n) => {
                            rx.lock().unwrap().push_back(buf[..n].to_vec());
                            got = true;
                        }
                        Err(_) => break,
                    }
                }
                if got || full {
                    core.poll();
                }
                if full {
                    // Invité arrêté, en pause ou sans pilote : la file ne se vide pas, on espace.
                    std::thread::sleep(nap);
                    nap = if rx.lock().unwrap().len() >= 2048 {
                        (nap * 2).min(FULL_NAP_MAX)
                    } else {
                        FULL_NAP
                    };
                } else {
                    nap = FULL_NAP;
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok((
        pci,
        NetHandle {
            _wake: None,
            _sock: Some(SockGuard {
                alive,
                path: cfg.local.clone(),
            }),
        },
    ))
}

/// Arrête le fil de réception et supprime notre socket à la destruction de la carte.
struct SockGuard {
    alive: Arc<std::sync::atomic::AtomicBool>,
    path: PathBuf,
}

impl Drop for SockGuard {
    fn drop(&mut self) {
        self.alive
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let _ = std::fs::remove_file(&self.path);
    }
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
    #[test]
    fn option_net_socket() {
        let n = SocketNet::parse("socket=/r/a.d,mac=52:54:00:aa:bb:cc").unwrap();
        assert_eq!(n.mac, [0x52, 0x54, 0, 0xaa, 0xbb, 0xcc]);
        assert_eq!(n.local, PathBuf::from("/r/a.d.vm"));
        let n = SocketNet::parse("socket=/r/a.d,mac=52-54-00-aa-bb-cc,local=/r/a.c").unwrap();
        assert_eq!(n.local, PathBuf::from("/r/a.c"));
        assert!(SocketNet::parse("socket=/r/a.d").is_err());
        assert!(SocketNet::parse("mac=52:54:00:aa:bb:cc").is_err());
        assert!(SocketNet::parse("socket=/a,mac=zz:54:00:aa:bb:cc").is_err());
        assert!(SocketNet::parse("socket=/a,mac=52:54:00:aa:bb:cc,x=1").is_err());
    }

    #[test]
    fn option_net_id_et_lien() {
        let n = SocketNet::parse("socket=/r/a.d,mac=52:54:00:aa:bb:cc,id=net1,link=down").unwrap();
        assert_eq!((n.id.as_str(), n.link_up), ("net1", false));
        let n = SocketNet::parse("socket=/r/a.d,mac=52:54:00:aa:bb:cc").unwrap();
        assert!(n.link_up && n.id.starts_with("net-"));
        assert!(SocketNet::parse("socket=/a,mac=52:54:00:aa:bb:cc,link=zz").is_err());
    }

    #[test]
    fn coupure_du_cable_bascule_status_et_leve_l_interruption() {
        let rx: FrameQueue = Arc::new(Mutex::new(VecDeque::new()));
        let (tx, _tx_rx) = sync_channel(TX_QUEUE);
        let (a, _b) = UnixStream::pair().unwrap();
        let link = link_state("test-lien", true);
        let backend = VirtioNet {
            rx,
            tx: Tx::Nat(tx, Mutex::new(a)),
            mac: GUEST_MAC,
            link,
        };
        let r = Rig::new(Box::new(backend));
        bind_link_handle("test-lien", VirtioHandle(r.core.clone()));
        assert_eq!(r.dev_read(6, 2), 1, "câble branché au départ");
        // Débrancher : `status` passe à 0 et l'interruption de configuration est levée.
        set_link("test-lien", false).unwrap();
        assert_eq!(r.dev_read(6, 2), 0);
        assert_eq!(r.isr(), 2);
        assert_eq!(link_is_up("test-lien"), Some(false));
        // Sans changement d'état, pas de nouvelle interruption.
        set_link("test-lien", false).unwrap();
        assert_eq!(r.isr(), 0);
        set_link("test-lien", true).unwrap();
        assert_eq!((r.dev_read(6, 2), r.isr()), (1, 2));
        // Un redémarrage de la VM retrouve l'état courant, pas celui de la ligne de commande.
        set_link("test-lien", false).unwrap();
        assert!(!link_state("test-lien", true).load(std::sync::atomic::Ordering::SeqCst));
        assert!(set_link("inconnue", true).is_err());
    }

    #[test]
    fn file_de_controle_acquitte_les_commandes() {
        let rx: FrameQueue = Arc::new(Mutex::new(VecDeque::new()));
        let (tx, _tx_rx) = sync_channel(TX_QUEUE);
        let (a, _b) = UnixStream::pair().unwrap();
        let backend = VirtioNet {
            rx,
            tx: Tx::Nat(tx, Mutex::new(a)),
            mac: GUEST_MAC,
            link: Arc::new(AtomicBool::new(true)),
        };
        let mut r = Rig::new(Box::new(backend));
        assert_ne!(r.device_features() & F_CTRL_VQ, 0);
        // Commande RX (classe 0, promiscuité) puis octet d'état, initialisé à une valeur non nulle.
        r.mem.write(q_data(2), &[0, 0, 1]);
        r.mem.write(q_data(2) + 16, &[0xff]);
        r.post(2, &[(q_data(2), 3, false), (q_data(2) + 16, 1, true)], 0);
        r.kick(2);
        assert_eq!(r.take_used(2), vec![(0, 1)]);
        let mut ack = [0xffu8];
        r.mem.read(q_data(2) + 16, &mut ack);
        assert_eq!(ack[0], CTRL_OK);
    }

    #[test]
    fn emission_bornee_et_trame_trop_longue_refusee() {
        let (tx, tx_rx) = sync_channel(1);
        let (a, _b) = UnixStream::pair().unwrap();
        let backend = VirtioNet {
            rx: Arc::default(),
            tx: Tx::Nat(tx, Mutex::new(a)),
            mac: GUEST_MAC,
            link: Arc::new(AtomicBool::new(true)),
        };
        let mut r = Rig::new(Box::new(backend));
        let big = (HDR_LEN + MAX_FRAME + 1) as u32;
        r.post(1, &[(q_data(1), big, false)], 0);
        r.kick(1);
        assert!(tx_rx.try_recv().is_err(), "trame trop longue");
        assert_eq!(r.take_used(1), vec![(0, 0)]);
        // File pleine : les trames en trop sont perdues, les tampons rendus, sans blocage.
        r.post(1, &[(q_data(1), 64, false)], 1);
        r.post(1, &[(q_data(1), 64, false)], 2);
        r.kick(1);
        assert_eq!(r.take_used(1), vec![(1, 0), (2, 0)]);
        assert_eq!(tx_rx.try_iter().count(), 1);
    }

    #[test]
    fn configuration_emission_et_reception() {
        let rx: FrameQueue = Arc::new(Mutex::new(VecDeque::new()));
        let (tx, tx_rx) = sync_channel(TX_QUEUE);
        let (a, mut b) = UnixStream::pair().unwrap();
        b.set_nonblocking(true).unwrap();
        let backend = VirtioNet {
            rx: rx.clone(),
            tx: Tx::Nat(tx, Mutex::new(a)),
            mac: GUEST_MAC,
            link: Arc::new(AtomicBool::new(true)),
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
