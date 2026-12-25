//! Serveur de commandes : socket Unix protégé, vérification de l'appelant, protocole borné,
//! registre des interfaces ouvertes et relais. L'accès au système est derrière [`LinkBackend`]
//! (vmnet et BPF en production, un faux dans les tests).

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use fv_helper_common::codeid::{check_peer, peer_token, CdHash};
use fv_helper_common::sock::{authorize, bind_private_socket, is_unix_dgram, Caller};
use fv_net_proto::policy::{self, IfaceClass};
use fv_net_proto::wire::{recv_line, send_line};
use fv_net_proto::{
    truncate_utf8, Answer, HelperIface, LinkInfo, Request, Response, HELPER_VERSION,
    MAX_ERROR_BYTES, MAX_LINKS, PROTOCOL_VERSION,
};

use crate::link::{LinkBackend, Opened};
use crate::logger::Logger;
use crate::relay::{self, Counters, End};

/// Délai pour recevoir la requête d'un client (au-delà : connexion fermée).
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Connexions contrôlées en même temps.
const MAX_PENDING: usize = 16;

#[derive(Clone)]
pub struct ServerConfig {
    pub socket_dir: PathBuf,
    pub socket_name: String,
    /// Seul utilisateur autorisé (celui qui a installé l'assistant).
    pub allowed_uid: u32,
    /// Seul programme autorisé à ouvrir ou fermer une interface : le `fv-netd` de l'app installée (empreinte écrite par
    /// l'installateur dans le plist, que root seul peut modifier). Absent : aucune ouverture.
    pub client: Option<CdHash>,
    /// Ne contrôle pas le programme client (essais) : l'uid reste vérifié.
    pub any_client: bool,
    pub max_links: usize,
}

