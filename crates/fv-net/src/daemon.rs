//! Cœur du démon `fv-netd` : un fil de données par réseau (commutateur + passerelle), un socket
//! `SOCK_DGRAM` Unix par carte (une trame Ethernet par datagramme), un socket de contrôle JSON.
//! Sans privilège ; un par utilisateur (`FV_HOME`) ; quitte quand plus aucune carte n'est
//! connectée depuis quelques secondes.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::def::{NetworkDef, NetworkStore};
use crate::dhcp::Lease;
use crate::gateway::Gateway;
use crate::nat::{host_resolver, GuestFwd};
use crate::pkt::{mac_to_string, parse_mac, Mac};
use crate::proto::*;
use crate::switch::{Node, PortId, Switch};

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
    attached: Instant,
    rx_frames: u64,
    tx_frames: u64,
    rx_bytes: u64,
    tx_bytes: u64,
    dropped: u64,
}

/// Tampon du destinataire plein : `EAGAIN`, ou `ENOBUFS` sur macOS quand le moteur (QEMU, dont on
/// ne règle pas le tampon de réception) n'a pas encore lu. On réessaie au tour suivant.
fn full_buffer(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::WouldBlock || e.raw_os_error() == Some(libc::ENOBUFS)
}

/// Trames en attente au plus par carte (au-delà : perte, comme un commutateur saturé).
const MAX_PENDING: usize = 4096;

