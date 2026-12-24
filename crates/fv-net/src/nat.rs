//! NAT utilisateur « slirp » minimal, partagé par le mode `user` historique de `fv-vmm` (une
//! seule carte, 10.0.2.15) et par les réseaux Partagés de `fv-netd` (plusieurs cartes).
//!
//! `vmnet.framework` exige l'entitlement restreint `com.apple.vm.networking` (un binaire signé ad
//! hoc avec lui est tué par AMFI au lancement : vérifié, voir `docs/phase-10.md`). On émule donc,
//! comme le réseau utilisateur de SLIRP, une passerelle qui traduit les flux de l'invité en sockets de
//! l'hôte :
//!
//! - ARP : la passerelle, le DNS et les adresses de `guestfwd` répondent ;
//! - UDP : un socket hôte par flux (DNS relayé vers le résolveur de l'hôte) ;
//! - TCP : la connexion de l'invité est **terminée ici** (nous jouons le serveur distant) et
//!   rejouée par un socket TCP de l'hôte. Le lien virtuel ne perd ni ne réordonne rien, donc la
//!   machine à états est réduite à l'essentiel : suivi des numéros de séquence, fenêtre annoncée
//!   par l'invité, une retransmission simple, FIN/RST ;
//! - ICMP : les pings vers la passerelle sont acquittés ici, les autres passent par un socket
//!   ICMP « datagramme » (sans privilège sur macOS), sans quoi ils restent sans réponse.
//!
//! Le DHCP n'est pas ici : `fv-netd` a son serveur ([`crate::dhcp`]) ; le mode `user` de `fv-vmm`
//! branche le sien par [`Nat::set_dhcp_handler`]. Les flux sont indexés par l'adresse de l'invité :
//! plusieurs invités peuvent partager un même NAT.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::egress::Egress;
use crate::pkt::*;

enum Tag {
    Tcp(TcpKey),
    Udp(UdpKey),
}

/// Étiquettes des descripteurs ajoutés par [`Nat::poll_fds`].
pub struct NatTags(Vec<Tag>);

impl NatTags {
    pub fn empty() -> Self {
        Self(Vec::new())
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Réponse DHCP (charge BOOTP) à une requête BOOTP, ou `None`.
pub type DhcpHandler = Box<dyn FnMut(&[u8]) -> Option<Vec<u8>> + Send>;

/// Paramètres d'un NAT.
#[derive(Debug, Clone)]
pub struct NatConfig {
    pub gateway_ip: Ipv4Addr,
    pub gateway_mac: Mac,
    pub dns_ip: Ipv4Addr,
    /// Adresse de diffusion du sous-réseau (diffusions et multicast non relayés).
    pub broadcast: Ipv4Addr,
    /// Adresses supplémentaires auxquelles la passerelle répond en ARP (hors `gateway_ip` et
    /// `dns_ip`), par exemple 10.0.2.4 (`guestfwd` Samba).
    pub extra_ips: Vec<Ipv4Addr>,
    /// Mode historique : la passerelle répond en ARP pour tout le `/24` sauf l'invité.
    pub arp_whole_subnet: Option<[u8; 3]>,
    /// Si défini, seules les trames venant de cette adresse (ou 0.0.0.0) sont traitées.
    pub only_src: Option<Ipv4Addr>,
    /// Sous-réseau local (préfixe /24 ou autre) : une destination locale qui n'est pas une
    /// adresse de la passerelle est abandonnée, jamais relayée vers l'hôte.
    pub subnet: Option<(Ipv4Addr, u8)>,
    /// Résolveur de l'hôte vers lequel le DNS (`dns_ip`) est relayé.
    pub dns_upstream: Ipv4Addr,
    /// Mode débit (fv-netd) : mise à l'échelle des fenêtres TCP (1 Mio), écriture immédiate vers
    /// l'hôte et lectures en rafale. Faux (mode `user` historique) : comportement d'origine.
    pub fast: bool,
}

impl NatConfig {
    fn is_gateway_addr(&self, ip: Ipv4Addr) -> bool {
        ip == self.gateway_ip || ip == self.dns_ip
    }
    fn in_subnet(&self, ip: Ipv4Addr) -> bool {
        match self.subnet {
            Some((net, prefix)) => {
                let mask = if prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - u32::from(prefix))
                };
                u32::from(ip) & mask == u32::from(net) & mask
            }
            None => false,
        }
    }
}

pub const F_FIN: u8 = 0x01;
pub const F_SYN: u8 = 0x02;
pub const F_RST: u8 = 0x04;
pub const F_PSH: u8 = 0x08;
pub const F_ACK: u8 = 0x10;

const MSS: usize = 1460;
/// Fenêtre annoncée à l'invité (sans mise à l'échelle) et plafond de la file vers l'hôte.
const RECV_WINDOW: usize = 65535;
/// Fenêtre avec mise à l'échelle (mode débit) : 1 Mio, échelle 4.
const BIG_WINDOW: usize = 1 << 20;
const WS_SHIFT: u8 = 4;
/// Segments lus de l'hôte par événement en mode débit.
const READ_BURST: usize = 32;
/// Octets non acquittés au plus vers l'invité : au-delà d'un flux de ce volume en vol, une rafale
/// perdue coûte trop cher à rattraper (la fenêtre de l'invité peut atteindre 16 Mio).
const SND_CAP: u32 = 1024 * 1024;
/// Segments renvoyés d'un coup au délai de retransmission.
const RECOVERY_SEGS: usize = 8;
/// Trames en attente pour l'invité avant d'arrêter de lire les sockets de l'hôte.
const MAX_OUT_FRAMES: usize = 512;
const RTO: Duration = Duration::from_millis(300);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const IDLE_TCP: Duration = Duration::from_secs(600);
const IDLE_UDP: Duration = Duration::from_secs(60);

// Plafonds par carte : une VM ne doit pas épuiser les descripteurs, fils et processus du démon au
// détriment des autres. Au-delà : RST (TCP, Samba) ou abandon (UDP, ping).
/// Flux TCP simultanés (connexions en cours comprises).
const MAX_TCP_PER_CARD: usize = 4096;
/// Flux UDP simultanés (ils expirent après [`IDLE_UDP`]).
const MAX_UDP_PER_CARD: usize = 2048;
/// Pings relayés en attente de réponse (un fil chacun, 2 s au plus).
const MAX_PINGS_PER_CARD: usize = 64;
/// Processus de redirection (`smbd`) vivants.
const MAX_SMBD_PER_CARD: usize = 32;

#[derive(Clone, Copy)]
struct Limits {
    tcp: usize,
    udp: usize,
    pings: usize,
    smbd: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            tcp: MAX_TCP_PER_CARD,
            udp: MAX_UDP_PER_CARD,
            pings: MAX_PINGS_PER_CARD,
            smbd: MAX_SMBD_PER_CARD,
        }
    }
}

/// Jetons en cours d'une carte : chaque clone de l'`Arc` détenu par un fil compte pour un.
type Slots = HashMap<Mac, Arc<()>>;

/// Prend un jeton pour la carte, `None` si `max` sont déjà détenus.
fn take_slot(slots: &mut Slots, card: Mac, max: usize) -> Option<Arc<()>> {
    let s = slots.entry(card).or_default();
    (Arc::strong_count(s) - 1 < max).then(|| s.clone())
}

/// Destinations jamais relayées vers l'hôte : « ce réseau » (0/8), boucle locale, lien-local,
/// multicast, réservé (240/4) et diffusion. Sans ce refus, une VM joindrait directement les services
/// en 127.0.0.1 du Mac ; le seul chemin voulu vers eux est l'adresse de la passerelle.
fn forbidden_dst(ip: Ipv4Addr) -> bool {
    ip.octets()[0] == 0 || ip.is_loopback() || ip.is_link_local() || ip.octets()[0] >= 224
}

// ---- TCP ------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TcpKey {
    gip: Ipv4Addr,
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
    /// Échelle de fenêtre annoncée par l'invité (0 sans option) et la nôtre (`None` : pas de
    /// mise à l'échelle négociée).
    snd_shift: u8,
    ws_offer: Option<u8>,
    /// Capacité de la file vers l'hôte (la fenêtre que nous annonçons au maximum).
    cap: usize,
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
    /// Octets de l'invité écrits vers l'hôte, et de l'hôte remis à l'invité (statistiques).
    up: u64,
    down: u64,
    /// Carte (MAC) qui a ouvert le flux.
    owner: Mac,
    /// Destinataire des réponses : la MAC de la dernière trame reçue de la carte.
    mac: Mac,
    /// Établissement par un proxy (étape 15d) : le fil auxiliaire écrit `K` (réussi) ou `F` dans le
    /// socket, au lieu du `POLLOUT` d'une connexion directe.
    proxied: bool,
    /// ACK en double consécutifs (retransmission rapide, RFC 5681).
    dup_acks: u32,
    /// Segments retransmis (statistiques et diagnostic).
    retx: u64,
    /// Récupération de perte : jusqu'à ce numéro de séquence (inclus), chaque ACK partiel renvoie
    /// la suite sans attendre le délai (NewReno).
    recover: Option<u32>,
    /// Prochain numéro de séquence à renvoyer pendant la récupération.
    rexmit_nxt: u32,
    /// Délais de retransmission consécutifs sans progrès (le délai double, au plus 8 fois).
    backoff: u32,
    /// Fenêtre de congestion et seuil de démarrage lent (étape 21a) : la fenêtre annoncée par
    /// Windows dépasse ce que sa pile absorbe vraiment (elle annonce 16 Mio puis ne peut plus
    /// rien accepter) ; sans limite apprise des pertes, chaque rafale était perdue et seul le
    /// délai de retransmission débloquait le flux.
    cwnd: u32,
    ssthresh: u32,
}

