//! Relais hôte du canal de l'agent invité (un processus par VM, lancé avec la VM).
//!
//! Le moteur (`fv-vmm`) ne sert qu'un seul client sur le canal de l'agent et ne rend pas la main
//! proprement quand ce client part pendant que l'invité écrit. Le relais inverse les rôles :
//! le moteur est **client** de `<run>/agent-engine.sock` (il se reconnecte tout seul) ; le relais
//! écoute ce socket (une connexion du moteur, la plus récente
//! remplace l'ancienne) et `run/agent.sock` (autant de clients hôtes que l'on veut : app, fvctl).
//!
//! - chaque ligne venant de l'invité est diffusée à tous les clients ;
//! - chaque ligne d'un client est transmise à l'invité (perdue si le moteur n'est pas connecté) ;
//! - le dernier `Hello` de l'invité est mémorisé et rejoué à tout nouveau client (l'agent ne
//!   s'annonce qu'à l'ouverture du port, donc avant l'arrivée de la plupart des clients) ;
//! - un client trop lent (file pleine ou écriture bloquée) est déconnecté, jamais attendu.
//!
//! Le relais s'arrête sur SIGTERM/SIGINT, ou seul quand le moteur a disparu (`engine.pid`).

use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fv_agent_proto::LineSplitter;
use fv_config::VmBundle;
use tracing::{debug, info, warn};

use crate::process::{pid_alive, read_pid};

/// Lignes en attente par destinataire avant de le déconnecter.
const QUEUE_LINES: usize = 512;
/// Octets en attente par destinataire avant de le déconnecter (une ligne peut faire 8 Mio).
const QUEUE_BYTES: usize = 64 * 1024 * 1024;
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const READ_POLL: Duration = Duration::from_millis(250);
const ACCEPT_WAIT: Duration = Duration::from_millis(500);
const WATCH_POLL: Duration = Duration::from_millis(250);

/// Configuration du relais.
#[derive(Debug, Clone)]
pub struct RelayConfig {
    /// Socket que le moteur joint en client.
    pub engine_socket: PathBuf,
    /// Socket des clients hôtes.
    pub client_socket: PathBuf,
    /// Fichier pid écrit une fois les deux sockets prêts, retiré à la sortie.
    pub pid_file: Option<PathBuf>,
    /// `engine.pid` : le relais s'arrête quand ce processus meurt (ou n'apparaît jamais).
    pub engine_pid_file: Option<PathBuf>,
    /// Fichier créé à la première annonce (`hello`) de l'agent invité (voir
    /// `VmBundle::agent_seen_marker`).
    pub hello_marker: Option<PathBuf>,
    /// Fichier créé quand l'agent annonce une première configuration terminée
    /// (`VmBundle::provisioned_marker`).
    pub provisioned_marker: Option<PathBuf>,
    /// Demande d'identité d'un clone (`VmBundle::clone_identity_request`, étape 16h) : envoyée à
    /// l'agent au `hello`, retirée quand l'agent répond `identity_result` avec `ok`.
    pub identity_request: Option<PathBuf>,
    /// Délai laissé au moteur pour écrire son pid avant de conclure qu'il ne viendra pas.
    pub startup_grace: Duration,
}

impl RelayConfig {
    pub fn for_bundle(bundle: &VmBundle) -> Self {
        Self {
            engine_socket: bundle.agent_engine_socket(),
            client_socket: bundle.agent_socket(),
            pid_file: Some(bundle.agent_relay_pid_file()),
            engine_pid_file: Some(bundle.engine_pid_file()),
            hello_marker: Some(bundle.agent_seen_marker()),
            provisioned_marker: Some(bundle.provisioned_marker()),
            identity_request: Some(bundle.clone_identity_request()),
            startup_grace: Duration::from_secs(60),
        }
    }
}

type Line = Arc<str>;

struct Peer {
    id: u64,
    tx: SyncSender<Line>,
    /// Octets confiés au fil d'écriture et pas encore partis.
    pending: Arc<AtomicUsize>,
    stream: UnixStream,
}

impl Peer {
    /// Met une ligne en file ; `false` si le destinataire est à jeter (file pleine ou fermée).
    fn push(&self, line: &Line) -> bool {
        if self.pending.fetch_add(line.len(), Ordering::Relaxed) + line.len() > QUEUE_BYTES {
            warn!(id = self.id, "destinataire trop lent, déconnecté");
            return false;
        }
        match self.tx.try_send(line.clone()) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                warn!(id = self.id, "destinataire trop lent, déconnecté");
                false
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }

