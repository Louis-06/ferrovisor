//! Réseau utilisateur (NAT « slirp » minimal) pour l'invité : sans privilège, sans vmnet.
//!
//! `vmnet.framework` exige l'entitlement restreint `com.apple.vm.networking` (un binaire signé ad
//! hoc avec lui est tué par AMFI au lancement : vérifié, voir `docs/phase-10.md`). On émule donc,
//! comme `-nic user` de QEMU, un petit réseau 10.0.2.0/24 derrière une passerelle qui traduit les
//! flux de l'invité en sockets de l'hôte :
//!
//! - ARP : la passerelle (10.0.2.2) et le DNS (10.0.2.3) répondent ;
//! - DHCP : l'invité reçoit 10.0.2.15, passerelle 10.0.2.2, DNS 10.0.2.3 ;
//! - UDP : un socket hôte par flux (DNS relayé vers le résolveur de l'hôte) ;
//! - TCP : la connexion de l'invité est **terminée ici** (nous jouons le serveur distant) et
//!   rejouée par un socket TCP de l'hôte. Le lien virtuel ne perd ni ne réordonne rien, donc la
//!   machine à états est réduite à l'essentiel : suivi des numéros de séquence, fenêtre annoncée
//!   par l'invité, une retransmission simple, FIN/RST ;
//! - ICMP : les pings vers la passerelle sont acquittés ici, les autres passent par un socket
//!   ICMP « datagramme » (sans privilège sur macOS), sans quoi ils restent sans réponse.
//!
//! Tout le traitement vit dans un seul fil (`Slirp::run`) ; les trames de l'invité y arrivent par
//! un canal, celles pour l'invité sont déposées dans une file et signalées par un rappel.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const GUEST_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
pub const GATEWAY_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
pub const DNS_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);
/// Adresse MAC de la carte de l'invité (annoncée par le périphérique virtio-net).
pub const GUEST_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
/// Adresse MAC de la passerelle et du DNS.
pub const GATEWAY_MAC: [u8; 6] = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];

const MSS: usize = 1460;
/// Fenêtre annoncée à l'invité (sans mise à l'échelle) et plafond de la file vers l'hôte.
const RECV_WINDOW: usize = 65535;
/// Trames en attente pour l'invité avant d'arrêter de lire les sockets de l'hôte.
const MAX_OUT_FRAMES: usize = 512;
const RTO: Duration = Duration::from_millis(300);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const IDLE_TCP: Duration = Duration::from_secs(600);
const IDLE_UDP: Duration = Duration::from_secs(60);

const ETH_ARP: u16 = 0x0806;
const ETH_IP: u16 = 0x0800;
const PROTO_ICMP: u8 = 1;
const PROTO_TCP: u8 = 6;
const PROTO_UDP: u8 = 17;

const F_FIN: u8 = 0x01;
const F_SYN: u8 = 0x02;
const F_RST: u8 = 0x04;
const F_PSH: u8 = 0x08;
const F_ACK: u8 = 0x10;

// ---- Utilitaires de paquets -----------------------------------------------------------------

fn sum16(data: &[u8], mut acc: u32) -> u32 {
    let mut chunks = data.chunks_exact(2);
    for c in &mut chunks {
        acc += u32::from(u16::from_be_bytes([c[0], c[1]]));
    }
    if let [last] = chunks.remainder() {
        acc += u32::from(*last) << 8;
    }
    acc
}

fn fold(mut acc: u32) -> u16 {
    while acc >> 16 != 0 {
        acc = (acc & 0xffff) + (acc >> 16);
    }
    !(acc as u16)
}

fn checksum(data: &[u8]) -> u16 {
    fold(sum16(data, 0))
}

fn l4_checksum(src: Ipv4Addr, dst: Ipv4Addr, proto: u8, seg: &[u8]) -> u16 {
    let mut acc = sum16(&src.octets(), 0);
    acc = sum16(&dst.octets(), acc);
    acc += u32::from(proto) + seg.len() as u32;
    fold(sum16(seg, acc))
}

fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}
fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn ip4(b: &[u8], o: usize) -> Ipv4Addr {
    Ipv4Addr::new(b[o], b[o + 1], b[o + 2], b[o + 3])
}

/// Différence signée de numéros de séquence.
fn seq_diff(a: u32, b: u32) -> i32 {
    a.wrapping_sub(b) as i32
}

struct Ip<'a> {
    src: Ipv4Addr,
    dst: Ipv4Addr,
    proto: u8,
    payload: &'a [u8],
}

fn parse_ip(frame: &[u8]) -> Option<Ip<'_>> {
    let b = frame.get(14..)?;
    if b.len() < 20 || b[0] >> 4 != 4 {
        return None;
    }
    let ihl = usize::from(b[0] & 0xf) * 4;
    let total = usize::from(be16(b, 2));
    if ihl < 20 || total < ihl || b.len() < total {
        return None;
    }
    // Fragments : non pris en charge.
    if be16(b, 6) & 0x3fff != 0 {
        return None;
    }
    Some(Ip {
        src: ip4(b, 12),
        dst: ip4(b, 16),
        proto: b[9],
        payload: &b[ihl..total],
    })
}

/// Trame Ethernet + IPv4 vers l'invité.
fn build_ip_frame(id: u16, src: Ipv4Addr, dst: Ipv4Addr, proto: u8, l4: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(34 + l4.len());
    f.extend_from_slice(&GUEST_MAC);
    f.extend_from_slice(&GATEWAY_MAC);
    f.extend_from_slice(&ETH_IP.to_be_bytes());
    let mut ip = [0u8; 20];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&((20 + l4.len()) as u16).to_be_bytes());
    ip[4..6].copy_from_slice(&id.to_be_bytes());
    ip[6] = 0x40; // DF
    ip[8] = 64;
    ip[9] = proto;
    ip[12..16].copy_from_slice(&src.octets());
    ip[16..20].copy_from_slice(&dst.octets());
    let c = checksum(&ip);
    ip[10..12].copy_from_slice(&c.to_be_bytes());
    f.extend_from_slice(&ip);
    f.extend_from_slice(l4);
    f
}

fn build_udp(src: Ipv4Addr, dst: Ipv4Addr, sport: u16, dport: u16, data: &[u8]) -> Vec<u8> {
    let mut u = Vec::with_capacity(8 + data.len());
    u.extend_from_slice(&sport.to_be_bytes());
    u.extend_from_slice(&dport.to_be_bytes());
    u.extend_from_slice(&((8 + data.len()) as u16).to_be_bytes());
    u.extend_from_slice(&[0, 0]);
    u.extend_from_slice(data);
    let mut c = l4_checksum(src, dst, PROTO_UDP, &u);
    if c == 0 {
        c = 0xffff;
    }
    u[6..8].copy_from_slice(&c.to_be_bytes());
    u
}

// ---- DHCP -----------------------------------------------------------------------------------

