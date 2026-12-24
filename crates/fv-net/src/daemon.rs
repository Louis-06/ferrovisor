//! Cœur du démon `fv-netd` : un fil de données par réseau (commutateur + passerelle), un socket
//! `SOCK_DGRAM` Unix par carte (une trame Ethernet par datagramme), un socket de contrôle JSON.
//! Sans privilège ; un par utilisateur (`FV_HOME`) ; quitte quand plus aucune carte n'est
//! connectée depuis quelques secondes.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::Ipv4Addr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::capfilter::Filter;
use crate::capture::{CaptureHub, Dir as CapDir, Ev, Verdict};
use crate::def::{NetworkDef, NetworkStore};
use crate::dhcp::Lease;
use crate::egress::Egress;
use crate::egress::{EgressConfig, Secret};
use crate::firewall::{Direction, Firewall, FirewallConfig};
use crate::gateway::Gateway;
use crate::nat::{host_resolver, GuestFwd};
use crate::pkt::{be16, eth_src, ip4, mac_to_string, parse_ip, parse_mac, Mac, ETH_ARP};
use crate::proto::*;
use crate::shaping::ShapeConfig;
use crate::shaping::{Fate, Lane, Shaper};
use crate::switch::{Node, PortId, Switch, MAX_MACS_UPLINK};
use crate::tunnel::{CardView, TunnelHub};
use crate::uplink::{HelperUplinks, Uplink, UplinkProvider, UplinkSpec, UplinkStatus};

/// Délai sans carte avant l'arrêt du démon.
pub const IDLE_EXIT: Duration = Duration::from_secs(5);
/// Délai de grâce après l'attache avant de surveiller le pid du moteur.
const ATTACH_GRACE: Duration = Duration::from_secs(60);
const SOCK_BUF: libc::c_int = 4 * 1024 * 1024;

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn log(msg: &str) {
    eprintln!("[fv-netd {}] {msg}", unix_now());
}

/// Journal du démon, pour les autres modules (supervision des tunnels).
pub fn log_msg(msg: &str) {
    log(msg);
}

fn set_buf(fd: i32) {
    for opt in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
        // SAFETY: option entière sur un descripteur valide.
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                opt,
                (&SOCK_BUF as *const libc::c_int).cast(),
                4,
            );
        }
    }
}

struct Card {
    req: AttachReq,
    mac: Mac,
    sock: UnixDatagram,
    connected: bool,
    /// Trames que le socket de la carte n'a pas pu prendre (tampon plein) : renvoyées dès qu'il
    /// redevient inscriptible, plutôt que perdues.
    pending: std::collections::VecDeque<Vec<u8>>,
    retry: Retry,
    attached: Instant,
    rx_frames: u64,
    tx_frames: u64,
    rx_bytes: u64,
    tx_bytes: u64,
    dropped: u64,
    fw: Firewall,
    link_up: bool,
    drops_link: u64,
    /// Débits : dernier échantillon (instant, octets reçus de la VM, octets envoyés à la VM).
    sample: (Instant, u64, u64),
    out_bps: u64,
    in_bps: u64,
    history: std::collections::VecDeque<RatePoint>,
    /// Lien dégradé (étape 15d) : `None` quand rien n'est réglé (coût nul).
    shaper: Option<Box<Shaper>>,
    /// Sortie imposée (étape 15d), partagée avec le NAT du réseau.
    egress: Option<Arc<Egress>>,
    /// Dernière adresse IPv4 vue en source des trames ARP/IPv4 de la carte (réseaux sans bail :
    /// pont, hôte seul ; secours ailleurs).
    learned_ip: Option<Ipv4Addr>,
}

/// Points de la courbe de débit conservés (une seconde chacun).
const HISTORY: usize = 60;

/// Tampon du destinataire plein : `EAGAIN`, ou `ENOBUFS` sur macOS quand le moteur (dont on
/// ne règle pas le tampon de réception) n'a pas encore lu. On réessaie au tour suivant.
fn full_buffer(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::WouldBlock || e.raw_os_error() == Some(libc::ENOBUFS)
}

/// Trames en attente au plus par carte (au-delà : perte, comme un commutateur saturé).
const MAX_PENDING: usize = 4096;
/// Nouvel essai d'une carte dont le tampon est plein : d'abord très vite (transfert en cours),
/// puis de plus en plus rarement (VM en pause ou sans pilote) pour ne pas brûler un cœur.
const RETRY_MIN: Duration = Duration::from_micros(40);
const RETRY_MAX: Duration = Duration::from_millis(20);
/// Au-delà, la carte est tenue pour bloquée : ses trames ne freinent plus les autres.
const STALLED: Duration = RETRY_MAX;
/// Attente la plus longue du fil de données (expirations grossières).
const MAX_WAIT: Duration = Duration::from_secs(1);
/// Démon gardé au plus ce temps tant qu'une capture détient des paquets non exportés.
const CAPTURE_LINGER: Duration = Duration::from_secs(600);

/// Recul d'une carte bloquée.
#[derive(Clone, Copy)]
struct Retry {
    delay: Duration,
    at: Instant,
}

impl Retry {
    fn new(now: Instant) -> Self {
        Self {
            delay: RETRY_MIN,
            at: now + RETRY_MIN,
        }
    }
    /// Après un essai : remise à zéro si des trames sont parties, sinon on double.
    fn after(&mut self, progressed: bool, now: Instant) {
        self.delay = if progressed {
            RETRY_MIN
        } else {
            (self.delay * 2).min(RETRY_MAX)
        };
        self.at = now + self.delay;
    }
}

impl Card {
    /// Remet les trames en attente ; `false` si le socket est encore plein.
    fn flush(&mut self) -> bool {
        while let Some(f) = self.pending.front() {
            match self.sock.send(f) {
                Ok(_) => {
                    self.tx_frames += 1;
                    self.tx_bytes += f.len() as u64;
                    self.pending.pop_front();
                    self.retry = Retry::new(Instant::now());
                }
                Err(e) if full_buffer(&e) => return false,
                Err(_) => {
                    // Moteur parti ou redémarré : ces trames sont perdues.
                    self.dropped += self.pending.len() as u64;
                    self.pending.clear();
                    self.connected = false;
                    return true;
                }
            }
        }
        true
    }

    fn send(&mut self, frame: &[u8]) {
        if !self.connected {
            if self.sock.connect(&self.req.client_path).is_err() {
                self.dropped += 1;
                return;
            }
            self.connected = true;
        }
        if !self.pending.is_empty() && !self.flush() {
            if self.pending.len() < MAX_PENDING {
                self.pending.push_back(frame.to_vec());
            } else {
                self.dropped += 1;
            }
            return;
        }
        match self.sock.send(frame) {
            Ok(_) => {
                self.tx_frames += 1;
                self.tx_bytes += frame.len() as u64;
            }
            Err(e) if full_buffer(&e) => {
                if self.pending.len() < MAX_PENDING {
                    if self.pending.is_empty() {
                        self.retry = Retry::new(Instant::now());
                    }
                    self.pending.push_back(frame.to_vec());
                } else {
                    self.dropped += 1;
                }
            }
            Err(e) => {
                self.dropped += 1;
                if matches!(
                    e.raw_os_error(),
                    Some(libc::ECONNREFUSED | libc::ENOTCONN | libc::ENOENT | libc::EDESTADDRREQ)
                ) {
                    // Le moteur a redémarré : nouvelle connexion au prochain envoi.
                    self.connected = false;
                    let _ = self
                        .sock
                        .connect(&self.req.client_path)
                        .map(|_| self.connected = true);
                }
            }
        }
    }
}

/// Port du commutateur relié à l'interface réelle (pont, hôte seul) ; les cartes commencent à 1.
const UPLINK_PORT: PortId = 0;

/// Interface réelle ouverte par l'assistant privilégié (réseaux en pont et hôte seul).
struct UplinkRt {
    up: Uplink,
    rx_frames: u64,
    tx_frames: u64,
    rx_bytes: u64,
    tx_bytes: u64,
    dropped: u64,
}

struct NetState {
    def: NetworkDef,
    switch: Switch,
    gateway: Gateway,
    cards: HashMap<PortId, Card>,
    next_port: PortId,
    /// Pont et hôte seul : l'interface ouverte (absente : assistant non installé, arrêté, ou perdu).
    uplink: Option<UplinkRt>,
    /// Pourquoi il n'y en a pas (affiché dans l'état du réseau).
    uplink_msg: String,
    /// Dernier essai de (ré)ouverture.
    uplink_try: Option<Instant>,
    /// Compteurs d'une interface perdue (conservés pour l'affichage).
    uplink_last: Option<UplinkStatus>,
}

impl NetState {
    /// Envoie une trame vers l'interface réelle ; perdue (et comptée) si elle n'est pas là ou si
    /// son tampon est plein.
    fn uplink_send(&mut self, frame: &[u8]) {
        let Some(u) = self.uplink.as_mut() else {
            return;
        };
        match u.up.sock.send(frame) {
            Ok(_) => {
                u.tx_frames += 1;
                u.tx_bytes += frame.len() as u64;
            }
            Err(e) if full_buffer(&e) => u.dropped += 1,
            Err(e) => {
                u.dropped += 1;
                if matches!(
                    e.raw_os_error(),
                    Some(libc::ECONNRESET | libc::ENOTCONN | libc::EPIPE | libc::ECONNREFUSED)
                ) {
                    self.lose_uplink("assistant réseau déconnecté (l'interface a été refermée)");
                }
            }
        }
    }

    fn uplink_status(&self) -> UplinkStatus {
        match &self.uplink {
            Some(u) => UplinkStatus {
                connected: true,
                interface: u.up.info.interface.clone(),
                backend: Some(u.up.info.backend.label().to_string()),
                mac: Some(u.up.info.mac.clone()),
                mtu: u.up.info.mtu,
                start_address: u.up.info.start_address.clone(),
                end_address: u.up.info.end_address.clone(),
                subnet_mask: u.up.info.subnet_mask.clone(),
                message: String::new(),
                rx_frames: u.rx_frames,
                tx_frames: u.tx_frames,
                rx_bytes: u.rx_bytes,
                tx_bytes: u.tx_bytes,
                dropped: u.dropped,
            },
            None => {
                let mut s = self.uplink_last.clone().unwrap_or_default();
                s.connected = false;
                s.interface = self.def.interface.clone();
                s.message = self.uplink_msg.clone();
                s
            }
        }
    }