    fn close(&self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

#[derive(Default)]
struct Hub {
    clients: HashMap<u64, Peer>,
    engine: Option<Peer>,
    last_hello: Option<Line>,
    /// Dernier envoi de la demande d'identité (les `hello` arrivent en rafale).
    identity_sent: Option<Instant>,
}

/// Délai minimal entre deux envois de la demande d'identité d'un clone.
const IDENTITY_RESEND: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Engine,
    Client,
}

struct Shared {
    hello_marker: Option<PathBuf>,
    provisioned_marker: Option<PathBuf>,
    identity_request: Option<PathBuf>,
    hub: Mutex<Hub>,
    next_id: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// La ligne (sans saut de ligne) est-elle un message `hello` ?
fn is_hello(line: &str) -> bool {
    line.contains("hello")
        && serde_json::from_str::<serde_json::Value>(line)
            .ok()
            .is_some_and(|v| v["type"] == "hello")
}

/// La ligne est-elle la réponse `identity_result` de l'agent ? `Some(ok)` si oui.
fn identity_result(line: &str) -> Option<bool> {
    if !line.contains("identity_result") {
        return None;
    }
    let v = serde_json::from_str::<serde_json::Value>(line).ok()?;
    (v["type"] == "identity_result").then(|| v["ok"] == true)
}

/// Ligne `set_identity` à envoyer à l'agent d'après le fichier de demande.
fn identity_line(path: &Path) -> Option<String> {
    let req = fv_config::CloneIdentityRequest::read(path)?;
    fv_agent_proto::encode(&fv_agent_proto::HostMessage::SetIdentity {
        hostname: req.hostname,
        machine_id: req.machine_id,
        ssh_keys: req.ssh_keys,
    })
    .ok()
}

/// La ligne est-elle un état de session annonçant la première configuration terminée ?
fn is_provisioned(line: &str) -> bool {
    line.contains("\"provision\"")
        && serde_json::from_str::<serde_json::Value>(line)
            .ok()
            .is_some_and(|v| v["type"] == "session" && v["provision"] == "done")
}

impl Shared {
    fn new(
        hello_marker: Option<PathBuf>,
        provisioned_marker: Option<PathBuf>,
        identity_request: Option<PathBuf>,
    ) -> Arc<Self> {
        Arc::new(Self {
            hello_marker,
            provisioned_marker,
            identity_request,
            hub: Mutex::new(Hub::default()),
            next_id: AtomicU64::new(1),
        })
    }

    /// Enregistre une connexion et lance son fil d'écriture. Renvoie son identifiant.
    fn register(&self, side: Side, stream: &UnixStream) -> Option<u64> {
        let writer = stream.try_clone().ok()?;
        let closer = stream.try_clone().ok()?;
        let _ = writer.set_write_timeout(Some(WRITE_TIMEOUT));
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = sync_channel::<Line>(QUEUE_LINES);
        let pending = Arc::new(AtomicUsize::new(0));
        let peer = Peer {
            id,
            tx,
            pending: pending.clone(),
            stream: closer,
        };
        // Le fil d'écriture vit tant que l'émetteur (dans le hub) vit.
        std::thread::Builder::new()
            .name(format!("fv-relay-w{id}"))
            .spawn(move || write_loop(writer, rx, &pending))
            .ok()?;
        let mut hub = lock(&self.hub);
        match side {
            Side::Engine => {
                if let Some(old) = hub.engine.take() {
                    old.close();
                }
                // Un `Hello` mémorisé d'une ancienne connexion du moteur est périmé.
                hub.last_hello = None;
                hub.engine = Some(peer);
            }
            Side::Client => {
                if let Some(h) = hub.last_hello.clone() {
                    let _ = peer.push(&h);
                }
                hub.clients.insert(id, peer);
            }
        }
        Some(id)
    }

    fn unregister(&self, side: Side, id: u64) {
        let mut hub = lock(&self.hub);
        match side {
            Side::Engine => {
                if hub.engine.as_ref().is_some_and(|p| p.id == id) {
                    hub.engine = None;
                    hub.last_hello = None;
                    info!("moteur déconnecté du relais");
                }
            }
            Side::Client => {
                if let Some(p) = hub.clients.remove(&id) {
                    p.close();
                }
            }
        }
    }