/// Réponse DHCP (offre ou acquittement) à une requête BOOTP de l'invité.
fn dhcp_reply(req: &[u8]) -> Option<Vec<u8>> {
    if req.len() < 240 || req[0] != 1 || req[236..240] != [0x63, 0x82, 0x53, 0x63] {
        return None;
    }
    let mut kind = 0u8;
    let mut i = 240;
    while i < req.len() {
        match req[i] {
            0 => i += 1,
            255 => break,
            opt => {
                let len = usize::from(*req.get(i + 1)?);
                if opt == 53 && len == 1 {
                    kind = *req.get(i + 2)?;
                }
                i += 2 + len;
            }
        }
    }
    let reply_kind = match kind {
        1 => 2, // DISCOVER -> OFFER
        3 => 5, // REQUEST -> ACK
        _ => return None,
    };
    let mut r = vec![0u8; 240];
    r[0] = 2;
    r[1] = 1;
    r[2] = 6;
    r[4..8].copy_from_slice(&req[4..8]); // xid
    r[10..12].copy_from_slice(&req[10..12]); // flags
    r[16..20].copy_from_slice(&GUEST_IP.octets()); // yiaddr
    r[20..24].copy_from_slice(&GATEWAY_IP.octets()); // siaddr
    r[28..44].copy_from_slice(&req[28..44]); // chaddr
    r[236..240].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]);
    let mut opt = |code: u8, data: &[u8]| {
        r.push(code);
        r.push(data.len() as u8);
        r.extend_from_slice(data);
    };
    opt(53, &[reply_kind]);
    opt(54, &GATEWAY_IP.octets());
    opt(51, &86400u32.to_be_bytes());
    opt(58, &43200u32.to_be_bytes());
    opt(59, &75600u32.to_be_bytes());
    opt(1, &[255, 255, 255, 0]);
    opt(3, &GATEWAY_IP.octets());
    opt(6, &DNS_IP.octets());
    opt(28, &[10, 0, 2, 255]);
    opt(26, &1500u16.to_be_bytes());
    r.push(255);
    Some(r)
}

// ---- TCP ------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TcpKey {
    sport: u16,
    dst: Ipv4Addr,
    dport: u16,
}

#[derive(PartialEq, Eq, Debug)]
enum TcpState {
    /// Connexion hôte en cours : le SYN-ACK n'est pas encore parti.
    Connecting,
    Established,
}

struct Tcp {
    sock: TcpStream,
    state: TcpState,
    /// Prochain octet attendu de l'invité.
    rcv_nxt: u32,
    snd_una: u32,
    snd_nxt: u32,
    iss: u32,
    guest_wnd: u32,
    mss: usize,
    /// Octets de l'invité à écrire vers l'hôte.
    host_wbuf: VecDeque<u8>,
    /// Octets envoyés à l'invité et pas encore acquittés (à partir de `snd_una`).
    unacked: VecDeque<u8>,
    last_tx: Instant,
    created: Instant,
    last_active: Instant,
    guest_fin: bool,
    host_eof: bool,
    fin_sent: bool,
    fin_acked: bool,
    host_shut_wr: bool,
}

impl Tcp {
    fn adv_window(&self) -> u16 {
        (RECV_WINDOW.saturating_sub(self.host_wbuf.len())).min(65535) as u16
    }
}

fn connect_nonblocking(addr: SocketAddrV4) -> std::io::Result<TcpStream> {
    // SAFETY: appels système sur un descripteur que nous possédons ; en cas d'échec il est fermé.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let flags = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        let one: libc::c_int = 1;
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            (&one as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as u32,
        );
        let sa = libc::sockaddr_in {
            sin_len: std::mem::size_of::<libc::sockaddr_in>() as u8,
            sin_family: libc::AF_INET as u8,
            sin_port: addr.port().to_be(),
            sin_addr: libc::in_addr {
                s_addr: u32::from_ne_bytes(addr.ip().octets()),
            },
            sin_zero: [0; 8],
        };
        let r = libc::connect(
            fd,
            (&sa as *const libc::sockaddr_in).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as u32,
        );
        if r < 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EINPROGRESS) {
                libc::close(fd);
                return Err(e);
            }
        }
        Ok(TcpStream::from_raw_fd(fd))
    }
}

fn so_error(s: &TcpStream) -> i32 {
    let mut err: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as u32;
    // SAFETY: lecture d'un entier d'état du socket.
    unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_ERROR,
            (&mut err as *mut libc::c_int).cast(),
            &mut len,
        );
    }
    err
}

// ---- UDP / ICMP -----------------------------------------------------------------------------

struct Udp {
    key: (u16, Ipv4Addr, u16),
    sock: UdpSocket,
    last_active: Instant,
}

/// Une réponse d'écho reçue par un fil de ping.
struct PingReply {
    guest_src: Ipv4Addr,
    dst: Ipv4Addr,
    id: u16,
    seq: u16,
    data: Vec<u8>,
}

/// Résolveur de l'hôte : premier `nameserver` de `/etc/resolv.conf`, sinon 1.1.1.1.
pub fn host_resolver() -> Ipv4Addr {
    std::fs::read_to_string("/etc/resolv.conf")
        .ok()
        .and_then(|t| {
            t.lines()
                .filter_map(|l| l.trim().strip_prefix("nameserver"))
                .filter_map(|v| v.trim().parse::<Ipv4Addr>().ok())
                .next()
        })
        .unwrap_or(Ipv4Addr::new(1, 1, 1, 1))
}

/// File des trames (Ethernet, sans en-tête virtio) à remettre à l'invité.
/// Redirection « invité → commande de l'hôte » (comme `guestfwd=tcp:ADRESSE:PORT-cmd:COMMANDE` de
/// QEMU/libslirp) : une connexion TCP de l'invité vers `ip:port` lance `command` avec le flux
/// sur son entrée et sa sortie standard (`smbd` en mode inetd pour le dossier partagé).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestFwd {
    pub ip: Ipv4Addr,
    pub port: u16,
    /// Ligne de commande interprétée par `/bin/sh -c` (avec `exec`).
    pub command: String,
}

impl GuestFwd {
    /// Analyse `ADRESSE:PORT=COMMANDE` (option `--guestfwd`).
    pub fn parse(spec: &str) -> Result<Self, String> {
        let (addr, command) = spec
            .split_once('=')
            .ok_or("--guestfwd : ADRESSE:PORT=COMMANDE attendu")?;
        let (ip, port) = addr
            .rsplit_once(':')
            .ok_or("--guestfwd : ADRESSE:PORT attendu")?;
        let ip: Ipv4Addr = ip
            .parse()
            .map_err(|_| format!("--guestfwd : adresse {ip}"))?;
        let port: u16 = port
            .parse()
            .map_err(|_| format!("--guestfwd : port {port}"))?;
        if command.trim().is_empty() {
            return Err("--guestfwd : commande vide".into());
        }
        Ok(Self {
            ip,
            port,
            command: command.to_string(),
        })
    }
}