struct Active {
    info: LinkInfo,
    /// Sous-réseau demandé (hôte seul), pour refuser deux interfaces sur le même.
    subnet: Option<[u8; 3]>,
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    counters: Arc<Counters>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Active {
    fn snapshot(&self) -> LinkInfo {
        let mut i = self.info.clone();
        i.to_guest_frames = self.counters.to_guest.load(Ordering::Relaxed);
        i.from_guest_frames = self.counters.from_guest.load(Ordering::Relaxed);
        i.dropped_frames = self.counters.dropped.load(Ordering::Relaxed);
        i
    }

    fn stop_and_join(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Demande contrôlée, prête à être exécutée.
struct Admitted {
    stream: UnixStream,
    req: Request,
    fds: Vec<OwnedFd>,
    who: String,
}

/// Contrôle du demandeur et lecture de sa demande. Chaque connexion a son fil : un client lent
/// n'attend que lui-même. L'exécution, elle, reste l'affaire d'un seul fil.
#[derive(Clone)]
struct Gate {
    cfg: ServerConfig,
    log: Arc<Logger>,
}

pub struct Server {
    cfg: ServerConfig,
    backend: Arc<dyn LinkBackend>,
    log: Arc<Logger>,
    listener: UnixListener,
    links: Vec<Active>,
    next_id: u64,
}

impl Gate {
    fn authorize(&self, s: &UnixStream) -> Result<Caller, String> {
        // Premier contrôle : uid, et exécutable parmi tous les clients connus ; le contrôle par
        // opération vient après la lecture de la requête.
        let names: Vec<&str> = if self.cfg.any_client {
            Vec::new()
        } else {
            policy::READ_CLIENTS.to_vec()
        };
        authorize(s, self.cfg.allowed_uid, &names)
    }

    /// Le demandeur est-il le `fv-netd` autorisé, et est-ce bien lui qui a parlé ? Le noyau donne le jeton du dernier
    /// processus à s'être servi du socket : il est contrôlé, puis un défi imprévisible est envoyé, et le jeton doit être le
    /// même quand la réponse arrive. Un programme qui prépare sa demande puis devient `fv-netd` (`exec`) ne peut pas répondre.
    fn verify_client(&self, s: &UnixStream) -> Result<(), String> {
        let want = self
            .cfg
            .client
            .as_ref()
            .ok_or("aucun programme autorisé (assistant à réinstaller)")?;
        let fd = s.as_raw_fd();
        let token = |e: std::io::Error| format!("jeton du pair : {e}");
        let before = peer_token(fd).map_err(token)?;
        check_peer(&before, want)?;
        let mut n = [0u8; 16];
        // SAFETY: tampon local de 16 octets.
        if unsafe { libc::getentropy(n.as_mut_ptr().cast(), n.len()) } != 0 {
            return Err("défi impossible à tirer".into());
        }
        let nonce: String = n.iter().map(|b| format!("{b:02x}")).collect();
        let ask = Response {
            challenge: Some(nonce.clone()),
            ..Response::default()
        };
        send_line(fd, &resp_json(&ask), None).map_err(|e| format!("envoi du défi : {e}"))?;
        let (line, _fds) = recv_line(fd, READ_TIMEOUT).map_err(|e| format!("défi : {e}"))?;
        let after = peer_token(fd).map_err(token)?;
        let a: Answer = serde_json::from_slice(&line).map_err(|e| format!("défi : {e}"))?;
        if a.answer != nonce || after != before {
            return Err("réponse au défi refusée".into());
        }
        check_peer(&after, want)
    }

    /// Contrôle une connexion ; un refus est répondu ici.
    fn admit(&self, s: UnixStream) -> Option<Admitted> {
        let _ = s.set_nonblocking(false);
        let who = match self.authorize(&s) {
            Ok(w) => w,
            Err(why) => {
                self.log.warn(&format!("connexion refusée : {why}"));
                let _ = send_line(
                    s.as_raw_fd(),
                    &resp_json(&Response::err("non autorisé")),
                    None,
                );
                return None;
            }
        };
        let (line, fds) = match recv_line(s.as_raw_fd(), READ_TIMEOUT) {
            Ok(x) => x,
            Err(e) => {
                self.log
                    .warn(&format!("requête illisible ({}) : {e}", who.describe()));
                return None;
            }
        };
        let req: Request = match serde_json::from_slice(&line) {
            Ok(r) => r,
            Err(e) => {
                self.log
                    .warn(&format!("requête invalide ({}) : {e}", who.describe()));
                let _ = send_line(
                    s.as_raw_fd(),
                    &resp_json(&Response::err("requête invalide")),
                    None,
                );
                return None;
            }
        };
        // Contrôle par opération : seul fv-netd ouvre ou ferme une interface.
        if !self.cfg.any_client {
            let names = policy::allowed_clients(&req);
            if let Err(why) = fv_helper_common::caller_allowed(
                who.uid,
                self.cfg.allowed_uid,
                who.exe_name.as_deref(),
                names,
            ) {
                self.log
                    .warn(&format!("opération refusée ({}) : {why}", who.describe()));
                let _ = send_line(
                    s.as_raw_fd(),
                    &resp_json(&Response::err("non autorisé pour cette opération")),
                    None,
                );
                return None;
            }
            if policy::needs_identity(&req) {
                if let Err(why) = self.verify_client(&s) {
                    self.log
                        .warn(&format!("programme refusé ({}) : {why}", who.describe()));
                    let _ = send_line(
                        s.as_raw_fd(),
                        &resp_json(&Response::err(
                            "l'assistant réseau ne reconnaît pas cette version de Ferrovisor : réinstallez-le \
                             (fenêtre Réseaux de l'app, ou `fvctl net-helper install-command`)",
                        )),
                        None,
                    );
                    return None;
                }
            }
        }
        Some(Admitted {
            stream: s,
            req,
            fds,
            who: who.describe(),
        })
    }
}

impl Server {
    /// Crée le dossier et le socket (voir `fv_helper_common::sock::bind_private_socket`).
    pub fn bind(
        cfg: ServerConfig,
        backend: Arc<dyn LinkBackend>,
        log: Arc<Logger>,
    ) -> Result<Self, String> {
        let listener = bind_private_socket(&cfg.socket_dir, &cfg.socket_name, cfg.allowed_uid)?;
        Ok(Self {
            cfg,
            backend,
            log,
            listener,
            links: Vec::new(),
            next_id: 1,
        })
    }

    pub fn socket_path(&self) -> PathBuf {
        self.cfg.socket_dir.join(&self.cfg.socket_name)
    }

    /// Boucle d'acceptation, jusqu'à `stop`. À la sortie, toutes les interfaces sont refermées et
    /// le socket supprimé.
    pub fn run(&mut self, stop: &AtomicBool) {
        let gate = Gate {
            cfg: self.cfg.clone(),
            log: self.log.clone(),
        };
        let (tx, rx) = std::sync::mpsc::channel::<Admitted>();
        // Réveille la boucle quand une demande est prête.
        let (wake, ring) = match UnixStream::pair() {
            Ok(p) => p,
            Err(e) => {
                self.log.warn(&format!("réveil : {e}"));
                return self.shutdown();
            }
        };
        let _ = wake.set_nonblocking(true);
        let ring = Arc::new(ring);
        let pending = Arc::new(AtomicUsize::new(0));
        while !stop.load(Ordering::Relaxed) {
            let mut p = [self.listener.as_raw_fd(), wake.as_raw_fd()].map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            // SAFETY: deux pollfd valides.
            let r = unsafe { libc::poll(p.as_mut_ptr(), 2, 500) };
            self.reap();
            while (&wake).read(&mut [0u8; 64]).is_ok_and(|n| n > 0) {}
            while let Ok(a) = rx.try_recv() {
                self.answer(a);
            }
            if r <= 0 || p[0].revents == 0 {
                continue;
            }
            match self.listener.accept() {
                Ok((s, _)) => {
                    if pending.load(Ordering::SeqCst) >= MAX_PENDING {
                        self.log
                            .warn("trop de demandes à la fois : connexion fermée");
                        continue;
                    }
                    pending.fetch_add(1, Ordering::SeqCst);
                    let (gate, tx, ring, left) =
                        (gate.clone(), tx.clone(), ring.clone(), pending.clone());
                    let spawned = std::thread::Builder::new().spawn(move || {
                        if let Some(a) = gate.admit(s) {
                            let _ = tx.send(a);
                            let _ = (&*ring).write(&[1]);
                        }
                        left.fetch_sub(1, Ordering::SeqCst);
                    });
                    if let Err(e) = spawned {
                        pending.fetch_sub(1, Ordering::SeqCst);
                        self.log.warn(&format!("fil d'une demande : {e}"));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    self.log.warn(&format!("accept : {e}"));
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        self.shutdown();
    }

    /// Exécute une demande contrôlée et y répond.
    fn answer(&mut self, mut a: Admitted) {
        self.reap();
        // Les descripteurs joints à autre chose qu'une ouverture sont fermés (drop), jamais utilisés.
        let resp = self.dispatch(a.req, &mut a.fds, &a.who);
        drop(a.fds);
        let _ = send_line(a.stream.as_raw_fd(), &resp_json(&resp), None);
    }

    /// Referme tout et supprime le socket.
    pub fn shutdown(&mut self) {
        for a in self.links.drain(..) {
            self.log.info(&format!("arrêt : referme {}", a.info.id));
            a.stop_and_join();
        }
        let _ = std::fs::remove_file(self.socket_path());
    }

    /// Retire les interfaces dont le relais est terminé (client parti, erreur).
    fn reap(&mut self) {
        let mut i = 0;
        while i < self.links.len() {
            if self.links[i].done.load(Ordering::SeqCst) {
                let a = self.links.remove(i);
                self.log.info(&format!(
                    "interface {} ({}) refermée",
                    a.info.id, a.info.label
                ));
                a.stop_and_join();
            } else {
                i += 1;
            }
        }
    }

    fn dispatch(&mut self, req: Request, fds: &mut Vec<OwnedFd>, who: &str) -> Response {
        match req {
            Request::Hello {} => Response {
                ok: true,
                version: Some(HELPER_VERSION.into()),
                proto: Some(PROTOCOL_VERSION),
                sandboxed: Some(fv_helper_common::sandbox::ACTIVE.load(Ordering::SeqCst)),
                client: self.cfg.client.map(|c| c.to_string()),
                ..Response::default()
            },
            Request::Interfaces {} => Response {
                ok: true,
                interfaces: Some(
                    self.backend
                        .interfaces()
                        .into_iter()
                        .map(|(name, class)| HelperIface {
                            kind: match class {
                                IfaceClass::Wifi => "wifi",
                                IfaceClass::Ethernet => "ethernet",
                                _ => "other",
                            }
                            .into(),
                            refused: policy::evaluate_interface(&name, class).err(),
                            name,
                        })
                        .collect(),
                ),
                ..Response::default()
            },
            Request::Links {} => Response {
                ok: true,
                links: Some(self.links.iter().map(Active::snapshot).collect()),
                ..Response::default()
            },
            Request::Close { id } => {
                if !policy::valid_link_id(&id) {
                    return Response::err("identifiant invalide");
                }
                match self.links.iter().position(|a| a.info.id == id) {
                    Some(i) => {
                        let a = self.links.remove(i);
                        self.log.info(&format!(
                            "referme {} ({}) à la demande de {who}",
                            a.info.id, a.info.label
                        ));
                        a.stop_and_join();
                        Response::ok()
                    }
                    None => Response::err("interface inconnue"),
                }
            }
            Request::OpenBridge {
                interface,
                bpf_fallback,
                label,
            } => self.open_bridge(&interface, bpf_fallback, &label, fds, who),
            Request::OpenHostOnly { subnet, label } => {
                self.open_host_only(subnet.as_deref(), &label, fds, who)
            }
        }
    }

    /// Contrôles communs : étiquette, un seul descripteur de socket `SOCK_DGRAM`, limite.
    fn precheck(
        &self,
        what: &str,
        label: &str,
        fds: &mut Vec<OwnedFd>,
        who: &str,
    ) -> Result<UnixDatagram, Box<Response>> {
        let refuse = |why: &str| {
            self.log.warn(&format!("{what} refusée ({who}) : {why}"));
            Box::new(Response::err(why))
        };
        if !policy::valid_label(label) {
            return Err(refuse("étiquette invalide"));
        }
        if fds.len() != 1 {
            return Err(refuse("un (et un seul) descripteur de socket est attendu"));
        }
        let fd = fds.remove(0);
        if !is_unix_dgram(fd.as_raw_fd()) {
            return Err(refuse(
                "le descripteur joint n'est pas un socket Unix en mode datagramme",
            ));
        }
        if self.links.len() >= self.cfg.max_links.min(MAX_LINKS) {
            return Err(refuse("trop d'interfaces ouvertes"));
        }
        Ok(UnixDatagram::from(fd))
    }

    fn open_bridge(
        &mut self,
        interface: &str,
        bpf_fallback: bool,
        label: &str,
        fds: &mut Vec<OwnedFd>,
        who: &str,
    ) -> Response {
        let what = format!("pont sur {interface}");
        let sock = match self.precheck(&what, label, fds, who) {
            Ok(s) => s,
            Err(r) => return *r,
        };
        let refuse = |log: &Logger, why: String| {
            log.warn(&format!("{what} refusé ({who}) : {why}"));
            Response::err(truncate_utf8(&why, MAX_ERROR_BYTES))
        };
        // La nature de l'interface est lue par le démon (le client n'en dit rien).
        let class = if policy::valid_interface_name(interface) {
            self.backend.iface_class(interface)
        } else {
            IfaceClass::Other
        };
        if let Err(why) = policy::evaluate_interface(interface, class) {
            return refuse(&self.log, why);
        }
        if self
            .links
            .iter()
            .any(|a| a.info.interface.as_deref() == Some(interface))
        {
            return refuse(&self.log, format!("{interface} est déjà ouverte"));
        }
        self.log.info(&format!(
            "{what} demandé par {who} (réseau {label}, repli BPF {})",
            if bpf_fallback { "permis" } else { "non" }
        ));
        let opened = match self.backend.open_vmnet_bridge(interface) {
            Ok(o) => o,
            Err(e) => {
                self.log.warn(&format!("vmnet sur {interface} : {e}"));
                let mut msg = e;
                if fv_helper_common::sandbox::ACTIVE.load(Ordering::SeqCst) {
                    msg.push_str(
                        " ; le bac à sable de l'assistant est actif (si vmnet y échoue, \
                         réinstaller avec --no-sandbox pour comparer)",
                    );
                }
                if !bpf_fallback {
                    return refuse(&self.log, msg);
                }
                if let Err(why) = policy::bpf_allowed(class) {
                    return refuse(&self.log, format!("{msg} ; repli BPF impossible : {why}"));
                }
                match self.backend.open_bpf(interface) {
                    Ok(o) => {
                        self.log
                            .warn(&format!("repli BPF sur {interface} (vmnet a échoué)"));
                        o
                    }
                    Err(e2) => {
                        return refuse(&self.log, format!("{msg} ; repli BPF échoué : {e2}"))
                    }
                }
            }
        };
        self.start(opened, sock, label, Some(interface.to_string()), None, who)
    }

    fn open_host_only(
        &mut self,
        subnet: Option<&str>,
        label: &str,
        fds: &mut Vec<OwnedFd>,
        who: &str,
    ) -> Response {
        let what = "hôte seul";
        let sock = match self.precheck(what, label, fds, who) {
            Ok(s) => s,
            Err(r) => return *r,
        };
        let refuse = |log: &Logger, why: String| {
            log.warn(&format!("{what} refusé ({who}) : {why}"));
            Response::err(truncate_utf8(&why, MAX_ERROR_BYTES))
        };
        let base = match subnet {
            Some(s) => match policy::evaluate_host_subnet(s, &self.backend.local_nets()) {
                Ok(b) => Some(b),
                Err(why) => return refuse(&self.log, why),
            },
            None => None,
        };
        if let Some(b) = base {
            if self.links.iter().any(|a| a.subnet == Some(b)) {
                return refuse(&self.log, "ce sous-réseau est déjà utilisé".into());
            }
        }
        self.log.info(&format!(
            "{what} demandé par {who} (réseau {label}, sous-réseau {})",
            subnet.unwrap_or("choisi par vmnet")
        ));
        match self.backend.open_host_only(base) {
            Ok(o) => self.start(o, sock, label, None, base, who),
            Err(e) => {
                self.log.warn(&format!("vmnet hôte seul : {e}"));
                refuse(&self.log, e)
            }
        }
    }

    /// Lance le relais et enregistre l'interface.
    fn start(
        &mut self,
        opened: Opened,
        sock: UnixDatagram,
        label: &str,
        interface: Option<String>,
        subnet: Option<[u8; 3]>,
        who: &str,
    ) -> Response {
        let (mut link, meta) = opened;
        let id = format!("l{}", self.next_id);
        self.next_id += 1;
        let info = LinkInfo {
            id: id.clone(),
            label: label.to_string(),
            backend: meta.backend,
            interface,
            mac: meta.mac,
            mtu: meta.mtu,
            max_packet: meta.max_packet,
            start_address: meta.start_address,
            end_address: meta.end_address,
            subnet_mask: meta.subnet_mask,
            to_guest_frames: 0,
            from_guest_frames: 0,
            dropped_frames: 0,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let counters = Arc::new(Counters::default());
        let (s2, d2, c2, log2, id2) = (
            stop.clone(),
            done.clone(),
            counters.clone(),
            self.log.clone(),
            id.clone(),
        );
        let thread = std::thread::Builder::new()
            .name(format!("relay-{id}"))
            .spawn(move || {
                let end = relay::run(&mut *link, &sock, &s2, &c2);
                match &end {
                    End::Stopped => log2.info(&format!("relais {id2} arrêté")),
                    End::PeerClosed => {
                        log2.info(&format!("relais {id2} : fv-netd a fermé son bout"))
                    }
                    End::LinkError(e) => log2.error(&format!("relais {id2} : {e}")),
                }
                // L'interface (vmnet, BPF) est refermée ici, avant de signaler la fin.
                drop(link);
                d2.store(true, Ordering::SeqCst);
            });
        let thread = match thread {
            Ok(t) => t,
            Err(e) => return Response::err(format!("fil de relais : {e}")),
        };
        self.log.info(&format!(
            "interface {} ouverte pour {who} : réseau {label}, {} {}, MAC {}, MTU {}",
            info.id,
            info.backend.label(),
            info.interface.as_deref().unwrap_or("hôte seul"),
            info.mac,
            info.mtu
        ));
        self.links.push(Active {
            info: info.clone(),
            subnet,
            stop,
            done,
            counters,
            thread: Some(thread),
        });
        Response {
            ok: true,
            link: Some(info),
            ..Response::default()
        }
    }
}

fn resp_json(r: &Response) -> String {
    serde_json::to_string(r).unwrap_or_else(|_| r#"{"ok":false}"#.into())
}

#[cfg(test)]
pub mod testing {
    //! Faux système pour les tests : des paires de sockets font office de réseau physique.
    use super::*;
    use crate::link::{Link, LinkMeta};
    use fv_net_proto::Backend;
    use std::os::fd::RawFd;
    use std::sync::Mutex;

    pub struct FakeLink {
        pub side: UnixDatagram,
        pub max: usize,
    }

    impl Link for FakeLink {
        fn wake_fd(&self) -> RawFd {
            self.side.as_raw_fd()
        }
        fn max_packet(&self) -> usize {
            self.max
        }
        fn read_frame(&mut self, buf: &mut [u8]) -> std::io::Result<Option<usize>> {
            match self.side.recv(buf) {
                Ok(n) => Ok(Some(n)),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
                Err(e) => Err(e),
            }
        }
        fn write_frame(&mut self, frame: &[u8]) -> std::io::Result<bool> {
            self.side.send(frame).map(|_| true)
        }
    }

    pub struct FakeBackend {
        pub ifaces: Vec<(String, IfaceClass)>,
        pub local: Vec<policy::LocalNet>,
        pub vmnet_fails: bool,
        pub bpf_fails: bool,
        /// Bouts « réseau physique » des interfaces ouvertes, dans l'ordre.
        pub wires: Mutex<Vec<UnixDatagram>>,
        /// (mode, interface ou sous-réseau) de chaque ouverture réussie.
        pub opened: Mutex<Vec<String>>,
        pub closed: Arc<Mutex<u32>>,
    }

    struct CountDrop {
        inner: FakeLink,
        closed: Arc<Mutex<u32>>,
    }
    impl Drop for CountDrop {
        fn drop(&mut self) {
            *self.closed.lock().unwrap() += 1;
        }
    }
    impl Link for CountDrop {
        fn wake_fd(&self) -> RawFd {
            self.inner.wake_fd()
        }
        fn max_packet(&self) -> usize {
            self.inner.max_packet()
        }
        fn read_frame(&mut self, b: &mut [u8]) -> std::io::Result<Option<usize>> {
            self.inner.read_frame(b)
        }
        fn write_frame(&mut self, f: &[u8]) -> std::io::Result<bool> {
            self.inner.write_frame(f)
        }
    }

    impl FakeBackend {
        pub fn new() -> Arc<Self> {
            Arc::new(Self {
                ifaces: vec![
                    ("en0".into(), IfaceClass::Wifi),
                    ("en7".into(), IfaceClass::Ethernet),
                    ("en3".into(), IfaceClass::Other),
                ],
                local: vec![(std::net::Ipv4Addr::new(10, 10, 0, 42), 21)],
                vmnet_fails: false,
                bpf_fails: false,
                wires: Mutex::new(Vec::new()),
                opened: Mutex::new(Vec::new()),
                closed: Arc::new(Mutex::new(0)),
            })
        }

        fn fake(&self, mode: &str, backend: Backend) -> Opened {
            let (a, b) = UnixDatagram::pair().unwrap();
            a.set_nonblocking(true).unwrap();
            self.wires.lock().unwrap().push(b);
            self.opened.lock().unwrap().push(mode.to_string());
            (
                Box::new(CountDrop {
                    inner: FakeLink { side: a, max: 1518 },
                    closed: self.closed.clone(),
                }),
                LinkMeta {
                    backend,
                    mac: "02:00:00:aa:bb:cc".into(),
                    mtu: 1500,
                    max_packet: 1518,
                    start_address: mode.starts_with("host").then(|| "192.168.99.1".into()),
                    end_address: mode.starts_with("host").then(|| "192.168.99.254".into()),
                    subnet_mask: mode.starts_with("host").then(|| "255.255.255.0".into()),
                },
            )
        }
    }

    impl LinkBackend for FakeBackend {
        fn interfaces(&self) -> Vec<(String, IfaceClass)> {
            self.ifaces.clone()
        }
        fn iface_class(&self, name: &str) -> IfaceClass {
            self.ifaces
                .iter()
                .find(|(n, _)| n == name)
                .map_or(IfaceClass::Missing, |(_, c)| *c)
        }
        fn local_nets(&self) -> Vec<policy::LocalNet> {
            self.local.clone()
        }
        fn open_vmnet_bridge(&self, iface: &str) -> Result<Opened, String> {
            if self.vmnet_fails {
                return Err("vmnet : échec général (VMNET_FAILURE) (code 1001)".into());
            }
            Ok(self.fake(&format!("vmnet:{iface}"), Backend::Vmnet))
        }
        fn open_bpf(&self, iface: &str) -> Result<Opened, String> {
            if self.bpf_fails {
                return Err("BPF : refusé".into());
            }
            Ok(self.fake(&format!("bpf:{iface}"), Backend::Bpf))
        }
        fn open_host_only(&self, subnet: Option<[u8; 3]>) -> Result<Opened, String> {
            if self.vmnet_fails {
                return Err("vmnet : échec général (VMNET_FAILURE) (code 1001)".into());
            }
            Ok(self.fake(&format!("host:{subnet:?}"), Backend::Vmnet))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use fv_net_proto::client::HelperClient;
    use fv_net_proto::Backend;
    use std::os::unix::fs::PermissionsExt;

    struct Rig {
        client: HelperClient,
        backend: Arc<FakeBackend>,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
        dir: tempfile::TempDir,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    fn rig_with(backend: Arc<FakeBackend>, any_client: bool, uid: Option<u32>) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: geteuid sans effet de bord.
        let me = unsafe { libc::geteuid() };
        let sock_dir = dir.path().join("run");
        let log = Arc::new(Logger::open(Some(&dir.path().join("test.log"))));
        let mut srv = Server::bind(
            ServerConfig {
                socket_dir: sock_dir.clone(),
                socket_name: "s.sock".into(),
                allowed_uid: uid.unwrap_or(me),
                client: None,
                any_client,
                max_links: 2,
            },
            backend.clone(),
            log,
        )
        .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let thread = std::thread::spawn(move || srv.run(&s2));
        Rig {
            client: HelperClient::new(sock_dir.join("s.sock"), me),
            dir,
            backend,
            stop,
            thread: Some(thread),
        }
    }

    // Le nom d'exécutable des tests n'est ni « fv-netd » ni « fvctl » : `any_client` lève ce
    // contrôle, sauf dans le test dédié.
    fn rig() -> Rig {
        rig_with(FakeBackend::new(), true, None)
    }

    fn wait_for(f: impl Fn() -> bool) -> bool {
        for _ in 0..100 {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    fn wire(r: &Rig, i: usize) -> UnixDatagram {
        r.backend.wires.lock().unwrap()[i].try_clone().unwrap()
    }

    #[test]
    fn hello_et_interfaces() {
        let r = rig();
        let h = r.client.hello().unwrap();
        assert_eq!(h.version, HELPER_VERSION);
        assert_eq!(h.proto, PROTOCOL_VERSION);
        assert!(!h.sandboxed);
        let l = r.client.interfaces().unwrap();
        assert_eq!(l.len(), 3);
        let en7 = l.iter().find(|i| i.name == "en7").unwrap();
        assert_eq!(
            (en7.kind.as_str(), en7.refused.is_none()),
            ("ethernet", true)
        );
        let en0 = l.iter().find(|i| i.name == "en0").unwrap();
        assert_eq!(en0.kind, "wifi");
        assert!(l
            .iter()
            .find(|i| i.name == "en3")
            .unwrap()
            .refused
            .is_some());
    }

    /// Des clients muets ne retardent pas les autres.
    #[test]
    fn client_lent_sans_effet_sur_les_autres() {
        let r = rig();
        let path = r.dir.path().join("run/s.sock");
        let _mute: Vec<_> = (0..4)
            .map(|_| UnixStream::connect(&path).unwrap())
            .collect();
        std::thread::sleep(Duration::from_millis(100));
        let t = std::time::Instant::now();
        r.client.hello().unwrap();
        assert!(t.elapsed() < READ_TIMEOUT / 2, "{:?}", t.elapsed());
    }

    #[test]
    fn pont_et_relais_dans_les_deux_sens() {
        let r = rig();
        let o = r.client.open_bridge("en7", false, "lab").unwrap();
        assert_eq!(o.info.id, "l1");
        assert_eq!(o.info.interface.as_deref(), Some("en7"));
        assert_eq!(o.info.backend, Backend::Vmnet);
        assert_eq!(r.backend.opened.lock().unwrap().as_slice(), ["vmnet:en7"]);
        let w = wire(&r, 0);
        w.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        o.sock
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        // fv-netd -> réseau
        let f1: Vec<u8> = (0..100).map(|i| i as u8).collect();
        o.sock.send(&f1).unwrap();
        let mut b = [0u8; 2048];
        let n = w.recv(&mut b).unwrap();
        assert_eq!(&b[..n], &f1[..]);
        // réseau -> fv-netd
        let f2 = vec![0xabu8; 1400];
        w.send(&f2).unwrap();
        let n = o.sock.recv(&mut b).unwrap();
        assert_eq!(&b[..n], &f2[..]);
        // compteurs
        let l = r.client.links().unwrap();
        assert_eq!(l.len(), 1);
        assert!(l[0].to_guest_frames >= 1 && l[0].from_guest_frames >= 1);
        // trop grande : perdue, jamais transmise
        o.sock.send(&vec![1u8; 3000]).unwrap();
        o.sock.send(&f1).unwrap();
        let n = w.recv(&mut b).unwrap();
        assert_eq!(
            &b[..n],
            &f1[..],
            "la trame géante est perdue, la suivante passe"
        );
        assert!(wait_for(|| r.client.links().unwrap()[0].dropped_frames >= 1));
    }

    #[test]
    fn fermeture_cote_netd_referme_l_interface() {
        let r = rig();
        let o = r.client.open_bridge("en7", false, "lab").unwrap();
        assert!(wait_for(|| !r.client.links().unwrap().is_empty()));
        drop(o);
        assert!(wait_for(|| *r.backend.closed.lock().unwrap() == 1));
        assert!(wait_for(|| r.client.links().unwrap().is_empty()));
    }

    #[test]
    fn close_explicite() {
        let r = rig();
        let o = r.client.open_bridge("en7", false, "lab").unwrap();
        r.client.close(&o.info.id).unwrap();
        assert_eq!(*r.backend.closed.lock().unwrap(), 1);
        assert!(r.client.close(&o.info.id).is_err());
        assert!(r.client.close("../../x").is_err());
        assert!(r.client.links().unwrap().is_empty());
    }

    #[test]
    fn refus_de_politique() {
        let r = rig();
        for (name, mot) in [
            ("lo0", "physique"),
            ("utun3", "physique"),
            ("bridge100", "physique"),
            ("en0; rm -rf /", "physique"),
            ("../en0", "physique"),
            ("en9", "n'existe pas"),
            ("en3", "pas une interface Ethernet"),
            ("", "physique"),
        ] {
            let e = r.client.open_bridge(name, true, "lab").unwrap_err();
            assert!(e.to_string().contains(mot), "{name} : {e}");
        }
        assert!(r.backend.opened.lock().unwrap().is_empty());
        // étiquette invalide
        let e = r.client.open_bridge("en7", false, "a b\n").unwrap_err();
        assert!(e.to_string().contains("étiquette"), "{e}");
        // la même interface ne s'ouvre pas deux fois
        let _o = r.client.open_bridge("en7", false, "a").unwrap();
        let e = r.client.open_bridge("en7", false, "b").unwrap_err();
        assert!(e.to_string().contains("déjà ouverte"), "{e}");
    }

    #[test]
    fn repli_bpf_seulement_si_demande_et_filaire() {
        let mut b = FakeBackend::new();
        Arc::get_mut(&mut b).unwrap().vmnet_fails = true;
        let r = rig_with(b, true, None);
        // sans repli : l'échec de vmnet remonte avec son code
        let e = r.client.open_bridge("en7", false, "a").unwrap_err();
        assert!(e.to_string().contains("1001"), "{e}");
        assert!(r.backend.opened.lock().unwrap().is_empty());
        // avec repli, sur l'Ethernet : BPF
        let o = r.client.open_bridge("en7", true, "a").unwrap();
        assert_eq!(o.info.backend, Backend::Bpf);
        assert_eq!(r.backend.opened.lock().unwrap().as_slice(), ["bpf:en7"]);
        // avec repli, sur le Wi-Fi : refusé
        let e = r.client.open_bridge("en0", true, "b").unwrap_err();
        assert!(
            e.to_string().contains("BPF n'est pas permis sur le Wi-Fi"),
            "{e}"
        );
    }

    #[test]
    fn repli_bpf_qui_echoue() {
        let mut b = FakeBackend::new();
        {
            let m = Arc::get_mut(&mut b).unwrap();
            m.vmnet_fails = true;
            m.bpf_fails = true;
        }
        let r = rig_with(b, true, None);
        let e = r.client.open_bridge("en7", true, "a").unwrap_err();
        let t = e.to_string();
        assert!(t.contains("1001") && t.contains("BPF"), "{t}");
    }

    #[test]
    fn hote_seul() {
        let r = rig();
        let o = r.client.open_host_only(Some("10.88.0.0/24"), "h").unwrap();
        assert_eq!(o.info.interface, None);
        assert_eq!(o.info.start_address.as_deref(), Some("192.168.99.1"));
        assert_eq!(
            r.backend.opened.lock().unwrap().as_slice(),
            ["host:Some([10, 88, 0])"]
        );
        // même sous-réseau : refusé ; sous-réseau du Wi-Fi : refusé ; public : refusé
        for (s, mot) in [
            ("10.88.0.0/24", "déjà utilisé"),
            ("10.10.2.0/24", "recouvre"),
            ("8.8.8.0/24", "privées"),
            ("10.0.0.0/8", "invalide"),
        ] {
            let e = r.client.open_host_only(Some(s), "x").unwrap_err();
            assert!(e.to_string().contains(mot), "{s} : {e}");
        }
        // sans sous-réseau : vmnet choisit
        let _o2 = r.client.open_host_only(None, "h2").unwrap();
        // limite de 2 interfaces dans ce banc d'essai
        let e = r.client.open_host_only(None, "h3").unwrap_err();
        assert!(e.to_string().contains("trop d'interfaces"), "{e}");
    }

    #[test]
    fn descripteurs_invalides() {
        use fv_net_proto::wire::{recv_line, send_line};
        let r = rig();
        let path = r.dir.path().join("run/s.sock");
        let me = unsafe { libc::geteuid() };
        let call = |line: &str, fds: &[&dyn AsRawFd]| -> Response {
            let s = fv_helper_common::sock::connect_trusted(&path, me).unwrap();
            // un seul descripteur par message dans `send_line` : le cas de plusieurs est
            // couvert par « aucun descripteur ».
            send_line(s.as_raw_fd(), line, fds.first().map(|f| f.as_raw_fd())).unwrap();
            let (resp, _) = recv_line(s.as_raw_fd(), Duration::from_secs(5)).unwrap();
            serde_json::from_slice(&resp).unwrap()
        };
        let open = r#"{"op":"open_bridge","interface":"en7","label":"x"}"#;
        // aucun descripteur
        let resp = call(open, &[]);
        assert!(!resp.ok && resp.error.unwrap().contains("descripteur"));
        // un fichier
        let f = std::fs::File::open("/dev/null").unwrap();
        let resp = call(open, &[&f]);
        assert!(!resp.ok && resp.error.unwrap().contains("datagramme"));
        // un socket de flux
        let (a, _b) = UnixStream::pair().unwrap();
        let resp = call(open, &[&a]);
        assert!(!resp.ok && resp.error.unwrap().contains("datagramme"));
        assert!(r.backend.opened.lock().unwrap().is_empty());
        // un descripteur joint à hello est simplement fermé
        let (d, _e) = UnixDatagram::pair().unwrap();
        assert!(call(r#"{"op":"hello"}"#, &[&d]).ok);
    }

    #[test]
    fn requetes_malformees() {
        use fv_net_proto::wire::{recv_line, send_line};
        let r = rig();
        let path = r.dir.path().join("run/s.sock");
        let me = unsafe { libc::geteuid() };
        for bad in [
            "pas du json",
            r#"{"op":"exec","cmd":"id"}"#,
            r#"{"op":"hello","x":1}"#,
            r#"{"op":"open_bridge","interface":"en7"}"#,
            r#"{"op":"open_bridge","interface":"en7","label":"a","path":"/etc/passwd"}"#,
            r#"[]"#,
            "",
        ] {
            let s = fv_helper_common::sock::connect_trusted(&path, me).unwrap();
            send_line(s.as_raw_fd(), bad, None).unwrap();
            let (resp, _) = recv_line(s.as_raw_fd(), Duration::from_secs(5)).unwrap();
            let resp: Response = serde_json::from_slice(&resp).unwrap();
            assert!(!resp.ok, "{bad}");
        }
        // trop long : fermé sans réponse utile
        let s = fv_helper_common::sock::connect_trusted(&path, me).unwrap();
        use std::io::Write;
        let _ = (&s).write_all(&vec![b'x'; 9000]);
        let _ = recv_line(s.as_raw_fd(), Duration::from_secs(2));
        // le serveur répond encore
        assert!(r.client.hello().is_ok());
    }

    #[test]
    fn mauvais_executable_et_mauvais_uid() {
        // exécutable de test (ni fv-netd ni fvctl) : refusé dès la connexion
        let r = rig_with(FakeBackend::new(), false, None);
        let e = r.client.hello().unwrap_err();
        assert!(e.to_string().contains("non autorisé"), "{e}");
        assert!(exe_is_not_a_client());
        // Autoriser un autre uid exige de lui donner le socket (chown) : impossible sans root,
        // et le démon refuse de démarrer plutôt que de laisser un socket mal protégé.
        let me = unsafe { libc::geteuid() };
        if me != 0 {
            let dir = tempfile::tempdir().unwrap();
            let log = Arc::new(Logger::open(None));
            let r = Server::bind(
                ServerConfig {
                    socket_dir: dir.path().join("run"),
                    socket_name: "s.sock".into(),
                    allowed_uid: me + 1,
                    client: None,
                    any_client: true,
                    max_links: 2,
                },
                FakeBackend::new(),
                log,
            );
            assert!(r.is_err());
        }
    }

    fn exe_is_not_a_client() -> bool {
        let n = fv_net_proto::wire::exe_name_of(std::process::id() as i32).unwrap();
        !policy::READ_CLIENTS.contains(&n.as_str())
    }

    #[test]
    fn arret_referme_tout_et_supprime_le_socket() {
        let backend = FakeBackend::new();
        let dir = tempfile::tempdir().unwrap();
        let me = unsafe { libc::geteuid() };
        let log = Arc::new(Logger::open(Some(&dir.path().join("t.log"))));
        let mut srv = Server::bind(
            ServerConfig {
                socket_dir: dir.path().join("run"),
                socket_name: "s.sock".into(),
                allowed_uid: me,
                client: None,
                any_client: true,
                max_links: 2,
            },
            backend.clone(),
            log,
        )
        .unwrap();
        let path = srv.socket_path();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let t = std::thread::spawn(move || srv.run(&s2));
        let client = HelperClient::new(path.clone(), me);
        let o = client.open_bridge("en7", false, "x").unwrap();
        stop.store(true, Ordering::SeqCst);
        t.join().unwrap();
        assert_eq!(*backend.closed.lock().unwrap(), 1);
        assert!(!path.exists());
        drop(o);
    }

    #[test]
    fn socket_en_0600_et_dossier_en_0755() {
        let r = rig();
        let p = r.dir.path().join("run/s.sock");
        let m = std::fs::metadata(&p).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
        let d = std::fs::metadata(p.parent().unwrap()).unwrap();
        assert_eq!(d.permissions().mode() & 0o777, 0o755);
    }

    #[test]
    fn le_client_refuse_un_serveur_qui_n_est_pas_root() {
        // Le serveur du banc d'essai tourne sous l'uid de l'utilisateur : le client système
        // (qui exige root) ne lui parle pas, même si le dossier est sûr.
        let r = rig();
        let c = HelperClient::new(r.dir.path().join("run/s.sock"), 0);
        let e = c.hello().unwrap_err();
        assert!(e.to_string().contains("non fiable"), "{e}");
    }

    // ---- Identité du programme -----------------------------------------------------------------------------------
    // Le programme de test est copié sous le nom `fv-netd` et signé, puis lancé pour jouer le client.

    const ROLE: &str = "server::tests::role_client";

    fn copy_signed(dir: &std::path::Path, id: &str) -> std::path::PathBuf {
        let d = dir.join(id);
        std::fs::create_dir(&d).unwrap();
        let p = d.join("fv-netd");
        std::fs::copy(std::env::current_exe().unwrap(), &p).unwrap();
        let o = std::process::Command::new("/usr/bin/codesign")
            .args(["--force", "--options", "runtime", "-i", id, "-s", "-"])
            .arg(&p)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        p
    }

    fn play(
        exe: &std::path::Path,
        mode: &str,
        sock: &std::path::Path,
        real: &std::path::Path,
    ) -> String {
        let o = std::process::Command::new(exe)
            .args([
                "--ignored",
                "--exact",
                ROLE,
                "--nocapture",
                "--test-threads=1",
            ])
            .env("FV_ROLE", mode)
            .env("FV_ROLE_SOCK", sock)
            .env("FV_ROLE_REAL", real)
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    /// Joué par la copie : `ouvre` se comporte comme `fv-netd`, `dort` ne fait rien, `usurpe` envoie sa demande puis devient
    /// le vrai `fv-netd` pendant qu'un processus fils, qui garde le socket, répond au défi.
    #[test]
    #[ignore = "joué par les tests d'identité"]
    fn role_client() {
        let Ok(mode) = std::env::var("FV_ROLE") else {
            return;
        };
        let sock = PathBuf::from(std::env::var_os("FV_ROLE_SOCK").unwrap());
        // SAFETY: lecture sans effet de bord.
        let me = unsafe { libc::geteuid() };
        match mode.as_str() {
            "ouvre" => match HelperClient::new(sock, me).open_bridge("en7", false, "lab") {
                Ok(_) => println!("OUVERT"),
                Err(e) => println!("REFUS {e}"),
            },
            "dort" => std::thread::sleep(Duration::from_secs(3)),
            "usurpe" => {
                let s = UnixStream::connect(&sock).unwrap();
                let (_mine, theirs) = UnixDatagram::pair().unwrap();
                let fd = s.as_raw_fd();
                // SAFETY: retire « fermer à l'exec » : le vrai `fv-netd` hérite du socket.
                unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
                // SAFETY: le fils n'utilise que des lectures et écritures sur le socket, puis sort.
                if unsafe { libc::fork() } == 0 {
                    std::thread::sleep(Duration::from_millis(700));
                    let req = r#"{"op":"open_bridge","interface":"en7","label":"lab"}"#;
                    // Le père, devenu `fv-netd`, ne s'est plus servi du socket depuis `connect`.
                    let _ = send_line(fd, req, Some(theirs.as_raw_fd()));
                    if let Ok((l, _)) = recv_line(fd, Duration::from_secs(2)) {
                        let r: Response = serde_json::from_slice(&l).unwrap();
                        if let Some(answer) = r.challenge {
                            println!("DEFI");
                            let a = serde_json::to_string(&Answer { answer }).unwrap();
                            let _ = send_line(fd, &a, None);
                            if let Ok((l, _)) = recv_line(fd, Duration::from_secs(2)) {
                                println!("SUITE {}", String::from_utf8_lossy(&l));
                            }
                        } else {
                            println!("REFUS {:?}", r.error);
                        }
                    }
                    use std::io::Write;
                    let _ = std::io::stdout().flush();
                    // SAFETY: sortie immédiate du fils.
                    unsafe { libc::_exit(0) };
                }
                use std::os::unix::process::CommandExt;
                let real = std::env::var_os("FV_ROLE_REAL").unwrap();
                let e = std::process::Command::new(real)
                    .args(["--ignored", "--exact", ROLE])
                    .env("FV_ROLE", "dort")
                    .exec();
                panic!("{e}");
            }
            m => panic!("{m}"),
        }
    }

    #[test]
    fn seul_le_programme_signe_ouvre_une_interface() {
        let d = tempfile::tempdir().unwrap();
        let real = copy_signed(d.path(), "vrai");
        let other = copy_signed(d.path(), "autre");
        // Même nom, même code, sans protection renforcée.
        std::fs::create_dir(d.path().join("nu")).unwrap();
        let bare = d.path().join("nu/fv-netd");
        std::fs::copy(std::env::current_exe().unwrap(), &bare).unwrap();
        let hash =
            fv_helper_common::codeid::cdhash_of_macho(&std::fs::read(&real).unwrap()).unwrap();

        let run = |client: Option<CdHash>| {
            // SAFETY: lecture sans effet de bord.
            let me = unsafe { libc::geteuid() };
            let dir = tempfile::tempdir().unwrap();
            let backend = FakeBackend::new();
            let mut server = Server::bind(
                ServerConfig {
                    socket_dir: dir.path().join("s"),
                    socket_name: "x.sock".into(),
                    allowed_uid: me,
                    client,
                    any_client: false,
                    max_links: 2,
                },
                backend,
                Arc::new(Logger::open(Some(&dir.path().join("log")))),
            )
            .unwrap();
            let sock = server.socket_path();
            let stop = Arc::new(AtomicBool::new(false));
            let s2 = stop.clone();
            let t = std::thread::spawn(move || server.run(&s2));
            (dir, sock, stop, t)
        };

        let (dir, sock, stop, t) = run(Some(hash));
        assert!(play(&real, "ouvre", &sock, &real).contains("OUVERT"));
        for exe in [&other, &bare] {
            let o = play(exe, "ouvre", &sock, &real);
            assert!(o.contains("REFUS") && !o.contains("OUVERT"), "{o}");
        }
        let o = play(&bare, "usurpe", &sock, &real);
        assert!(!o.contains("\"ok\":true"), "{o}");
        assert!(
            o.contains("REFUS") || o.contains("SUITE") || o.contains("DEFI"),
            "{o}"
        );
        let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
        assert_eq!(log.matches("pont sur en7 demandé").count(), 1, "{log}");
        assert!(log.matches("programme refusé").count() >= 3, "{log}");
        stop.store(true, Ordering::SeqCst);
        t.join().unwrap();

        // Assistant installé sans empreinte : personne n'ouvre rien.
        let (_dir, sock, stop, t) = run(None);
        assert!(play(&real, "ouvre", &sock, &real).contains("REFUS"));
        stop.store(true, Ordering::SeqCst);
        t.join().unwrap();
    }
}