    /// Une ligne complète reçue de `side`.
    fn dispatch(&self, side: Side, line: &str) {
        let msg: Line = Arc::from(format!("{line}\n"));
        let mut hub = lock(&self.hub);
        match side {
            Side::Engine => {
                if is_hello(line) {
                    hub.last_hello = Some(msg.clone());
                    if let Some(m) = &self.hello_marker {
                        // Preuve durable que l'agent s'est annoncé (voir `agent_seen_marker`).
                        let _ = fs::write(m, "");
                    }
                }
                if let Some(m) = &self.provisioned_marker {
                    if is_provisioned(line) {
                        let _ = fs::write(m, "");
                    }
                }
                if let Some(req) = &self.identity_request {
                    if let Some(ok) = identity_result(line) {
                        if ok {
                            let _ = fs::remove_file(req);
                            info!("identité du clone appliquée par l'agent");
                        } else {
                            warn!("l'agent n'a pas pu appliquer l'identité du clone : {line}");
                        }
                    } else if is_hello(line)
                        && !hub
                            .identity_sent
                            .is_some_and(|t| t.elapsed() < IDENTITY_RESEND)
                    {
                        if let (true, Some(l)) = (req.exists(), identity_line(req)) {
                            if let Some(q) = &hub.engine {
                                if q.push(&Arc::from(l)) {
                                    hub.identity_sent = Some(Instant::now());
                                    info!("demande d'identité du clone envoyée à l'agent");
                                }
                            }
                        }
                    }
                }
                let dead: Vec<u64> = hub
                    .clients
                    .values()
                    .filter(|p| !p.push(&msg))
                    .map(|p| p.id)
                    .collect();
                for id in dead {
                    if let Some(p) = hub.clients.remove(&id) {
                        p.close();
                    }
                }
            }
            Side::Client => match &hub.engine {
                Some(q) => {
                    if !q.push(&msg) {
                        let id = q.id;
                        if let Some(q) = hub.engine.take() {
                            q.close();
                        }
                        debug!(id, "connexion du moteur jetée (file pleine)");
                    }
                }
                None => debug!("ligne d'un client perdue : le moteur n'est pas connecté"),
            },
        }
    }