/// Lance `command` avec une extrémité d'une paire de sockets pour entrée et sortie ; renvoie
/// l'autre extrémité (non bloquante). Le processus est attendu par un fil (pas de zombie).
fn spawn_command_stream(command: &str) -> std::io::Result<TcpStream> {
    use std::net::TcpListener;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    // Paire de sockets TCP sur la boucle locale (et non AF_UNIX) : smbd interroge `getpeername`
    // sur son entrée standard pour nommer le client et refuse une adresse AF_UNIX
    // (« get_remote_hostname failed - Invalid argument »).
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let ours = TcpStream::connect(listener.local_addr()?)?;
    let (theirs, _) = listener.accept()?;
    drop(listener);
    let _ = ours.set_nodelay(true);
    let _ = theirs.set_nodelay(true);
    let out = theirs.try_clone()?;
    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg(format!("exec {command}"))
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(theirs)))
        .stdout(Stdio::from(std::os::fd::OwnedFd::from(out)))
        .stderr(Stdio::null())
        // Propre groupe de processus : un signal de groupe émis par la commande (smbd) ne doit
        // jamais atteindre le VMM.
        .process_group(0)
        .spawn()?;
    let _ = std::thread::Builder::new()
        .name("guestfwd-wait".into())
        .spawn(move || {
            let _ = child.wait();
        });
    ours.set_nonblocking(true)?;
    let one: libc::c_int = 1;
    // SAFETY: descripteur valide appartenant à `ours` ; SO_NOSIGPIPE évite SIGPIPE à l'écriture.
    unsafe {
        libc::setsockopt(
            ours.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            (&one as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as u32,
        );
    }
    Ok(ours)
}

/// File des trames (Ethernet, sans en-tête virtio) à remettre à l'invité.
pub type FrameQueue = Arc<Mutex<VecDeque<Vec<u8>>>>;

pub struct Slirp {
    out: FrameQueue,
    /// Appelé après dépôt de trames pour réveiller la remise à l'invité.
    notify: Box<dyn Fn() + Send>,
    dns_upstream: Ipv4Addr,
    guestfwd: Vec<GuestFwd>,
    tcp: HashMap<TcpKey, Tcp>,
    udp: HashMap<(u16, Ipv4Addr, u16), Udp>,
    ip_id: u16,
    isn: u32,
    ping_tx: std::sync::mpsc::Sender<PingReply>,
    ping_rx: Receiver<PingReply>,
}

impl Slirp {
    pub fn new(out: FrameQueue, notify: Box<dyn Fn() + Send>, dns_upstream: Ipv4Addr) -> Self {
        let (ping_tx, ping_rx) = std::sync::mpsc::channel();
        Self {
            out,
            notify,
            dns_upstream,
            guestfwd: Vec::new(),
            tcp: HashMap::new(),
            udp: HashMap::new(),
            ip_id: 1,
            isn: 0x1000_0000,
            ping_tx,
            ping_rx,
        }
    }

    /// Ajoute une redirection invité → commande de l'hôte.
    pub fn add_guestfwd(&mut self, fwd: GuestFwd) {
        self.guestfwd.push(fwd);
    }

    fn push(&mut self, frame: Vec<u8>) {
        let mut q = self.out.lock().unwrap();
        if q.len() < MAX_OUT_FRAMES * 2 {
            q.push_back(frame);
        }
    }

    fn out_len(&self) -> usize {
        self.out.lock().unwrap().len()
    }

    fn next_id(&mut self) -> u16 {
        self.ip_id = self.ip_id.wrapping_add(1);
        self.ip_id
    }

    /// Adresse réelle (côté hôte) d'une destination de l'invité.
    fn map_dst(&self, ip: Ipv4Addr) -> Ipv4Addr {
        if ip == DNS_IP {
            self.dns_upstream
        } else if ip == GATEWAY_IP {
            Ipv4Addr::LOCALHOST
        } else {
            ip
        }
    }

    // -- Trames de l'invité -------------------------------------------------------------------