impl Tcp {
    /// Octets encore acceptés de l'invité.
    fn free(&self) -> usize {
        self.cap.saturating_sub(self.host_wbuf.len())
    }
    /// Octets au plus en vol vers l'invité : fenêtre de l'invité, plafond et fenêtre de congestion.
    fn send_limit(&self) -> u32 {
        self.guest_wnd.min(SND_CAP).min(self.cwnd)
    }
    /// Perte constatée : le seuil passe à la moitié de ce qui est en vol (au moins 2 segments).
    fn on_loss(&mut self, timeout: bool) {
        let flight = seq_diff(self.snd_nxt, self.snd_una).max(0) as u32;
        let mss = self.mss as u32;
        self.ssthresh = (flight / 2).max(2 * mss);
        self.cwnd = if timeout { 2 * mss } else { self.ssthresh };
    }
    /// Octets acquittés hors récupération : démarrage lent puis croissance linéaire.
    fn on_ack_progress(&mut self, acked: u32) {
        let mss = self.mss as u32;
        if self.cwnd < self.ssthresh {
            self.cwnd = self.cwnd.saturating_add(acked.min(mss));
        } else {
            self.cwnd = self
                .cwnd
                .saturating_add((mss * mss / self.cwnd.max(1)).max(1));
        }
        self.cwnd = self.cwnd.min(SND_CAP);
    }
    /// Fenêtre à annoncer (déjà décalée de notre échelle).
    fn adv_window(&self) -> u16 {
        (self.free() >> self.ws_offer.unwrap_or(0)).min(65535) as u16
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

type UdpKey = (Ipv4Addr, u16, Ipv4Addr, u16);

struct Udp {
    key: UdpKey,
    sock: UdpSocket,
    last_active: Instant,
    created: Instant,
    up: u64,
    down: u64,
    owner: Mac,
    /// Destinataire des réponses : la MAC de la dernière trame reçue de la carte.
    mac: Mac,
    /// Socket fourni par une sortie imposée : une erreur d'envoi retire le flux.
    via_egress: bool,
}

/// Un flux suivi par le NAT (statistiques par carte).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowInfo {
    pub tcp: bool,
    pub guest: Ipv4Addr,
    pub guest_port: u16,
    pub dst: Ipv4Addr,
    pub dst_port: u16,
    /// Octets de l'invité vers l'extérieur et de l'extérieur vers l'invité.
    pub up: u64,
    pub down: u64,
    pub age_secs: u64,
    pub owner: Mac,
}

/// Une réponse d'écho reçue par un fil de ping.
struct PingReply {
    mac: Mac,
    gip: Ipv4Addr,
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

/// Redirection « invité → commande de l'hôte » (comme `guestfwd=tcp:ADRESSE:PORT-cmd:COMMANDE` de
/// libslirp) : une connexion TCP de l'invité vers `ip:port` lance `command` avec le flux
/// sur son entrée et sa sortie standard (`smbd` en mode inetd pour le dossier partagé).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestFwd {
    pub ip: Ipv4Addr,
    pub port: u16,
    /// Ligne de commande découpée en arguments par [`split_command`] (guillemets simples ou
    /// doubles et antislash, comme `g_shell_parse_argv`) puis lancée directement : aucun shell.
    pub command: String,
    /// Carte (adresse MAC) à laquelle la redirection appartient : sur un réseau partagé par
    /// plusieurs VM, chacune a son propre `smbd`. `None` : tous les invités (mode historique).
    pub owner: Option<Mac>,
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
        split_command(command).map_err(|e| format!("--guestfwd : {e}"))?;
        Ok(Self {
            ip,
            port,
            command: command.to_string(),
            owner: None,
        })
    }
}