    fn close_all(&self) {
        let mut hub = lock(&self.hub);
        if let Some(q) = hub.engine.take() {
            q.close();
        }
        for (_, p) in hub.clients.drain() {
            p.close();
        }
    }
}

fn write_loop(mut stream: UnixStream, rx: Receiver<Line>, pending: &AtomicUsize) {
    for line in rx {
        if stream.write_all(line.as_bytes()).is_err() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            return;
        }
        pending.fetch_sub(line.len(), Ordering::Relaxed);
    }
}

/// Lecture d'une connexion jusqu'à sa fin ; chaque ligne est distribuée.
fn read_loop(shared: &Shared, side: Side, mut stream: UnixStream, stop: &AtomicBool) {
    let _ = stream.set_read_timeout(Some(READ_POLL));
    let mut splitter = LineSplitter::new();
    let mut buf = vec![0u8; 64 * 1024];
    while !stop.load(Ordering::SeqCst) {
        match stream.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => {
                for l in splitter.push(&buf[..n]) {
                    match l {
                        Ok(l) => shared.dispatch(side, &l),
                        Err(e) => warn!("ligne ignorée : {e}"),
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(_) => return,
        }
    }
}

/// Attend une connexion (ou `limit`) sans réveils à vide.
fn wait_readable(fd: &impl std::os::fd::AsRawFd, limit: Duration) {
    let mut p = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: un seul pollfd valide, sur un descripteur emprunté pendant l'appel.
    unsafe { libc::poll(&mut p, 1, limit.as_millis() as libc::c_int) };
}

fn accept_loop(
    shared: Arc<Shared>,
    listener: UnixListener,
    side: Side,
    stop: Arc<AtomicBool>,
) -> std::io::Result<()> {
    listener.set_nonblocking(true)?;
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let Some(id) = shared.register(side, &stream) else {
                    continue;
                };
                match side {
                    Side::Engine => info!(id, "moteur connecté au relais"),
                    Side::Client => debug!(id, "client hôte connecté"),
                }
                let (shared, stop) = (shared.clone(), stop.clone());
                let _ = std::thread::Builder::new()
                    .name(format!("fv-relay-r{id}"))
                    .spawn(move || {
                        read_loop(&shared, side, stream, &stop);
                        shared.unregister(side, id);
                    });
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => wait_readable(&listener, ACCEPT_WAIT),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => warn!("accept : {e}"),
        }
    }
    Ok(())
}

fn bind(path: &Path) -> std::io::Result<UnixListener> {
    let _ = fs::remove_file(path);
    let l = UnixListener::bind(path)?;
    // Accessible au seul utilisateur (comme les autres sockets du bundle).
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    Ok(l)
}

/// Faut-il arrêter le relais parce que le moteur a disparu ? `seen` mémorise qu'on a vu son pid.
fn engine_gone(cfg: &RelayConfig, seen: &mut bool, started: Instant) -> bool {
    let Some(pidf) = &cfg.engine_pid_file else {
        return false;
    };
    match read_pid(pidf) {
        Some(pid) if pid_alive(pid) => {
            *seen = true;
            false
        }
        Some(_) => true,
        None if *seen => true,
        None => started.elapsed() > cfg.startup_grace,
    }
}

/// Exécute le relais jusqu'à `stop` ou la disparition du moteur. Retire sockets et pid à la fin.
pub fn run(cfg: &RelayConfig, stop: &AtomicBool) -> std::io::Result<()> {
    let result = run_inner(cfg, stop);
    let _ = fs::remove_file(&cfg.engine_socket);
    let _ = fs::remove_file(&cfg.client_socket);
    if let Some(p) = &cfg.pid_file {
        if read_pid(p) == Some(std::process::id()) {
            let _ = fs::remove_file(p);
        }
    }
    result
}

fn run_inner(cfg: &RelayConfig, stop: &AtomicBool) -> std::io::Result<()> {
    let engine_listener = bind(&cfg.engine_socket)?;
    let client_listener = bind(&cfg.client_socket)?;
    if let Some(p) = &cfg.pid_file {
        fs::write(p, std::process::id().to_string())?;
    }
    info!(engine = %cfg.engine_socket.display(), clients = %cfg.client_socket.display(), "relais prêt");

    let shared = Shared::new(
        cfg.hello_marker.clone(),
        cfg.provisioned_marker.clone(),
        cfg.identity_request.clone(),
    );
    let local_stop = Arc::new(AtomicBool::new(false));
    let mut threads = Vec::new();
    for (l, side) in [
        (engine_listener, Side::Engine),
        (client_listener, Side::Client),
    ] {
        let (s, st) = (shared.clone(), local_stop.clone());
        threads.push(std::thread::spawn(move || accept_loop(s, l, side, st)));
    }

    let started = Instant::now();
    let mut seen = false;
    while !stop.load(Ordering::SeqCst) {
        if engine_gone(cfg, &mut seen, started) {
            info!("le moteur a disparu : arrêt du relais");
            break;
        }
        std::thread::sleep(WATCH_POLL);
    }
    local_stop.store(true, Ordering::SeqCst);
    shared.close_all();
    for t in threads {
        let _ = t.join();
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Signaux (binaire `fv-agent-relay`).

static SIGNALLED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    SIGNALLED.store(true, Ordering::SeqCst);
}

/// Installe SIGTERM/SIGINT/SIGHUP : l'indicateur renvoyé passe à vrai.
pub fn install_signal_handlers() -> &'static AtomicBool {
    for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: le gestionnaire ne fait qu'une écriture atomique (async-signal-safe).
        unsafe { libc::signal(sig, on_signal as *const () as libc::sighandler_t) };
    }
    &SIGNALLED
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    struct Rig {
        _dir: tempfile::TempDir,
        cfg: RelayConfig,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<std::io::Result<()>>>,
    }