    pub fn handle_guest_frame(&mut self, frame: &[u8]) {
        if frame.len() < 14 {
            return;
        }
        match be16(frame, 12) {
            ETH_ARP => self.handle_arp(frame),
            ETH_IP => {
                if let Some(ip) = parse_ip(frame).filter(|i| {
                    // Source usurpée : abandon (0.0.0.0 reste permis pour le DHCP).
                    i.src == GUEST_IP || i.src == Ipv4Addr::UNSPECIFIED
                }) {
                    match ip.proto {
                        PROTO_UDP => self.handle_udp(&ip),
                        PROTO_TCP => self.handle_tcp(&ip),
                        PROTO_ICMP => self.handle_icmp(&ip),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_arp(&mut self, f: &[u8]) {
        let a = &f[14..];
        // Ethernet/IPv4, requête.
        if a.len() < 28 || be16(a, 0) != 1 || be16(a, 2) != ETH_IP || be16(a, 6) != 1 {
            return;
        }
        let target = ip4(a, 24);
        let o = target.octets();
        // Passerelle, DNS et tout le reste du /24 sauf l'invité lui-même (détection de doublon).
        if target == GUEST_IP || o[..3] != [10, 0, 2] {
            return;
        }
        let mut r = Vec::with_capacity(42);
        r.extend_from_slice(&GUEST_MAC);
        r.extend_from_slice(&GATEWAY_MAC);
        r.extend_from_slice(&ETH_ARP.to_be_bytes());
        r.extend_from_slice(&[0, 1, 8, 0, 6, 4, 0, 2]);
        r.extend_from_slice(&GATEWAY_MAC);
        r.extend_from_slice(&target.octets());
        r.extend_from_slice(&a[8..14]); // MAC demandeur
        r.extend_from_slice(&a[14..18]); // IP demandeur
        self.push(r);
    }

    fn handle_icmp(&mut self, ip: &Ip) {
        let p = ip.payload;
        if p.len() < 8 || p[0] != 8 {
            return; // seulement les requêtes d'écho
        }
        let (id, seq) = (be16(p, 4), be16(p, 6));
        if ip.dst == GATEWAY_IP || ip.dst == DNS_IP {
            self.send_echo_reply(ip.dst, id, seq, &p[8..]);
            return;
        }
        let (dst, tx, src, data) = (
            self.map_dst(ip.dst),
            self.ping_tx.clone(),
            ip.dst,
            p[8..].to_vec(),
        );
        // Un fil par ping : le noyau (socket ICMP « datagramme ») fait le travail.
        let _ = std::thread::Builder::new()
            .name("slirp-ping".into())
            .spawn(move || {
                if let Some(d) = host_ping(dst, id, seq, &data) {
                    let _ = tx.send(PingReply {
                        guest_src: src,
                        dst: src,
                        id,
                        seq,
                        data: d,
                    });
                }
            });
    }

    fn send_echo_reply(&mut self, from: Ipv4Addr, id: u16, seq: u16, data: &[u8]) {
        let mut icmp = vec![0u8, 0, 0, 0];
        icmp.extend_from_slice(&id.to_be_bytes());
        icmp.extend_from_slice(&seq.to_be_bytes());
        icmp.extend_from_slice(data);
        let c = checksum(&icmp);
        icmp[2..4].copy_from_slice(&c.to_be_bytes());
        let id = self.next_id();
        let f = build_ip_frame(id, from, GUEST_IP, PROTO_ICMP, &icmp);
        self.push(f);
    }

    fn handle_udp(&mut self, ip: &Ip) {
        let u = ip.payload;
        if u.len() < 8 {
            return;
        }
        let (sport, dport) = (be16(u, 0), be16(u, 2));
        let len = usize::from(be16(u, 4)).clamp(8, u.len());
        let data = &u[8..len];
        if dport == 67 {
            if let Some(r) = dhcp_reply(data) {
                let udp = build_udp(GATEWAY_IP, Ipv4Addr::BROADCAST, 67, 68, &r);
                let id = self.next_id();
                let mut f = build_ip_frame(id, GATEWAY_IP, Ipv4Addr::BROADCAST, PROTO_UDP, &udp);
                f[0..6].copy_from_slice(&[0xff; 6]);
                self.push(f);
            }
            return;
        }
        let o = ip.dst.octets();
        if ip.dst == Ipv4Addr::BROADCAST || o[0] >= 224 || (o[..3] == [10, 0, 2] && o[3] == 255) {
            return; // diffusion et multicast : non relayés
        }
        let key = (sport, ip.dst, dport);
        if !self.udp.contains_key(&key) {
            let real = self.map_dst(ip.dst);
            let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
                return;
            };
            if sock.connect(SocketAddrV4::new(real, dport)).is_err() {
                return;
            }
            let _ = sock.set_nonblocking(true);
            self.udp.insert(
                key,
                Udp {
                    key,
                    sock,
                    last_active: Instant::now(),
                },
            );
        }
        if let Some(f) = self.udp.get_mut(&key) {
            f.last_active = Instant::now();
            let _ = f.sock.send(data);
        }
    }

    // -- TCP ----------------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)] // champs d'un segment TCP
    fn send_tcp(
        &mut self,
        key: &TcpKey,
        flags: u8,
        seq: u32,
        ack: u32,
        wnd: u16,
        data: &[u8],
        mss_opt: bool,
    ) {
        let hlen = if mss_opt { 24 } else { 20 };
        let mut s = vec![0u8; hlen];
        s[0..2].copy_from_slice(&key.dport.to_be_bytes());
        s[2..4].copy_from_slice(&key.sport.to_be_bytes());
        s[4..8].copy_from_slice(&seq.to_be_bytes());
        s[8..12].copy_from_slice(&ack.to_be_bytes());
        s[12] = ((hlen / 4) as u8) << 4;
        s[13] = flags;
        s[14..16].copy_from_slice(&wnd.to_be_bytes());
        if mss_opt {
            s[20..24].copy_from_slice(&[2, 4, (MSS >> 8) as u8, MSS as u8]);
        }
        s.extend_from_slice(data);
        let c = l4_checksum(key.dst, GUEST_IP, PROTO_TCP, &s);
        s[16..18].copy_from_slice(&c.to_be_bytes());
        let id = self.next_id();
        let f = build_ip_frame(id, key.dst, GUEST_IP, PROTO_TCP, &s);
        self.push(f);
    }

    fn send_rst_for(
        &mut self,
        key: &TcpKey,
        seg_seq: u32,
        seg_ack: u32,
        flags: u8,
        payload_len: usize,
    ) {
        if flags & F_ACK != 0 {
            self.send_tcp(key, F_RST, seg_ack, 0, 0, &[], false);
        } else {
            let ack = seg_seq
                .wrapping_add(payload_len as u32)
                .wrapping_add(u32::from(flags & F_SYN != 0))
                .wrapping_add(u32::from(flags & F_FIN != 0));
            self.send_tcp(key, F_RST | F_ACK, 0, ack, 0, &[], false);
        }
    }

    fn handle_tcp(&mut self, ip: &Ip) {
        let t = ip.payload;
        if t.len() < 20 {
            return;
        }
        let doff = usize::from(t[12] >> 4) * 4;
        if doff < 20 || t.len() < doff {
            return;
        }
        let key = TcpKey {
            sport: be16(t, 0),
            dst: ip.dst,
            dport: be16(t, 2),
        };
        let (seq, ack, flags, wnd) = (be32(t, 4), be32(t, 8), t[13], u32::from(be16(t, 14)));
        let payload = &t[doff..];

        if flags & F_RST != 0 {
            self.tcp.remove(&key);
            return;
        }
        if flags & F_SYN != 0 && flags & F_ACK == 0 {
            if let Some(f) = self.tcp.get_mut(&key) {
                // SYN retransmis : si le SYN-ACK est parti, on le renvoie.
                if f.state == TcpState::Established && f.snd_una == f.iss.wrapping_add(1) {
                    let (iss, rcv) = (f.iss, f.rcv_nxt);
                    let w = f.adv_window();
                    self.send_tcp(&key, F_SYN | F_ACK, iss, rcv, w, &[], true);
                }
                return;
            }
            // Options : MSS de l'invité.
            let mut mss = 536usize;
            let mut i = 20;
            while i < doff {
                match t[i] {
                    0 => break,
                    1 => i += 1,
                    k => {
                        let l = usize::from(*t.get(i + 1).unwrap_or(&0));
                        if l < 2 {
                            break;
                        }
                        if k == 2 && l == 4 && i + 4 <= doff {
                            mss = usize::from(be16(t, i + 2));
                        }
                        i += l;
                    }
                }
            }
            let real = SocketAddrV4::new(self.map_dst(ip.dst), key.dport);
            let fwd = self
                .guestfwd
                .iter()
                .find(|g| g.ip == ip.dst && g.port == key.dport)
                .map(|g| spawn_command_stream(&g.command));
            match fwd.unwrap_or_else(|| connect_nonblocking(real)) {
                Ok(sock) => {
                    self.isn = self.isn.wrapping_add(0x0001_0007);
                    let now = Instant::now();
                    self.tcp.insert(
                        key,
                        Tcp {
                            sock,
                            state: TcpState::Connecting,
                            rcv_nxt: seq.wrapping_add(1),
                            snd_una: self.isn,
                            snd_nxt: self.isn,
                            iss: self.isn,
                            guest_wnd: 0,
                            mss: mss.clamp(100, MSS),
                            host_wbuf: VecDeque::new(),
                            unacked: VecDeque::new(),
                            last_tx: now,
                            created: now,
                            last_active: now,
                            guest_fin: false,
                            host_eof: false,
                            fin_sent: false,
                            fin_acked: false,
                            host_shut_wr: false,
                        },
                    );
                }
                Err(_) => self.send_rst_for(&key, seq, ack, flags, payload.len()),
            }
            return;
        }

        let Some(f) = self.tcp.get_mut(&key) else {
            self.send_rst_for(&key, seq, ack, flags, payload.len());
            return;
        };
        if f.state == TcpState::Connecting {
            return; // l'invité ne peut pas encore parler : on attend la connexion hôte
        }
        f.last_active = Instant::now();
        let mut reply_ack = false;
        if flags & F_ACK != 0 {
            // Octets acquittés (le SYN a déjà été compté dans snd_una).
            let acked = seq_diff(ack, f.snd_una);
            let outstanding = seq_diff(f.snd_nxt, f.snd_una);
            if acked > 0 && acked <= outstanding {
                let mut n = acked as usize;
                if f.fin_sent && ack == f.snd_nxt {
                    f.fin_acked = true;
                    n -= 1;
                }
                let n = n.min(f.unacked.len());
                f.unacked.drain(..n);
                f.snd_una = ack;
                f.last_tx = Instant::now();
            }
            f.guest_wnd = wnd;
        }
        // Données dans l'ordre ; recouvrements rognés, trous ignorés (ACK en double).
        let mut data = payload;
        let mut s = seq;
        if !data.is_empty() || flags & F_FIN != 0 {
            let skip = seq_diff(f.rcv_nxt, s);
            if skip > 0 {
                let skip = (skip as usize).min(data.len());
                data = &data[skip..];
                s = s.wrapping_add(skip as u32);
            }
            if s == f.rcv_nxt {
                let room = RECV_WINDOW.saturating_sub(f.host_wbuf.len());
                let take = data.len().min(room);
                f.host_wbuf.extend(&data[..take]);
                f.rcv_nxt = f.rcv_nxt.wrapping_add(take as u32);
                if take == data.len() && flags & F_FIN != 0 && !f.guest_fin {
                    f.guest_fin = true;
                    f.rcv_nxt = f.rcv_nxt.wrapping_add(1);
                }
            }
            reply_ack = true;
        }
        if reply_ack {
            let (sn, rn, w) = (f.snd_nxt, f.rcv_nxt, f.adv_window());
            self.send_tcp(&key, F_ACK, sn, rn, w, &[], false);
        }
    }

    // -- Boucle d'événements ------------------------------------------------------------------

    /// Une itération : attend jusqu'à `timeout_ms` les événements des sockets (et de `wake_fd`),
    /// traite les connexions, lectures et écritures, puis les minuteries. Renvoie `true` si le
    /// descripteur de réveil est lisible.
    pub fn poll_once(&mut self, wake_fd: Option<i32>, timeout_ms: i32) -> bool {
        enum Tag {
            Wake,
            Tcp(TcpKey),
            Udp((u16, Ipv4Addr, u16)),
        }
        let mut fds: Vec<libc::pollfd> = Vec::new();
        let mut tags: Vec<Tag> = Vec::new();
        if let Some(fd) = wake_fd {
            fds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            tags.push(Tag::Wake);
        }
        let room_out = self.out_len() < MAX_OUT_FRAMES;
        for (k, f) in &self.tcp {
            let mut ev = 0;
            match f.state {
                TcpState::Connecting => ev |= libc::POLLOUT,
                TcpState::Established => {
                    let in_flight = seq_diff(f.snd_nxt, f.snd_una).max(0) as u32;
                    if room_out && !f.host_eof && in_flight < f.guest_wnd {
                        ev |= libc::POLLIN;
                    }
                    if !f.host_wbuf.is_empty() {
                        ev |= libc::POLLOUT;
                    }
                }
            }
            if ev != 0 {
                fds.push(libc::pollfd {
                    fd: f.sock.as_raw_fd(),
                    events: ev,
                    revents: 0,
                });
                tags.push(Tag::Tcp(*k));
            }
        }
        if room_out {
            for (k, u) in &self.udp {
                fds.push(libc::pollfd {
                    fd: u.sock.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
                tags.push(Tag::Udp(*k));
            }
        }
        // SAFETY: tableau de pollfd valide pendant l'appel.
        unsafe {
            libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms);
        }
        let mut woken = false;
        for (fd, tag) in fds.iter().zip(tags) {
            if fd.revents == 0 {
                continue;
            }
            match tag {
                Tag::Wake => woken = true,
                Tag::Tcp(k) => self.tcp_event(&k, fd.revents),
                Tag::Udp(k) => self.udp_event(&k),
            }
        }
        self.drain_pings();
        self.timers();
        if !self.out.lock().unwrap().is_empty() {
            (self.notify)();
        }
        woken
    }

    fn drain_pings(&mut self) {
        while let Ok(r) = self.ping_rx.try_recv() {
            let _ = r.dst;
            self.send_echo_reply(r.guest_src, r.id, r.seq, &r.data);
        }
    }

    fn udp_event(&mut self, key: &(u16, Ipv4Addr, u16)) {
        let mut buf = vec![0u8; 65535];
        loop {
            let Some(u) = self.udp.get_mut(key) else {
                return;
            };
            match u.sock.recv(&mut buf) {
                Ok(n) => {
                    u.last_active = Instant::now();
                    let (sport, dst, dport) = u.key;
                    // Les datagrammes trop gros pour la MTU de l'invité sont abandonnés.
                    if n <= 1472 {
                        let udp = build_udp(dst, GUEST_IP, dport, sport, &buf[..n]);
                        let id = self.next_id();
                        let f = build_ip_frame(id, dst, GUEST_IP, PROTO_UDP, &udp);
                        self.push(f);
                    }
                }
                Err(_) => return,
            }
        }
    }

    fn tcp_event(&mut self, key: &TcpKey, revents: i16) {
        let Some(f) = self.tcp.get_mut(key) else {
            return;
        };
        if f.state == TcpState::Connecting {
            if revents & (libc::POLLOUT | libc::POLLERR | libc::POLLHUP) != 0 {
                if so_error(&f.sock) == 0 {
                    f.state = TcpState::Established;
                    f.snd_nxt = f.iss.wrapping_add(1);
                    f.snd_una = f.snd_nxt;
                    f.last_tx = Instant::now();
                    f.guest_wnd = 0;
                    let (iss, rcv, w) = (f.iss, f.rcv_nxt, f.adv_window());
                    let k = *key;
                    self.send_tcp(&k, F_SYN | F_ACK, iss, rcv, w, &[], true);
                } else {
                    let (rcv, k) = (f.rcv_nxt, *key);
                    self.tcp.remove(&k);
                    self.send_tcp(&k, F_RST | F_ACK, 0, rcv, 0, &[], false);
                }
            }
            return;
        }
        // Écriture vers l'hôte.
        if revents & libc::POLLOUT != 0 {
            let window_before = f.adv_window();
            while !f.host_wbuf.is_empty() {
                let (a, _) = f.host_wbuf.as_slices();
                match f.sock.write(a) {
                    Ok(0) => break,
                    Ok(n) => {
                        f.host_wbuf.drain(..n);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        let k = *key;
                        self.reset_flow(&k);
                        return;
                    }
                }
            }
            // Fenêtre quasi fermée puis rouverte (hôte lent à consommer, ex. smbd avec signature) :
            // l'invité n'enverrait plus rien avant sa sonde de fenêtre nulle (plusieurs secondes,
            // jusqu'à l'expiration SMB). On l'annonce tout de suite.
            let window_after = f.adv_window();
            if usize::from(window_before) < 2 * f.mss
                && usize::from(window_after) >= usize::from(window_before) + f.mss
            {
                let (sn, rn, k) = (f.snd_nxt, f.rcv_nxt, *key);
                self.send_tcp(&k, F_ACK, sn, rn, window_after, &[], false);
                return;
            }
        }
        // Lecture depuis l'hôte (dans la limite de la fenêtre de l'invité).
        if revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 && !f.host_eof {
            let in_flight = seq_diff(f.snd_nxt, f.snd_una).max(0) as usize;
            let room = (f.guest_wnd as usize).saturating_sub(in_flight).min(f.mss);
            if room > 0 {
                let mut buf = vec![0u8; room];
                match f.sock.read(&mut buf) {
                    Ok(0) => f.host_eof = true,
                    Ok(n) => {
                        f.last_active = Instant::now();
                        let seq = f.snd_nxt;
                        f.snd_nxt = f.snd_nxt.wrapping_add(n as u32);
                        f.unacked.extend(&buf[..n]);
                        f.last_tx = Instant::now();
                        let (rcv, w, k) = (f.rcv_nxt, f.adv_window(), *key);
                        self.send_tcp(&k, F_ACK | F_PSH, seq, rcv, w, &buf[..n], false);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => {
                        let k = *key;
                        self.reset_flow(&k);
                    }
                }
            }
        }
    }

    fn reset_flow(&mut self, key: &TcpKey) {
        if let Some(f) = self.tcp.remove(key) {
            self.send_tcp(key, F_RST | F_ACK, f.snd_nxt, f.rcv_nxt, 0, &[], false);
        }
    }

    fn timers(&mut self) {
        let now = Instant::now();
        let keys: Vec<TcpKey> = self.tcp.keys().copied().collect();
        for k in keys {
            let Some(f) = self.tcp.get_mut(&k) else {
                continue;
            };
            // Fin d'écriture vers l'hôte quand l'invité a fermé et que tout est parti.
            if f.guest_fin && f.host_wbuf.is_empty() && !f.host_shut_wr {
                f.host_shut_wr = true;
                let _ = f.sock.shutdown(std::net::Shutdown::Write);
            }
            match f.state {
                TcpState::Connecting => {
                    if now.duration_since(f.created) > CONNECT_TIMEOUT {
                        let rcv = f.rcv_nxt;
                        self.tcp.remove(&k);
                        self.send_tcp(&k, F_RST | F_ACK, 0, rcv, 0, &[], false);
                    }
                    continue;
                }
                TcpState::Established => {}
            }
            // FIN vers l'invité : l'hôte a fini et tout ce qu'il a envoyé est parti.
            if f.host_eof && !f.fin_sent {
                f.fin_sent = true;
                let (seq, rcv, w) = (f.snd_nxt, f.rcv_nxt, f.adv_window());
                f.snd_nxt = f.snd_nxt.wrapping_add(1);
                f.last_tx = now;
                self.send_tcp(&k, F_FIN | F_ACK, seq, rcv, w, &[], false);
                continue;
            }
            // Retransmission (lien sans perte, mais l'invité peut avoir manqué de tampons).
            if now.duration_since(f.last_tx) >= RTO {
                if !f.unacked.is_empty() {
                    let n = f.unacked.len().min(f.mss);
                    let data: Vec<u8> = f.unacked.iter().take(n).copied().collect();
                    let (seq, rcv, w) = (f.snd_una, f.rcv_nxt, f.adv_window());
                    f.last_tx = now;
                    self.send_tcp(&k, F_ACK | F_PSH, seq, rcv, w, &data, false);
                } else if f.fin_sent && !f.fin_acked {
                    let (seq, rcv, w) = (f.snd_nxt.wrapping_sub(1), f.rcv_nxt, f.adv_window());
                    f.last_tx = now;
                    self.send_tcp(&k, F_FIN | F_ACK, seq, rcv, w, &[], false);
                }
            }
            // Fin de vie : tout est fermé et acquitté, ou inactivité prolongée.
            let f = &self.tcp[&k];
            let done = f.guest_fin && f.fin_acked;
            if done || now.duration_since(f.last_active) > IDLE_TCP {
                self.tcp.remove(&k);
            }
        }
        self.udp
            .retain(|_, u| now.duration_since(u.last_active) < IDLE_UDP);
    }

    /// Fil principal : traite les trames de l'invité et les sockets de l'hôte jusqu'à la
    /// fermeture du canal.
    pub fn run(mut self, frames: Receiver<Vec<u8>>, wake: std::os::unix::net::UnixStream) {
        let _ = wake.set_nonblocking(true);
        let fd = wake.as_raw_fd();
        let mut wake = wake;
        loop {
            let woken = self.poll_once(Some(fd), 20);
            if woken {
                let mut b = [0u8; 256];
                while let Ok(n) = wake.read(&mut b) {
                    if n == 0 {
                        return;
                    }
                }
            }
            loop {
                match frames.try_recv() {
                    Ok(f) => self.handle_guest_frame(&f),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(_) => return,
                }
            }
        }
    }
}

/// Ping sortant par socket ICMP « datagramme » (sans privilège sur macOS) ; renvoie les données
/// de la réponse, ou `None` (délai de 2 s, ou socket indisponible).
fn host_ping(dst: Ipv4Addr, id: u16, seq: u16, data: &[u8]) -> Option<Vec<u8>> {
    // SAFETY: socket créé et refermé ici ; tampons locaux.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_ICMP);
        if fd < 0 {
            return None;
        }
        let tv = libc::timeval {
            tv_sec: 2,
            tv_usec: 0,
        };
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&tv as *const libc::timeval).cast(),
            std::mem::size_of::<libc::timeval>() as u32,
        );
        let mut pkt = vec![8u8, 0, 0, 0];
        pkt.extend_from_slice(&id.to_be_bytes());
        pkt.extend_from_slice(&seq.to_be_bytes());
        pkt.extend_from_slice(data);
        let c = checksum(&pkt);
        pkt[2..4].copy_from_slice(&c.to_be_bytes());
        let sa = libc::sockaddr_in {
            sin_len: std::mem::size_of::<libc::sockaddr_in>() as u8,
            sin_family: libc::AF_INET as u8,
            sin_port: 0,
            sin_addr: libc::in_addr {
                s_addr: u32::from_ne_bytes(dst.octets()),
            },
            sin_zero: [0; 8],
        };
        let r = libc::sendto(
            fd,
            pkt.as_ptr().cast(),
            pkt.len(),
            0,
            (&sa as *const libc::sockaddr_in).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as u32,
        );
        let mut out = None;
        if r >= 0 {
            let mut buf = vec![0u8; 2048];
            let n = libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), 0);
            if n > 0 {
                let mut b = &buf[..n as usize];
                // Sur macOS la réponse comprend l'en-tête IP ; ailleurs, non.
                if b.len() >= 20 && b[0] >> 4 == 4 {
                    b = &b[usize::from(b[0] & 0xf) * 4..];
                }
                if b.len() >= 8 && b[0] == 0 {
                    out = Some(b[8..].to_vec());
                }
            }
        }
        libc::close(fd);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn new_slirp() -> (Slirp, FrameQueue) {
        let q: FrameQueue = Arc::default();
        let s = Slirp::new(q.clone(), Box::new(|| {}), Ipv4Addr::LOCALHOST);
        (s, q)
    }

    fn guest_eth(ethertype: u16, body: &[u8]) -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(&GATEWAY_MAC);
        f.extend_from_slice(&GUEST_MAC);
        f.extend_from_slice(&ethertype.to_be_bytes());
        f.extend_from_slice(body);
        f
    }

    fn guest_ip(src: Ipv4Addr, dst: Ipv4Addr, proto: u8, l4: &[u8]) -> Vec<u8> {
        let mut f = build_ip_frame(1, src, dst, proto, l4);
        f[0..6].copy_from_slice(&GATEWAY_MAC);
        f[6..12].copy_from_slice(&GUEST_MAC);
        f
    }

    fn tcp_seg(sport: u16, dport: u16, seq: u32, ack: u32, flags: u8, data: &[u8]) -> Vec<u8> {
        let mut s = vec![0u8; 20];
        s[0..2].copy_from_slice(&sport.to_be_bytes());
        s[2..4].copy_from_slice(&dport.to_be_bytes());
        s[4..8].copy_from_slice(&seq.to_be_bytes());
        s[8..12].copy_from_slice(&ack.to_be_bytes());
        s[12] = 5 << 4;
        s[13] = flags;
        s[14..16].copy_from_slice(&65535u16.to_be_bytes());
        s.extend_from_slice(data);
        s
    }

    fn take(q: &FrameQueue) -> Vec<Vec<u8>> {
        q.lock().unwrap().drain(..).collect()
    }

    fn pump(
        s: &mut Slirp,
        q: &FrameQueue,
        mut until: impl FnMut(&[Vec<u8>]) -> bool,
    ) -> Vec<Vec<u8>> {
        let mut all = Vec::new();
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) {
            s.poll_once(None, 10);
            all.extend(take(q));
            if until(&all) {
                return all;
            }
        }
        panic!("événement attendu absent ({} trames)", all.len());
    }

