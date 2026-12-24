//! Redirections de ports du Mac vers les VM d'un réseau (étape 15b).
//!
//! Le Mac écoute sur `127.0.0.1:port` (ou `0.0.0.0` sur demande explicite). Une connexion TCP
//! acceptée devient, côté VM, une connexion **sortante de la passerelle** (adresse de la
//! passerelle, port éphémère) vers `cible:port` : le démon joue le client TCP (SYN, fenêtre,
//! retransmission, FIN) face à la pile de l'invité. UDP : un port éphémère par pair du Mac. Les
//! redirections ne sont à l'écoute que tant que la VM visée est connectée au réseau ; la cible est
//! résolue à chaque connexion (nom de VM par le bail, ou adresse), et une VM sans adresse voit la
//! connexion refusée avec un message clair dans l'état de la redirection.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::def::{FwdProto, PortForward};
use crate::nat::{F_ACK, F_FIN, F_PSH, F_RST, F_SYN};
use crate::pkt::*;
use crate::tcpsend::{initial_cwnd, set_keepalive, Resend, SendState, IDLE_ESTABLISHED, IDLE_HALF};

const MSS: usize = 1460;
const WINDOW: usize = 65535;
const BIG_WINDOW: usize = 1 << 20;
const WS_SHIFT: u8 = 4;
const SYN_RETRY: Duration = Duration::from_millis(500);
const SYN_TRIES: u32 = 10;
/// Connexions TCP simultanées, toutes redirections confondues.
const MAX_CONNS: usize = 4096;
const IDLE_UDP: Duration = Duration::from_secs(60);
const READ_BURST: usize = 32;
const MAX_OUT: usize = 512;
const EPH_FIRST: u16 = 40000;

/// Résolution d'une cible : adresse (bail ou IP fixe) et, si on la connaît, adresse MAC.
pub type Resolver<'a> = &'a mut dyn FnMut(&PortForward) -> Option<(Ipv4Addr, Option<Mac>)>;

/// État d'une redirection, tel que l'exposent le démon, `fvctl` et l'app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FwdStatus {
    pub forward: PortForward,
    /// Le Mac écoute sur ce port.
    pub active: bool,
    /// Adresse actuelle de la cible (si elle en a une).
    pub target_ip: Option<Ipv4Addr>,
    /// Explication lisible de l'état.
    pub message: String,
    /// Connexions TCP acceptées (ou pairs UDP) depuis l'activation.
    pub accepted: u64,
    pub active_conns: u32,
    /// Octets du Mac vers la VM, de la VM vers le Mac.
    pub bytes_in: u64,
    pub bytes_out: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum St {
    SynSent,
    Established,
}

struct Conn {
    sock: TcpStream,
    st: St,
    gip: Ipv4Addr,
    gmac: Option<Mac>,
    gport: u16,
    eph: u16,
    iss: u32,
    /// Émission vers la VM (même logique que le NAT), accessible directement.
    snd: SendState,
    rcv_nxt: u32,
    ws_offer: Option<u8>,
    cap: usize,
    host_wbuf: VecDeque<u8>,
    last_active: Instant,
    syn_tries: u32,
    guest_fin: bool,
    host_eof: bool,
    host_shut_wr: bool,
    /// Octets Mac -> VM et VM -> Mac.
    to_vm: u64,
    to_mac: u64,
}

impl std::ops::Deref for Conn {
    type Target = SendState;
    fn deref(&self) -> &SendState {
        &self.snd
    }
}

impl std::ops::DerefMut for Conn {
    fn deref_mut(&mut self) -> &mut SendState {
        &mut self.snd
    }
}

impl Conn {
    fn free(&self) -> usize {
        self.cap.saturating_sub(self.host_wbuf.len())
    }
    fn adv_window(&self) -> u16 {
        (self.free() >> self.ws_offer.unwrap_or(0)).min(65535) as u16
    }
}

struct Peer {
    addr: SocketAddr,
    eph: u16,
    gip: Ipv4Addr,
    gmac: Option<Mac>,
    last: Instant,
}

struct Item {
    spec: PortForward,
    tcp_l: Option<TcpListener>,
    udp_s: Option<UdpSocket>,
    error: Option<String>,
    last_refusal: Option<String>,
    conns: HashMap<u16, Conn>,
    peers: Vec<Peer>,
    accepted: u64,
    /// Octets des connexions déjà fermées.
    done_in: u64,
    done_out: u64,
}

impl Item {
    fn bound(&self) -> bool {
        self.tcp_l.is_some() || self.udp_s.is_some()
    }
}

/// Trames et état d'émission communs.
struct Tx {
    out: Vec<Vec<u8>>,
    id: u16,
    gw_ip: Ipv4Addr,
    gw_mac: Mac,
}

impl Tx {
    fn next_id(&mut self) -> u16 {
        self.id = self.id.wrapping_add(1);
        self.id
    }

    fn arp_request(&mut self, target: Ipv4Addr) {
        let mut f = Vec::with_capacity(42);
        f.extend_from_slice(&BROADCAST_MAC);
        f.extend_from_slice(&self.gw_mac);
        f.extend_from_slice(&ETH_ARP.to_be_bytes());
        f.extend_from_slice(&[0, 1, 8, 0, 6, 4, 0, 1]);
        f.extend_from_slice(&self.gw_mac);
        f.extend_from_slice(&self.gw_ip.octets());
        f.extend_from_slice(&[0; 6]);
        f.extend_from_slice(&target.octets());
        self.out.push(f);
    }