    impl Rig {
        fn start(engine_pid_file: Option<PathBuf>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let cfg = RelayConfig {
                engine_socket: dir.path().join("agent-engine.sock"),
                client_socket: dir.path().join("agent.sock"),
                pid_file: Some(dir.path().join("agent-relay.pid")),
                engine_pid_file,
                hello_marker: Some(dir.path().join("agent-seen")),
                provisioned_marker: Some(dir.path().join("provisioned")),
                identity_request: Some(dir.path().join("clone-identity.json")),
                startup_grace: Duration::from_secs(60),
            };
            let stop = Arc::new(AtomicBool::new(false));
            let (c, s) = (cfg.clone(), stop.clone());
            let thread = Some(std::thread::spawn(move || run(&c, &s)));
            let rig = Self {
                _dir: dir,
                cfg,
                stop,
                thread,
            };
            let t = Instant::now();
            while !(rig.cfg.pid_file.as_ref().unwrap().exists()) {
                assert!(t.elapsed() < Duration::from_secs(5), "relais pas prêt");
                std::thread::sleep(Duration::from_millis(10));
            }
            rig
        }

        fn engine(&self) -> Peer2 {
            Peer2::new(&self.cfg.engine_socket)
        }
        fn client(&self) -> Peer2 {
            Peer2::new(&self.cfg.client_socket)
        }
        fn finish(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            self.thread.take().unwrap().join().unwrap().unwrap();
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    /// Extrémité de test : écrit des lignes, lit des lignes avec délai.
    struct Peer2 {
        w: UnixStream,
        r: BufReader<UnixStream>,
    }

    impl Peer2 {
        fn new(path: &Path) -> Self {
            let w = UnixStream::connect(path).unwrap();
            let r = w.try_clone().unwrap();
            r.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            Self {
                w,
                r: BufReader::new(r),
            }
        }
        fn say(&mut self, line: &str) {
            self.w.write_all(format!("{line}\n").as_bytes()).unwrap();
        }
        fn hear(&mut self) -> String {
            let mut l = String::new();
            self.r.read_line(&mut l).expect("ligne attendue");
            l.trim_end().to_string()
        }
        /// Rien à lire pendant `ms` millisecondes ?
        fn silent(&mut self, ms: u64) -> bool {
            self.r
                .get_ref()
                .set_read_timeout(Some(Duration::from_millis(ms)))
                .unwrap();
            let mut l = String::new();
            let quiet = self.r.read_line(&mut l).is_err();
            self.r
                .get_ref()
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            quiet
        }
    }

    const HELLO: &str =
        r#"{"type":"hello","agent_version":"1","os_version":"10","hostname":"h","user":"u","v":1}"#;

    /// Attend que le relais ait enregistré `n` clients (la connexion est acceptée en différé).
    fn settle() {
        std::thread::sleep(Duration::from_millis(150));
    }

    #[test]
    fn diffusion_aux_clients_et_retour_vers_le_moteur() {
        let rig = Rig::start(None);
        let mut engine = rig.engine();
        let mut a = rig.client();
        let mut b = rig.client();
        settle();
        engine.say(r#"{"v":1,"type":"pong","id":7}"#);
        assert_eq!(a.hear(), r#"{"v":1,"type":"pong","id":7}"#);
        assert_eq!(b.hear(), r#"{"v":1,"type":"pong","id":7}"#);
        a.say(r#"{"v":1,"type":"ping","id":1}"#);
        b.say(r#"{"v":1,"type":"ping","id":2}"#);
        let mut got = [engine.hear(), engine.hear()];
        got.sort();
        assert!(got[0].contains("\"id\":1") && got[1].contains("\"id\":2"));
    }

    #[test]
    fn le_hello_pose_le_marqueur_et_pas_les_autres_messages() {
        let rig = Rig::start(None);
        let marker = rig.cfg.hello_marker.clone().unwrap();
        let mut engine = rig.engine();
        settle();
        engine.say(r#"{"v":1,"type":"pong","id":7}"#);
        settle();
        assert!(!marker.exists(), "un pong n'est pas une annonce");
        engine.say(HELLO);
        settle();
        assert!(marker.exists(), "le hello pose le marqueur");
    }

    #[test]
    fn la_fin_de_la_premiere_configuration_pose_son_marqueur() {
        let rig = Rig::start(None);
        let marker = rig.cfg.provisioned_marker.clone().unwrap();
        let mut engine = rig.engine();
        settle();
        for etat in ["none", "running", "failed", ""] {
            engine.say(&format!(
                r#"{{"v":1,"type":"session","assistant":false,"provision":"{etat}"}}"#
            ));
        }
        engine.say(r#"{"v":1,"type":"pong","id":"provision done"}"#);
        settle();
        assert!(!marker.exists(), "seul `done` pose le marqueur");
        engine.say(r#"{"v":1,"type":"session","provision":"done"}"#);
        settle();
        assert!(marker.exists());
    }

    #[test]
    fn la_demande_d_identite_d_un_clone_part_au_hello_une_fois_puis_est_retiree() {
        let rig = Rig::start(None);
        let req = rig.cfg.identity_request.clone().unwrap();
        fv_config::CloneIdentityRequest {
            hostname: "t16h-copie".into(),
            machine_id: true,
            ssh_keys: false,
        }
        .write(&req)
        .unwrap();
        let mut engine = rig.engine();
        settle();
        engine.say(HELLO);
        let line = engine.hear();
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["type"], "set_identity");
        assert_eq!(v["hostname"], "t16h-copie");
        assert_eq!(v["machine_id"], true);
        assert_eq!(v["ssh_keys"], false);
        // Rafale de hello : une seule demande dans la fenêtre de renvoi.
        engine.say(HELLO);
        assert!(engine.silent(300), "pas de doublon immédiat");
        // Un échec garde la demande ; un succès la retire.
        engine.say(r#"{"v":1,"type":"identity_result","ok":false,"hostname":"x","message":"non"}"#);
        settle();
        assert!(req.exists(), "échec : demande conservée");
        engine.say(
            r#"{"v":1,"type":"identity_result","ok":true,"hostname":"t16h-copie","message":"ok"}"#,
        );
        settle();
        assert!(!req.exists(), "succès : demande retirée");
        // Plus de demande : un hello ne renvoie rien.
        let mut engine2 = rig.engine();
        settle();
        engine2.say(HELLO);
        assert!(engine2.silent(300));
    }

    #[test]
    fn hello_rejoue_aux_nouveaux_clients() {
        let rig = Rig::start(None);
        let mut engine = rig.engine();
        settle();
        engine.say(HELLO);
        engine.say(r#"{"v":1,"type":"pong","id":1}"#);
        settle();
        let mut late = rig.client();
        assert_eq!(late.hear(), HELLO, "Hello mémorisé rejoué");
        assert!(late.silent(200), "le pong passé n'est pas rejoué");
        // Un second Hello remplace le premier.
        let hello2 = HELLO.replace("\"user\":\"u\"", "\"user\":\"v\"");
        engine.say(&hello2);
        assert_eq!(late.hear(), hello2);
        let mut later = rig.client();
        assert_eq!(later.hear(), hello2);
    }

    #[test]
    fn hello_oublie_quand_le_moteur_se_reconnecte() {
        let rig = Rig::start(None);
        let mut engine = rig.engine();
        settle();
        engine.say(HELLO);
        settle();
        drop(engine);
        settle();
        let mut c = rig.client();
        assert!(c.silent(300), "Hello périmé non rejoué");
        let mut engine2 = rig.engine();
        settle();
        c.say("{\"v\":1,\"type\":\"ping\",\"id\":3}");
        assert!(
            engine2.hear().contains("\"id\":3"),
            "nouvelle connexion du moteur servie"
        );
    }

    #[test]
    fn clients_qui_vont_et_viennent() {
        let rig = Rig::start(None);
        let mut engine = rig.engine();
        let mut stable = rig.client();
        settle();
        for i in 0..20 {
            let mut c = rig.client();
            c.say(&format!("{{\"v\":1,\"type\":\"ping\",\"id\":{i}}}"));
            engine.hear();
            drop(c);
        }
        settle();
        engine.say(r#"{"v":1,"type":"pong","id":99}"#);
        assert_eq!(stable.hear(), r#"{"v":1,"type":"pong","id":99}"#);
    }

    #[test]
    fn moteur_plus_recent_remplace_l_ancien() {
        let rig = Rig::start(None);
        let mut old = rig.engine();
        settle();
        let mut new = rig.engine();
        settle();
        let mut c = rig.client();
        settle();
        c.say("{\"v\":1,\"type\":\"ping\",\"id\":5}");
        assert!(new.hear().contains("\"id\":5"));
        // L'ancienne connexion est fermée par le relais.
        let mut l = String::new();
        assert_eq!(old.r.read_line(&mut l).unwrap_or(0), 0);
    }

    #[test]
    fn client_lent_deconnecte_sans_gener_les_autres() {
        let rig = Rig::start(None);
        let mut engine = rig.engine();
        let slow = UnixStream::connect(&rig.cfg.client_socket).unwrap(); // ne lit jamais
        let mut fast = rig.client();
        settle();
        let big = format!(
            "{{\"v\":1,\"type\":\"log\",\"level\":\"info\",\"text\":\"{}\"}}",
            "x".repeat(8000)
        );
        let reader = std::thread::spawn(move || {
            let mut n = 0;
            while n < 3000 {
                let l = fast.hear();
                assert!(l.len() > 8000);
                n += 1;
            }
            fast
        });
        let t = Instant::now();
        for _ in 0..3000 {
            engine.say(&big);
        }
        let mut fast = reader.join().unwrap();
        assert!(t.elapsed() < Duration::from_secs(30));
        // Le client lent a été jeté : le relais a fermé sa connexion.
        let mut s = BufReader::new(slow);
        let _ = s.get_ref().set_read_timeout(Some(Duration::from_secs(5)));
        let mut total = 0usize;
        loop {
            let mut l = String::new();
            match s.read_line(&mut l) {
                Ok(0) | Err(_) => break,
                Ok(n) => total += n,
            }
        }
        assert!(total < 3000 * 8000, "client lent coupé avant la fin");
        engine.say(r#"{"v":1,"type":"pong","id":1}"#);
        assert!(fast.hear().contains("pong"));
    }

    #[test]
    fn arret_propre_retire_sockets_et_pid() {
        let mut rig = Rig::start(None);
        let mut c = rig.client();
        let _q = rig.engine();
        settle();
        rig.finish();
        assert!(!rig.cfg.engine_socket.exists());
        assert!(!rig.cfg.client_socket.exists());
        assert!(!rig.cfg.pid_file.as_ref().unwrap().exists());
        let mut l = String::new();
        assert_eq!(c.r.read_line(&mut l).unwrap_or(0), 0, "clients déconnectés");
    }

    #[test]
    fn s_arrete_seul_quand_le_moteur_disparait() {
        let dir = tempfile::tempdir().unwrap();
        let pidf = dir.path().join("engine.pid");
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        fs::write(&pidf, child.id().to_string()).unwrap();
        let mut rig = Rig::start(Some(pidf));
        std::thread::sleep(Duration::from_millis(600));
        assert!(!rig.thread.as_ref().unwrap().is_finished(), "moteur vivant");
        child.kill().unwrap();
        child.wait().unwrap();
        let t = Instant::now();
        while !rig.thread.as_ref().unwrap().is_finished() {
            assert!(
                t.elapsed() < Duration::from_secs(5),
                "le relais devait s'arrêter"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        rig.finish();
        assert!(!rig.cfg.client_socket.exists());
    }

    #[test]
    fn detection_de_hello() {
        assert!(is_hello(HELLO));
        assert!(!is_hello(
            r#"{"v":1,"type":"clipboard_changed","text":"hello"}"#
        ));
        assert!(!is_hello("pas du json hello"));
    }

    #[test]
    fn engine_gone_logique() {
        let dir = tempfile::tempdir().unwrap();
        let pidf = dir.path().join("q.pid");
        let cfg = RelayConfig {
            engine_socket: "/x".into(),
            client_socket: "/y".into(),
            pid_file: None,
            engine_pid_file: Some(pidf.clone()),
            hello_marker: None,
            provisioned_marker: None,
            identity_request: None,
            startup_grace: Duration::from_millis(50),
        };
        let mut seen = false;
        let t0 = Instant::now();
        assert!(
            !engine_gone(&cfg, &mut seen, t0),
            "pid pas encore écrit : délai de grâce"
        );
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            engine_gone(&cfg, &mut seen, t0),
            "le moteur n'est jamais venu"
        );
        fs::write(&pidf, std::process::id().to_string()).unwrap();
        let mut seen = false;
        assert!(!engine_gone(&cfg, &mut seen, Instant::now()));
        assert!(seen);
        fs::remove_file(&pidf).unwrap();
        assert!(
            engine_gone(&cfg, &mut seen, Instant::now()),
            "pid disparu après avoir été vu"
        );
        fs::write(&pidf, "2147483000").unwrap();
        assert!(engine_gone(&cfg, &mut false, Instant::now()), "pid mort");
    }
}