    fn tcp_of(f: &[u8]) -> (u32, u32, u8, Vec<u8>) {
        let ip = parse_ip(f).unwrap();
        assert_eq!(ip.proto, PROTO_TCP);
        let t = ip.payload;
        let doff = usize::from(t[12] >> 4) * 4;
        (be32(t, 4), be32(t, 8), t[13], t[doff..].to_vec())
    }

    #[test]
    fn checksum_ip_connu() {
        // Exemple classique (RFC 1071 / Wikipedia) : en-tête 4500 0073 0000 4000 4011 ....
        let h = [
            0x45, 0x00, 0x00, 0x73, 0x00, 0x00, 0x40, 0x00, 0x40, 0x11, 0x00, 0x00, 0xc0, 0xa8,
            0x00, 0x01, 0xc0, 0xa8, 0x00, 0xc7,
        ];
        assert_eq!(checksum(&h), 0xb861);
    }

    #[test]
    fn arp_passerelle_repond_pas_a_l_invite() {
        let (mut s, q) = new_slirp();
        let mut a = vec![0, 1, 8, 0, 6, 4, 0, 1];
        a.extend_from_slice(&GUEST_MAC);
        a.extend_from_slice(&GUEST_IP.octets());
        a.extend_from_slice(&[0; 6]);
        a.extend_from_slice(&GATEWAY_IP.octets());
        s.handle_guest_frame(&guest_eth(ETH_ARP, &a));
        let r = take(&q);
        assert_eq!(r.len(), 1);
        assert_eq!(&r[0][22..28], &GATEWAY_MAC, "MAC émettrice");
        assert_eq!(&r[0][28..32], &GATEWAY_IP.octets());
        // Détection d'adresse en double : la cible est l'invité, personne ne répond.
        let mut a = vec![0, 1, 8, 0, 6, 4, 0, 1];
        a.extend_from_slice(&GUEST_MAC);
        a.extend_from_slice(&[0; 4]);
        a.extend_from_slice(&[0; 6]);
        a.extend_from_slice(&GUEST_IP.octets());
        s.handle_guest_frame(&guest_eth(ETH_ARP, &a));
        assert!(take(&q).is_empty());
    }