/// Découpe une ligne de commande en arguments sans rien interpréter d'autre : espaces, guillemets
/// simples (littéraux), guillemets doubles (antislash devant `"`, `\\`, `$` et `` ` ``) et antislash
/// hors guillemets. Pas d'expansion, de redirection ni de substitution : la commande est lancée
/// directement, jamais par un shell.
pub fn split_command(line: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut started = false;
    let mut it = line.chars();
    while let Some(c) = it.next() {
        match c {
            c if c.is_whitespace() => {
                if started {
                    args.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            '\'' => {
                started = true;
                loop {
                    match it.next() {
                        Some('\'') => break,
                        Some(c) => cur.push(c),
                        None => return Err("guillemet simple non fermé".into()),
                    }
                }
            }
            '"' => {
                started = true;
                loop {
                    match it.next() {
                        Some('"') => break,
                        Some('\\') => match it.next() {
                            Some(e @ ('"' | '\\' | '$' | '`')) => cur.push(e),
                            Some(e) => {
                                cur.push('\\');
                                cur.push(e);
                            }
                            None => return Err("guillemet double non fermé".into()),
                        },
                        Some(c) => cur.push(c),
                        None => return Err("guillemet double non fermé".into()),
                    }
                }
            }
            '\\' => {
                started = true;
                match it.next() {
                    Some(e) => cur.push(e),
                    None => return Err("antislash final".into()),
                }
            }
            c => {
                started = true;
                cur.push(c);
            }
        }
    }
    if started {
        args.push(cur);
    }
    if args.is_empty() {
        return Err("commande vide".into());
    }
    Ok(args)
}

/// Accepte la connexion venant de `expected` et ferme les autres : n'importe quel processus du Mac
/// peut se connecter à l'écoute éphémère avant nous, et parlerait alors à la VM à la place de smbd
/// (ou à smbd à la place de la VM).
fn accept_from(
    listener: &std::net::TcpListener,
    expected: std::net::SocketAddr,
) -> std::io::Result<TcpStream> {
    for _ in 0..16 {
        let (s, peer) = listener.accept()?;
        if peer == expected {
            return Ok(s);
        }
    }
    Err(std::io::Error::other(
        "connexions étrangères sur la boucle locale",
    ))
}

/// Lance `command` avec une extrémité d'une paire de sockets pour entrée et sortie ; renvoie
/// l'autre extrémité (non bloquante). Le processus est attendu par un fil (pas de zombie), qui
/// rend alors le jeton `slot`.
fn spawn_command_stream(command: &str, slot: Arc<()>) -> std::io::Result<TcpStream> {
    use std::net::TcpListener;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    // Paire de sockets TCP sur la boucle locale (et non AF_UNIX) : smbd interroge `getpeername`
    // sur son entrée standard pour nommer le client et refuse une adresse AF_UNIX
    // (« get_remote_hostname failed - Invalid argument »).
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let ours = TcpStream::connect(listener.local_addr()?)?;
    let theirs = accept_from(&listener, ours.local_addr()?)?;
    drop(listener);
    let _ = ours.set_nodelay(true);
    let _ = theirs.set_nodelay(true);
    let out = theirs.try_clone()?;
    // Lancement direct (`execve` de l'exécutable) : le processus de `smbd` est l'enfant du VMM,
    // sans `/bin/sh` intermédiaire à surveiller ni à interrompre.
    let argv = split_command(command).map_err(|e| std::io::Error::other(e.to_string()))?;
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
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
            drop(slot);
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

pub struct Nat {
    cfg: NatConfig,
    dhcp: Option<DhcpHandler>,
    /// Adresse MAC de chaque invité vu (apprise des trames reçues) : destinataire des réponses.
    hosts: HashMap<Ipv4Addr, Mac>,
    /// MAC source de la trame en cours de traitement (destinataire des réponses).
    cur_mac: Mac,
    /// Carte d'où vient la trame : elle seule décide de la sortie imposée, du `smbd` joignable et
    /// des plafonds, quelle que soit la MAC annoncée.
    cur_card: Mac,
    limits: Limits,
    pings: Slots,
    smbd: Slots,
    backlog: usize,
    out: FrameQueue,
    /// Appelé après dépôt de trames pour réveiller la remise à l'invité.
    notify: Box<dyn Fn() + Send>,
    guestfwd: Vec<GuestFwd>,
    last_debug: Instant,
    /// Trames vers l'invité abandonnées faute de place dans la file (diagnostic).
    dropped: u64,
    tcp: HashMap<TcpKey, Tcp>,
    udp: HashMap<UdpKey, Udp>,
    ip_id: u16,
    isn: u32,
    ping_tx: std::sync::mpsc::Sender<PingReply>,
    ping_rx: Receiver<PingReply>,
    /// Sorties imposées par carte (MAC), étape 15d. Vide : comportement inchangé.
    egress: HashMap<Mac, Arc<Egress>>,
    last_egress_check: Instant,
}

impl Nat {
    pub fn new(cfg: NatConfig, out: FrameQueue, notify: Box<dyn Fn() + Send>) -> Self {
        let (ping_tx, ping_rx) = std::sync::mpsc::channel();
        Self {
            cfg,
            dhcp: None,
            hosts: HashMap::new(),
            cur_mac: [0; 6],
            cur_card: [0; 6],
            limits: Limits::default(),
            pings: Slots::new(),
            smbd: Slots::new(),
            backlog: 0,
            out,
            notify,
            guestfwd: Vec::new(),
            last_debug: Instant::now(),
            dropped: 0,
            tcp: HashMap::new(),
            udp: HashMap::new(),
            ip_id: 1,
            isn: 0x1000_0000,
            ping_tx,
            ping_rx,
            egress: HashMap::new(),
            last_egress_check: Instant::now(),
        }
    }

    /// Impose (ou retire) la sortie d'une carte. Les flux en cours de la carte sont coupés : aucun
    /// ne doit continuer par l'ancien chemin.
    pub fn set_egress(&mut self, mac: Mac, e: Option<Arc<Egress>>) {
        match e {
            Some(e) => {
                self.egress.insert(mac, e);
            }
            None => {
                self.egress.remove(&mac);
            }
        }
        self.cut_flows(|m| *m == mac, None);
    }

    pub fn egress_of(&self, mac: &Mac) -> Option<&Arc<Egress>> {
        self.egress.get(mac)
    }

    /// Coupe les flux des cartes retenues par `pick` ; compte les coupures sur leur sortie.
    fn cut_flows(
        &mut self,
        pick: impl Fn(&Mac) -> bool,
        count: Option<&HashMap<Mac, Arc<Egress>>>,
    ) {
        let tk: Vec<TcpKey> = self
            .tcp
            .iter()
            .filter(|(_, f)| pick(&f.owner))
            .map(|(k, _)| *k)
            .collect();
        let mut per: HashMap<Mac, u64> = HashMap::new();
        for k in tk {
            if let Some(o) = self.tcp.get(&k).map(|f| f.owner) {
                *per.entry(o).or_default() += 1;
            }
            self.reset_flow(&k);
        }
        let before: Vec<Mac> = self
            .udp
            .values()
            .filter(|u| pick(&u.owner))
            .map(|u| u.owner)
            .collect();
        for o in before {
            *per.entry(o).or_default() += 1;
        }
        self.udp.retain(|_, u| !pick(&u.owner));
        if let Some(eg) = count {
            for (m, n) in per {
                if let Some(e) = eg.get(&m) {
                    e.note_cut(n);
                }
            }
        }
    }

    /// Oublie les flux d'une carte retirée, sans rien lui envoyer.
    pub fn forget_card(&mut self, mac: &Mac) {
        self.tcp.retain(|_, f| f.owner != *mac);
        self.udp.retain(|_, u| u.owner != *mac);
    }

    /// Destination réelle d'un flux de l'invité et sortie à utiliser. `None` : le flux n'a pas de
    /// sens avec une sortie imposée (refusé). Le Mac lui-même (passerelle) reste direct.
    fn route(
        &self,
        eg: &Option<Arc<Egress>>,
        dst: Ipv4Addr,
        dport: u16,
    ) -> Option<(Ipv4Addr, Option<Arc<Egress>>)> {
        let Some(e) = eg else {
            return Some((self.map_dst(dst), None));
        };
        let dns = dport == 53 && (dst == self.cfg.dns_ip || dst == self.cfg.gateway_ip);
        if dns {
            return Some((e.dns_server(), Some(e.clone())));
        }
        if dst == self.cfg.gateway_ip {
            return Some((Ipv4Addr::LOCALHOST, None)); // le Mac lui-même : pas de la sortie Internet
        }
        if dst == self.cfg.dns_ip {
            return None;
        }
        Some((dst, Some(e.clone())))
    }

    /// Flux TCP et UDP en cours (statistiques par carte).
    pub fn flows(&self) -> Vec<FlowInfo> {
        let now = Instant::now();
        let t = self.tcp.iter().map(|(k, f)| FlowInfo {
            tcp: true,
            guest: k.gip,
            guest_port: k.sport,
            dst: k.dst,
            dst_port: k.dport,
            up: f.up,
            down: f.down,
            age_secs: now.duration_since(f.created).as_secs(),
            owner: f.owner,
        });
        let u = self.udp.values().map(|f| FlowInfo {
            tcp: false,
            guest: f.key.0,
            guest_port: f.key.1,
            dst: f.key.2,
            dst_port: f.key.3,
            up: f.up,
            down: f.down,
            age_secs: now.duration_since(f.created).as_secs(),
            owner: f.owner,
        });
        t.chain(u).collect()
    }

    /// Ajoute une redirection invité → commande de l'hôte.
    pub fn add_guestfwd(&mut self, fwd: GuestFwd) {
        self.guestfwd.push(fwd);
    }

    /// Retire les redirections d'une carte (déconnexion).
    pub fn remove_guestfwd_of(&mut self, owner: &Mac) {
        self.guestfwd.retain(|g| g.owner.as_ref() != Some(owner));
    }

    /// Branche un serveur DHCP (port UDP 67) : la réponse part en diffusion vers l'invité.
    pub fn set_dhcp_handler(&mut self, h: DhcpHandler) {
        self.dhcp = Some(h);
    }

    /// Trame IPv4 vers l'invité `gip`.
    /// L'adresse MAC est celle de la carte qui a ouvert l'échange, jamais une table commune par
    /// adresse IP : une autre VM pourrait s'y inscrire et recevoir les réponses.
    fn ip_to_guest(
        &mut self,
        mac: Mac,
        gip: Ipv4Addr,
        src: Ipv4Addr,
        proto: u8,
        l4: &[u8],
    ) -> Vec<u8> {
        let id = self.next_id();
        build_ip_frame(mac, self.cfg.gateway_mac, id, src, gip, proto, l4)
    }

    fn push(&mut self, frame: Vec<u8>) {
        let mut q = self.out.lock().unwrap();
        if q.len() < MAX_OUT_FRAMES * 2 {
            q.push_back(frame);
        } else {
            self.dropped += 1;
        }
    }

    fn out_len(&self) -> usize {
        self.out.lock().unwrap().len() + self.backlog
    }

    /// Trames déjà sorties du NAT mais pas encore remises aux invités (files des cartes de
    /// `fv-netd`) : comptées dans la contre-pression qui suspend la lecture des sockets de l'hôte.
    pub fn set_backlog(&mut self, frames: usize) {
        self.backlog = frames;
    }

    fn next_id(&mut self) -> u16 {
        self.ip_id = self.ip_id.wrapping_add(1);
        self.ip_id
    }

    /// Adresse réelle (côté hôte) d'une destination de l'invité.
    fn map_dst(&self, ip: Ipv4Addr) -> Ipv4Addr {
        if ip == self.cfg.dns_ip {
            self.cfg.dns_upstream
        } else if ip == self.cfg.gateway_ip {
            Ipv4Addr::LOCALHOST
        } else {
            ip
        }
    }

    // -- Trames de l'invité -------------------------------------------------------------------

    pub fn handle_guest_frame(&mut self, frame: &[u8]) {
        self.handle_guest_frame_from(frame, None);
    }

    /// Comme [`Nat::handle_guest_frame`], pour une trame reçue sur le port de la carte `card`.
    /// `None` (mode `user`, un seul invité) : la carte est désignée par la MAC source.
    pub fn handle_guest_frame_from(&mut self, frame: &[u8], card: Option<Mac>) {
        if frame.len() < 14 {
            return;
        }
        self.cur_mac = eth_src(frame).unwrap_or([0; 6]);
        self.cur_card = card.unwrap_or(self.cur_mac);
        match be16(frame, 12) {
            ETH_ARP => self.handle_arp(frame),
            ETH_IP => {
                let only = self.cfg.only_src;
                if let Some(ip) = parse_ip(frame).filter(|i| {
                    // Source usurpée : abandon (0.0.0.0 reste permis pour le DHCP).
                    i.src == Ipv4Addr::UNSPECIFIED || only.map_or(true, |o| i.src == o)
                }) {
                    // Ne sert qu'à la détection de doublon du mode historique (un seul /24).
                    if self.cfg.arp_whole_subnet
                        == Some([ip.src.octets()[0], ip.src.octets()[1], ip.src.octets()[2]])
                    {
                        self.hosts.insert(ip.src, self.cur_mac);
                    }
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
        let sender = ip4(a, 14);
        let o = target.octets();
        let answer = if let Some(base) = self.cfg.arp_whole_subnet {
            // Mode historique : toute adresse du /24 sauf l'invité lui-même (détection de doublon).
            target != sender
                && Some(target) != self.cfg.only_src
                && o[..3] == base
                && !self.hosts.contains_key(&target)
        } else {
            self.cfg.is_gateway_addr(target) || self.cfg.extra_ips.contains(&target)
        };
        if !answer {
            return;
        }
        let r = build_arp_reply(
            self.cfg.gateway_mac,
            target,
            a[8..14].try_into().unwrap_or([0; 6]),
            a[14..18].try_into().unwrap_or([0; 4]),
        );
        self.push(r);
    }

    fn handle_icmp(&mut self, ip: &Ip) {
        let p = ip.payload;
        if p.len() < 8 || p[0] != 8 {
            return; // seulement les requêtes d'écho
        }
        let (id, seq) = (be16(p, 4), be16(p, 6));
        if self.cfg.is_gateway_addr(ip.dst) {
            self.send_echo_reply(self.cur_mac, ip.src, ip.dst, id, seq, &p[8..]);
            return;
        }
        if forbidden_dst(ip.dst) || self.cfg.in_subnet(ip.dst) {
            return; // destination interdite ou locale sans propriétaire : ni relais ni réponse
        }
        let eg = self.egress.get(&self.cur_card).cloned();
        let (mac, gip, dst, tx, src, data) = (
            self.cur_mac,
            ip.src,
            self.map_dst(ip.dst),
            self.ping_tx.clone(),
            ip.dst,
            p[8..].to_vec(),
        );
        if let Some(e) = &eg {
            if e.blocked().is_some() {
                e.note_refused();
                return;
            }
        }
        let Some(slot) = take_slot(&mut self.pings, self.cur_card, self.limits.pings) else {
            return;
        };
        // Un fil par ping : le noyau (socket ICMP « datagramme ») fait le travail.
        let _ = std::thread::Builder::new()
            .name("slirp-ping".into())
            .spawn(move || {
                let reply = match &eg {
                    // Sortie imposée : par l'interface liée ; par un proxy : pas d'ICMP.
                    Some(e) => e.ping(dst, id, seq, &data),
                    None => host_ping(dst, id, seq, &data),
                };
                drop(slot);
                if let Some(d) = reply {
                    let _ = tx.send(PingReply {
                        mac,
                        gip,
                        guest_src: src,
                        dst: src,
                        id,
                        seq,
                        data: d,
                    });
                }
            });
    }

    fn send_echo_reply(
        &mut self,
        mac: Mac,
        gip: Ipv4Addr,
        from: Ipv4Addr,
        id: u16,
        seq: u16,
        data: &[u8],
    ) {
        let mut icmp = vec![0u8, 0, 0, 0];
        icmp.extend_from_slice(&id.to_be_bytes());
        icmp.extend_from_slice(&seq.to_be_bytes());
        icmp.extend_from_slice(data);
        let c = checksum(&icmp);
        icmp[2..4].copy_from_slice(&c.to_be_bytes());
        let f = self.ip_to_guest(mac, gip, from, PROTO_ICMP, &icmp);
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
            if let Some(h) = self.dhcp.as_mut() {
                if let Some(r) = h(data) {
                    let udp = build_udp(self.cfg.gateway_ip, Ipv4Addr::BROADCAST, 67, 68, &r);
                    let id = self.next_id();
                    let f = build_ip_frame(
                        BROADCAST_MAC,
                        self.cfg.gateway_mac,
                        id,
                        self.cfg.gateway_ip,
                        Ipv4Addr::BROADCAST,
                        PROTO_UDP,
                        &udp,
                    );
                    self.push(f);
                }
            }
            return;
        }
        if forbidden_dst(ip.dst) || ip.dst == self.cfg.broadcast {
            return; // diffusion, multicast, boucle locale, etc. : non relayés
        }
        if self.cfg.in_subnet(ip.dst) && !self.cfg.is_gateway_addr(ip.dst) {
            return; // adresse locale sans propriétaire ici
        }
        let key = (ip.src, sport, ip.dst, dport);
        if self.udp.get(&key).is_some_and(|f| f.owner != self.cur_card) {
            return; // flux d'une autre carte (adresse IP usurpée)
        }
        if !self.udp.contains_key(&key) {
            let card = self.cur_card;
            if self.udp.values().filter(|u| u.owner == card).count() >= self.limits.udp {
                return;
            }
            let eg0 = self.egress.get(&card).cloned();
            let Some((real, eg)) = self.route(&eg0, ip.dst, dport) else {
                return;
            };
            let dns = dport == 53 && (ip.dst == self.cfg.dns_ip || ip.dst == self.cfg.gateway_ip);
            let (sock, via_egress) = match &eg {
                Some(e) => match e.udp_flow(SocketAddrV4::new(real, dport), dns) {
                    Ok(Some(s)) => (s, true),
                    Ok(None) => return, // UDP impossible par cette sortie
                    Err(_) => {
                        e.note_refused();
                        return;
                    }
                },
                None => {
                    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
                        return;
                    };
                    if sock.connect(SocketAddrV4::new(real, dport)).is_err() {
                        return;
                    }
                    let _ = sock.set_nonblocking(true);
                    (sock, false)
                }
            };
            self.udp.insert(
                key,
                Udp {
                    key,
                    sock,
                    last_active: Instant::now(),
                    created: Instant::now(),
                    up: 0,
                    down: 0,
                    owner: card,
                    mac: self.cur_mac,
                    via_egress,
                },
            );
        }
        if let Some(f) = self.udp.get_mut(&key) {
            f.last_active = Instant::now();
            f.up += data.len() as u64;
            f.mac = self.cur_mac;
            if let Err(e) = f.sock.send(data) {
                // Fil auxiliaire parti (proxy sans UDP, association close) : le flux est retiré.
                if f.via_egress && e.kind() != std::io::ErrorKind::WouldBlock {
                    self.udp.remove(&key);
                }
            }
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
        let ws = if mss_opt {
            self.tcp.get(key).and_then(|f| f.ws_offer)
        } else {
            None
        };
        let hlen = if mss_opt {
            if ws.is_some() {
                28
            } else {
                24
            }
        } else {
            20
        };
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
            if let Some(sh) = ws {
                s[24..28].copy_from_slice(&[1, 3, 3, sh]); // NOP, échelle de fenêtre
            }
        }
        s.extend_from_slice(data);
        let c = l4_checksum(key.dst, key.gip, PROTO_TCP, &s);
        s[16..18].copy_from_slice(&c.to_be_bytes());
        let mac = self.tcp.get(key).map_or(self.cur_mac, |f| f.mac);
        let f = self.ip_to_guest(mac, key.gip, key.dst, PROTO_TCP, &s);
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
            gip: ip.src,
            sport: be16(t, 0),
            dst: ip.dst,
            dport: be16(t, 2),
        };
        let (seq, ack, flags, wnd) = (be32(t, 4), be32(t, 8), t[13], u32::from(be16(t, 14)));
        let payload = &t[doff..];

        if self.tcp.get(&key).is_some_and(|f| f.owner != self.cur_card) {
            return; // flux d'une autre carte (adresse IP usurpée) : ni touché ni répondu
        }
        if let Some(f) = self.tcp.get_mut(&key) {
            f.mac = self.cur_mac;
        }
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
            let mut guest_ws: Option<u8> = None;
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
                            guest_ws = Some(t[i + 2].min(14));
                        }
                        i += l;
                    }
                }
            }
            let src_mac = self.cur_card;
            let eg0 = self.egress.get(&src_mac).cloned();
            let guestfwd_hit = self.guestfwd.iter().any(|g| {
                g.ip == ip.dst && g.port == key.dport && g.owner.map_or(true, |o| o == src_mac)
            });
            if (!guestfwd_hit && forbidden_dst(ip.dst))
                || self.tcp.values().filter(|f| f.owner == src_mac).count() >= self.limits.tcp
            {
                self.send_rst_for(&key, seq, ack, flags, payload.len());
                return;
            }
            let routed = if guestfwd_hit {
                Some((self.map_dst(ip.dst), None))
            } else {
                self.route(&eg0, ip.dst, key.dport)
            };
            let Some((real_ip, eg)) = routed else {
                self.send_rst_for(&key, seq, ack, flags, payload.len());
                return;
            };
            let real = SocketAddrV4::new(real_ip, key.dport);
            let fwd = self
                .guestfwd
                .iter()
                .find(|g| {
                    g.ip == ip.dst && g.port == key.dport && g.owner.map_or(true, |o| o == src_mac)
                })
                .map(|g| {
                    take_slot(&mut self.smbd, src_mac, self.limits.smbd)
                        .ok_or_else(|| std::io::Error::other("trop de processus pour cette carte"))
                        .and_then(|slot| spawn_command_stream(&g.command, slot))
                });
            if fwd.is_none() && self.cfg.in_subnet(ip.dst) && !self.cfg.is_gateway_addr(ip.dst) {
                // Adresse locale sans service : refus immédiat.
                self.send_rst_for(&key, seq, ack, flags, payload.len());
                return;
            }
            let conn = match fwd {
                Some(r) => r.map(|s| (s, false)),
                None => match &eg {
                    Some(e) => {
                        if e.blocked().is_some() {
                            e.note_refused();
                        }
                        e.tcp_connect(real)
                    }
                    None => connect_nonblocking(real).map(|s| (s, false)),
                },
            };
            match conn {
                Ok((sock, proxied)) => {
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
                            snd_shift: guest_ws.unwrap_or(0),
                            // Échelle négociée seulement si l'invité l'a proposée (RFC 7323).
                            ws_offer: (self.cfg.fast && guest_ws.is_some()).then_some(WS_SHIFT),
                            cap: if self.cfg.fast && guest_ws.is_some() {
                                BIG_WINDOW
                            } else {
                                RECV_WINDOW
                            },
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
                            up: 0,
                            down: 0,
                            owner: src_mac,
                            mac: self.cur_mac,
                            proxied,
                            dup_acks: 0,
                            retx: 0,
                            recover: None,
                            rexmit_nxt: 0,
                            backoff: 0,
                            // Fenêtre initiale généreuse : le lien virtuel n'a ni délai ni file.
                            cwnd: (10 * mss.clamp(100, MSS) as u32).max(32 * 1024),
                            ssthresh: SND_CAP,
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
                f.dup_acks = 0;
                f.backoff = 0;
                if f.recover.is_none() {
                    f.on_ack_progress(acked as u32);
                }
                match f.recover {
                    Some(r) if seq_diff(r, ack) > 0 && !f.unacked.is_empty() => {
                        // ACK partiel en récupération : la perte continue. On renvoie la suite au
                        // rythme des ACK (autant d'octets que d'acquittés, au moins 2 segments), jamais
                        // plus que ce qui était en vol au moment du délai : pas d'effet boule de neige.
                        if seq_diff(ack, f.rexmit_nxt) > 0 {
                            f.rexmit_nxt = ack;
                        }
                        let seg = f.mss;
                        let budget = (acked as usize).max(2 * seg);
                        let until = seq_diff(r, f.rexmit_nxt).max(0) as usize;
                        let off = seq_diff(f.rexmit_nxt, ack).max(0) as usize;
                        let n = budget.min(until).min(f.unacked.len().saturating_sub(off));
                        if n > 0 {
                            let data: Vec<u8> =
                                f.unacked.iter().skip(off).take(n).copied().collect();
                            let (rcv, w, k, start) = (f.rcv_nxt, f.adv_window(), key, f.rexmit_nxt);
                            f.rexmit_nxt = f.rexmit_nxt.wrapping_add(n as u32);
                            f.retx += data.chunks(seg).count() as u64;
                            f.guest_wnd = wnd << f.snd_shift;
                            for (i, c) in data.chunks(seg).enumerate() {
                                let sq = start.wrapping_add((i * seg) as u32);
                                self.send_tcp(&k, F_ACK | F_PSH, sq, rcv, w, c, false);
                            }
                            return;
                        }
                    }
                    Some(r) if seq_diff(r, ack) <= 0 => f.recover = None,
                    _ => {}
                }
            } else if acked == 0
                && payload.is_empty()
                && flags & (F_SYN | F_FIN | F_RST) == 0
                && !f.unacked.is_empty()
            {
                // ACK en double : un segment manque côté invité. Dès le troisième, on retransmet les
                // premiers segments non acquittés sans attendre le délai (RFC 5681 §3.2).
                // Ne comptent pas (RFC 5681 §2) : un ACK qui change la fenêtre (mise à jour de
                // fenêtre), ni ceux reçus pendant une récupération déjà en cours (NewReno) : les
                // doublons renvoyés font répondre l'invité par d'autres ACK en double.
                let window_same = wnd << f.snd_shift == f.guest_wnd;
                if window_same && f.recover.is_none() {
                    f.dup_acks += 1;
                }
                if window_same && f.recover.is_none() && f.dup_acks == 3 {
                    let seg = f.mss;
                    let n = f.unacked.len().min(seg * 4);
                    let data: Vec<u8> = f.unacked.iter().take(n).copied().collect();
                    let (rcv, w, snd_una, k) = (f.rcv_nxt, f.adv_window(), f.snd_una, key);
                    f.last_tx = Instant::now();
                    f.on_loss(false);
                    f.recover = Some(f.snd_nxt);
                    f.rexmit_nxt = f.snd_una.wrapping_add(n as u32);
                    f.retx += data.chunks(seg).count() as u64;
                    f.guest_wnd = wnd << f.snd_shift;
                    for (i, c) in data.chunks(seg).enumerate() {
                        let seq = snd_una.wrapping_add((i * seg) as u32);
                        self.send_tcp(&k, F_ACK | F_PSH, seq, rcv, w, c, false);
                    }
                    return;
                }
            }
            f.guest_wnd = wnd << f.snd_shift;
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
                let room = f.free();
                let take = data.len().min(room);
                f.up += take as u64;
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
            // Mode débit : on pousse tout de suite vers l'hôte au lieu d'attendre le prochain tour
            // de `poll` (la fenêtre annoncée reflète alors l'espace réellement libre).
            if self.cfg.fast {
                while !f.host_wbuf.is_empty() {
                    let (a, _) = f.host_wbuf.as_slices();
                    match f.sock.write(a) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            f.host_wbuf.drain(..n);
                        }
                    }
                }
            }
            let (sn, rn, w) = (f.snd_nxt, f.rcv_nxt, f.adv_window());
            self.send_tcp(&key, F_ACK, sn, rn, w, &[], false);
        }
    }

    // -- Boucle d'événements ------------------------------------------------------------------

    /// Ajoute à `fds` les descripteurs que le NAT veut surveiller ; les étiquettes renvoyées
    /// servent à [`Nat::handle_events`] avec la tranche `fds[base..]` ajoutée ici.
    pub fn poll_fds(&self, fds: &mut Vec<libc::pollfd>) -> NatTags {
        let mut tags = Vec::new();
        let room_out = self.out_len() < MAX_OUT_FRAMES;
        for (k, f) in &self.tcp {
            let mut ev = 0;
            match f.state {
                TcpState::Connecting => {
                    ev |= if f.proxied {
                        libc::POLLIN
                    } else {
                        libc::POLLOUT
                    }
                }
                TcpState::Established => {
                    let in_flight = seq_diff(f.snd_nxt, f.snd_una).max(0) as u32;
                    if room_out && !f.host_eof && in_flight < f.send_limit() {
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
        NatTags(tags)
    }

    /// Traite les événements lus par `poll(2)` sur la tranche de [`Nat::poll_fds`], puis les
    /// réponses de ping et les minuteries.
    pub fn handle_events(&mut self, fds: &[libc::pollfd], tags: NatTags) {
        for (fd, tag) in fds.iter().zip(tags.0) {
            if fd.revents == 0 {
                continue;
            }
            match tag {
                Tag::Tcp(k) => self.tcp_event(&k, fd.revents),
                Tag::Udp(k) => self.udp_event(&k),
            }
        }
        self.tick();
    }

    /// Réponses de ping, minuteries (retransmissions, délais) et signal de remise à l'invité.
    pub fn tick(&mut self) {
        self.drain_pings();
        self.timers();
        if !self.out.lock().unwrap().is_empty() {
            (self.notify)();
        }
    }

    /// Une itération : attend jusqu'à `timeout_ms` les événements des sockets (et de `wake_fd`),
    /// traite les connexions, lectures et écritures, puis les minuteries. Renvoie `true` si le
    /// descripteur de réveil est lisible.
    pub fn poll_once(&mut self, wake_fd: Option<i32>, timeout_ms: i32) -> bool {
        let mut fds: Vec<libc::pollfd> = Vec::new();
        if let Some(fd) = wake_fd {
            fds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let base = fds.len();
        let tags = self.poll_fds(&mut fds);
        // SAFETY: tableau de pollfd valide pendant l'appel.
        unsafe {
            libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms);
        }
        let woken = base == 1 && fds[0].revents != 0;
        self.handle_events(&fds[base..], tags);
        woken
    }

    fn drain_pings(&mut self) {
        while let Ok(r) = self.ping_rx.try_recv() {
            let _ = r.dst;
            self.send_echo_reply(r.mac, r.gip, r.guest_src, r.id, r.seq, &r.data);
        }
    }

    fn udp_event(&mut self, key: &UdpKey) {
        let mut buf = vec![0u8; 65535];
        loop {
            let Some(u) = self.udp.get_mut(key) else {
                return;
            };
            match u.sock.recv(&mut buf) {
                Ok(n) => {
                    u.last_active = Instant::now();
                    u.down += n as u64;
                    let (gip, sport, dst, dport) = u.key;
                    let mac = u.mac;
                    // Les datagrammes trop gros pour la MTU de l'invité sont abandonnés.
                    if n <= 1472 {
                        let udp = build_udp(dst, gip, dport, sport, &buf[..n]);
                        let f = self.ip_to_guest(mac, gip, dst, PROTO_UDP, &udp);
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
            // Connexion directe : `POLLOUT` puis `SO_ERROR`. Par un proxy : octet `K` ou `F`.
            let done = if f.proxied {
                if revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP) != 0 {
                    let mut b = [0u8; 1];
                    match f.sock.read(&mut b) {
                        Ok(1) => Some(b[0] == b'K'),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => None,
                        _ => Some(false),
                    }
                } else {
                    None
                }
            } else if revents & (libc::POLLOUT | libc::POLLERR | libc::POLLHUP) != 0 {
                Some(so_error(&f.sock) == 0)
            } else {
                None
            };
            if let Some(connected) = done {
                if connected {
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
                    self.send_tcp(&k, F_RST | F_ACK, 0, rcv, 0, &[], false);
                    self.tcp.remove(&k);
                }
            }
            return;
        }
        // Écriture vers l'hôte.
        if revents & libc::POLLOUT != 0 {
            let window_before = f.free();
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
            let window_after = f.free();
            if window_before < 2 * f.mss && window_after >= window_before + f.mss {
                let (sn, rn, k, w) = (f.snd_nxt, f.rcv_nxt, *key, f.adv_window());
                self.send_tcp(&k, F_ACK, sn, rn, w, &[], false);
                return;
            }
        }
        // Lecture depuis l'hôte (dans la limite de la fenêtre de l'invité), en rafale en mode débit.
        if revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 && !f.host_eof {
            let burst = if self.cfg.fast { READ_BURST } else { 1 };
            for _ in 0..burst {
                let Some(f) = self.tcp.get_mut(key) else {
                    return;
                };
                let in_flight = seq_diff(f.snd_nxt, f.snd_una).max(0) as usize;
                let room = (f.send_limit() as usize)
                    .saturating_sub(in_flight)
                    .min(f.mss);
                if room == 0 {
                    break;
                }
                let mut buf = vec![0u8; room];
                match f.sock.read(&mut buf) {
                    Ok(0) => {
                        f.host_eof = true;
                        break;
                    }
                    Ok(n) => {
                        f.last_active = Instant::now();
                        f.down += n as u64;
                        let seq = f.snd_nxt;
                        f.snd_nxt = f.snd_nxt.wrapping_add(n as u32);
                        f.unacked.extend(&buf[..n]);
                        f.last_tx = Instant::now();
                        let (rcv, w, k) = (f.rcv_nxt, f.adv_window(), *key);
                        self.send_tcp(&k, F_ACK | F_PSH, seq, rcv, w, &buf[..n], false);
                        if self.out_len() >= MAX_OUT_FRAMES {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        let k = *key;
                        self.reset_flow(&k);
                        return;
                    }
                }
            }
        }
    }

    fn reset_flow(&mut self, key: &TcpKey) {
        if let Some((snd, rcv)) = self.tcp.get(key).map(|f| (f.snd_nxt, f.rcv_nxt)) {
            self.send_tcp(key, F_RST | F_ACK, snd, rcv, 0, &[], false);
            self.tcp.remove(key);
        }
    }

    fn timers(&mut self) {
        let now = Instant::now();
        // Coupure de sécurité (étape 15d) : les flux des cartes dont la sortie est coupée tombent.
        if !self.egress.is_empty()
            && now.duration_since(self.last_egress_check) >= Duration::from_millis(250)
        {
            self.last_egress_check = now;
            let blocked: Vec<Mac> = self
                .egress
                .iter()
                .filter(|(_, e)| e.blocked().is_some())
                .map(|(m, _)| *m)
                .collect();
            if !blocked.is_empty() {
                let eg = self.egress.clone();
                self.cut_flows(|m| blocked.contains(m), Some(&eg));
            }
        }
        if let Some(path) = std::env::var_os("FV_NAT_DEBUG") {
            if now.duration_since(self.last_debug) >= Duration::from_secs(2) {
                self.last_debug = now;
                if let Ok(mut file) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                {
                    use std::io::Write as _;
                    for (k, f) in &self.tcp {
                        let _ = writeln!(
                            file,
                            "{}:{} -> {}:{} una={} nxt={} unacked={} wnd={} wbuf={} rcv={} retx={} dup={} down={} up={} eof={} out={} dropped={}",
                            k.gip, k.sport, k.dst, k.dport, f.snd_una, f.snd_nxt, f.unacked.len(),
                            f.guest_wnd, f.host_wbuf.len(), f.rcv_nxt, f.retx, f.dup_acks, f.down,
                            f.up, f.host_eof, self.out_len(), self.dropped
                        );
                    }
                }
            }
        }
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
                        self.send_tcp(&k, F_RST | F_ACK, 0, rcv, 0, &[], false);
                        self.tcp.remove(&k);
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
            if now.duration_since(f.last_tx) >= RTO * (1 << f.backoff.min(3)) {
                if !f.unacked.is_empty() {
                    // Délai écoulé sans progrès : on renvoie une petite fenêtre (jusqu'à 16
                    // segments) plutôt qu'un seul, sinon chaque perte d'une rafale coûte un délai.
                    let seg = f.mss;
                    let n = f.unacked.len().min(seg * RECOVERY_SEGS);
                    f.on_loss(true);
                    f.recover = Some(f.snd_nxt);
                    f.backoff += 1;
                    f.rexmit_nxt = f.snd_una.wrapping_add(n as u32);
                    let data: Vec<u8> = f.unacked.iter().take(n).copied().collect();
                    let (rcv, w, snd_una) = (f.rcv_nxt, f.adv_window(), f.snd_una);
                    f.last_tx = now;
                    f.retx += data.chunks(seg).count() as u64;
                    for (i, c) in data.chunks(seg).enumerate() {
                        let seq = snd_una.wrapping_add((i * seg) as u32);
                        self.send_tcp(&k, F_ACK | F_PSH, seq, rcv, w, c, false);
                    }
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
            // Les réponses aux trames de l'invité (ACK, retransmissions, fenêtre) partent tout de
            // suite : avant, elles attendaient la fin du `poll` suivant (jusqu'à 20 ms), ce qui
            // rythmait la récupération après une perte à un tour de 20 ms (étape 21a).
            if !self.out.lock().unwrap().is_empty() {
                (self.notify)();
            }
        }
    }
}

/// Ping sortant par socket ICMP « datagramme » (sans privilège sur macOS) ; renvoie les données
/// de la réponse, ou `None` (délai de 2 s, ou socket indisponible).
fn host_ping(dst: Ipv4Addr, id: u16, seq: u16, data: &[u8]) -> Option<Vec<u8>> {
    host_ping_bound(dst, id, seq, data, None)
}

/// Comme [`host_ping`], mais lié à l'interface d'index `bound` (sortie imposée, étape 15d).
pub fn host_ping_bound(
    dst: Ipv4Addr,
    id: u16,
    seq: u16,
    data: &[u8],
    bound: Option<u32>,
) -> Option<Vec<u8>> {
    // SAFETY: socket créé et refermé ici ; tampons locaux.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_ICMP);
        if fd < 0 {
            return None;
        }
        if let Some(i) = bound {
            if crate::egress::bind_to_interface(fd, i, false).is_err() {
                libc::close(fd);
                return None;
            }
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
    use crate::testkit::*;
    use std::net::TcpListener;

    const GW: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
    const DNS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);
    const SMB: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 4);
    const GW_MAC: Mac = [0x52, 0x55, 10, 0, 2, 2];
    const A_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 100);
    const A_MAC: Mac = [0x52, 0x54, 0, 0, 0, 0xa];
    const B_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 101);
    const B_MAC: Mac = [0x52, 0x54, 0, 0, 0, 0xb];

    fn new_nat() -> (Nat, FrameQueue) {
        let q: FrameQueue = Arc::default();
        let cfg = NatConfig {
            gateway_ip: GW,
            gateway_mac: GW_MAC,
            dns_ip: DNS,
            broadcast: Ipv4Addr::new(10, 0, 2, 255),
            extra_ips: vec![SMB],
            arp_whole_subnet: None,
            only_src: None,
            subnet: Some((Ipv4Addr::new(10, 0, 2, 0), 24)),
            dns_upstream: Ipv4Addr::LOCALHOST,
            fast: false,
        };
        let s = Nat::new(cfg, q.clone(), Box::new(|| {}));
        (s, q)
    }

    fn from_guest(mac: Mac, ip: Ipv4Addr, dst: Ipv4Addr, proto: u8, l4: &[u8]) -> Vec<u8> {
        build_ip_frame(GW_MAC, mac, 1, ip, dst, proto, l4)
    }

    fn arp_request(mac: Mac, ip: Ipv4Addr, target: Ipv4Addr) -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(&BROADCAST_MAC);
        f.extend_from_slice(&mac);
        f.extend_from_slice(&ETH_ARP.to_be_bytes());
        f.extend_from_slice(&[0, 1, 8, 0, 6, 4, 0, 1]);
        f.extend_from_slice(&mac);
        f.extend_from_slice(&ip.octets());
        f.extend_from_slice(&[0; 6]);
        f.extend_from_slice(&target.octets());
        f
    }

    #[test]
    fn arp_seulement_pour_les_adresses_de_la_passerelle() {
        let (mut s, q) = new_nat();
        for target in [GW, DNS, SMB] {
            s.handle_guest_frame(&arp_request(A_MAC, A_IP, target));
            let r = take(&q);
            assert_eq!(r.len(), 1, "{target}");
            assert_eq!(&r[0][22..28], &GW_MAC);
            assert_eq!(&r[0][28..32], &target.octets());
            assert_eq!(&r[0][0..6], &A_MAC, "réponse vers le demandeur");
        }
        // Un pair du réseau n'est pas l'affaire de la passerelle : il répond lui-même.
        s.handle_guest_frame(&arp_request(A_MAC, A_IP, B_IP));
        assert!(take(&q).is_empty());
    }

    #[test]
    fn ping_de_la_passerelle_vers_le_bon_invite() {
        let (mut s, q) = new_nat();
        for (mac, ip) in [(A_MAC, A_IP), (B_MAC, B_IP)] {
            let mut icmp = vec![8u8, 0, 0, 0, 0x12, 0x34, 0, 7];
            icmp.extend_from_slice(b"abcd");
            let c = checksum(&icmp);
            icmp[2..4].copy_from_slice(&c.to_be_bytes());
            s.handle_guest_frame(&from_guest(mac, ip, GW, PROTO_ICMP, &icmp));
            let r = take(&q);
            assert_eq!(&r[0][0..6], &mac, "la réponse va à l'invité demandeur");
            let p = parse_ip(&r[0]).unwrap();
            assert_eq!((p.src, p.dst), (GW, ip));
            assert_eq!(p.payload[0], 0);
            assert_eq!(&p.payload[8..], b"abcd");
            assert_eq!(checksum(p.payload), 0);
        }
    }

    #[test]
    fn udp_relaye_deux_invites_meme_port_source() {
        let srv = UdpSocket::bind("127.0.0.1:0").unwrap();
        srv.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let port = srv.local_addr().unwrap().port();
        let (mut s, q) = new_nat();
        // Deux invités, même port source, même destination : deux flux distincts.
        for (mac, ip, msg) in [(A_MAC, A_IP, "A"), (B_MAC, B_IP, "B")] {
            let udp = build_udp(ip, GW, 40000, port, msg.as_bytes());
            s.handle_guest_frame(&from_guest(mac, ip, GW, PROTO_UDP, &udp));
            let mut b = [0u8; 64];
            let (n, from) = srv.recv_from(&mut b).unwrap();
            assert_eq!(&b[..n], msg.as_bytes());
            srv.send_to(format!("re{msg}").as_bytes(), from).unwrap();
            let r = pump(
                || {
                    s.poll_once(None, 10);
                },
                &q,
                |f| !f.is_empty(),
            );
            assert_eq!(&r[0][0..6], &mac);
            let ip4 = parse_ip(&r[0]).unwrap();
            assert_eq!((ip4.src, ip4.dst), (GW, ip));
            assert_eq!(&ip4.payload[8..], format!("re{msg}").as_bytes());
            assert_eq!(l4_checksum(ip4.src, ip4.dst, PROTO_UDP, ip4.payload), 0);
        }
    }

    #[test]
    fn dhcp_branche_repond_en_diffusion() {
        let (mut s, q) = new_nat();
        s.set_dhcp_handler(Box::new(|d| Some(d.to_vec())));
        let udp = build_udp(Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, 68, 67, b"bootp");
        s.handle_guest_frame(&from_guest(
            A_MAC,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::BROADCAST,
            PROTO_UDP,
            &udp,
        ));
        let r = take(&q);
        assert_eq!(r.len(), 1);
        assert_eq!(&r[0][0..6], &BROADCAST_MAC);
        assert_eq!(&parse_ip(&r[0]).unwrap().payload[8..], b"bootp");
    }

    #[test]
    fn adresse_locale_sans_service_refusee() {
        let (mut s, q) = new_nat();
        s.handle_guest_frame(&from_guest(
            A_MAC,
            A_IP,
            Ipv4Addr::new(10, 0, 2, 50),
            PROTO_TCP,
            &tcp_seg(50002, 80, 7, 0, F_SYN, &[]),
        ));
        let r = take(&q);
        let (_, ack, flags, _) = tcp_of(&r[0]);
        assert_ne!(flags & F_RST, 0);
        assert_eq!(ack, 8);
    }

    #[test]
    fn tcp_poignee_donnees_dans_les_deux_sens_et_fermeture() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (mut s, q) = new_nat();
        let step = |s: &mut Nat| {
            s.poll_once(None, 10);
        };
        let (gsport, gisn) = (50000u16, 1000u32);
        let lo = GW;
        s.handle_guest_frame(&from_guest(
            A_MAC,
            A_IP,
            lo,
            PROTO_TCP,
            &tcp_seg(gsport, port, gisn, 0, F_SYN, &[]),
        ));
        let (mut peer, _) = l.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let r = pump(|| step(&mut s), &q, |f| !f.is_empty());
        let (iss, ack, flags, _) = tcp_of(&r[0]);
        assert_eq!(flags, F_SYN | F_ACK);
        assert_eq!(ack, gisn + 1);
        assert_eq!(&r[0][0..6], &A_MAC);
        let sn = gisn + 1;
        s.handle_guest_frame(&from_guest(
            A_MAC,
            A_IP,
            lo,
            PROTO_TCP,
            &tcp_seg(gsport, port, sn, iss + 1, F_ACK | F_PSH, b"GET /"),
        ));
        let r = take(&q);
        let (_, ack, flags, _) = tcp_of(&r[0]);
        assert_eq!((flags, ack), (F_ACK, sn + 5), "données acquittées");
        let _ = pump(
            || {
                step(&mut s);
                std::thread::sleep(Duration::from_millis(20));
            },
            &q,
            |_| true,
        );
        let mut b = [0u8; 16];
        let n = peer.read(&mut b).unwrap();
        assert_eq!(&b[..n], b"GET /");
        peer.write_all(b"HTTP/1.0 200 OK").unwrap();
        let r = pump(
            || step(&mut s),
            &q,
            |f| f.iter().any(|x| tcp_of(x).3 == b"HTTP/1.0 200 OK"),
        );
        let data = r.iter().find(|x| !tcp_of(x).3.is_empty()).unwrap();
        let (seq, _, _, d) = tcp_of(data);
        assert_eq!(seq, iss + 1);
        s.handle_guest_frame(&from_guest(
            A_MAC,
            A_IP,
            lo,
            PROTO_TCP,
            &tcp_seg(gsport, port, sn + 5, seq + d.len() as u32, F_ACK, &[]),
        ));
        drop(peer);
        let r = pump(
            || step(&mut s),
            &q,
            |f| f.iter().any(|x| tcp_of(x).2 & F_FIN != 0),
        );
        assert!(r.iter().any(|x| tcp_of(x).2 & F_FIN != 0));
    }

    #[test]
    fn tcp_connexion_refusee_donne_un_rst() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let (mut s, q) = new_nat();
        s.handle_guest_frame(&from_guest(
            A_MAC,
            A_IP,
            GW,
            PROTO_TCP,
            &tcp_seg(50001, port, 7, 0, F_SYN, &[]),
        ));
        let r = pump(
            || {
                s.poll_once(None, 10);
            },
            &q,
            |f| !f.is_empty(),
        );
        let (_, ack, flags, _) = tcp_of(&r[0]);
        assert_ne!(flags & F_RST, 0);
        assert_eq!(ack, 8);
    }

    #[test]
    fn guestfwd_analyse() {
        let g = GuestFwd::parse("10.0.2.4:445=/usr/bin/smbd -l '/a b' -s c").unwrap();
        assert_eq!(
            (g.ip, g.port, g.command.as_str()),
            (SMB, 445, "/usr/bin/smbd -l '/a b' -s c")
        );
        assert!(g.owner.is_none());
        assert!(GuestFwd::parse("10.0.2.4:445").is_err());
        assert!(GuestFwd::parse("10.0.2.4=cat").is_err());
        assert!(GuestFwd::parse("x:445=cat").is_err());
        assert!(GuestFwd::parse("10.0.2.4:445= ").is_err());
    }

    #[test]
    fn decoupe_de_la_ligne_de_commande() {
        let v = |l: &str| split_command(l).unwrap();
        assert_eq!(
            v("/usr/bin/smbd -l /a -s c"),
            ["/usr/bin/smbd", "-l", "/a", "-s", "c"]
        );
        // Forme produite par `shell_quote` du partage : chemins avec espaces et apostrophes.
        assert_eq!(
            v(r"'/opt/s mbd' -l '/Users/x/Application Support/l'\''a/logs' -s '/c'"),
            [
                "/opt/s mbd",
                "-l",
                "/Users/x/Application Support/l'a/logs",
                "-s",
                "/c"
            ]
        );
        assert_eq!(v(r#""a b" c\ d '' e"#), ["a b", "c d", "", "e"]);
        assert_eq!(v(r#""a\"b\\c\$d\e""#), [r#"a"b\c$d\e"#]);
        // Rien n'est interprété : ni `;`, ni `$VAR`, ni redirection (simples caractères).
        assert_eq!(v("a;b $HOME >x"), ["a;b", "$HOME", ">x"]);
        assert!(split_command("").is_err());
        assert!(split_command("   ").is_err());
        assert!(split_command("a 'b").is_err());
        assert!(split_command("a \"b").is_err());
        assert!(split_command("a\\").is_err());
        assert!(GuestFwd::parse("10.0.2.4:445=cmd 'x").is_err());
    }

    /// La commande est lancée sans shell : un `;` ou un `$` ne sont que des caractères d'argument,
    /// et l'enfant direct du processus est l'exécutable lui-même (pas de `/bin/sh` intermédiaire).
    #[test]
    fn guestfwd_sans_shell() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("injecte");
        // `echo` n'est pas un shell : le `;` et la redirection restent des arguments littéraux.
        let line = format!("/bin/echo salut ; touch {} > /dev/null", marker.display());
        let argv = split_command(&line).unwrap();
        assert_eq!(argv[0], "/bin/echo");
        assert!(argv.contains(&";".to_string()));
        let mut s = spawn_command_stream(&line, Arc::new(())).unwrap();
        let mut got = Vec::new();
        let t = Instant::now();
        let mut buf = [0u8; 256];
        while t.elapsed() < Duration::from_secs(5) {
            match std::io::Read::read(&mut s, &mut buf) {
                Ok(0) => break,
                Ok(n) => got.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(_) => break,
            }
        }
        let text = String::from_utf8_lossy(&got).into_owned();
        assert!(text.starts_with("salut ; touch"), "{text:?}");
        assert!(!marker.exists(), "aucun shell n'a interprété la ligne");
    }

    /// Chaque carte a son propre `guestfwd` vers la même adresse 10.0.2.4:445.
    #[test]
    fn guestfwd_par_carte() {
        let (mut s, q) = new_nat();
        for (mac, cmd) in [
            (A_MAC, "/bin/cat"),
            (B_MAC, "/bin/sh -c 'echo -n B-ici; cat'"),
        ] {
            s.add_guestfwd(GuestFwd {
                ip: SMB,
                port: 445,
                command: cmd.into(),
                owner: Some(mac),
            });
        }
        for (mac, ip, sport, marker) in [
            (A_MAC, A_IP, 50100u16, "ping-a"),
            (B_MAC, B_IP, 50101, "B-ici"),
        ] {
            let gisn = 5000u32;
            s.handle_guest_frame(&from_guest(
                mac,
                ip,
                SMB,
                PROTO_TCP,
                &tcp_seg(sport, 445, gisn, 0, F_SYN, &[]),
            ));
            let r = pump(
                || {
                    s.poll_once(None, 10);
                },
                &q,
                |f| !f.is_empty(),
            );
            let (iss, ack, flags, _) = tcp_of(&r[0]);
            assert_eq!((flags, ack), (F_SYN | F_ACK, gisn + 1));
            assert_eq!(&r[0][0..6], &mac);
            let sn = gisn + 1;
            s.handle_guest_frame(&from_guest(
                mac,
                ip,
                SMB,
                PROTO_TCP,
                &tcp_seg(sport, 445, sn, iss + 1, F_ACK | F_PSH, b"ping-a"),
            ));
            let r = pump(
                || {
                    s.poll_once(None, 10);
                },
                &q,
                |f| {
                    f.iter().any(|x| {
                        let d = tcp_of(x).3;
                        d.windows(marker.len()).any(|w| w == marker.as_bytes())
                    })
                },
            );
            assert!(r.iter().all(|x| x[0..6] == mac));
        }
        s.remove_guestfwd_of(&A_MAC);
        assert_eq!(s.guestfwd.len(), 1);
    }

    fn new_fast() -> (Nat, FrameQueue) {
        let (mut s, q) = new_nat();
        s.cfg.fast = true;
        (s, q)
    }

    fn syn_with_ws(sport: u16, dport: u16, seq: u32, ws: u8) -> Vec<u8> {
        let mut s = tcp_seg(sport, dport, seq, 0, F_SYN, &[]);
        s[12] = 6 << 4;
        s.extend_from_slice(&[1, 3, 3, ws]); // NOP + échelle de fenêtre
        s
    }

    /// Mode débit : l'échelle de fenêtre est négociée (si l'invité la propose), les fenêtres
    /// annoncées et lues sont décalées ; sans option, rien ne change.
    #[test]
    fn mode_debit_negocie_l_echelle_de_fenetre() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let lo = GW;
        let (mut s, q) = new_fast();
        s.handle_guest_frame(&from_guest(
            A_MAC,
            A_IP,
            lo,
            PROTO_TCP,
            &syn_with_ws(50300, port, 100, 8),
        ));
        let (mut peer, _) = l.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let r = pump(
            || {
                s.poll_once(None, 10);
            },
            &q,
            |f| !f.is_empty(),
        );
        let seg = &parse_ip(&r[0]).unwrap().payload.to_vec();
        assert_eq!(seg[13], F_SYN | F_ACK);
        assert_eq!(seg[12] >> 4, 7, "MSS + échelle de fenêtre");
        assert_eq!(&seg[24..28], &[1, 3, 3, WS_SHIFT]);
        let (iss, _, _, _) = tcp_of(&r[0]);
        // Fenêtre de 1 Mio annoncée en unités de 2^4 : 65535 au plus.
        assert_eq!(be16(seg, 14), 0xffff);
        // L'invité annonce 100 << 8 = 25 600 octets de fenêtre : l'hôte ne peut envoyer que cela.
        let mut ack = tcp_seg(50300, port, 101, iss + 1, F_ACK, &[]);
        ack[14..16].copy_from_slice(&100u16.to_be_bytes());
        s.handle_guest_frame(&from_guest(A_MAC, A_IP, lo, PROTO_TCP, &ack));
        peer.write_all(&vec![7u8; 100_000]).unwrap();
        let mut got = 0usize;
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(400) {
            s.poll_once(None, 10);
            for f in take(&q) {
                got += tcp_of(&f).3.len();
            }
        }
        // 25 600 octets de fenêtre (une retransmission de 8 segments de 536 octets est tolérée) : sans l'échelle
        // l'invité n'aurait annoncé que 100 octets.
        assert!(
            (25_600..=25_600 + 8 * 536).contains(&got),
            "limité par la fenêtre mise à l'échelle : {got}"
        );
        // Sans option d'échelle : 65535 d'origine, pas d'option dans le SYN-ACK.
        let (mut s2, q2) = new_fast();
        s2.handle_guest_frame(&from_guest(
            A_MAC,
            A_IP,
            lo,
            PROTO_TCP,
            &tcp_seg(50301, port, 5, 0, F_SYN, &[]),
        ));
        let _peer2 = l.accept().unwrap();
        let r = pump(
            || {
                s2.poll_once(None, 10);
            },
            &q2,
            |f| !f.is_empty(),
        );
        let seg = parse_ip(&r[0]).unwrap().payload.to_vec();
        assert_eq!(seg[12] >> 4, 6, "pas d'échelle sans offre de l'invité");
    }

    /// Envoi volumineux de l'invité vers la commande (3 Mio) : tout doit arriver, dans l'ordre.
    #[test]
    fn guestfwd_envoi_volumineux() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("recu.bin");
        let (mut s, q) = new_nat();
        s.add_guestfwd(GuestFwd {
            ip: SMB,
            port: 445,
            command: format!("/bin/sh -c 'cat > {}'", file.display()),
            owner: None,
        });
        let (gsport, gisn) = (50200u16, 9000u32);
        s.handle_guest_frame(&from_guest(
            A_MAC,
            A_IP,
            SMB,
            PROTO_TCP,
            &tcp_seg(gsport, 445, gisn, 0, F_SYN, &[]),
        ));
        let r = pump(
            || {
                s.poll_once(None, 10);
            },
            &q,
            |f| !f.is_empty(),
        );
        let (iss, _, _, _) = tcp_of(&r[0]);
        let total = 3_000_000usize;
        let mut sent = 0usize;
        let mut seq = gisn + 1;
        let mut ack_in = iss + 1;
        let t = Instant::now();
        while sent < total && t.elapsed() < Duration::from_secs(20) {
            let n = 1400.min(total - sent);
            let data: Vec<u8> = (0..n).map(|i| ((sent + i) % 251) as u8).collect();
            s.handle_guest_frame(&from_guest(
                A_MAC,
                A_IP,
                SMB,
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

    /// Étape 21a : un ACK qui ne fait que changer la fenêtre (Windows en envoie à chaque lecture de
    /// l'application) n'est pas un ACK en double ; trois vrais ACK en double déclenchent une seule
    /// retransmission rapide, les suivants (réponses de l'invité aux doublons) n'en déclenchent plus.
    #[test]
    fn ack_de_fenetre_pas_un_ack_en_double_et_pas_de_tempete() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let lo = GW;
        let (mut s, q) = new_nat();
        let (gsport, gisn) = (50400u16, 700u32);
        let send = |s: &mut Nat, seq: u32, ack: u32, wnd: u16| {
            let mut a = tcp_seg(gsport, port, seq, ack, F_ACK, &[]);
            a[14..16].copy_from_slice(&wnd.to_be_bytes());
            s.handle_guest_frame(&from_guest(A_MAC, A_IP, lo, PROTO_TCP, &a));
        };
        s.handle_guest_frame(&from_guest(
            A_MAC,
            A_IP,
            lo,
            PROTO_TCP,
            &tcp_seg(gsport, port, gisn, 0, F_SYN, &[]),
        ));
        let (mut peer, _) = l.accept().unwrap();
        let r = pump(
            || {
                s.poll_once(None, 10);
            },
            &q,
            |f| !f.is_empty(),
        );
        let (iss, _, _, _) = tcp_of(&r[0]);
        send(&mut s, gisn + 1, iss + 1, 30000);
        // L'hôte envoie 8 segments.
        peer.write_all(&vec![7u8; 8 * 1460]).unwrap();
        let r = pump(
            || {
                s.poll_once(None, 10);
            },
            &q,
            |f| f.len() >= 8,
        );
        assert!(r.len() >= 8);
        let retx = |s: &Nat| s.tcp.values().next().unwrap().retx;
        // Cinq mises à jour de fenêtre : aucune retransmission.
        for w in [30100u16, 30200, 30300, 30400, 30500] {
            send(&mut s, gisn + 1, iss + 1, w);
        }
        assert_eq!(
            retx(&s),
            0,
            "des mises à jour de fenêtre ne sont pas des pertes"
        );
        // Trois vrais ACK en double (même fenêtre) : une retransmission rapide.
        let cwnd0 = s.tcp.values().next().unwrap().cwnd;
        for _ in 0..3 {
            send(&mut s, gisn + 1, iss + 1, 30500);
        }
        let n1 = retx(&s);
        assert!(n1 > 0, "retransmission rapide au troisième ACK en double");
        assert!(
            s.tcp.values().next().unwrap().cwnd < cwnd0,
            "la fenêtre de congestion baisse après une perte"
        );
        // Les doublons renvoyés font répondre l'invité par d'autres ACK en double : pas de boucle.
        for _ in 0..30 {
            send(&mut s, gisn + 1, iss + 1, 30500);
        }
        assert_eq!(
            retx(&s),
            n1,
            "pas de nouvelle retransmission pendant la récupération"
        );
    }

    fn ping(mac: Mac, ip: Ipv4Addr, dst: Ipv4Addr) -> Vec<u8> {
        from_guest(mac, ip, dst, PROTO_ICMP, &[8, 0, 0, 0, 0, 1, 0, 1])
    }

    fn syn(mac: Mac, ip: Ipv4Addr, dst: Ipv4Addr, sport: u16, dport: u16) -> Vec<u8> {
        let seg = tcp_seg(sport, dport, 7, 0, F_SYN, &[]);
        from_guest(mac, ip, dst, PROTO_TCP, &seg)
    }

    #[test]
    fn destinations_interdites_refusees_avant_tout_socket() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        for dst in [
            "127.0.0.1",
            "127.1.2.3",
            "0.0.0.0",
            "0.1.2.3",
            "169.254.1.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
        ] {
            let dst: Ipv4Addr = dst.parse().unwrap();
            let (mut s, q) = new_nat();
            s.handle_guest_frame(&syn(A_MAC, A_IP, dst, 50000, port));
            assert!(s.tcp.is_empty(), "{dst}");
            assert_ne!(tcp_of(&take(&q)[0]).2 & F_RST, 0, "{dst}");
            let udp = build_udp(A_IP, dst, 40000, port, b"x");
            s.handle_guest_frame(&from_guest(A_MAC, A_IP, dst, PROTO_UDP, &udp));
            assert!(s.udp.is_empty(), "{dst}");
            s.handle_guest_frame(&ping(A_MAC, A_IP, dst));
            assert!(s.pings.is_empty(), "{dst}");
        }
        // La passerelle reste le chemin voulu vers le Mac.
        let (mut s, _q) = new_nat();
        s.handle_guest_frame(&syn(A_MAC, A_IP, GW, 50000, port));
        assert_eq!(s.tcp.len(), 1);
    }

    #[test]
    fn la_carte_decide_de_la_redirection_pas_la_mac_annoncee() {
        let (mut s, q) = new_nat();
        s.add_guestfwd(GuestFwd {
            ip: SMB,
            port: 445,
            command: "/bin/cat".into(),
            owner: Some(A_MAC),
        });
        // La carte B se fait passer pour A : pas de smbd de A.
        s.handle_guest_frame_from(&syn(A_MAC, A_IP, SMB, 50000, 445), Some(B_MAC));
        assert!(s.tcp.is_empty());
        assert_ne!(tcp_of(&take(&q)[0]).2 & F_RST, 0);
        // La carte A avec une MAC changée garde le sien, et la réponse va à cette MAC.
        let other = [0x02, 0, 0, 0, 0, 0x77];
        s.handle_guest_frame_from(&syn(other, A_IP, SMB, 50001, 445), Some(A_MAC));
        assert_eq!(s.tcp.values().next().unwrap().owner, A_MAC);
        // Un RST de B avec l'adresse de A ne touche pas le flux.
        let rst = tcp_seg(50001, 445, 8, 0, F_RST, &[]);
        s.handle_guest_frame_from(&from_guest(B_MAC, A_IP, SMB, PROTO_TCP, &rst), Some(B_MAC));
        assert_eq!(s.tcp.len(), 1);
        // B écrit ensuite avec l'adresse IP de A : ce qui revient pour A va toujours à A.
        s.handle_guest_frame_from(&ping(B_MAC, A_IP, GW), Some(B_MAC));
        take(&q);
        let key = *s.tcp.keys().next().unwrap();
        s.reset_flow(&key);
        assert_eq!(take(&q)[0][..6], other);
        assert!(s.tcp.is_empty());
    }

    #[test]
    fn plafonds_par_carte() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (mut s, q) = new_nat();
        s.limits = Limits {
            tcp: 2,
            udp: 2,
            pings: 2,
            smbd: 1,
        };
        for sport in 50000..50003 {
            s.handle_guest_frame(&syn(A_MAC, A_IP, GW, sport, port));
        }
        assert_eq!(s.tcp.len(), 2);
        assert_ne!(tcp_of(&take(&q)[0]).2 & F_RST, 0);
        for sport in 40000..40003 {
            let udp = build_udp(A_IP, GW, sport, port, b"x");
            s.handle_guest_frame(&from_guest(A_MAC, A_IP, GW, PROTO_UDP, &udp));
        }
        assert_eq!(s.udp.len(), 2);
        // Pings : jetons déjà détenus, aucun fil de plus (et rien n'est émis sur le réseau).
        let held: Vec<_> = (0..2)
            .map(|_| take_slot(&mut s.pings, A_MAC, 2).unwrap())
            .collect();
        s.handle_guest_frame(&ping(A_MAC, A_IP, Ipv4Addr::new(192, 0, 2, 1)));
        assert_eq!(Arc::strong_count(&s.pings[&A_MAC]), 3);
        drop(held);
        // smbd : un seul processus pour A ; B n'est pas gênée.
        s.add_guestfwd(GuestFwd {
            ip: SMB,
            port: 445,
            command: "/bin/cat".into(),
            owner: None,
        });
        s.limits.tcp = 100;
        s.handle_guest_frame(&syn(A_MAC, A_IP, SMB, 51000, 445));
        assert!(take(&q).is_empty());
        s.handle_guest_frame(&syn(A_MAC, A_IP, SMB, 51001, 445));
        assert_ne!(tcp_of(&take(&q)[0]).2 & F_RST, 0);
        s.handle_guest_frame(&syn(B_MAC, B_IP, SMB, 51002, 445));
        assert!(take(&q).is_empty());
        assert_eq!(s.tcp.len(), 4);
    }

    #[test]
    fn une_connexion_etrangere_est_ecartee() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let _intrus = TcpStream::connect(addr).unwrap();
        let ours = TcpStream::connect(addr).unwrap();
        let got = accept_from(&listener, ours.local_addr().unwrap()).unwrap();
        assert_eq!(got.peer_addr().unwrap(), ours.local_addr().unwrap());
    }
}