    fn lose_uplink(&mut self, why: &str) {
        if self.uplink.is_some() {
            self.uplink_last = Some(self.uplink_status());
            self.uplink = None;
            self.switch.remove_port(UPLINK_PORT);
            self.uplink_msg = why.to_string();
            log(&format!("réseau {} : {why}", self.def.name));
        }
    }
}

struct NetRt {
    state: Mutex<NetState>,
    wake: UnixStream,
    stop: AtomicBool,
}

impl NetRt {
    fn wake(&self) {
        let _ = (&self.wake).write(&[1]);
    }
}

pub struct Netd {
    home: PathBuf,
    nets: Mutex<HashMap<String, Arc<NetRt>>>,
    store: Mutex<NetworkStore>,
    pub stop: AtomicBool,
    idle_since: Mutex<Option<Instant>>,
    seq: AtomicU64,
    last_fwd_sync: Mutex<Instant>,
    /// Captures de trafic (étape 15c) ; coût nul tant qu'aucune n'est active.
    hub: Arc<CaptureHub>,
    /// Fournisseur des interfaces privilégiées (pont, hôte seul) : l'assistant `fv-net-helper`.
    uplinks: Arc<dyn UplinkProvider>,
    /// Tunnels Cloudflare et Tailscale des VM (étape 15f), processus utilisateur.
    tunnels: Arc<TunnelHub>,
    /// Voir [`CAPTURE_LINGER`] (raccourci par les tests).
    linger: Mutex<Duration>,
    /// Arrêts de tunnels en cours, attendus avant de quitter.
    reapers: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

/// La trame émise par la carte `own` usurpe-t-elle une identité ? La décision part du port
/// d'entrée, jamais de la MAC annoncée.
/// - `strict` (sortie imposée ou pare-feu actif) : MAC source et émetteur ARP sont ceux de la carte, et
///   l'adresse IP source n'est pas celle du bail actif d'une autre carte ;
/// - sinon la MAC peut changer (`macchanger`), mais jamais pour celle de la passerelle ou d'une autre
///   carte connectée. L'usurpation ARP y reste possible, comme sur un vrai réseau local : c'est un
///   usage voulu (labos de sécurité entre ses propres VM).
fn spoofed(
    frame: &[u8],
    own: Mac,
    strict: bool,
    gateway: Option<Mac>,
    mut others: impl Iterator<Item = (Mac, Option<Ipv4Addr>)>,
) -> bool {
    let Some(src) = eth_src(frame) else {
        return false;
    };
    let arp = (frame.len() >= 42 && be16(frame, 12) == ETH_ARP).then(|| {
        (
            <Mac>::try_from(&frame[22..28]).unwrap_or(src),
            ip4(frame, 28),
        )
    });
    let macs = [Some(src), arp.map(|a| a.0)];
    let macs = macs.into_iter().flatten();
    if strict && macs.clone().any(|m| m != own) {
        return true;
    }
    if macs.clone().any(|m| m != own && Some(m) == gateway) {
        return true;
    }
    let ip = arp.map(|a| a.1).or_else(|| parse_ip(frame).map(|i| i.src));
    let ip = ip.filter(|i| !i.is_unspecified());
    others.any(|(mac, lease)| {
        mac != own && (macs.clone().any(|m| m == mac) || (strict && ip.is_some() && lease == ip))
    })
}

/// Remet une trame à une carte, après son état de lien et son pare-feu entrant. Une capture voit
/// aussi les trames perdues ici (pare-feu, câble), marquées comme telles.
fn deliver(st: &mut NetState, hub: &CaptureHub, net: &str, port: PortId, frame: &[u8]) {
    if let Some(c) = st.cards.get_mut(&port) {
        let mut verdict = if !c.link_up {
            c.drops_link += 1;
            Verdict::Cable
        } else if c.fw.is_active() && !c.fw.check(Direction::In, frame) {
            Verdict::Firewall
        } else {
            Verdict::Pass
        };
        // Lien dégradé, sens entrant : retard (file) ou perte simulée.
        let mut queued = false;
        if verdict == Verdict::Pass {
            if let Some(sh) = c.shaper.as_mut() {
                match sh.submit(Lane::In, frame, Instant::now()) {
                    Fate::Pass => {}
                    Fate::Queued => queued = true,
                    Fate::Lost => verdict = Verdict::Loss,
                }
            }
        }
        if hub.is_active() {
            let ev = Ev {
                network: net,
                vm: Some(&c.req.vm),
                nic: c.req.nic,
                dir: CapDir::ToVm,
            };
            hub.record(&ev, verdict, frame);
        }
        if verdict == Verdict::Pass && !queued {
            c.send(frame);
        }
    }
}

/// Fait suivre une trame émise par le port `id` : commutateur, cartes destinataires, passerelle.
fn route_from_port(
    st: &mut NetState,
    hub: &CaptureHub,
    name: &str,
    id: PortId,
    frame: &[u8],
    now: u64,
) {
    let dests = st.switch.forward(Node::Port(id), frame, now);
    for d in dests {
        match d {
            Node::Port(UPLINK_PORT) => st.uplink_send(frame),
            Node::Port(q) => deliver(st, hub, name, q, frame),
            Node::Gateway => {
                let card = st.cards.get(&id).map(|c| c.mac);
                st.gateway.handle_frame_from(frame, card, now);
            }
        }
    }
    deliver_gateway_out(st, hub, name, now);
}

/// Remet les trames retardées dont l'heure est venue (les deux sens de chaque carte) et retire
/// les dégradeurs devenus inutiles. Renvoie la prochaine échéance.
fn run_shapers(st: &mut NetState, hub: &CaptureHub, name: &str, now: u64) -> Option<Instant> {
    let t = Instant::now();
    let mut out_frames: Vec<(PortId, Vec<u8>)> = Vec::new();
    for (id, c) in st.cards.iter_mut() {
        let Some(sh) = c.shaper.as_mut() else {
            continue;
        };
        while let Some(f) = sh.pop_due(Lane::Out, t) {
            out_frames.push((*id, f));
        }
        let mut to_send = Vec::new();
        while let Some(f) = sh.pop_due(Lane::In, t) {
            to_send.push(f);
        }
        if sh.is_idle() {
            c.shaper = None;
        }
        for f in to_send {
            c.send(&f);
        }
    }
    for (id, f) in out_frames {
        route_from_port(st, hub, name, id, &f, now);
    }
    st.cards
        .values()
        .filter_map(|c| c.shaper.as_ref()?.next_due())
        .min()
}

fn deliver_gateway_out(st: &mut NetState, hub: &CaptureHub, net: &str, now: u64) {
    for f in st.gateway.take_out() {
        if hub.is_active() {
            let ev = Ev {
                network: net,
                vm: None,
                nic: 0,
                dir: CapDir::FromGateway,
            };
            hub.record(&ev, Verdict::Pass, &f);
        }
        for n in st.switch.forward(Node::Gateway, &f, now) {
            if let Node::Port(p) = n {
                deliver(st, hub, net, p, &f);
            }
        }
    }
}

/// Trames en attente pour les invités (contre-pression du NAT). Une carte bloquée n'y compte
/// plus : elle ne doit pas ralentir les autres.
fn backlog_of(st: &NetState) -> usize {
    st.cards
        .values()
        .map(|c| {
            let pending = if c.retry.delay < STALLED {
                c.pending.len()
            } else {
                0
            };
            pending + c.shaper.as_ref().map_or(0, |s| s.backlog_in())
        })
        .sum()
}

/// Temps à attendre jusqu'à la prochaine échéance réelle (les descripteurs réveillent avant).
fn wait_of(st: &NetState) -> Duration {
    let now = Instant::now();
    let mut wait = MAX_WAIT;
    let cards = st.cards.values().flat_map(|c| {
        let retry = (!c.pending.is_empty()).then_some(c.retry.at);
        retry
            .into_iter()
            .chain(c.shaper.as_ref().and_then(|s| s.next_due()))
    });
    if let Some(d) = cards.chain(st.gateway.next_deadline()).min() {
        wait = wait.min(d.saturating_duration_since(now));
    }
    if st.gateway.awaits_replies() {
        wait = wait.min(Duration::from_millis(5));
    }
    wait
}

fn data_loop(
    rt: Arc<NetRt>,
    wake_r: UnixStream,
    home: PathBuf,
    name: String,
    hub: Arc<CaptureHub>,
) {
    let _ = wake_r.set_nonblocking(true);
    let mut buf = vec![0u8; 4096];
    let mut last_save = Instant::now();
    loop {
        // 1. Descripteurs à surveiller.
        let (mut fds, ids, tags, base, wait, up_idx) = {
            let mut st = rt.state.lock().unwrap();
            let backlog = backlog_of(&st);
            st.gateway.set_backlog(backlog);
            let mut fds = vec![libc::pollfd {
                fd: wake_r.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            let mut ids = Vec::new();
            for (id, c) in &st.cards {
                fds.push(libc::pollfd {
                    fd: c.sock.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
                ids.push(*id);
            }
            // Interface réelle (pont, hôte seul) : surveillée comme une carte.
            let up_idx = st.uplink.as_ref().map(|u| {
                fds.push(libc::pollfd {
                    fd: u.up.sock.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
                fds.len() - 1
            });
            let base = fds.len();
            let tags = st.gateway.poll_fds(&mut fds);
            (fds, ids, tags, base, wait_of(&st), up_idx)
        };
        // Un destinataire plein ne réveille pas `poll` (ENOBUFS) : on revient à l'heure de son
        // prochain essai. Sous 1 ms (résolution de `poll`), on dort juste après.
        let short = wait < Duration::from_millis(1);
        let wait_ms = if short {
            0
        } else {
            wait.as_micros().div_ceil(1000) as libc::c_int
        };
        // SAFETY: tableau valide ; les sockets restent ouverts tant que les cartes existent
        // (un retrait concurrent ferme le descripteur : poll renvoie alors POLLNVAL, sans danger).
        unsafe {
            libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait_ms);
        }
        if short && !wait.is_zero() {
            std::thread::sleep(wait);
        }
        if rt.stop.load(Ordering::Relaxed) {
            return;
        }
        if fds[0].revents != 0 {
            let mut b = [0u8; 64];
            while (&wake_r).read_nb(&mut b) > 0 {}
        }
        let now = unix_now();
        let mut st = rt.state.lock().unwrap();
        let t = Instant::now();
        for c in st.cards.values_mut() {
            if !c.pending.is_empty() && t >= c.retry.at {
                let before = c.pending.len();
                c.flush();
                c.retry.after(c.pending.len() < before, t);
            }
        }
        // 2. Trames des cartes.
        for (i, id) in ids.iter().enumerate() {
            if fds[1 + i].revents & libc::POLLIN == 0 {
                continue;
            }
            for _ in 0..256 {
                let Some(card) = st.cards.get_mut(id) else {
                    break;
                };
                let n = match card.sock.recv(&mut buf) {
                    Ok(n) => n,
                    Err(_) => break,
                };
                card.rx_frames += 1;
                card.rx_bytes += n as u64;
                let frame = &buf[..n];
                if let Some(ip) = crate::pkt::learn_source_ip(frame, &card.mac) {
                    if card.learned_ip != Some(ip) {
                        card.learned_ip = Some(ip);
                    }
                }
                // Câble débranché, puis usurpation et pare-feu sortant de la carte, puis lien dégradé.
                let (own, strict) = (card.mac, card.egress.is_some() || card.fw.is_active());
                let gw = (!st.gateway.is_passive()).then(|| st.gateway.mac());
                let others = st
                    .cards
                    .values()
                    .map(|c| (c.mac, st.gateway.lease_ip(&c.mac, now)));
                let forged = spoofed(frame, own, strict, gw, others);
                let Some(card) = st.cards.get_mut(id) else {
                    break;
                };
                let mut verdict = if !card.link_up {
                    card.drops_link += 1;
                    Verdict::Cable
                } else if forged || (card.fw.is_active() && !card.fw.check(Direction::Out, frame)) {
                    Verdict::Firewall
                } else {
                    Verdict::Pass
                };
                let mut queued = false;
                if verdict == Verdict::Pass {
                    if let Some(sh) = card.shaper.as_mut() {
                        match sh.submit(Lane::Out, frame, Instant::now()) {
                            Fate::Pass => {}
                            Fate::Queued => queued = true,
                            Fate::Lost => verdict = Verdict::Loss,
                        }
                    }
                }
                if hub.is_active() {
                    let ev = Ev {
                        network: &name,
                        vm: Some(&card.req.vm),
                        nic: card.req.nic,
                        dir: CapDir::FromVm,
                    };
                    hub.record(&ev, verdict, frame);
                }
                if verdict != Verdict::Pass || queued {
                    continue;
                }
                route_from_port(&mut st, &hub, &name, *id, frame, now);
            }
        }
        // 2a. Trames de l'interface réelle (réseau physique ou vmnet) vers le commutateur.
        if let Some(i) = up_idx {
            if fds[i].revents != 0 {
                for _ in 0..256 {
                    let n = match st.uplink.as_mut().map(|u| u.up.sock.recv(&mut buf)) {
                        Some(Ok(n)) => n,
                        Some(Err(e)) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Some(Err(_)) => {
                            st.lose_uplink(
                                "assistant réseau déconnecté (l'interface a été refermée)",
                            );
                            break;
                        }
                        None => break,
                    };
                    if let Some(u) = st.uplink.as_mut() {
                        u.rx_frames += 1;
                        u.rx_bytes += n as u64;
                    }
                    if hub.is_active() {
                        let ev = Ev {
                            network: &name,
                            vm: None,
                            nic: 0,
                            dir: CapDir::FromUplink,
                        };
                        hub.record(&ev, Verdict::Pass, &buf[..n]);
                    }
                    route_from_port(&mut st, &hub, &name, UPLINK_PORT, &buf[..n], now);
                }
            }
        }
        // 2b. Trames retardées échues (lien dégradé).
        run_shapers(&mut st, &hub, &name, now);
        // 3. NAT (sockets de l'hôte), minuteries ; contre-pression selon les files des cartes.
        let backlog = backlog_of(&st);
        st.gateway.set_backlog(backlog);
        st.gateway.handle_events(&fds[base..], tags);
        deliver_gateway_out(&mut st, &hub, &name, now);
        // 4. Baux.
        if st.gateway.leases_dirty() || last_save.elapsed() > Duration::from_secs(30) {
            let leases = st.gateway.leases();
            drop(st);
            save_leases(&home, &name, &leases);
            last_save = Instant::now();
        }
    }
}

trait ReadNb {
    fn read_nb(&self, b: &mut [u8]) -> isize;
}
impl ReadNb for &UnixStream {
    fn read_nb(&self, b: &mut [u8]) -> isize {
        // SAFETY: lecture non bloquante dans un tampon local.
        unsafe { libc::read(self.as_raw_fd(), b.as_mut_ptr().cast(), b.len()) }
    }
}

fn load_leases(home: &Path) -> HashMap<String, Vec<Lease>> {
    std::fs::read_to_string(leases_file(home))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Un seul verrou pour toutes les réécritures du fichier des baux (même fichier temporaire).
static LEASES_LOCK: Mutex<()> = Mutex::new(());

fn write_leases(home: &Path, all: &HashMap<String, Vec<Lease>>) {
    let tmp = home.join("leases.json.tmp");
    if let Ok(b) = serde_json::to_vec_pretty(all) {
        if std::fs::write(&tmp, b).is_ok() {
            let _ = std::fs::rename(&tmp, leases_file(home));
        }
    }
}

/// Enregistre les baux d'un réseau ; rien n'est écrit s'ils n'ont pas changé.
fn save_leases(home: &Path, name: &str, leases: &[Lease]) {
    let _g = LEASES_LOCK.lock().unwrap();
    let mut all = load_leases(home);
    let text = |v: &[Lease]| serde_json::to_string(v).unwrap_or_default();
    // L'ordre d'export n'est pas garanti : comparaison triée.
    let mut new = leases.to_vec();
    new.sort_by(|a, b| a.mac.cmp(&b.mac));
    if let Some(old) = all.get(name) {
        let mut old = old.clone();
        old.sort_by(|a, b| a.mac.cmp(&b.mac));
        if text(&old) == text(&new) {
            return;
        }
    } else if new.is_empty() {
        return;
    }
    all.insert(name.to_string(), new);
    write_leases(home, &all);
}

/// Retire ces cartes de tous les baux enregistrés sur disque ; renvoie le nombre de baux retirés.
pub fn remove_persisted_leases(home: &Path, macs: &[Mac], network: Option<&str>) -> usize {
    let _g = LEASES_LOCK.lock().unwrap();
    let mut all = load_leases(home);
    let mut n = 0;
    for (name, v) in all.iter_mut() {
        if network.is_some_and(|n| n != name) {
            continue;
        }
        let before = v.len();
        v.retain(|l| !parse_mac(&l.mac).is_some_and(|m| macs.contains(&m)));
        n += before - v.len();
    }
    if n > 0 {
        write_leases(home, &all);
    }
    n
}

/// Baux persistés d'un réseau (lecture sur disque, démon arrêté).
pub fn persisted_leases(home: &Path, network: &str) -> Vec<Lease> {
    load_leases(home).remove(network).unwrap_or_default()
}

fn pid_alive_from(file: &str) -> bool {
    let Ok(t) = std::fs::read_to_string(file) else {
        return false;
    };
    let Ok(pid) = t.trim().parse::<i32>() else {
        return false;
    };
    // SAFETY: signal 0 : simple test d'existence.
    unsafe { libc::kill(pid, 0) == 0 || *libc::__error() == libc::EPERM }
}

impl Netd {
    pub fn new(home: &Path) -> Result<Arc<Self>, String> {
        Self::with_uplinks(home, Arc::new(HelperUplinks))
    }

    /// Comme [`Netd::new`], avec un autre fournisseur d'interfaces privilégiées (tests).
    pub fn with_uplinks(
        home: &Path,
        uplinks: Arc<dyn UplinkProvider>,
    ) -> Result<Arc<Self>, String> {
        let store = NetworkStore::load(home)?;
        let d = Arc::new(Self {
            tunnels: TunnelHub::new(home),
            uplinks,
            home: home.to_path_buf(),
            nets: Mutex::new(HashMap::new()),
            store: Mutex::new(store),
            stop: AtomicBool::new(false),
            idle_since: Mutex::new(Some(Instant::now())),
            seq: AtomicU64::new(1),
            last_fwd_sync: Mutex::new(Instant::now()),
            hub: Arc::new(CaptureHub::new()),
            linger: Mutex::new(CAPTURE_LINGER),
            reapers: Mutex::new(Vec::new()),
        });
        // Le gestionnaire de tunnels interroge le démon (carte présente, adresse de la VM) sans
        // le posséder : référence faible.
        let w = Arc::downgrade(&d);
        d.tunnels.set_lookup(Arc::new(move |vm, nic| {
            w.upgrade()
                .map_or(CardView::Absent, |d| d.card_view(vm, nic))
        }));
        Ok(d)
    }

    /// Carte `nic` de la VM `vm`, vue par le gestionnaire de tunnels.
    fn card_view(&self, vm: &str, nic: u32) -> CardView {
        let Some(c) = self
            .all_cards()
            .into_iter()
            .find(|c| c.vm == vm && c.nic == nic)
        else {
            return CardView::Absent;
        };
        let passive = self
            .store
            .lock()
            .unwrap()
            .get(&c.network)
            .is_some_and(|d| d.kind.is_passive());
        // Sur un pont, l'adresse est celle que la VM annonce : jamais une adresse du Mac ou du
        // routeur, sinon le tunnel publierait un de leurs services.
        let ip =
            c.ip.filter(|ip| !passive || !crate::egress::is_mac_or_router(*ip));
        CardView::Present { ip, passive }
    }

    /// Tunnels : relance ceux des VM dont les cartes ont été restaurées (sans jeton : un client le renvoie, voir `client::resume_secrets`), après avoir retiré les restes d'un démon précédent.
    pub fn restore_tunnels(self: &Arc<Self>) {
        self.tunnels.reap_stale();
        let mut vms: Vec<String> = self.all_cards().into_iter().map(|c| c.vm).collect();
        vms.sort();
        vms.dedup();
        for vm in vms {
            self.tunnels.vm_up(&vm, &HashMap::new());
        }
    }

    /// Secrets absents : mots de passe de proxy et jetons de tunnels nommés (après un redémarrage).
    pub fn pending_secrets(&self) -> PendingSecrets {
        let mut cards = Vec::new();
        for rt in self.nets.lock().unwrap().values() {
            for c in rt.state.lock().unwrap().cards.values() {
                if c.req.egress.user().is_some() && c.req.egress_password.is_none() {
                    cards.push(PendingCard {
                        vm: c.req.vm.clone(),
                        nic: c.req.nic,
                        mac: c.req.mac.clone(),
                        config: c.req.egress.clone(),
                    });
                }
            }
        }
        cards.sort_by(|a, b| (&a.vm, a.nic).cmp(&(&b.vm, b.nic)));
        PendingSecrets {
            cards,
            tunnels: self.tunnels.pending_token_ids(),
        }
    }

    fn runtime(&self, name: &str) -> Result<Arc<NetRt>, String> {
        let mut nets = self.nets.lock().unwrap();
        if let Some(r) = nets.get(name) {
            return Ok(r.clone());
        }
        let def = self
            .store
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .ok_or_else(|| format!("réseau « {name} » inconnu"))?;
        let mut gateway = Gateway::new(&def, host_resolver())?;
        gateway.import_leases(&persisted_leases(&self.home, name), unix_now());
        gateway.sync_forwards(&def.forwards);
        // Pont, hôte seul : pas de passerelle, donc aucune adresse de passerelle dans le commutateur.
        let switch = Switch::new((!gateway.is_passive()).then(|| gateway.mac()));
        let (wake_r, wake_w) = UnixStream::pair().map_err(|e| e.to_string())?;
        let _ = wake_w.set_nonblocking(true);
        let def_passive = def.kind.is_passive();
        let rt = Arc::new(NetRt {
            state: Mutex::new(NetState {
                def,
                switch,
                gateway,
                cards: HashMap::new(),
                next_port: 1,
                uplink: None,
                uplink_msg: if def_passive {
                    "interface non ouverte (aucune VM connectée)".into()
                } else {
                    String::new()
                },
                uplink_try: None,
                uplink_last: None,
            }),
            wake: wake_w,
            stop: AtomicBool::new(false),
        });
        let (r2, home, n2, hub) = (
            rt.clone(),
            self.home.clone(),
            name.to_string(),
            self.hub.clone(),
        );
        std::thread::Builder::new()
            .name(format!("net-{name}"))
            .spawn(move || data_loop(r2, wake_r, home, n2, hub))
            .map_err(|e| e.to_string())?;
        nets.insert(name.to_string(), rt.clone());
        Ok(rt)
    }

    fn all_cards(&self) -> Vec<CardInfo> {
        let nets: Vec<(String, Arc<NetRt>)> = self
            .nets
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let now = unix_now();
        let mut v = Vec::new();
        for (name, rt) in nets {
            let st = rt.state.lock().unwrap();
            for c in st.cards.values() {
                v.push(CardInfo {
                    network: name.clone(),
                    vm: c.req.vm.clone(),
                    nic: c.req.nic,
                    mac: c.req.mac.clone(),
                    ip: st.gateway.lease_ip(&c.mac, now).or(c.learned_ip),
                    rx_frames: c.rx_frames,
                    tx_frames: c.tx_frames,
                    rx_bytes: c.rx_bytes,
                    tx_bytes: c.tx_bytes,
                    dropped: c.dropped,
                    fw_blocked: c.fw.stats().blocked_total,
                    link_up: c.link_up,
                });
            }
        }
        v.sort_by(|a, b| (&a.network, &a.vm, a.nic).cmp(&(&b.network, &b.vm, b.nic)));
        v
    }

    fn card_count(&self) -> usize {
        self.nets
            .lock()
            .unwrap()
            .values()
            .map(|r| r.state.lock().unwrap().cards.len())
            .sum()
    }

    pub fn attach(&self, req: AttachReq) -> Result<String, String> {
        let mac = parse_mac(&req.mac).ok_or("adresse MAC invalide")?;
        for p in [&req.daemon_path, &req.client_path] {
            if p.len() > 100 {
                return Err(format!(
                    "chemin de socket trop long ({} octets) : {p}",
                    p.len()
                ));
            }
        }
        // Une carte (MAC) ne peut être que sur un réseau à la fois ; un nouvel attache de la
        // même VM et carte remplace le précédent.
        let _ = self.detach(&req.vm, req.nic);
        if self
            .all_cards()
            .iter()
            .any(|c| parse_mac(&c.mac) == Some(mac))
        {
            return Err(format!("l'adresse MAC {} est déjà connectée", req.mac));
        }
        let fw = Firewall::new(req.firewall.clone()).map_err(|e| format!("pare-feu : {e}"))?;
        req.shaping
            .validate()
            .map_err(|e| format!("lien dégradé : {e}"))?;
        let rt = self.runtime(&req.network)?;
        // Pont, hôte seul : l'interface réelle doit être ouverte (assistant installé et prêt), sinon
        // la carte n'est pas connectée et le message dit quoi faire.
        self.ensure_uplink(&rt)?;
        let egress = if req.egress.is_default() {
            None
        } else {
            if !rt.state.lock().unwrap().gateway.has_nat() {
                return Err(
                    "la sortie par interface ou proxy n'existe que sur les réseaux Partagés".into(),
                );
            }
            Some(Egress::new(
                req.egress.clone(),
                req.egress_password.clone(),
            )?)
        };
        let _ = std::fs::remove_file(&req.daemon_path);
        let sock = UnixDatagram::bind(&req.daemon_path)
            .map_err(|e| format!("socket {} : {e}", req.daemon_path))?;
        sock.set_nonblocking(true).map_err(|e| e.to_string())?;
        set_buf(sock.as_raw_fd());
        let _ = std::fs::set_permissions(&req.daemon_path, std::fs::Permissions::from_mode(0o600));
        let fwd: Vec<GuestFwd> = req
            .guestfwd
            .iter()
            .map(|f| GuestFwd {
                ip: f.ip,
                port: f.port,
                command: f.command.clone(),
                owner: None,
            })
            .collect();
        {
            let mut st = rt.state.lock().unwrap();
            let id = st.next_port;
            st.next_port += 1;
            st.switch.add_port(id, Some(mac));
            st.gateway.add_card(mac, &req.vm, fwd);
            st.gateway.set_egress(mac, egress.clone())?;
            st.cards.insert(
                id,
                Card {
                    req: req.clone(),
                    mac,
                    sock,
                    connected: false,
                    pending: std::collections::VecDeque::new(),
                    retry: Retry::new(Instant::now()),
                    attached: Instant::now(),
                    rx_frames: 0,
                    tx_frames: 0,
                    rx_bytes: 0,
                    tx_bytes: 0,
                    dropped: 0,
                    fw,
                    link_up: req.link_up,
                    drops_link: 0,
                    sample: (Instant::now(), 0, 0),
                    out_bps: 0,
                    in_bps: 0,
                    history: std::collections::VecDeque::new(),
                    shaper: (!req.shaping.is_none())
                        .then(|| Box::new(Shaper::new(req.shaping.clone(), Instant::now()))),
                    egress,
                    learned_ip: None,
                },
            );
            let fwds = st.def.forwards.clone();
            st.gateway.sync_forwards(&fwds);
        }
        rt.wake();
        *self.idle_since.lock().unwrap() = None;
        self.save_cards();
        log(&format!(
            "carte {} (VM {}, carte {}) -> réseau {}",
            req.mac, req.vm, req.nic, req.network
        ));
        self.seq.fetch_add(1, Ordering::Relaxed);
        Ok(req.daemon_path)
    }

    /// Ouvre l'interface réelle d'un réseau en pont ou hôte seul si elle ne l'est pas. L'appel à
    /// l'assistant (jusqu'à plusieurs secondes) se fait hors des verrous.
    fn ensure_uplink(&self, rt: &Arc<NetRt>) -> Result<(), String> {
        let def = {
            let st = rt.state.lock().unwrap();
            if !st.def.kind.is_passive() || st.uplink.is_some() {
                return Ok(());
            }
            st.def.clone()
        };
        let opened = self.uplinks.open(&UplinkSpec::of(&def));
        let mut st = rt.state.lock().unwrap();
        st.uplink_try = Some(Instant::now());
        match opened {
            Ok(up) => {
                if st.uplink.is_some() {
                    return Ok(()); // une autre attache a ouvert entre-temps : `up` se referme
                }
                up.sock.set_nonblocking(true).map_err(|e| e.to_string())?;
                set_buf(up.sock.as_raw_fd());
                log(&format!(
                    "réseau {} : interface {} ouverte ({}, MAC {}, MTU {})",
                    def.name,
                    up.info.interface.as_deref().unwrap_or("hôte seul"),
                    up.info.backend.label(),
                    up.info.mac,
                    up.info.mtu
                ));
                st.switch.add_port(UPLINK_PORT, None);
                st.switch.set_limit(UPLINK_PORT, MAX_MACS_UPLINK);
                st.uplink = Some(UplinkRt {
                    up,
                    rx_frames: 0,
                    tx_frames: 0,
                    rx_bytes: 0,
                    tx_bytes: 0,
                    dropped: 0,
                });
                st.uplink_msg.clear();
                drop(st);
                rt.wake();
                Ok(())
            }
            Err(e) => {
                st.uplink_msg = e.clone();
                Err(e)
            }
        }
    }

    /// Réseaux en pont ou hôte seul dont l'interface a été perdue (assistant relancé, mis à jour) :
    /// nouvel essai toutes les 3 s tant que des cartes y sont connectées, dans un fil à part.
    fn reconnect_uplinks(self: &Arc<Self>) {
        let nets: Vec<Arc<NetRt>> = self.nets.lock().unwrap().values().cloned().collect();
        for rt in nets {
            let due = {
                let st = rt.state.lock().unwrap();
                st.def.kind.is_passive()
                    && st.uplink.is_none()
                    && !st.cards.is_empty()
                    && st
                        .uplink_try
                        .map_or(true, |t| t.elapsed() > Duration::from_secs(3))
            };
            if !due {
                continue;
            }
            rt.state.lock().unwrap().uplink_try = Some(Instant::now());
            let me = self.clone();
            let _ = std::thread::Builder::new()
                .name("uplink-retry".into())
                .spawn(move || {
                    let _ = me.ensure_uplink(&rt);
                });
        }
    }

    pub fn detach(&self, vm: &str, nic: u32) -> Result<(), String> {
        self.detach_card(vm, nic, false)
    }

    /// `background` : l'arrêt des tunnels (jusqu'à 20 s) se fait dans un fil à part, pour ne pas
    /// figer la boucle de contrôle.
    fn detach_card(&self, vm: &str, nic: u32, background: bool) -> Result<(), String> {
        let nets: Vec<Arc<NetRt>> = self.nets.lock().unwrap().values().cloned().collect();
        let mut found = false;
        for rt in nets {
            let mut st = rt.state.lock().unwrap();
            let ids: Vec<PortId> = st
                .cards
                .iter()
                .filter(|(_, c)| c.req.vm == vm && c.req.nic == nic)
                .map(|(i, _)| *i)
                .collect();
            for id in ids {
                if let Some(c) = st.cards.remove(&id) {
                    st.switch.remove_port(id);
                    st.gateway.remove_card(&c.mac);
                    let _ = std::fs::remove_file(&c.req.daemon_path);
                    log(&format!("carte {} déconnectée", c.req.mac));
                    found = true;
                }
            }
            let fwds = st.def.forwards.clone();
            st.gateway.sync_forwards(&fwds);
            drop(st);
            rt.wake();
        }
        self.save_cards();
        if self.card_count() == 0 {
            self.idle_since
                .lock()
                .unwrap()
                .get_or_insert_with(Instant::now);
        }
        // Plus aucune carte pour cette VM : ses tunnels s'arrêtent avec elle.
        if found && !self.all_cards().iter().any(|c| c.vm == vm) {
            if background {
                let (tunnels, vm) = (self.tunnels.clone(), vm.to_string());
                if let Ok(t) = std::thread::Builder::new()
                    .name("tunnel-down".into())
                    .spawn(move || tunnels.vm_down(&vm))
                {
                    let mut r = self.reapers.lock().unwrap();
                    r.retain(|t| !t.is_finished());
                    r.push(t);
                }
            } else {
                self.tunnels.vm_down(vm);
            }
        }
        if found {
            Ok(())
        } else {
            Err(format!("aucune carte {nic} pour la VM {vm}"))
        }
    }

    fn save_cards(&self) {
        let reqs: Vec<AttachReq> = {
            let nets = self.nets.lock().unwrap();
            nets.values()
                .flat_map(|r| {
                    r.state
                        .lock()
                        .unwrap()
                        .cards
                        .values()
                        .map(|c| {
                            // Le mot de passe du proxy ne va jamais sur le disque.
                            let mut r = c.req.clone();
                            r.egress_password = None;
                            r
                        })
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        if let Ok(b) = serde_json::to_vec_pretty(&reqs) {
            let _ = std::fs::write(cards_file(&self.home), b);
        }
    }

    /// Reconnecte les cartes d'un démon précédent dont le moteur tourne encore.
    pub fn restore(&self) {
        let Ok(t) = std::fs::read_to_string(cards_file(&self.home)) else {
            return;
        };
        let Ok(reqs) = serde_json::from_str::<Vec<AttachReq>>(&t) else {
            return;
        };
        for r in reqs {
            if r.pidfile.as_deref().is_some_and(pid_alive_from) {
                if let Err(e) = self.attach(r.clone()) {
                    log(&format!("restauration de {} : {e}", r.mac));
                }
            }
        }
    }

    /// Surveillance : cartes dont le moteur a disparu, arrêt à vide. `true` : le démon doit quitter.
    pub fn housekeeping(self: &Arc<Self>) -> bool {
        self.sample_rates();
        self.reconnect_uplinks();
        // Redirections : retente les ports pris au moment de l'activation, suit les baux.
        if self.last_fwd_sync.lock().unwrap().elapsed() > Duration::from_secs(3) {
            *self.last_fwd_sync.lock().unwrap() = Instant::now();
            let nets: Vec<Arc<NetRt>> = self.nets.lock().unwrap().values().cloned().collect();
            for rt in nets {
                let mut st = rt.state.lock().unwrap();
                if !st.def.forwards.is_empty() {
                    let f = st.def.forwards.clone();
                    st.gateway.sync_forwards(&f);
                    drop(st);
                    rt.wake();
                }
            }
        }
        let mut dead = Vec::new();
        for rt in self.nets.lock().unwrap().values() {
            for c in rt.state.lock().unwrap().cards.values() {
                let gone = c.req.pidfile.as_deref().is_some_and(|f| !pid_alive_from(f));
                if gone
                    && c.attached.elapsed()
                        > ATTACH_GRACE.min(Duration::from_secs(if cfg!(test) { 0 } else { 60 }))
                {
                    dead.push((c.req.vm.clone(), c.req.nic));
                }
            }
        }
        for (vm, nic) in dead {
            let _ = self.detach_card(&vm, nic, true);
        }
        if self.stop.load(Ordering::Relaxed) {
            return true;
        }
        let idle = *self.idle_since.lock().unwrap();
        let linger = *self.linger.lock().unwrap();
        self.card_count() == 0
            && idle.is_some_and(|t| {
                t.elapsed() > IDLE_EXIT && (t.elapsed() > linger || !self.hub.has_unexported())
            })
    }

    pub fn reload(&self) -> Result<(), String> {
        let new = NetworkStore::load(&self.home)?;
        let nets: Vec<(String, Arc<NetRt>)> = self
            .nets
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (name, rt) in nets {
            let mut st = rt.state.lock().unwrap();
            match new.get(&name) {
                Some(d) => {
                    st.gateway.update_def(d);
                    st.def = d.clone();
                    let fwds = d.forwards.clone();
                    st.gateway.sync_forwards(&fwds);
                    drop(st);
                    rt.wake();
                }
                None if st.cards.is_empty() => {
                    rt.stop.store(true, Ordering::Relaxed);
                    drop(st);
                    rt.wake();
                    self.nets.lock().unwrap().remove(&name);
                }
                None => log(&format!(
                    "réseau {name} supprimé mais des cartes y sont connectées"
                )),
            }
        }
        *self.store.lock().unwrap() = new;
        Ok(())
    }

    /// Applique `f` à la carte (VM, numéro) du réseau où elle se trouve.
    fn with_card<R>(
        &self,
        vm: &str,
        nic: u32,
        f: impl FnOnce(&mut Card) -> Result<R, String>,
    ) -> Result<R, String> {
        let nets: Vec<Arc<NetRt>> = self.nets.lock().unwrap().values().cloned().collect();
        for rt in nets {
            let mut st = rt.state.lock().unwrap();
            if let Some(c) = st
                .cards
                .values_mut()
                .find(|c| c.req.vm == vm && c.req.nic == nic)
            {
                let r = f(c);
                drop(st);
                // Le fil de données dort jusqu'à sa prochaine échéance : qu'il la recalcule.
                rt.wake();
                return r;
            }
        }
        Err(format!("aucune carte {nic} connectée pour la VM {vm}"))
    }

    pub fn set_firewall(&self, vm: &str, nic: u32, cfg: FirewallConfig) -> Result<(), String> {
        let fw = Firewall::new(cfg.clone()).map_err(|e| format!("pare-feu : {e}"))?;
        self.with_card(vm, nic, |c| {
            c.fw = fw;
            c.req.firewall = cfg;
            Ok(())
        })?;
        self.save_cards();
        Ok(())
    }

    /// Change à chaud la qualité du lien d'une carte (les trames déjà en file gardent leur heure).
    pub fn set_shaping(&self, vm: &str, nic: u32, cfg: ShapeConfig) -> Result<(), String> {
        cfg.validate()?;
        self.with_card(vm, nic, |c| {
            match c.shaper.as_mut() {
                Some(s) => s.set_config(cfg.clone()),
                None if !cfg.is_none() => {
                    c.shaper = Some(Box::new(Shaper::new(cfg.clone(), Instant::now())));
                }
                None => {}
            }
            c.req.shaping = cfg;
            Ok(())
        })?;
        self.save_cards();
        Ok(())
    }

    /// Change à chaud la sortie imposée d'une carte ; ses flux en cours sont coupés.
    pub fn set_egress(
        &self,
        vm: &str,
        nic: u32,
        cfg: EgressConfig,
        password: Option<Secret>,
    ) -> Result<(), String> {
        cfg.validate()?;
        // La vérification du proxy peut durer quelques secondes : hors verrou.
        let eg = if cfg.is_default() {
            None
        } else {
            Some(Egress::new(cfg.clone(), password.clone())?)
        };
        let nets: Vec<Arc<NetRt>> = self.nets.lock().unwrap().values().cloned().collect();
        for rt in nets {
            let mut st = rt.state.lock().unwrap();
            let Some((id, mac)) = st
                .cards
                .iter()
                .find(|(_, c)| c.req.vm == vm && c.req.nic == nic)
                .map(|(i, c)| (*i, c.mac))
            else {
                continue;
            };
            st.gateway.set_egress(mac, eg.clone())?;
            if let Some(c) = st.cards.get_mut(&id) {
                c.egress = eg;
                c.req.egress = cfg;
                c.req.egress_password = password;
            }
            drop(st);
            rt.wake();
            self.save_cards();
            return Ok(());
        }
        Err(format!("aucune carte {nic} connectée pour la VM {vm}"))
    }

    /// Libère les baux de ces cartes (réseaux actifs et fichier des baux).
    pub fn release_leases(&self, macs: &[String], network: Option<&str>) -> usize {
        let macs: Vec<Mac> = macs.iter().filter_map(|m| parse_mac(m)).collect();
        let mut n = 0;
        let nets: Vec<(String, Arc<NetRt>)> = self
            .nets
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (name, rt) in nets {
            if network.is_some_and(|x| x != name) {
                continue;
            }
            n += rt.state.lock().unwrap().gateway.release_leases(&macs);
            rt.wake();
        }
        // Les réseaux sans fil de données (jamais démarrés dans ce démon) vivent dans le fichier.
        n.max(remove_persisted_leases(&self.home, &macs, network))
    }

    pub fn set_link(&self, vm: &str, nic: u32, up: bool) -> Result<(), String> {
        self.with_card(vm, nic, |c| {
            c.link_up = up;
            c.req.link_up = up;
            Ok(())
        })?;
        self.save_cards();
        Ok(())
    }

    /// Échantillonne les débits (appelé toutes les 500 ms ; un point par seconde).
    pub fn sample_rates(&self) {
        let nets: Vec<Arc<NetRt>> = self.nets.lock().unwrap().values().cloned().collect();
        for rt in nets {
            let mut st = rt.state.lock().unwrap();
            for c in st.cards.values_mut() {
                let dt = c.sample.0.elapsed().as_secs_f64();
                if dt < 1.0 {
                    continue;
                }
                c.out_bps = (((c.rx_bytes - c.sample.1) as f64) * 8.0 / dt) as u64;
                c.in_bps = (((c.tx_bytes - c.sample.2) as f64) * 8.0 / dt) as u64;
                c.sample = (Instant::now(), c.rx_bytes, c.tx_bytes);
                if c.history.len() >= HISTORY {
                    c.history.pop_front();
                }
                c.history.push_back(RatePoint {
                    out_bps: c.out_bps,
                    in_bps: c.in_bps,
                });
            }
        }
    }

    pub fn stats(&self, network: Option<&str>, vm: Option<&str>) -> Vec<CardStats> {
        let nets: Vec<(String, Arc<NetRt>)> = self
            .nets
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| network.is_none() || network == Some(k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let now = unix_now();
        let mut v = Vec::new();
        for (name, rt) in nets {
            let st = rt.state.lock().unwrap();
            let flows = st.gateway.flows();
            for c in st.cards.values() {
                if vm.is_some_and(|x| x != c.req.vm) {
                    continue;
                }
                let ip = st.gateway.lease_ip(&c.mac, now).or(c.learned_ip);
                let mine: Vec<&crate::nat::FlowInfo> =
                    flows.iter().filter(|f| f.owner == c.mac).collect();
                let mut top: Vec<FlowStat> = mine
                    .iter()
                    .map(|f| FlowStat {
                        tcp: f.tcp,
                        guest_port: f.guest_port,
                        dst: f.dst,
                        dst_port: f.dst_port,
                        out_bytes: f.up,
                        in_bytes: f.down,
                        age_secs: f.age_secs,
                    })
                    .collect();
                top.sort_by_key(|f| std::cmp::Reverse(f.out_bytes + f.in_bytes));
                top.truncate(20);
                let fw = c.fw.stats();
                v.push(CardStats {
                    network: name.clone(),
                    vm: c.req.vm.clone(),
                    nic: c.req.nic,
                    mac: c.req.mac.clone(),
                    ip,
                    link_up: c.link_up,
                    out_frames: c.rx_frames,
                    out_bytes: c.rx_bytes,
                    in_frames: c.tx_frames,
                    in_bytes: c.tx_bytes,
                    drops_queue: c.dropped,
                    drops_link: c.drops_link,
                    drops_firewall: fw.blocked_total,
                    out_bps: c.out_bps,
                    in_bps: c.in_bps,
                    history: c.history.iter().copied().collect(),
                    connections: mine.len() as u32,
                    flows: top,
                    firewall: fw,
                    shaping: c.shaper.as_ref().map(|s| s.stats()),
                    egress: c.egress.as_ref().map(|e| e.status()),
                });
            }
        }
        v.sort_by(|a, b| (&a.network, &a.vm, a.nic).cmp(&(&b.network, &b.vm, b.nic)));
        v
    }

    fn show(&self, name: &str) -> Result<ShowInfo, String> {
        let def = self
            .store
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .ok_or_else(|| format!("réseau « {name} » inconnu"))?;
        // Pont, hôte seul : ni passerelle ni DNS de Ferrovisor (adresses 0.0.0.0).
        let (gateway, dns) = if def.kind.is_passive() {
            (Ipv4Addr::UNSPECIFIED, Ipv4Addr::UNSPECIFIED)
        } else {
            let a = def.addressing()?;
            (a.gateway(), a.dns())
        };
        let now = unix_now();
        let rt = self.nets.lock().unwrap().get(name).cloned();
        let uplink = def.kind.is_passive().then(|| match &rt {
            Some(rt) => rt.state.lock().unwrap().uplink_status(),
            None => UplinkStatus {
                interface: def.interface.clone(),
                message: "interface non ouverte (aucune VM connectée)".into(),
                ..UplinkStatus::default()
            },
        });
        let forwards;
        let (leases, cards) = match rt {
            Some(rt) => {
                forwards = rt.state.lock().unwrap().gateway.forward_status();
                let cards: Vec<CardInfo> = self
                    .all_cards()
                    .into_iter()
                    .filter(|c| c.network == name)
                    .collect();
                let st = rt.state.lock().unwrap();
                let names: HashMap<Mac, String> = st
                    .cards
                    .values()
                    .map(|c| (c.mac, c.req.vm.clone()))
                    .collect();
                let l = st.gateway.leases();
                (lease_infos(&l, &names, now), cards)
            }
            None => {
                forwards = idle_forward_status(&def);
                (
                    lease_infos(&persisted_leases(&self.home, name), &HashMap::new(), now),
                    vec![],
                )
            }
        };
        Ok(ShowInfo {
            forwards,
            gateway,
            dns,
            uplink,
            def,
            leases,
            cards,
            running: true,
        })
    }

    pub fn handle(&self, req: Request) -> Response {
        let r: Result<serde_json::Value, String> = (|| match req {
            Request::Ping => Ok(serde_json::to_value(PingInfo {
                version: PROTOCOL_VERSION,
                pid: std::process::id(),
            })
            .unwrap()),
            Request::List => {
                let defs = self.store.lock().unwrap().networks.clone();
                let cards = self.all_cards();
                let now = unix_now();
                let v: Vec<NetworkInfo> = defs
                    .into_iter()
                    .map(|d| {
                        let n = cards.iter().filter(|c| c.network == d.name).count();
                        let l = persisted_leases(&self.home, &d.name)
                            .iter()
                            .filter(|l| l.expires > now)
                            .count();
                        NetworkInfo {
                            def: d,
                            cards: n,
                            leases: l,
                        }
                    })
                    .collect();
                Ok(serde_json::to_value(v).unwrap())
            }
            Request::Show { network } => Ok(serde_json::to_value(self.show(&network)?).unwrap()),
            Request::Cards => Ok(serde_json::to_value(self.all_cards()).unwrap()),
            Request::Attach(a) => self.attach(a).map(|p| serde_json::json!({ "socket": p })),
            Request::Detach { vm, nic } => self.detach(&vm, nic).map(|_| serde_json::Value::Null),
            Request::Reload => self.reload().map(|_| serde_json::Value::Null),
            Request::SetFirewall { vm, nic, config } => self
                .set_firewall(&vm, nic, config)
                .map(|_| serde_json::Value::Null),
            Request::SetShaping { vm, nic, config } => self
                .set_shaping(&vm, nic, config)
                .map(|_| serde_json::Value::Null),
            Request::SetEgress {
                vm,
                nic,
                config,
                password,
            } => self
                .set_egress(&vm, nic, config, password)
                .map(|_| serde_json::Value::Null),
            Request::SetLink { vm, nic, up } => {
                self.set_link(&vm, nic, up).map(|_| serde_json::Value::Null)
            }
            Request::Stats { network, vm } => {
                Ok(serde_json::to_value(self.stats(network.as_deref(), vm.as_deref())).unwrap())
            }
            Request::ReleaseLeases { macs, network } => Ok(
                serde_json::json!({ "released": self.release_leases(&macs, network.as_deref()) }),
            ),
            Request::CaptureStart(spec) => {
                self.check_capture_target(&spec.target)?;
                Ok(serde_json::to_value(self.hub.start(spec)?).unwrap())
            }
            Request::CaptureList => Ok(serde_json::to_value(self.hub.list()).unwrap()),
            Request::CaptureStop { id } => Ok(serde_json::to_value(self.hub.stop(id)?).unwrap()),
            Request::CaptureRemove { id } => self.hub.remove(id).map(|_| serde_json::Value::Null),
            Request::CaptureRead {
                id,
                after,
                max,
                filter,
            } => {
                let f = Filter::parse(&filter).map_err(|e| e.explain(&filter))?;
                let page = self
                    .hub
                    .get(id)?
                    .read(after, (max as usize).clamp(1, 5000), &f);
                Ok(serde_json::to_value(page).unwrap())
            }
            Request::CapturePacket { id, seq } => {
                Ok(serde_json::to_value(self.hub.get(id)?.detail(seq)?).unwrap())
            }
            Request::CaptureFollow { id, seq } => {
                Ok(serde_json::to_value(self.hub.get(id)?.follow(seq)?).unwrap())
            }
            Request::CaptureExport {
                id,
                path,
                filter,
                overwrite,
            } => {
                let f = Filter::parse(&filter).map_err(|e| e.explain(&filter))?;
                let n = self.hub.get(id)?.export(&path, &f, overwrite)?;
                Ok(serde_json::json!({ "packets": n }))
            }
            Request::TunnelsVmUp { vm, tokens } => {
                let t: HashMap<String, String> =
                    tokens.into_iter().map(|(k, v)| (k, v.0)).collect();
                self.tunnels.vm_up(&vm, &t);
                Ok(serde_json::Value::Null)
            }
            Request::TunnelStart { id, token } => self
                .tunnels
                .start(&id, token.map(|t| t.0))
                .map(|_| serde_json::Value::Null),
            Request::TunnelStop { id } => self.tunnels.stop(&id).map(|_| serde_json::Value::Null),
            Request::TunnelStatuses => Ok(serde_json::to_value(self.tunnels.statuses()).unwrap()),
            Request::PendingSecrets => Ok(serde_json::to_value(self.pending_secrets()).unwrap()),
            Request::TunnelsSync => {
                self.tunnels.sync();
                Ok(serde_json::Value::Null)
            }
            Request::Shutdown => {
                self.stop.store(true, Ordering::Relaxed);
                Ok(serde_json::Value::Null)
            }
        })();
        match r {
            Ok(d) => Response::ok(d),
            Err(e) => Response::err(e),
        }
    }

    /// La cible d'une capture existe-t-elle (réseau défini, ou VM ayant une carte connectée) ?
    fn check_capture_target(&self, t: &crate::capture::CaptureTarget) -> Result<(), String> {
        use crate::capture::CaptureTarget;
        match t {
            CaptureTarget::Network { network } => {
                if self.store.lock().unwrap().get(network).is_none() {
                    return Err(format!("réseau « {network} » inconnu"));
                }
            }
            CaptureTarget::Vm { vm, nic } => {
                let cards = self.all_cards();
                if !cards
                    .iter()
                    .any(|c| &c.vm == vm && (nic.is_none() || *nic == Some(c.nic)))
                {
                    return Err(match nic {
                        Some(n) => format!(
                            "la carte {} de la VM « {vm} » n'est pas connectée (VM arrêtée, ou en mode « user » historique)",
                            n + 1
                        ),
                        None => format!("aucune carte de la VM « {vm} » n'est connectée (VM arrêtée, ou en mode « user » historique)"),
                    });
                }
            }
        }
        Ok(())
    }

    /// Cartes connectées (tests).
    pub fn all_cards_for_test(&self) -> Vec<CardInfo> {
        self.all_cards()
    }

    /// MAC de la passerelle d'un réseau (tests et diagnostic).
    pub fn attach_gateway_mac_for_test(&self, name: &str) -> Mac {
        self.store
            .lock()
            .unwrap()
            .get(name)
            .and_then(|d| d.addressing().ok())
            .map(|a| a.gateway_mac())
            .unwrap_or([0; 6])
    }

    /// Arrête les fils de données.
    pub fn shutdown(&self) {
        let reapers = std::mem::take(&mut *self.reapers.lock().unwrap());
        for t in reapers {
            let _ = t.join();
        }
        self.tunnels.shutdown();
        self.hub.stop_all();
        for rt in self.nets.lock().unwrap().values() {
            rt.stop.store(true, Ordering::Relaxed);
            rt.wake();
            for c in rt.state.lock().unwrap().cards.values() {
                let _ = std::fs::remove_file(&c.req.daemon_path);
            }
        }
    }
}

/// État des redirections d'un réseau sans carte connectée (démon sans activité sur ce réseau).
fn idle_forward_status(def: &NetworkDef) -> Vec<crate::portfwd::FwdStatus> {
    def.forwards
        .iter()
        .map(|f| crate::portfwd::FwdStatus {
            forward: f.clone(),
            active: false,
            target_ip: f.target_ip(),
            message: if f.target_ip().is_some() {
                "inactive : aucune VM connectée à ce réseau".to_string()
            } else {
                format!("inactive : la VM « {} » n'est pas démarrée", f.target)
            },
            accepted: 0,
            active_conns: 0,
            bytes_in: 0,
            bytes_out: 0,
        })
        .collect()
}

fn lease_infos(l: &[Lease], names: &HashMap<Mac, String>, now: u64) -> Vec<LeaseInfo> {
    let mut v: Vec<LeaseInfo> = l
        .iter()
        .map(|l| {
            let m = parse_mac(&l.mac);
            LeaseInfo {
                mac: l.mac.clone(),
                ip: l.ip,
                hostname: l.hostname.clone(),
                vm: m.and_then(|m| names.get(&m).cloned()),
                expires: l.expires,
                active: l.expires > now,
                orphan: false,
            }
        })
        .collect();
    v.sort_by_key(|l| l.ip);
    v
}

/// Taille d'une requête au plus.
const MAX_REQUEST: u64 = 4 << 20;

fn serve_conn(d: Arc<Netd>, s: UnixStream) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let mut line = String::new();
    if BufReader::new(std::io::Read::take(&s, MAX_REQUEST))
        .read_line(&mut line)
        .is_err()
    {
        return;
    }
    let resp = match serde_json::from_str::<Envelope<Request>>(&line) {
        Ok(e) if e.v == PROTOCOL_VERSION => d.handle(e.body),
        Ok(e) => Response::err(format!(
            "version de protocole {} non prise en charge (attendu {PROTOCOL_VERSION})",
            e.v
        )),
        Err(e) => Response::err(format!("requête invalide : {e}")),
    };
    let mut out = serde_json::to_vec(&resp).unwrap_or_default();
    out.push(b'\n');
    let _ = (&s).write_all(&out);
}

/// Période de l'entretien (débits, cartes mortes, redirections).
const HOUSEKEEPING: Duration = Duration::from_millis(500);

fn wait_readable(fd: i32, timeout: Duration) {
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: un seul descripteur valide.
    unsafe { libc::poll(&mut p, 1, timeout.as_millis() as libc::c_int) };
}

static TERM: AtomicBool = AtomicBool::new(false);
extern "C" fn on_term(_: libc::c_int) {
    TERM.store(true, Ordering::Relaxed);
}

/// Prépare `run/` (0700), prend le verrou, publie le socket de contrôle et sert jusqu'à l'arrêt.
/// `Ok(false)` : un autre démon tourne déjà.
pub fn run(home: &Path) -> Result<bool, String> {
    let rd = run_dir(home);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&rd)
        .map_err(|e| e.to_string())?;
    let _ = std::fs::set_permissions(&rd, std::fs::Permissions::from_mode(0o700));
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_file(home))
        .map_err(|e| e.to_string())?;
    // SAFETY: verrou consultatif sur un descripteur valide, gardé jusqu'à la fin du processus.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Ok(false);
    }
    // SAFETY: gestionnaire minimal (drapeau atomique).
    unsafe {
        libc::signal(libc::SIGTERM, on_term as *const () as usize);
        libc::signal(libc::SIGINT, on_term as *const () as usize);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    let sock = control_socket(home);
    if sock.as_os_str().len() > 100 {
        return Err(format!(
            "chemin du socket de contrôle trop long : {}",
            sock.display()
        ));
    }
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).map_err(|e| format!("{}: {e}", sock.display()))?;
    let _ = std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600));
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    // Le démon ne montre jamais de fenêtre du Trousseau : un secret illisible est une erreur journalisée.
    crate::secret::forbid_interaction();
    let d = Netd::new(home)?;
    d.restore();
    d.restore_tunnels();
    log(&format!(
        "démarré (pid {}, {})",
        std::process::id(),
        home.display()
    ));
    let mut last_hk = Instant::now();
    loop {
        match listener.accept() {
            Ok((s, _)) => {
                let _ = s.set_nonblocking(false);
                let d2 = d.clone();
                let _ = std::thread::Builder::new()
                    .name("ctl".into())
                    .spawn(move || serve_conn(d2, s));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                // Une connexion (ou un signal) réveille tout de suite ; sinon à la prochaine
                // passe d'entretien.
                let left = HOUSEKEEPING.saturating_sub(last_hk.elapsed());
                wait_readable(listener.as_raw_fd(), left + Duration::from_millis(1));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
        if TERM.load(Ordering::Relaxed) {
            d.stop.store(true, Ordering::Relaxed);
        }
        if last_hk.elapsed() >= HOUSEKEEPING {
            last_hk = Instant::now();
            if d.housekeeping() {
                break;
            }
        }
    }
    d.shutdown();
    let _ = std::fs::remove_file(&sock);
    log("arrêt");
    drop(lock);
    Ok(true)
}

/// Pour les tests : une trame prête à envoyer sur une carte (aide de `mac_to_string`).
pub fn mac_str(m: &Mac) -> String {
    mac_to_string(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze::tests::sample_frames;
    use crate::capture::{CaptureSpec, CaptureTarget, PacketPage};
    use crate::firewall::Action;

    fn page(d: &Netd, id: u32, after: u64, filter: &str) -> PacketPage {
        let r = d.handle(Request::CaptureRead {
            id,
            after,
            max: 100,
            filter: filter.into(),
        });
        assert!(r.ok, "{:?}", r.error);
        serde_json::from_value(r.data).unwrap()
    }

    fn wait(mut f: impl FnMut() -> bool) {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) {
            if f() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("condition non atteinte");
    }

    #[test]
    fn capture_dans_le_demon_pare_feu_cable_et_cout_nul() {
        let dir = tempfile::tempdir().unwrap();
        let d = Netd::new(dir.path()).unwrap();
        let (dp, cp) = (dir.path().join("a.d"), dir.path().join("a.c"));
        let client = UnixDatagram::bind(&cp).unwrap();
        let req = AttachReq {
            network: "partage".into(),
            vm: "t".into(),
            nic: 0,
            mac: "52:54:00:00:00:01".into(),
            daemon_path: dp.to_string_lossy().into(),
            client_path: cp.to_string_lossy().into(),
            pidfile: None,
            guestfwd: vec![],
            firewall: FirewallConfig::default(),
            link_up: true,
            shaping: Default::default(),
            egress: Default::default(),
            egress_password: None,
        };
        d.attach(req).unwrap();
        client.connect(&dp).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        assert!(!d.hub.is_active(), "aucune capture : chemin rapide");
        let arp = &sample_frames()[0]; // qui a 10.0.2.2 ? (la passerelle répond)
                                       // Cible inexistante refusée.
        let r = d.handle(Request::CaptureStart(CaptureSpec::new(CaptureTarget::Vm {
            vm: "x".into(),
            nic: None,
        })));
        assert!(
            !r.ok
                && r.error
                    .as_deref()
                    .unwrap()
                    .contains("aucune carte de la VM « x »")
        );
        let r = d.handle(Request::CaptureStart(CaptureSpec::new(
            CaptureTarget::Network {
                network: "nope".into(),
            },
        )));
        assert!(!r.ok);
        let r = d.handle(Request::CaptureStart(CaptureSpec::new(CaptureTarget::Vm {
            vm: "t".into(),
            nic: Some(0),
        })));
        let id = serde_json::from_value::<crate::capture::CaptureInfo>(r.data)
            .unwrap()
            .id;
        let rn = d.handle(Request::CaptureStart(CaptureSpec::new(
            CaptureTarget::Network {
                network: "partage".into(),
            },
        )));
        let nid = serde_json::from_value::<crate::capture::CaptureInfo>(rn.data)
            .unwrap()
            .id;
        assert!(d.hub.is_active());

        // 1. Trame normale : vue sortante, puis la réponse ARP de la passerelle, entrante.
        client.send(arp).unwrap();
        let mut buf = [0u8; 2048];
        client.recv(&mut buf).unwrap();
        wait(|| page(&d, id, 1, "").rows.len() >= 2);
        let p = page(&d, id, 1, "");
        assert_eq!(
            (p.rows[0].dir, p.rows[0].verdict),
            (CapDir::FromVm, Verdict::Pass)
        );
        assert_eq!(
            (p.rows[1].dir, p.rows[1].proto.as_str()),
            (CapDir::ToVm, "ARP")
        );
        assert!(p.rows[1].info.contains("est à"), "{}", p.rows[1].info);
        // Réseau : la requête de la VM et la réponse de la passerelle.
        let pn = page(&d, nid, 1, "arp");
        assert_eq!(pn.rows.len(), 2);
        assert_eq!(pn.rows[1].dir, CapDir::FromGateway);
        assert_eq!(pn.rows[1].iface, "passerelle");

        // 2. Pare-feu sortant bloquant (l'ARP passe toujours : on envoie du DNS) : la trame est perdue
        // mais visible, marquée « bloqué ».
        let fw = FirewallConfig {
            default_out: Action::Block,
            ..FirewallConfig::default()
        };
        d.set_firewall("t", 0, fw).unwrap();
        let before = page(&d, id, 1, "").last;
        client.send(&sample_frames()[3]).unwrap();
        wait(|| page(&d, id, before + 1, "").rows.len() == 1);
        let blocked = page(&d, id, before + 1, "blocked");
        assert_eq!(blocked.rows.len(), 1);
        assert_eq!(
            (blocked.rows[0].verdict, blocked.rows[0].dir),
            (Verdict::Firewall, CapDir::FromVm)
        );
        client
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        assert!(
            client.recv(&mut buf).is_err(),
            "pas de réponse : la trame n'est pas passée"
        );

        // 3. Câble débranché.
        d.set_link("t", 0, false).unwrap();
        let before = page(&d, id, 1, "").last;
        client.send(arp).unwrap();
        wait(|| !page(&d, id, before + 1, "cable").rows.is_empty());
        assert_eq!(page(&d, nid, 1, "cable").rows[0].verdict, Verdict::Cable);

        // Arrêt : plus d'enregistrement, tampon lisible, chemin rapide retrouvé.
        d.handle(Request::CaptureStop { id });
        d.handle(Request::CaptureStop { id: nid });
        assert!(!d.hub.is_active());
        let n = page(&d, id, 1, "").rows.len();
        d.set_link("t", 0, true).unwrap();
        client.send(arp).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(page(&d, id, 1, "").rows.len(), n);
        d.shutdown();
    }

    #[test]
    fn liberation_des_baux() {
        let dir = tempfile::tempdir().unwrap();
        let mac = "52:54:00:00:00:09";
        let lease = |m: &str, ip: &str| Lease {
            mac: m.into(),
            ip: ip.parse().unwrap(),
            hostname: None,
            expires: unix_now() + 1000,
        };
        save_leases(
            dir.path(),
            "partage",
            &[
                lease(mac, "10.0.2.20"),
                lease("52:54:00:00:00:0a", "10.0.2.21"),
            ],
        );
        save_leases(dir.path(), "lab", &[lease(mac, "10.0.3.20")]);
        let d = Netd::new(dir.path()).unwrap();
        // Un seul réseau : l'autre bail de la même carte reste.
        let r = d.handle(Request::ReleaseLeases {
            macs: vec![mac.into()],
            network: Some("lab".into()),
        });
        assert!(r.ok);
        assert_eq!(persisted_leases(dir.path(), "partage").len(), 2);
        assert!(persisted_leases(dir.path(), "lab").is_empty());
        let r = d.handle(Request::ReleaseLeases {
            macs: vec![mac.into(), "pas-une-mac".into()],
            network: None,
        });
        assert!(r.ok);
        assert_eq!(persisted_leases(dir.path(), "partage").len(), 1);
        assert_eq!(
            persisted_leases(dir.path(), "partage")[0].mac,
            "52:54:00:00:00:0a"
        );
    }

    #[test]
    fn usurpation_jugee_par_la_carte_d_entree() {
        const A: Mac = [0x52, 0x54, 0, 0, 0, 1];
        const B: Mac = [0x52, 0x54, 0, 0, 0, 2];
        const NEW: Mac = [2, 0, 0, 0, 0, 9];
        const GWM: Mac = [0x52, 0x55, 10, 0, 2, 2];
        let ia = Ipv4Addr::new(10, 0, 2, 20);
        let ib = Ipv4Addr::new(10, 0, 2, 21);
        let ipf = |mac: Mac, ip: Ipv4Addr| {
            crate::pkt::build_ip_frame(GWM, mac, 1, ip, Ipv4Addr::new(1, 1, 1, 1), 17, &[0; 8])
        };
        let arp = |eth: Mac, sha: Mac, ip: Ipv4Addr| {
            let mut f = crate::pkt::build_arp_reply(sha, ip, [0xff; 6], [0; 4]);
            f[6..12].copy_from_slice(&eth);
            f
        };
        let others = || [(A, Some(ia)), (B, Some(ib))].into_iter();
        let check = |f: Vec<u8>, strict| spoofed(&f, A, strict, Some(GWM), others());
        assert!(!check(ipf(A, ia), true));
        assert!(!check(arp(A, A, ia), true));
        // MAC changée : permise seulement sans restriction.
        assert!(!check(ipf(NEW, ia), false));
        assert!(!check(arp(NEW, NEW, ia), false));
        assert!(check(ipf(NEW, ia), true));
        assert!(check(arp(A, NEW, ia), true));
        // MAC d'une autre carte ou de la passerelle : toujours refusée.
        for f in [ipf(B, ia), ipf(GWM, ia), arp(A, B, ia)] {
            assert!(check(f, false));
        }
        // IP d'une autre carte (usurpation ARP d'un labo) : refusée seulement sous restriction.
        for f in [ipf(A, ib), arp(A, A, ib)] {
            assert!(!check(f.clone(), false));
            assert!(check(f, true));
        }
    }

    #[test]
    fn recul_d_une_carte_bloquee() {
        let now = Instant::now();
        let mut r = Retry::new(now);
        for _ in 0..20 {
            r.after(false, now);
        }
        assert_eq!(r.delay, RETRY_MAX);
        r.after(true, now);
        assert_eq!(r.delay, RETRY_MIN);
    }

    #[test]
    fn baux_reecrits_seulement_s_ils_changent() {
        let dir = tempfile::tempdir().unwrap();
        let l = |m: &str| Lease {
            mac: m.into(),
            ip: "10.0.2.20".parse().unwrap(),
            hostname: None,
            expires: 10,
        };
        let (a, b) = (l("52:54:00:00:00:01"), l("52:54:00:00:00:02"));
        save_leases(dir.path(), "n", &[a.clone(), b.clone()]);
        let f = leases_file(dir.path());
        std::fs::remove_file(dir.path().join("leases.json.tmp")).ok();
        let ino = || std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&f).unwrap());
        let first = ino();
        save_leases(dir.path(), "n", &[b, a.clone()]);
        assert_eq!(ino(), first);
        save_leases(dir.path(), "n", &[a]);
        assert_ne!(ino(), first);
    }

    #[test]
    fn le_demon_attend_l_export_des_captures() {
        let dir = tempfile::tempdir().unwrap();
        let d = Netd::new(dir.path()).unwrap();
        let id = d
            .hub
            .start(CaptureSpec::new(CaptureTarget::Network {
                network: "partage".into(),
            }))
            .unwrap()
            .id;
        let ev = Ev {
            network: "partage",
            vm: Some("t"),
            nic: 0,
            dir: CapDir::FromVm,
        };
        d.hub.record(&ev, Verdict::Pass, &sample_frames()[0]);
        d.hub.stop(id).unwrap();
        *d.idle_since.lock().unwrap() = Instant::now().checked_sub(IDLE_EXIT * 2);
        assert!(!d.housekeeping(), "des paquets restent à exporter");
        *d.linger.lock().unwrap() = Duration::ZERO;
        assert!(d.housekeeping(), "délai maximal écoulé");
        d.shutdown();
    }
}