    #[test]
    fn dhcp_offre_et_acquittement() {
        let (mut s, q) = new_slirp();
        for (kind, reply) in [(1u8, 2u8), (3, 5)] {
            let mut b = vec![0u8; 240];
            b[0] = 1;
            b[1] = 1;
            b[2] = 6;
            b[4..8].copy_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
            b[28..34].copy_from_slice(&GUEST_MAC);
            b[236..240].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]);
            b.extend_from_slice(&[53, 1, kind, 255]);
            let udp = build_udp(Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, 68, 67, &b);
            s.handle_guest_frame(&guest_ip(
                Ipv4Addr::UNSPECIFIED,
                Ipv4Addr::BROADCAST,
                PROTO_UDP,
                &udp,
            ));
            let r = take(&q);
            assert_eq!(r.len(), 1);
            let ip = parse_ip(&r[0]).unwrap();
            let d = &ip.payload[8..];
            assert_eq!(&d[4..8], &[0xde, 0xad, 0xbe, 0xef]);
            assert_eq!(&d[16..20], &GUEST_IP.octets());
            assert!(d[240..].windows(3).any(|w| w == [53, 1, reply]));
            assert!(d[240..].windows(6).any(|w| w == [6, 4, 10, 0, 2, 3]), "DNS");
        }
    }

    #[test]
    fn ping_de_la_passerelle() {
        let (mut s, q) = new_slirp();
        let mut icmp = vec![8u8, 0, 0, 0, 0x12, 0x34, 0, 7];
        icmp.extend_from_slice(b"abcd");
        let c = checksum(&icmp);
        icmp[2..4].copy_from_slice(&c.to_be_bytes());
        s.handle_guest_frame(&guest_ip(GUEST_IP, GATEWAY_IP, PROTO_ICMP, &icmp));
        let r = take(&q);
        let ip = parse_ip(&r[0]).unwrap();
        assert_eq!(ip.src, GATEWAY_IP);
        assert_eq!(ip.payload[0], 0, "echo reply");
        assert_eq!(&ip.payload[4..8], &[0x12, 0x34, 0, 7]);
        assert_eq!(&ip.payload[8..], b"abcd");
        assert_eq!(checksum(ip.payload), 0);
    }

    #[test]
    fn udp_relaye_et_reponse() {
        let srv = UdpSocket::bind("127.0.0.1:0").unwrap();
        srv.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let port = srv.local_addr().unwrap().port();
        let (mut s, q) = new_slirp();
        let udp = build_udp(GUEST_IP, Ipv4Addr::LOCALHOST, 40000, port, b"question");
        s.handle_guest_frame(&guest_ip(GUEST_IP, Ipv4Addr::LOCALHOST, PROTO_UDP, &udp));
        let mut b = [0u8; 64];
        let (n, from) = srv.recv_from(&mut b).unwrap();
        assert_eq!(&b[..n], b"question");
        srv.send_to(b"reponse", from).unwrap();
        let r = pump(&mut s, &q, |f| !f.is_empty());
        let ip = parse_ip(&r[0]).unwrap();
        assert_eq!((ip.src, ip.dst), (Ipv4Addr::LOCALHOST, GUEST_IP));
        assert_eq!(be16(ip.payload, 2), 40000);
        assert_eq!(&ip.payload[8..], b"reponse");
        assert_eq!(l4_checksum(ip.src, ip.dst, PROTO_UDP, ip.payload), 0);
    }

    #[test]
    fn tcp_poignee_donnees_dans_les_deux_sens_et_fermeture() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (mut s, q) = new_slirp();
        let (gsport, gisn) = (50000u16, 1000u32);
        s.handle_guest_frame(&guest_ip(
            GUEST_IP,
            Ipv4Addr::LOCALHOST,
            PROTO_TCP,
            &tcp_seg(gsport, port, gisn, 0, F_SYN, &[]),
        ));
        let (mut peer, _) = l.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        // SYN-ACK après la connexion hôte.
        let r = pump(&mut s, &q, |f| !f.is_empty());
        let (iss, ack, flags, _) = tcp_of(&r[0]);
        assert_eq!(flags, F_SYN | F_ACK);
        assert_eq!(ack, gisn + 1);
        // ACK de l'invité + données vers l'hôte.
        let sn = gisn + 1;
        s.handle_guest_frame(&guest_ip(
            GUEST_IP,
            Ipv4Addr::LOCALHOST,
            PROTO_TCP,
            &tcp_seg(gsport, port, sn, iss + 1, F_ACK | F_PSH, b"GET /"),
        ));
        let r = take(&q);
        let (_, ack, flags, _) = tcp_of(&r[0]);
        assert_eq!((flags, ack), (F_ACK, sn + 5), "données acquittées");
        let _ = pump(&mut s, &q, |_| {
            // Laisse le temps d'écrire vers l'hôte.
            std::thread::sleep(Duration::from_millis(20));
            true
        });
        let mut b = [0u8; 16];
        let n = peer.read(&mut b).unwrap();
        assert_eq!(&b[..n], b"GET /");
        // Réponse de l'hôte vers l'invité.
        peer.write_all(b"HTTP/1.0 200 OK").unwrap();
        let r = pump(&mut s, &q, |f| {
            f.iter().any(|x| tcp_of(x).3 == b"HTTP/1.0 200 OK")
        });
        let data = r.iter().find(|x| !tcp_of(x).3.is_empty()).unwrap();
        let (seq, _, _, d) = tcp_of(data);
        assert_eq!(seq, iss + 1);
        s.handle_guest_frame(&guest_ip(
            GUEST_IP,
            Ipv4Addr::LOCALHOST,
            PROTO_TCP,
            &tcp_seg(gsport, port, sn + 5, seq + d.len() as u32, F_ACK, &[]),
        ));
        // L'hôte ferme : FIN vers l'invité.
        drop(peer);
        let r = pump(&mut s, &q, |f| f.iter().any(|x| tcp_of(x).2 & F_FIN != 0));
        assert!(r.iter().any(|x| tcp_of(x).2 & F_FIN != 0));
    }

    #[test]
    fn tcp_connexion_refusee_donne_un_rst() {
        // Port fermé : on prend un port libre puis on le ferme.
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let (mut s, q) = new_slirp();
        s.handle_guest_frame(&guest_ip(
            GUEST_IP,
            Ipv4Addr::LOCALHOST,
            PROTO_TCP,
            &tcp_seg(50001, port, 7, 0, F_SYN, &[]),
        ));
        let r = pump(&mut s, &q, |f| !f.is_empty());
        let (_, ack, flags, _) = tcp_of(&r[0]);
        assert_ne!(flags & F_RST, 0);
        assert_eq!(ack, 8);
    }

    #[test]
    fn guestfwd_analyse() {
        let g = GuestFwd::parse("10.0.2.4:445=/usr/bin/smbd -l '/a b' -s c").unwrap();
        assert_eq!(
            (g.ip, g.port, g.command.as_str()),
            (
                Ipv4Addr::new(10, 0, 2, 4),
                445,
                "/usr/bin/smbd -l '/a b' -s c"
            )
        );
        assert!(GuestFwd::parse("10.0.2.4:445").is_err());
        assert!(GuestFwd::parse("10.0.2.4=cat").is_err());
        assert!(GuestFwd::parse("x:445=cat").is_err());
        assert!(GuestFwd::parse("10.0.2.4:445= ").is_err());
    }

    #[test]
    fn guestfwd_lance_la_commande_avec_le_flux() {
        let (mut s, q) = new_slirp();
        let smb = Ipv4Addr::new(10, 0, 2, 4);
        s.add_guestfwd(GuestFwd {
            ip: smb,
            port: 445,
            command: "/bin/cat".into(),
        });
        let (gsport, gisn) = (50100u16, 5000u32);
        s.handle_guest_frame(&guest_ip(
            GUEST_IP,
            smb,
            PROTO_TCP,
            &tcp_seg(gsport, 445, gisn, 0, F_SYN, &[]),
        ));
        let r = pump(&mut s, &q, |f| !f.is_empty());
        let (iss, ack, flags, _) = tcp_of(&r[0]);
        assert_eq!((flags, ack), (F_SYN | F_ACK, gisn + 1));
        let sn = gisn + 1;
        s.handle_guest_frame(&guest_ip(
            GUEST_IP,
            smb,
            PROTO_TCP,
            &tcp_seg(gsport, 445, sn, iss + 1, F_ACK | F_PSH, b"ping-smb"),
        ));
        // `cat` renvoie ce qu'il reçoit : l'écho revient à l'invité.
        let r = pump(&mut s, &q, |f| f.iter().any(|x| tcp_of(x).3 == b"ping-smb"));
        assert!(r.iter().any(|x| tcp_of(x).3 == b"ping-smb"));
    }

    /// Envoi volumineux de l'invité vers la commande (3 Mio) : tout doit arriver, dans l'ordre.
    #[test]
    fn guestfwd_envoi_volumineux() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("recu.bin");
        let (mut s, q) = new_slirp();
        let smb = Ipv4Addr::new(10, 0, 2, 4);
        s.add_guestfwd(GuestFwd {
            ip: smb,
            port: 445,
            command: format!("/bin/sh -c 'cat > {}'", file.display()),
        });
        let (gsport, gisn) = (50200u16, 9000u32);
        s.handle_guest_frame(&guest_ip(
            GUEST_IP,
            smb,
            PROTO_TCP,
            &tcp_seg(gsport, 445, gisn, 0, F_SYN, &[]),
        ));
        let r = pump(&mut s, &q, |f| !f.is_empty());
        let (iss, _, _, _) = tcp_of(&r[0]);
        let total = 3_000_000usize;
        let mut sent = 0usize;
        let mut seq = gisn + 1;
        let mut ack_in = iss + 1;
        let t = Instant::now();
        while sent < total && t.elapsed() < Duration::from_secs(20) {
            let n = 1400.min(total - sent);
            let data: Vec<u8> = (0..n).map(|i| ((sent + i) % 251) as u8).collect();
            s.handle_guest_frame(&guest_ip(
                GUEST_IP,
                smb,
                PROTO_TCP,
                &tcp_seg(gsport, 445, seq, ack_in, F_ACK, &data),
            ));
            for f in take(&q) {
                let (sq, a, fl, d) = tcp_of(&f);
                assert_eq!(fl & F_RST, 0, "pas de RST");
                if fl & F_ACK != 0 && d.is_empty() && a == seq + n as u32 {
                    ack_in = ack_in.max(sq);
                    seq += n as u32;
                    sent += n;
                }
            }
            s.poll_once(None, 0);
        }
        assert_eq!(sent, total, "tout est acquitté");
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end && std::fs::metadata(&file).map_or(0, |m| m.len()) < total as u64
        {
            s.poll_once(None, 10);
            let _ = take(&q);
        }
        let got = std::fs::read(&file).unwrap();
        assert_eq!(got.len(), total);
        assert!(got.iter().enumerate().all(|(i, b)| *b == (i % 251) as u8));
    }
}