    #[allow(clippy::too_many_arguments)] // champs d'un segment TCP
    fn tcp(&mut self, c: &Conn, flags: u8, seq: u32, ack: u32, wnd: u16, opts: &[u8], data: &[u8]) {
        let Some(gmac) = c.gmac else { return };
        let hlen = 20 + opts.len();
        let mut s = vec![0u8; hlen];
        s[0..2].copy_from_slice(&c.eph.to_be_bytes());
        s[2..4].copy_from_slice(&c.gport.to_be_bytes());
        s[4..8].copy_from_slice(&seq.to_be_bytes());
        s[8..12].copy_from_slice(&ack.to_be_bytes());
        s[12] = ((hlen / 4) as u8) << 4;
        s[13] = flags;
        s[14..16].copy_from_slice(&wnd.to_be_bytes());
        s[20..].copy_from_slice(opts);
        s.extend_from_slice(data);
        let ck = l4_checksum(self.gw_ip, c.gip, PROTO_TCP, &s);
        s[16..18].copy_from_slice(&ck.to_be_bytes());
        let id = self.next_id();
        self.out.push(build_ip_frame(
            gmac,
            self.gw_mac,
            id,
            self.gw_ip,
            c.gip,
            PROTO_TCP,
            &s,
        ));
    }

    fn syn(&mut self, c: &Conn) {
        // MSS, NOP, échelle de fenêtre.
        let opts = [2, 4, (MSS >> 8) as u8, MSS as u8, 1, 3, 3, WS_SHIFT];
        self.tcp(c, F_SYN, c.iss, 0, 65535, &opts, &[]);
    }

    fn resend(&mut self, c: &Conn, r: &Resend) {
        for (i, d) in r.data.chunks(c.mss).enumerate() {
            let seq = r.start.wrapping_add((i * c.mss) as u32);
            self.tcp(c, F_ACK | F_PSH, seq, c.rcv_nxt, c.adv_window(), &[], d);
        }
    }

    fn ack(&mut self, c: &Conn) {
        self.tcp(c, F_ACK, c.snd_nxt, c.rcv_nxt, c.adv_window(), &[], &[]);
    }
}

#[derive(Debug)]
pub enum FTag {
    Listener(usize),
    Conn(usize, u16),
    Udp(usize),
}

pub struct Forwarder {
    items: Vec<Item>,
    tx: Tx,
    next_eph: u16,
    isn: u32,
    backlog: usize,
    /// Adresses MAC apprises (ARP, trames reçues).
    arp: HashMap<Ipv4Addr, Mac>,
    /// Durées d'inactivité (établie, à moitié fermée) et plafond (modifiables par les tests).
    idle: (Duration, Duration),
    max_conns: usize,
}

impl Default for Forwarder {
    fn default() -> Self {
        Self::new(Ipv4Addr::UNSPECIFIED, [0; 6])
    }
}

fn bind_error(proto: FwdProto, f: &PortForward, e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::AddrInUse => format!(
            "le port {} ({}) est déjà utilisé sur le Mac",
            f.port,
            proto.label()
        ),
        std::io::ErrorKind::PermissionDenied => format!(
            "le port {} ({}) exige des privilèges sur le Mac",
            f.port,
            proto.label()
        ),
        _ => format!("écoute sur {}:{} impossible : {e}", f.listen, f.port),
    }
}

/// Teste si le Mac peut ouvrir ce port (utilisé avant d'enregistrer une redirection).
pub fn test_bind(f: &PortForward) -> Result<(), String> {
    let a = SocketAddrV4::new(f.listen, f.port);
    match f.proto {
        FwdProto::Tcp => TcpListener::bind(a).map(|_| ()),
        FwdProto::Udp => UdpSocket::bind(a).map(|_| ()),
    }
    .map_err(|e| bind_error(f.proto, f, &e))
}

impl Forwarder {
    pub fn new(gw_ip: Ipv4Addr, gw_mac: Mac) -> Self {
        Self {
            items: Vec::new(),
            tx: Tx {
                out: Vec::new(),
                id: 0x4000,
                gw_ip,
                gw_mac,
            },
            next_eph: EPH_FIRST,
            isn: 0x2000_0000,
            backlog: 0,
            arp: HashMap::new(),
            idle: (IDLE_ESTABLISHED, IDLE_HALF),
            max_conns: MAX_CONNS,
        }
    }

    pub fn set_backlog(&mut self, n: usize) {
        self.backlog = n;
    }

    pub fn is_idle(&self) -> bool {
        self.items.iter().all(|i| !i.bound())
    }