impl Card {
    /// Remet les trames en attente ; `false` si le socket est encore plein.
    fn flush(&mut self) -> bool {
        while let Some(f) = self.pending.front() {
            match self.sock.send(f) {
                Ok(_) => {
                    self.tx_frames += 1;
                    self.tx_bytes += f.len() as u64;
                    self.pending.pop_front();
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

struct NetState {
    def: NetworkDef,
    switch: Switch,
    gateway: Gateway,
    cards: HashMap<PortId, Card>,
    next_port: PortId,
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
}

fn deliver_gateway_out(st: &mut NetState, now: u64) {
    for f in st.gateway.take_out() {
        for n in st.switch.forward(Node::Gateway, &f, now) {
            if let Node::Port(p) = n {
                if let Some(c) = st.cards.get_mut(&p) {
                    c.send(&f);
                }
            }
        }
    }
}

fn data_loop(rt: Arc<NetRt>, wake_r: UnixStream, home: PathBuf, name: String) {
    let _ = wake_r.set_nonblocking(true);
    let mut buf = vec![0u8; 4096];
    let mut last_save = Instant::now();
    loop {
        // 1. Descripteurs à surveiller.
        let (mut fds, ids, tags, base, waiting) = {
            let st = rt.state.lock().unwrap();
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
            let base = fds.len();
            let tags = st.gateway.poll_fds(&mut fds);
            let waiting = st.cards.values().any(|c| !c.pending.is_empty());
            (fds, ids, tags, base, waiting)
        };
        // SAFETY: tableau valide ; les sockets restent ouverts tant que les cartes existent
        // (un retrait concurrent ferme le descripteur : poll renvoie alors POLLNVAL, sans danger).
        unsafe {
            // Trames en attente : un destinataire plein ne réveille pas `poll` (ENOBUFS), on
            // repasse donc très vite.
            libc::poll(
                fds.as_mut_ptr(),
                fds.len() as libc::nfds_t,
                if waiting { 0 } else { 20 },
            );
            if waiting {
                std::thread::sleep(Duration::from_micros(40));
            }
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
        for c in st.cards.values_mut() {
            if !c.pending.is_empty() {
                c.flush();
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
                let dests = st.switch.forward(Node::Port(*id), frame, now);
                for d in dests {
                    match d {
                        Node::Port(q) => {
                            if let Some(c) = st.cards.get_mut(&q) {
                                c.send(frame);
                            }
                        }
                        Node::Gateway => st.gateway.handle_frame(frame, now),
                    }
                }
                deliver_gateway_out(&mut st, now);
            }
        }
        // 3. NAT (sockets de l'hôte), minuteries ; contre-pression selon les files des cartes.
        let backlog: usize = st.cards.values().map(|c| c.pending.len()).sum();
        st.gateway.set_backlog(backlog);
        st.gateway.handle_events(&fds[base..], tags);
        deliver_gateway_out(&mut st, now);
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

fn save_leases(home: &Path, name: &str, leases: &[Lease]) {
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock().unwrap();
    let mut all = load_leases(home);
    all.insert(name.to_string(), leases.to_vec());
    let tmp = home.join("leases.json.tmp");
    if let Ok(b) = serde_json::to_vec_pretty(&all) {
        if std::fs::write(&tmp, b).is_ok() {
            let _ = std::fs::rename(&tmp, leases_file(home));
        }
    }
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
        let store = NetworkStore::load(home)?;
        Ok(Arc::new(Self {
            home: home.to_path_buf(),
            nets: Mutex::new(HashMap::new()),
            store: Mutex::new(store),
            stop: AtomicBool::new(false),
            idle_since: Mutex::new(Some(Instant::now())),
            seq: AtomicU64::new(1),
        }))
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
        let switch = Switch::new(Some(gateway.mac()));
        let (wake_r, wake_w) = UnixStream::pair().map_err(|e| e.to_string())?;
        let _ = wake_w.set_nonblocking(true);
        let rt = Arc::new(NetRt {
            state: Mutex::new(NetState {
                def,
                switch,
                gateway,
                cards: HashMap::new(),
                next_port: 1,
            }),
            wake: wake_w,
            stop: AtomicBool::new(false),
        });
        let (r2, home, n2) = (rt.clone(), self.home.clone(), name.to_string());
        std::thread::Builder::new()
            .name(format!("net-{name}"))
            .spawn(move || data_loop(r2, wake_r, home, n2))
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
                    ip: st.gateway.lease_ip(&c.mac, now),
                    rx_frames: c.rx_frames,
                    tx_frames: c.tx_frames,
                    rx_bytes: c.rx_bytes,
                    tx_bytes: c.tx_bytes,
                    dropped: c.dropped,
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
        let rt = self.runtime(&req.network)?;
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
            st.cards.insert(
                id,
                Card {
                    req: req.clone(),
                    mac,
                    sock,
                    connected: false,
                    pending: std::collections::VecDeque::new(),
                    attached: Instant::now(),
                    rx_frames: 0,
                    tx_frames: 0,
                    rx_bytes: 0,
                    tx_bytes: 0,
                    dropped: 0,
                },
            );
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

    pub fn detach(&self, vm: &str, nic: u32) -> Result<(), String> {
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
                        .map(|c| c.req.clone())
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
    pub fn housekeeping(&self) -> bool {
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
            let _ = self.detach(&vm, nic);
        }
        if self.stop.load(Ordering::Relaxed) {
            return true;
        }
        let idle = *self.idle_since.lock().unwrap();
        self.card_count() == 0 && idle.is_some_and(|t| t.elapsed() > IDLE_EXIT)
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

    fn show(&self, name: &str) -> Result<ShowInfo, String> {
        let def = self
            .store
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .ok_or_else(|| format!("réseau « {name} » inconnu"))?;
        let a = def.addressing()?;
        let now = unix_now();
        let rt = self.nets.lock().unwrap().get(name).cloned();
        let (leases, cards) = match rt {
            Some(rt) => {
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
            None => (
                lease_infos(&persisted_leases(&self.home, name), &HashMap::new(), now),
                vec![],
            ),
        };
        Ok(ShowInfo {
            gateway: a.gateway(),
            dns: a.dns(),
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
        for rt in self.nets.lock().unwrap().values() {
            rt.stop.store(true, Ordering::Relaxed);
            rt.wake();
            for c in rt.state.lock().unwrap().cards.values() {
                let _ = std::fs::remove_file(&c.req.daemon_path);
            }
        }
    }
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
            }
        })
        .collect();
    v.sort_by_key(|l| l.ip);
    v
}

fn serve_conn(d: Arc<Netd>, s: UnixStream) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let mut line = String::new();
    if BufReader::new(&s).read_line(&mut line).is_err() {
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
    let d = Netd::new(home)?;
    d.restore();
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
                std::thread::sleep(Duration::from_millis(15))
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
        if TERM.load(Ordering::Relaxed) {
            d.stop.store(true, Ordering::Relaxed);
        }
        if last_hk.elapsed() > Duration::from_millis(500) {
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