    pub fn take_out(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.tx.out)
    }

    pub fn learn(&mut self, ip: Ipv4Addr, mac: Mac) {
        // Seules les adresses du réseau comptent : la table reste petite.
        let local = ip.octets()[..3] == self.tx.gw_ip.octets()[..3];
        if local && !self.items.is_empty() {
            self.arp.insert(ip, mac);
        }
    }

    /// Aligne les écoutes sur `specs` : `available(spec)` dit si la cible est connectée au réseau
    /// (sinon le port du Mac n'est pas ouvert).
    pub fn sync(&mut self, specs: &[PortForward], available: &dyn Fn(&PortForward) -> bool) {
        self.items.retain(|i| specs.contains(&i.spec));
        for s in specs {
            if !self.items.iter().any(|i| &i.spec == s) {
                self.items.push(Item {
                    spec: s.clone(),
                    tcp_l: None,
                    udp_s: None,
                    error: None,
                    last_refusal: None,
                    conns: HashMap::new(),
                    peers: Vec::new(),
                    accepted: 0,
                    done_in: 0,
                    done_out: 0,
                });
            }
        }
        for it in &mut self.items {
            if !available(&it.spec) {
                it.tcp_l = None;
                it.udp_s = None;
                it.conns.clear();
                it.peers.clear();
                it.error = None;
                continue;
            }
            if it.bound() {
                continue;
            }
            let a = SocketAddrV4::new(it.spec.listen, it.spec.port);
            let r: Result<(), std::io::Error> = match it.spec.proto {
                FwdProto::Tcp => TcpListener::bind(a).and_then(|l| {
                    l.set_nonblocking(true)?;
                    it.tcp_l = Some(l);
                    Ok(())
                }),
                FwdProto::Udp => UdpSocket::bind(a).and_then(|u| {
                    u.set_nonblocking(true)?;
                    it.udp_s = Some(u);
                    Ok(())
                }),
            };
            it.error = r.err().map(|e| bind_error(it.spec.proto, &it.spec, &e));
        }
    }

    pub fn status(
        &mut self,
        specs: &[PortForward],
        resolve: Resolver,
        connected: &dyn Fn(&PortForward) -> bool,
    ) -> Vec<FwdStatus> {
        specs
            .iter()
            .map(|s| {
                let it = self.items.iter().find(|i| &i.spec == s);
                let target = resolve(s);
                let target_ip = target.map(|t| t.0);
                let (active, accepted, conns, bin, bout, err, refusal) = match it {
                    Some(i) => (
                        i.bound(),
                        i.accepted,
                        (i.conns.len() + i.peers.len()) as u32,
                        i.done_in + i.conns.values().map(|c| c.to_vm).sum::<u64>(),
                        i.done_out + i.conns.values().map(|c| c.to_mac).sum::<u64>(),
                        i.error.clone(),
                        i.last_refusal.clone(),
                    ),
                    None => (false, 0, 0, 0, 0, None, None),
                };
                let message = if let Some(e) = err {
                    e
                } else if !active {
                    if connected(s) {
                        "en attente".to_string()
                    } else if s.target_ip().is_some() {
                        "inactive : aucune VM connectée à ce réseau".to_string()
                    } else {
                        format!("inactive : la VM « {} » n'est pas démarrée", s.target)
                    }
                } else if target_ip.is_none() {
                    format!(
                        "à l'écoute, mais la VM « {} » n'a pas encore d'adresse (bail DHCP en attente) : connexions refusées",
                        s.target
                    )
                } else if let Some(r) = refusal {
                    format!("active ; dernier refus : {r}")
                } else {
                    "active".to_string()
                };
                FwdStatus {
                    forward: s.clone(),
                    active,
                    target_ip,
                    message,
                    accepted,
                    active_conns: conns,
                    bytes_in: bin,
                    bytes_out: bout,
                }
            })
            .collect()
    }

    fn new_eph(&mut self) -> u16 {
        loop {
            let p = self.next_eph;
            self.next_eph = if p >= 65000 { EPH_FIRST } else { p + 1 };
            let used = self
                .items
                .iter()
                .any(|i| i.conns.contains_key(&p) || i.peers.iter().any(|x| x.eph == p));
            if !used {
                return p;
            }
        }
    }

    // -- Boucle d'événements ------------------------------------------------------------------

    pub fn poll_fds(&self, fds: &mut Vec<libc::pollfd>) -> Vec<FTag> {
        let mut tags = Vec::new();
        let room = self.tx.out.len() + self.backlog < MAX_OUT;
        for (n, it) in self.items.iter().enumerate() {
            let mut add = |fd: i32, ev: i16, t: FTag| {
                fds.push(libc::pollfd {
                    fd,
                    events: ev,
                    revents: 0,
                });
                tags.push(t);
            };
            if let Some(l) = &it.tcp_l {
                add(l.as_raw_fd(), libc::POLLIN, FTag::Listener(n));
            }
            if let (Some(u), true) = (&it.udp_s, room) {
                add(u.as_raw_fd(), libc::POLLIN, FTag::Udp(n));
            }
            for (k, c) in &it.conns {
                let mut ev = 0;
                if c.st == St::Established {
                    if room && !c.host_eof && c.in_flight() < c.send_limit() {
                        ev |= libc::POLLIN;
                    }
                    if !c.host_wbuf.is_empty() {
                        ev |= libc::POLLOUT;
                    }
                }
                if ev != 0 {
                    add(c.sock.as_raw_fd(), ev, FTag::Conn(n, *k));
                }
            }
        }
        tags
    }

    pub fn handle_events(&mut self, fds: &[libc::pollfd], tags: Vec<FTag>, resolve: Resolver) {
        for (fd, tag) in fds.iter().zip(tags) {
            if fd.revents == 0 {
                continue;
            }
            match tag {
                FTag::Listener(n) => self.accept(n, resolve),
                FTag::Udp(n) => self.udp_event(n, resolve),
                FTag::Conn(n, k) => self.conn_event(n, k, fd.revents),
            }
        }
        self.timers();
    }

    fn mac_for(&self, ip: Ipv4Addr, hint: Option<Mac>) -> Option<Mac> {
        hint.or_else(|| self.arp.get(&ip).copied())
    }

    fn refuse(&mut self, n: usize, why: String) {
        if let Some(it) = self.items.get_mut(n) {
            it.last_refusal = Some(why);
        }
    }

    fn accept(&mut self, n: usize, resolve: Resolver) {
        for _ in 0..16 {
            let Some(l) = self.items.get(n).and_then(|i| i.tcp_l.as_ref()) else {
                return;
            };
            let sock = match l.accept() {
                Ok((s, _)) => s,
                Err(_) => return,
            };
            let spec = self.items[n].spec.clone();
            let Some((gip, mac)) = resolve(&spec) else {
                self.refuse(
                    n,
                    format!("la VM « {} » n'a pas encore d'adresse", spec.target),
                );
                continue; // `sock` est fermé : connexion refusée
            };
            if sock.set_nonblocking(true).is_err() || !self.make_room() {
                continue;
            }
            set_keepalive(sock.as_raw_fd());
            let _ = sock.set_nodelay(true);
            let gmac = self.mac_for(gip, mac);
            let eph = self.new_eph();
            self.isn = self.isn.wrapping_add(0x0001_0007);
            let now = Instant::now();
            let c = Conn {
                sock,
                st: St::SynSent,
                gip,
                gmac,
                gport: spec.target_port,
                eph,
                iss: self.isn,
                snd: SendState::new(self.isn, self.isn.wrapping_add(1), 536, now),
                rcv_nxt: 0,
                ws_offer: Some(WS_SHIFT),
                cap: BIG_WINDOW,
                host_wbuf: VecDeque::new(),
                last_active: now,
                syn_tries: 1,
                guest_fin: false,
                host_eof: false,
                host_shut_wr: false,
                to_vm: 0,
                to_mac: 0,
            };
            if c.gmac.is_some() {
                self.tx.syn(&c);
            } else {
                self.tx.arp_request(gip);
            }
            let it = &mut self.items[n];
            it.accepted += 1;
            it.last_refusal = None;
            it.conns.insert(eph, c);
        }
    }

    /// Au plafond, la connexion inactive depuis le plus longtemps (plus de la durée « à moitié
    /// fermée ») est coupée pour faire place.
    fn make_room(&mut self) -> bool {
        if self.items.iter().map(|i| i.conns.len()).sum::<usize>() < self.max_conns {
            return true;
        }
        let now = Instant::now();
        let victim = self
            .items
            .iter()
            .enumerate()
            .flat_map(|(n, i)| i.conns.iter().map(move |(k, c)| (n, *k, c.last_active)))
            .filter(|(_, _, t)| now.duration_since(*t) > self.idle.1)
            .min_by_key(|(_, _, t)| *t);
        match victim {
            Some((n, k, _)) => {
                self.reset(n, k);
                true
            }
            None => false,
        }
    }

    fn udp_event(&mut self, n: usize, resolve: Resolver) {
        let mut buf = vec![0u8; 65535];
        for _ in 0..64 {
            let Some(it) = self.items.get_mut(n) else {
                return;
            };
            let Some(s) = &it.udp_s else { return };
            let (len, from) = match s.recv_from(&mut buf) {
                Ok(x) => x,
                Err(_) => return,
            };
            let spec = it.spec.clone();
            let Some((gip, mac)) = resolve(&spec) else {
                self.refuse(
                    n,
                    format!("la VM « {} » n'a pas encore d'adresse", spec.target),
                );
                continue;
            };
            if len > 1472 {
                continue;
            }
            let gmac = self.mac_for(gip, mac);
            let new_eph = self.new_eph();
            let it = &mut self.items[n];
            let idx = match it.peers.iter().position(|p| p.addr == from) {
                Some(i) => i,
                None => {
                    it.accepted += 1;
                    it.peers.push(Peer {
                        addr: from,
                        eph: new_eph,
                        gip,
                        gmac,
                        last: Instant::now(),
                    });
                    it.peers.len() - 1
                }
            };
            let p = &mut it.peers[idx];
            p.last = Instant::now();
            p.gip = gip;
            p.gmac = gmac;
            let (eph, gmac) = (p.eph, p.gmac);
            it.done_in += len as u64;
            match gmac {
                Some(m) => {
                    let udp = build_udp(self.tx.gw_ip, gip, eph, spec.target_port, &buf[..len]);
                    let id = self.tx.next_id();
                    let f =
                        build_ip_frame(m, self.tx.gw_mac, id, self.tx.gw_ip, gip, PROTO_UDP, &udp);
                    self.tx.out.push(f);
                }
                None => self.tx.arp_request(gip),
            }
        }
    }

    // -- Trames de l'invité -------------------------------------------------------------------

    /// Trame IPv4 adressée à la passerelle : `true` si elle appartient à une redirection.
    pub fn handle_guest_ip(&mut self, src_mac: Mac, ip: &Ip) -> bool {
        if self.items.is_empty() || ip.dst != self.tx.gw_ip {
            return false;
        }
        self.learn(ip.src, src_mac);
        match ip.proto {
            PROTO_TCP => self.guest_tcp(src_mac, ip),
            PROTO_UDP => self.guest_udp(ip),
            _ => false,
        }
    }

    fn guest_udp(&mut self, ip: &Ip) -> bool {
        let u = ip.payload;
        if u.len() < 8 {
            return false;
        }
        let (sport, dport) = (be16(u, 0), be16(u, 2));
        let len = usize::from(be16(u, 4)).clamp(8, u.len());
        for it in &mut self.items {
            let Some(p) = it.peers.iter_mut().find(|p| p.eph == dport) else {
                continue;
            };
            if p.gip != ip.src || sport != it.spec.target_port {
                return false;
            }
            p.last = Instant::now();
            if let Some(s) = &it.udp_s {
                let _ = s.send_to(&u[8..len], p.addr);
                it.done_out += (len - 8) as u64;
            }
            return true;
        }
        false
    }

    fn guest_tcp(&mut self, src_mac: Mac, ip: &Ip) -> bool {
        let t = ip.payload;
        if t.len() < 20 {
            return false;
        }
        let doff = usize::from(t[12] >> 4) * 4;
        if doff < 20 || t.len() < doff {
            return false;
        }
        let (sport, dport) = (be16(t, 0), be16(t, 2));
        let (seq, ack, flags, wnd) = (be32(t, 4), be32(t, 8), t[13], u32::from(be16(t, 14)));
        let payload = &t[doff..];
        let Some(n) = self.items.iter().position(|i| i.conns.contains_key(&dport)) else {
            return false;
        };
        let it = &mut self.items[n];
        let Some(c) = it.conns.get_mut(&dport) else {
            return false;
        };
        if c.gip != ip.src || c.gport != sport {
            return false;
        }
        c.gmac = Some(src_mac);
        c.last_active = Instant::now();
        if flags & F_RST != 0 {
            if let Some(c) = it.conns.remove(&dport) {
                it.done_in += c.to_vm;
                it.done_out += c.to_mac;
            }
            return true;
        }
        if c.st == St::SynSent {
            if flags & (F_SYN | F_ACK) == (F_SYN | F_ACK) && ack == c.iss.wrapping_add(1) {
                // Options du SYN-ACK : MSS et échelle de fenêtre de l'invité.
                let mut mss = 536usize;
                let mut ws: Option<u8> = None;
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
                            if k == 3 && l == 3 && i + 3 <= doff {
                                ws = Some(t[i + 2].min(14));
                            }
                            i += l;
                        }
                    }
                }
                c.mss = mss.clamp(100, MSS);
                c.cwnd = initial_cwnd(c.mss);
                c.snd_shift = ws.unwrap_or(0);
                if ws.is_none() {
                    c.ws_offer = None;
                    c.cap = WINDOW;
                }
                c.rcv_nxt = seq.wrapping_add(1);
                c.snd_una = ack;
                c.snd_nxt = ack;
                c.guest_wnd = wnd;
                c.st = St::Established;
                c.last_tx = Instant::now();
                let c = &*c;
                self.tx.ack(c);
            } else if flags & F_ACK != 0 && flags & F_SYN == 0 {
                // Port fermé côté invité (RST sans SYN) géré plus haut ; ACK intempestif : RST.
                self.tx.tcp(c, F_RST, ack, 0, 0, &[], &[]);
            }
            return true;
        }
        if flags & F_ACK != 0 {
            if let Some(r) = c.snd.on_ack(ack, wnd, payload.is_empty(), flags) {
                self.tx.resend(c, &r);
            }
        }
        let mut reply = false;
        if flags & F_SYN != 0 {
            // SYN-ACK retransmis : on réacquitte.
            reply = true;
        }
        let mut data = payload;
        let mut s = seq;
        if !data.is_empty() || flags & F_FIN != 0 {
            let skip = seq_diff(c.rcv_nxt, s);
            if skip > 0 {
                let skip = (skip as usize).min(data.len());
                data = &data[skip..];
                s = s.wrapping_add(skip as u32);
            }
            if s == c.rcv_nxt {
                let take = data.len().min(c.free());
                c.host_wbuf.extend(&data[..take]);
                c.to_mac += take as u64;
                c.rcv_nxt = c.rcv_nxt.wrapping_add(take as u32);
                if take == data.len() && flags & F_FIN != 0 && !c.guest_fin {
                    c.guest_fin = true;
                    c.rcv_nxt = c.rcv_nxt.wrapping_add(1);
                }
            }
            reply = true;
        }
        if reply {
            while !c.host_wbuf.is_empty() {
                let (a, _) = c.host_wbuf.as_slices();
                match c.sock.write(a) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => {
                        c.host_wbuf.drain(..k);
                    }
                }
            }
            let c = &*c;
            self.tx.ack(c);
        }
        true
    }

    fn conn_event(&mut self, n: usize, key: u16, revents: i16) {
        let Some(it) = self.items.get_mut(n) else {
            return;
        };
        let Some(c) = it.conns.get_mut(&key) else {
            return;
        };
        if c.st != St::Established {
            return;
        }
        if revents & libc::POLLOUT != 0 {
            let before = c.free();
            while !c.host_wbuf.is_empty() {
                let (a, _) = c.host_wbuf.as_slices();
                match c.sock.write(a) {
                    Ok(0) => break,
                    Ok(k) => {
                        c.host_wbuf.drain(..k);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        self.reset(n, key);
                        return;
                    }
                }
            }
            if before < 2 * c.mss && c.free() >= before + c.mss {
                let c = &*c;
                self.tx.ack(c);
                return;
            }
        }
        if revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 && !c.host_eof {
            for _ in 0..READ_BURST {
                let Some(c) = self.items[n].conns.get_mut(&key) else {
                    return;
                };
                let room = c.room();
                if room == 0 {
                    break;
                }
                let mut buf = vec![0u8; room];
                match c.sock.read(&mut buf) {
                    Ok(0) => {
                        c.host_eof = true;
                        break;
                    }
                    Ok(k) => {
                        c.last_active = Instant::now();
                        let seq = c.record_sent(&buf[..k]);
                        c.to_vm += k as u64;
                        let c = &*c;
                        self.tx.tcp(
                            c,
                            F_ACK | F_PSH,
                            seq,
                            c.rcv_nxt,
                            c.adv_window(),
                            &[],
                            &buf[..k],
                        );
                        if self.tx.out.len() + self.backlog >= MAX_OUT {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        self.reset(n, key);
                        return;
                    }
                }
            }
        }
    }

    fn reset(&mut self, n: usize, key: u16) {
        let it = &mut self.items[n];
        if let Some(c) = it.conns.remove(&key) {
            it.done_in += c.to_vm;
            it.done_out += c.to_mac;
            self.tx
                .tcp(&c, F_RST | F_ACK, c.snd_nxt, c.rcv_nxt, 0, &[], &[]);
        }
    }

    /// Prochaine échéance (SYN, retransmission, fin à envoyer), pour la boucle d'événements.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.items
            .iter()
            .flat_map(|i| i.conns.values())
            .filter_map(|c| match c.st {
                St::SynSent => Some(c.last_tx + SYN_RETRY),
                St::Established if c.host_eof && !c.fin_sent => Some(Instant::now()),
                St::Established => c.rto_deadline(),
            })
            .min()
    }

    /// Retransmissions, fins de vie.
    pub fn timers(&mut self) {
        let now = Instant::now();
        for n in 0..self.items.len() {
            let keys: Vec<u16> = self.items[n].conns.keys().copied().collect();
            for k in keys {
                let it = &mut self.items[n];
                let Some(c) = it.conns.get_mut(&k) else {
                    continue;
                };
                if c.guest_fin && c.host_wbuf.is_empty() && !c.host_shut_wr {
                    c.host_shut_wr = true;
                    let _ = c.sock.shutdown(std::net::Shutdown::Write);
                }
                let mut remove = false;
                match c.st {
                    St::SynSent => {
                        if now.duration_since(c.last_tx) >= SYN_RETRY {
                            if c.syn_tries >= SYN_TRIES {
                                remove = true;
                            } else {
                                c.syn_tries += 1;
                                c.last_tx = now;
                                if c.gmac.is_none() {
                                    if let Some(m) = self.arp.get(&c.gip) {
                                        c.gmac = Some(*m);
                                    }
                                }
                                if c.gmac.is_some() {
                                    let c = &*c;
                                    self.tx.syn(c);
                                } else {
                                    let ip = c.gip;
                                    self.tx.arp_request(ip);
                                }
                            }
                        }
                    }
                    St::Established => {
                        if c.host_eof && !c.fin_sent {
                            c.fin_sent = true;
                            let seq = c.snd_nxt;
                            c.snd_nxt = c.snd_nxt.wrapping_add(1);
                            c.last_tx = now;
                            let c = &*c;
                            self.tx
                                .tcp(c, F_FIN | F_ACK, seq, c.rcv_nxt, c.adv_window(), &[], &[]);
                            continue;
                        }
                        if c.rto_due(now) {
                            if let Some(r) = c.snd.on_timeout(now) {
                                let c = &*c;
                                self.tx.resend(c, &r);
                            } else if c.fin_sent && !c.fin_acked {
                                c.last_tx = now;
                                let c = &*c;
                                self.tx.tcp(
                                    c,
                                    F_FIN | F_ACK,
                                    c.snd_nxt.wrapping_sub(1),
                                    c.rcv_nxt,
                                    c.adv_window(),
                                    &[],
                                    &[],
                                );
                            }
                        }
                        let limit = if c.guest_fin || c.host_eof {
                            self.idle.1
                        } else {
                            self.idle.0
                        };
                        if c.guest_fin && c.fin_acked {
                            remove = true;
                        } else if now.duration_since(c.last_active) > limit {
                            // RST : la VM doit savoir que la connexion n'existe plus.
                            self.reset(n, k);
                            continue;
                        }
                    }
                }
                if remove {
                    let it = &mut self.items[n];
                    if let Some(c) = it.conns.remove(&k) {
                        it.done_in += c.to_vm;
                        it.done_out += c.to_mac;
                    }
                }
            }
            self.items[n]
                .peers
                .retain(|p| now.duration_since(p.last) < IDLE_UDP);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{tcp_of, tcp_seg};

    const GW_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
    const GW_MAC: Mac = [0x52, 0x55, 10, 0, 2, 2];
    const VM_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 101);
    const VM_MAC: Mac = [0x52, 0x54, 0, 0, 0, 7];

    /// Les essais choisissent un port libre puis le relient : sérialisés pour qu'un essai parallèle
    /// ne reprenne pas le port entre les deux.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static L: std::sync::Mutex<()> = std::sync::Mutex::new(());
        L.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    /// Une itération de la boucle d'événements (poll court).
    fn step(f: &mut Forwarder, res: Resolver) {
        let mut fds = Vec::new();
        let tags = f.poll_fds(&mut fds);
        // SAFETY: tableau de pollfd valide.
        unsafe {
            libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 20);
        }
        f.handle_events(&fds, tags, res);
    }

    /// Redirection active et son port. Un autre essai peut prendre le port choisi : on en change.
    fn setup(proto: FwdProto) -> (Forwarder, u16) {
        for _ in 0..20 {
            let port = free_port();
            let rules = [PortForward::new(proto, port, "vm", 80)];
            let mut f = Forwarder::new(GW_IP, GW_MAC);
            f.sync(&rules, &|_| true);
            if f.status(&rules, &mut |_: &PortForward| None, &|_| true)[0].active {
                return (f, port);
            }
        }
        panic!("aucun port libre");
    }

    fn guest_frame(proto: u8, sport: u16, dport: u16, l4: &[u8]) -> Vec<u8> {
        let _ = (sport, dport);
        build_ip_frame(GW_MAC, VM_MAC, 9, VM_IP, GW_IP, proto, l4)
    }

    #[test]
    fn tcp_du_mac_vers_la_vm_et_retour() {
        let _serial = serial();
        let (mut f, port) = setup(FwdProto::Tcp);
        let mut res = |_: &PortForward| Some((VM_IP, Some(VM_MAC)));
        let mut mac_side = TcpStream::connect(("127.0.0.1", port)).unwrap();
        mac_side.set_nonblocking(true).unwrap();
        // La passerelle ouvre la connexion vers la VM : SYN.
        let mut syn = None;
        for _ in 0..500 {
            step(&mut f, &mut res);
            if let Some(s) = f.take_out().into_iter().next() {
                syn = Some(s);
                break;
            }
        }
        let syn = syn.expect("SYN");
        let (iseq, _, fl, _) = tcp_of(&syn);
        assert_eq!(fl, F_SYN);
        assert_eq!(&syn[0..6], &VM_MAC);
        let ip = parse_ip(&syn).unwrap();
        assert_eq!((ip.src, ip.dst), (GW_IP, VM_IP));
        let eph = be16(ip.payload, 0);
        assert_eq!(be16(ip.payload, 2), 80);
        // SYN-ACK de la VM (sans option) puis ACK de la passerelle.
        let synack = tcp_seg(80, eph, 5000, iseq + 1, F_SYN | F_ACK, &[]);
        let fr = guest_frame(PROTO_TCP, 80, eph, &synack);
        assert!(f.handle_guest_ip(VM_MAC, &parse_ip(&fr).unwrap()));
        let out = f.take_out();
        assert_eq!(tcp_of(&out[0]).2, F_ACK);
        // Données du Mac -> VM.
        mac_side.write_all(b"bonjour VM").unwrap();
        let mut got = Vec::new();
        for _ in 0..500 {
            step(&mut f, &mut res);
            for o in f.take_out() {
                let (_, _, _, d) = tcp_of(&o);
                got.extend(d);
            }
            if got.len() >= 10 {
                break;
            }
        }
        assert_eq!(got, b"bonjour VM");
        // Données VM -> Mac, acquittement des nôtres.
        let reply = tcp_seg(80, eph, 5001, iseq + 1 + 10, F_ACK | F_PSH, b"salut Mac");
        let fr = guest_frame(PROTO_TCP, 80, eph, &reply);
        assert!(f.handle_guest_ip(VM_MAC, &parse_ip(&fr).unwrap()));
        let mut back = Vec::new();
        for _ in 0..500 {
            step(&mut f, &mut res);
            let mut b = [0u8; 64];
            if let Ok(n) = mac_side.read(&mut b) {
                back.extend_from_slice(&b[..n]);
            }
            if back.len() >= 9 {
                break;
            }
        }
        assert_eq!(back, b"salut Mac");
        let st = f.status(
            &[PortForward::new(FwdProto::Tcp, port, "vm", 80)],
            &mut res,
            &|_| true,
        );
        assert_eq!(
            (st[0].accepted, st[0].bytes_in, st[0].bytes_out),
            (1, 10, 9)
        );
        assert!(st[0].active && st[0].message == "active");
        // RST de la VM : la connexion disparaît.
        let rst = tcp_seg(80, eph, 5010, 0, F_RST, &[]);
        let fr = guest_frame(PROTO_TCP, 80, eph, &rst);
        assert!(f.handle_guest_ip(VM_MAC, &parse_ip(&fr).unwrap()));
        assert_eq!(
            f.status(
                &[PortForward::new(FwdProto::Tcp, port, "vm", 80)],
                &mut res,
                &|_| true
            )[0]
            .active_conns,
            0
        );
        // Une trame qui ne concerne pas une redirection n'est pas consommée.
        let other = tcp_seg(80, 12345, 1, 1, F_ACK, &[]);
        let fr = guest_frame(PROTO_TCP, 80, 12345, &other);
        assert!(!f.handle_guest_ip(VM_MAC, &parse_ip(&fr).unwrap()));
    }

    #[test]
    fn vm_sans_adresse_connexion_refusee_avec_message() {
        let _serial = serial();
        let (mut f, port) = setup(FwdProto::Tcp);
        let mut res = |_: &PortForward| None;
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        for _ in 0..5 {
            step(&mut f, &mut res);
        }
        // Fermée par le démon.
        let mut b = [0u8; 4];
        c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert!(matches!(c.read(&mut b), Ok(0) | Err(_)));
        let st = f.status(
            &[PortForward::new(FwdProto::Tcp, port, "vm", 80)],
            &mut res,
            &|_| true,
        );
        assert!(st[0].active);
        assert!(
            st[0].message.contains("pas encore d'adresse"),
            "{}",
            st[0].message
        );
        assert!(f.take_out().is_empty());
    }

    #[test]
    fn udp_aller_retour_et_inactif_sans_la_vm() {
        let _serial = serial();
        let (mut f, port) = setup(FwdProto::Udp);
        let mut res = |_: &PortForward| Some((VM_IP, Some(VM_MAC)));
        let c = UdpSocket::bind("127.0.0.1:0").unwrap();
        c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        c.send_to(b"ping", ("127.0.0.1", port)).unwrap();
        let mut frame = None;
        for _ in 0..500 {
            step(&mut f, &mut res);
            if let Some(x) = f.take_out().into_iter().next() {
                frame = Some(x);
                break;
            }
        }
        let frame = frame.expect("datagramme vers la VM");
        let ip = parse_ip(&frame).unwrap();
        let (sport, dport, data) = parse_udp(&ip).unwrap();
        assert_eq!((dport, data), (80, &b"ping"[..]));
        assert_eq!((ip.src, ip.dst), (GW_IP, VM_IP));
        // Réponse de la VM.
        let udp = build_udp(VM_IP, GW_IP, 80, sport, b"pong");
        let fr = build_ip_frame(GW_MAC, VM_MAC, 3, VM_IP, GW_IP, PROTO_UDP, &udp);
        assert!(f.handle_guest_ip(VM_MAC, &parse_ip(&fr).unwrap()));
        let mut b = [0u8; 16];
        let (n, from) = c.recv_from(&mut b).unwrap();
        assert_eq!((&b[..n], from.port()), (&b"pong"[..], port));
        // VM déconnectée : le port du Mac est refermé.
        f.sync(&[PortForward::new(FwdProto::Udp, port, "vm", 80)], &|_| {
            false
        });
        assert!(f.is_idle());
        // Port éphémère : un autre programme du Mac peut le prendre un instant, d'où les nouvelles tentatives.
        let libre = (0..50).any(|i| {
            std::thread::sleep(Duration::from_millis(if i == 0 { 0 } else { 40 }));
            UdpSocket::bind(("127.0.0.1", port)).is_ok()
        });
        assert!(libre, "port {port} encore pris");
    }

    #[test]
    fn conflit_de_port_detecte() {
        let _serial = serial();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let spec = PortForward::new(FwdProto::Tcp, port, "vm", 80);
        let e = test_bind(&spec).unwrap_err();
        assert!(e.contains("déjà utilisé"), "{e}");
        let mut f = Forwarder::new(GW_IP, GW_MAC);
        f.sync(std::slice::from_ref(&spec), &|_| true);
        let mut res = |_: &PortForward| None;
        let st = f.status(std::slice::from_ref(&spec), &mut res, &|_| true);
        assert!(!st[0].active && st[0].message.contains("déjà utilisé"));
        drop(l);
        // Libéré : la synchronisation suivante réussit. Un autre processus de test lancé en
        // parallèle peut reprendre ce port éphémère entre-temps : seul ce cas est toléré.
        let mut ok = false;
        for _ in 0..20 {
            f.sync(std::slice::from_ref(&spec), &|_| true);
            if f.status(std::slice::from_ref(&spec), &mut res, &|_| true)[0].active {
                ok = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            ok || test_bind(&spec).is_err(),
            "port libre mais redirection inactive"
        );
    }

    #[test]
    fn arp_demande_quand_la_mac_est_inconnue() {
        let _serial = serial();
        let (mut f, port) = setup(FwdProto::Tcp);
        let mut res = |_: &PortForward| Some((VM_IP, None));
        let _c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut arp = None;
        for _ in 0..500 {
            step(&mut f, &mut res);
            if let Some(x) = f.take_out().into_iter().next() {
                arp = Some(x);
                break;
            }
        }
        let a = arp.expect("requête ARP");
        assert_eq!(be16(&a, 12), ETH_ARP);
        assert_eq!(&a[38..42], &VM_IP.octets());
        // La MAC est apprise : le SYN part à la prochaine échéance.
        f.learn(VM_IP, VM_MAC);
        let mut syn = None;
        for _ in 0..100 {
            step(&mut f, &mut res);
            if let Some(x) = f.take_out().into_iter().find(|x| be16(x, 12) == ETH_IP) {
                syn = Some(x);
                break;
            }
        }
        assert_eq!(&syn.expect("SYN")[0..6], &VM_MAC);
    }

    #[test]
    fn retransmission_rapide_et_expiration_avec_rst() {
        let _serial = serial();
        let (mut f, port) = setup(FwdProto::Tcp);
        let mut res = |_: &PortForward| Some((VM_IP, Some(VM_MAC)));
        let mut mac_side = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut syn = None;
        for _ in 0..500 {
            step(&mut f, &mut res);
            if let Some(s) = f.take_out().into_iter().next() {
                syn = Some(s);
                break;
            }
        }
        let syn = syn.expect("SYN");
        let iseq = tcp_of(&syn).0;
        let eph = be16(parse_ip(&syn).unwrap().payload, 0);
        let send = |f: &mut Forwarder, ack: u32, flags: u8| {
            let seg = tcp_seg(
                80,
                eph,
                if flags & F_SYN != 0 { 5000 } else { 5001 },
                ack,
                flags,
                &[],
            );
            let fr = guest_frame(PROTO_TCP, 80, eph, &seg);
            assert!(f.handle_guest_ip(VM_MAC, &parse_ip(&fr).unwrap()));
        };
        send(&mut f, iseq + 1, F_SYN | F_ACK);
        f.take_out();
        mac_side.write_all(&[7u8; 100]).unwrap();
        for _ in 0..500 {
            step(&mut f, &mut res);
            if f.take_out().iter().any(|o| !tcp_of(o).3.is_empty()) {
                break;
            }
        }
        // Le premier ACK à fenêtre identique compte : trois doublons renvoient le segment.
        for _ in 0..3 {
            send(&mut f, iseq + 1, F_ACK);
        }
        let out = f.take_out();
        assert!(
            out.iter().any(|o| tcp_of(o).3 == [7u8; 100]),
            "retransmission rapide"
        );
        send(&mut f, iseq + 101, F_ACK);
        f.idle.0 = Duration::ZERO;
        std::thread::sleep(Duration::from_millis(2));
        f.timers();
        assert!(f.take_out().iter().any(|o| tcp_of(o).2 & F_RST != 0));
        assert!(f.items[0].conns.is_empty());
    }
}
