//! Serveur de commandes : socket Unix protégé, vérification de l'appelant, protocole borné,
//! registre des captures. L'accès aux appareils est derrière [`DeviceBackend`] (libusb/usbredir
//! en production, un faux appareil dans les tests).

use std::ffi::CString;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use fv_usb_proto::policy::{self, DeviceInfo};
use fv_usb_proto::wire::{exe_name_of, exe_path_of, peer_ids, peer_pid, recv_line, send_line};
use fv_usb_proto::{
    bound_report, truncate_utf8, valid_ports, valid_vm_name, HelperDevice, HelperSession, Request,
    Response, HELPER_VERSION, MAX_ERROR_BYTES, MAX_SESSIONS, PROTOCOL_VERSION,
};

use crate::logger::Logger;

/// Délai pour recevoir la requête d'un client (au-delà : connexion fermée).
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Un appareil vu par le backend.
#[derive(Debug, Clone)]
pub struct DeviceEntry {
    pub vid: u16,
    pub pid: u16,
    pub bus: u8,
    pub ports: Vec<u8>,
    pub info: DeviceInfo,
}

/// Capture en cours côté backend.
pub trait Session: Send {
    /// La capture est terminée (QEMU a fermé, appareil débranché, erreur) et l'appareil rendu.
    fn finished(&self) -> bool;
    /// Termine la capture et rend l'appareil à macOS (bloque jusqu'à la restitution).
    fn stop(self: Box<Self>);
}

pub trait DeviceBackend: Send + Sync {
    fn enumerate(&self) -> Result<Vec<DeviceEntry>, String>;
    /// Capture l'appareil et le sert en usbredir sur `guest` (socket reçu du client).
    fn start_session(&self, dev: &DeviceEntry, guest: OwnedFd) -> Result<Box<dyn Session>, String>;
    /// Essaie les étapes de capture dans l'ordre sur l'appareil, sans transfert ni écriture, le
    /// rend à macOS et renvoie une ligne par étape (code libusb/IOKit compris).
    fn diagnose(&self, _dev: &DeviceEntry) -> Vec<String> {
        vec!["diagnostic non pris en charge par ce backend".into()]
    }
}

pub struct ServerConfig {
    pub socket_dir: PathBuf,
    pub socket_name: String,
    /// Seul utilisateur autorisé (celui qui a installé l'assistant).
    pub allowed_uid: u32,
    /// Noms d'exécutables clients acceptés (défense en profondeur) ; vide : pas de contrôle.
    pub allowed_names: Vec<String>,
    pub max_sessions: usize,
}

struct Active {
    info: HelperSession,
    session: Box<dyn Session>,
}

pub struct Server {
    cfg: ServerConfig,
    backend: Arc<dyn DeviceBackend>,
    log: Arc<Logger>,
    listener: UnixListener,
    sessions: Vec<Active>,
    next_id: u64,
}

fn io_err(what: &str, e: std::io::Error) -> String {
    format!("{what} : {e}")
}

impl Server {
    /// Crée le dossier et le socket. Le dossier appartient à l'utilisateur courant du démon (root),
    /// en 0755 ; le socket en 0600 appartient à l'utilisateur autorisé.
    pub fn bind(
        cfg: ServerConfig,
        backend: Arc<dyn DeviceBackend>,
        log: Arc<Logger>,
    ) -> Result<Self, String> {
        // SAFETY: geteuid sans effet de bord.
        let me = unsafe { libc::geteuid() };
        match std::fs::symlink_metadata(&cfg.socket_dir) {
            Ok(m) => {
                if !m.is_dir() || m.file_type().is_symlink() || m.uid() != me {
                    return Err(format!(
                        "{} existe mais n'est pas un dossier de l'assistant",
                        cfg.socket_dir.display()
                    ));
                }
            }
            Err(_) => std::fs::create_dir(&cfg.socket_dir)
                .map_err(|e| io_err("création du dossier", e))?,
        }
        // Pendant la création du socket, le dossier est fermé à tous (0700) : aucun instant où
        // un autre utilisateur pourrait atteindre un socket aux droits pas encore posés.
        std::fs::set_permissions(&cfg.socket_dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| io_err("droits du dossier", e))?;
        let path = cfg.socket_dir.join(&cfg.socket_name);
        // Un ancien socket (arrêt brutal) est retiré ; tout autre objet est refusé.
        if let Ok(m) = std::fs::symlink_metadata(&path) {
            if !m.file_type().is_socket() {
                return Err(format!("{} existe et n'est pas un socket", path.display()));
            }
            std::fs::remove_file(&path).map_err(|e| io_err("ancien socket", e))?;
        }
        let listener = UnixListener::bind(&path).map_err(|e| io_err("socket", e))?;
        let cpath = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
        // SAFETY: chemin C valide ; gid inchangé (-1). Rien à faire si le démon est déjà cet utilisateur
        // (essais sans root).
        if cfg.allowed_uid != me
            && unsafe { libc::chown(cpath.as_ptr(), cfg.allowed_uid, u32::MAX) } != 0
        {
            return Err(io_err("chown du socket", std::io::Error::last_os_error()));
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| io_err("droits du socket", e))?;
        // Dossier ouvert en lecture/traversée seulement : root seul peut y créer ou remplacer.
        std::fs::set_permissions(&cfg.socket_dir, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| io_err("droits du dossier", e))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| io_err("socket non bloquant", e))?;
        Ok(Self {
            cfg,
            backend,
            log,
            listener,
            sessions: Vec::new(),
            next_id: 1,
        })
    }

    pub fn socket_path(&self) -> PathBuf {
        self.cfg.socket_dir.join(&self.cfg.socket_name)
    }

    /// Boucle d'acceptation, jusqu'à `stop`. À la sortie, toutes les captures sont relâchées et
    /// le socket supprimé.
    pub fn run(&mut self, stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            let mut p = libc::pollfd {
                fd: self.listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: un seul pollfd valide.
            let r = unsafe { libc::poll(&mut p, 1, 500) };
            self.reap();
            if r <= 0 {
                continue;
            }
            match self.listener.accept() {
                Ok((s, _)) => self.handle(s),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    self.log.warn(&format!("accept : {e}"));
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        self.shutdown();
    }

    /// Relâche tout et supprime le socket.
    pub fn shutdown(&mut self) {
        for a in self.sessions.drain(..) {
            self.log.info(&format!(
                "arrêt : relâche {} ({:04x}:{:04x})",
                a.info.id, a.info.vid, a.info.pid
            ));
            a.session.stop();
        }
        let _ = std::fs::remove_file(self.socket_path());
    }

    /// Retire les captures terminées (QEMU mort, appareil débranché).
    fn reap(&mut self) {
        let log = &self.log;
        self.sessions.retain(|a| {
            if a.session.finished() {
                log.info(&format!(
                    "capture {} terminée ({:04x}:{:04x}, VM {}) : appareil rendu à macOS",
                    a.info.id, a.info.vid, a.info.pid, a.info.vm
                ));
                false
            } else {
                true
            }
        });
    }

    fn authorize(&self, s: &UnixStream) -> Result<String, String> {
        let fd = s.as_raw_fd();
        let (uid, _gid) = peer_ids(fd).map_err(|e| format!("identité du pair : {e}"))?;
        let pid = peer_pid(fd).map_err(|e| format!("pid du pair : {e}"))?;
        let path = exe_path_of(pid).unwrap_or_default();
        let name = exe_name_of(pid);
        let names: Vec<&str> = self.cfg.allowed_names.iter().map(String::as_str).collect();
        if names.is_empty() {
            if uid != self.cfg.allowed_uid {
                return Err(format!("uid {uid} non autorisé (pid {pid})"));
            }
        } else {
            policy::caller_allowed(uid, self.cfg.allowed_uid, name.as_deref(), &names)
                .map_err(|e| format!("{e} (pid {pid}, {path:?})"))?;
        }
        Ok(format!("uid {uid} pid {pid} {path:?}"))
    }

    /// Traite une connexion : une requête, une réponse.
    pub fn handle(&mut self, s: UnixStream) {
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
                return;
            }
        };
        let (line, mut fds) = match recv_line(s.as_raw_fd(), READ_TIMEOUT) {
            Ok(x) => x,
            Err(e) => {
                self.log.warn(&format!("requête illisible ({who}) : {e}"));
                return;
            }
        };
        let req: Request = match serde_json::from_slice(&line) {
            Ok(r) => r,
            Err(e) => {
                self.log.warn(&format!("requête invalide ({who}) : {e}"));
                let _ = send_line(
                    s.as_raw_fd(),
                    &resp_json(&Response::err("requête invalide")),
                    None,
                );
                return;
            }
        };
        // Les descripteurs joints à autre chose qu'une capture sont fermés (drop), jamais utilisés.
        let resp = self.dispatch(req, &mut fds, &who);
        drop(fds);
        let _ = send_line(s.as_raw_fd(), &resp_json(&resp), None);
    }

    fn dispatch(&mut self, req: Request, fds: &mut Vec<OwnedFd>, who: &str) -> Response {
        self.reap();
        match req {
            Request::Hello {} => Response {
                ok: true,
                version: Some(HELPER_VERSION.into()),
                proto: Some(PROTOCOL_VERSION),
                ..Response::default()
            },
            Request::List {} => match self.backend.enumerate() {
                Ok(devs) => Response {
                    ok: true,
                    devices: Some(
                        devs.iter()
                            .map(|d| HelperDevice {
                                vid: d.vid,
                                pid: d.pid,
                                bus: d.bus,
                                ports: d.ports.clone(),
                                refused: policy::evaluate(&d.info).err(),
                            })
                            .collect(),
                    ),
                    ..Response::default()
                },
                Err(e) => Response::err(e),
            },
            Request::Sessions {} => Response {
                ok: true,
                sessions: Some(self.sessions.iter().map(|a| a.info.clone()).collect()),
                ..Response::default()
            },
            Request::Release { id } => match self.sessions.iter().position(|a| a.info.id == id) {
                Some(i) => {
                    let a = self.sessions.remove(i);
                    self.log.info(&format!(
                        "relâche {} ({:04x}:{:04x}) à la demande de {who}",
                        a.info.id, a.info.vid, a.info.pid
                    ));
                    a.session.stop();
                    Response::ok()
                }
                None => Response::err("capture inconnue"),
            },
            Request::Capture {
                vid,
                pid,
                bus,
                ports,
                vm,
            } => self.capture(vid, pid, bus, ports, vm, fds, who),
            Request::Diagnose {
                vid,
                pid,
                bus,
                ports,
            } => self.diagnose(vid, pid, bus, ports, who),
        }
    }

    /// Diagnostic d'un appareil : mêmes refus que la capture (politique, appareil déjà capturé),
    /// puis les étapes de capture une à une. Bloque le serveur pendant la durée de l'essai.
    fn diagnose(&mut self, vid: u16, pid: u16, bus: u8, ports: Vec<u8>, who: &str) -> Response {
        let refuse = |log: &Logger, why: &str| {
            log.warn(&format!(
                "diagnostic {vid:04x}:{pid:04x} refusé ({who}) : {why}"
            ));
            Response::err(why)
        };
        if !valid_ports(&ports) {
            return refuse(&self.log, "chemin de ports invalide");
        }
        let devs = match self.backend.enumerate() {
            Ok(d) => d,
            Err(e) => return refuse(&self.log, &format!("énumération impossible : {e}")),
        };
        let mut hits = devs
            .iter()
            .filter(|d| d.vid == vid && d.pid == pid && d.bus == bus && d.ports == ports);
        let Some(dev) = hits.next() else {
            return refuse(&self.log, "appareil introuvable à cet emplacement");
        };
        if hits.next().is_some() {
            return refuse(&self.log, "appareil ambigu à cet emplacement");
        }
        if let Err(why) = policy::evaluate(&dev.info) {
            return refuse(&self.log, &why);
        }
        if self
            .sessions
            .iter()
            .any(|a| a.info.bus == bus && a.info.ports == ports)
        {
            return refuse(&self.log, "appareil déjà capturé");
        }
        self.log.info(&format!(
            "diagnostic {vid:04x}:{pid:04x} {bus}-{} demandé par {who}",
            ports
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(".")
        ));
        let lines = self.backend.diagnose(dev);
        for l in &lines {
            self.log.info(&format!("diagnostic : {l}"));
        }
        Response {
            ok: true,
            report: Some(bound_report(&lines)),
            ..Response::default()
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn capture(
        &mut self,
        vid: u16,
        pid: u16,
        bus: u8,
        ports: Vec<u8>,
        vm: String,
        fds: &mut Vec<OwnedFd>,
        who: &str,
    ) -> Response {
        let refuse = |log: &Logger, why: &str| {
            log.warn(&format!(
                "capture {vid:04x}:{pid:04x} refusée ({who}) : {why}"
            ));
            Response::err(why)
        };
        if !valid_ports(&ports) {
            return refuse(&self.log, "chemin de ports invalide");
        }
        if !valid_vm_name(&vm) {
            return refuse(&self.log, "nom de VM invalide");
        }
        if fds.len() != 1 {
            return refuse(
                &self.log,
                "un (et un seul) descripteur de socket est attendu",
            );
        }
        let guest = fds.remove(0);
        if !is_socket(&guest) {
            return refuse(&self.log, "le descripteur joint n'est pas un socket");
        }
        if self.sessions.len() >= self.cfg.max_sessions.min(MAX_SESSIONS) {
            return refuse(&self.log, "trop de captures simultanées");
        }
        let devs = match self.backend.enumerate() {
            Ok(d) => d,
            Err(e) => return refuse(&self.log, &format!("énumération impossible : {e}")),
        };
        let mut hits = devs
            .iter()
            .filter(|d| d.vid == vid && d.pid == pid && d.bus == bus && d.ports == ports);
        let Some(dev) = hits.next() else {
            return refuse(&self.log, "appareil introuvable à cet emplacement");
        };
        if hits.next().is_some() {
            return refuse(&self.log, "appareil ambigu à cet emplacement");
        }
        if let Err(why) = policy::evaluate(&dev.info) {
            return refuse(&self.log, &why);
        }
        if self
            .sessions
            .iter()
            .any(|a| a.info.bus == bus && a.info.ports == ports)
        {
            return refuse(&self.log, "appareil déjà capturé");
        }
        match self.backend.start_session(dev, guest) {
            Ok(session) => {
                let id = format!("cap-{}", self.next_id);
                self.next_id += 1;
                self.log.info(&format!(
                    "capture {id} : {vid:04x}:{pid:04x} {bus}-{} pour la VM {vm} ({who})",
                    ports
                        .iter()
                        .map(u8::to_string)
                        .collect::<Vec<_>>()
                        .join(".")
                ));
                self.sessions.push(Active {
                    info: HelperSession {
                        id: id.clone(),
                        vid,
                        pid,
                        bus,
                        ports,
                        vm,
                    },
                    session,
                });
                Response {
                    ok: true,
                    id: Some(id),
                    ..Response::default()
                }
            }
            Err(e) => {
                self.log.warn(&format!(
                    "capture {vid:04x}:{pid:04x} échouée ({who}) : {e}"
                ));
                // La cause détaillée (codes libusb/usbredir) remonte jusqu'à fvctl.
                Response::err(truncate_utf8(&e, MAX_ERROR_BYTES))
            }
        }
    }
}

fn is_socket(fd: &OwnedFd) -> bool {
    // SAFETY: fstat sur un descripteur valide avec un tampon local.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        libc::fstat(fd.as_raw_fd(), &mut st) == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFSOCK
    }
}

fn resp_json(r: &Response) -> String {
    serde_json::to_string(r).unwrap_or_else(|_| r#"{"ok":false}"#.into())
}

#[cfg(test)]
pub mod testing {
    //! Faux appareils pour les tests du serveur.
    use super::*;
    use std::sync::Mutex;

    pub struct FakeSession {
        pub done: Arc<AtomicBool>,
        pub stop: Arc<AtomicBool>,
        pub thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Session for FakeSession {
        fn finished(&self) -> bool {
            self.done.load(Ordering::SeqCst)
        }
        fn stop(mut self: Box<Self>) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    pub struct FakeBackend {
        pub devices: Mutex<Vec<DeviceEntry>>,
        pub released: Arc<Mutex<Vec<(u16, u16)>>>,
    }

    impl FakeBackend {
        pub fn new(devices: Vec<DeviceEntry>) -> Arc<Self> {
            Arc::new(Self {
                devices: Mutex::new(devices),
                released: Arc::new(Mutex::new(Vec::new())),
            })
        }
    }

    impl DeviceBackend for FakeBackend {
        fn enumerate(&self) -> Result<Vec<DeviceEntry>, String> {
            Ok(self.devices.lock().unwrap().clone())
        }
        fn diagnose(&self, dev: &DeviceEntry) -> Vec<String> {
            (0..60)
                .map(|i| {
                    format!(
                        "étape {i} pour {:04x}:{:04x} {}",
                        dev.vid,
                        dev.pid,
                        "x".repeat(80)
                    )
                })
                .collect()
        }
        fn start_session(
            &self,
            dev: &DeviceEntry,
            guest: OwnedFd,
        ) -> Result<Box<dyn Session>, String> {
            let done = Arc::new(AtomicBool::new(false));
            let stop = Arc::new(AtomicBool::new(false));
            let (d2, s2) = (done.clone(), stop.clone());
            let released = self.released.clone();
            let key = (dev.vid, dev.pid);
            let thread = std::thread::spawn(move || {
                // Comme le vrai backend : attend la fermeture du côté QEMU ou l'ordre d'arrêt.
                loop {
                    if s2.load(Ordering::SeqCst) {
                        break;
                    }
                    let mut p = libc::pollfd {
                        fd: guest.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: un pollfd valide.
                    let r = unsafe { libc::poll(&mut p, 1, 50) };
                    if r > 0 {
                        let mut b = [0u8; 64];
                        // SAFETY: lecture dans un tampon local.
                        let n = unsafe { libc::read(guest.as_raw_fd(), b.as_mut_ptr().cast(), 64) };
                        if n <= 0 {
                            break;
                        }
                    }
                }
                released.lock().unwrap().push(key);
                d2.store(true, Ordering::SeqCst);
            });
            Ok(Box::new(FakeSession {
                done,
                stop,
                thread: Some(thread),
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use fv_usb_proto::client::{ClientError, HelperClient};
    use fv_usb_proto::policy::IfaceInfo;
    use std::io::Write;
    use std::sync::Mutex;

    fn dev(vid: u16, pid: u16, bus: u8, ports: &[u8]) -> DeviceEntry {
        DeviceEntry {
            vid,
            pid,
            bus,
            ports: ports.to_vec(),
            info: DeviceInfo {
                vid,
                pid,
                device_class: 0,
                interfaces: vec![IfaceInfo {
                    class: 8,
                    subclass: 6,
                    protocol: 0x50,
                }],
                network_interfaces: vec![],
                mounted: vec![],
                inspected: true,
            },
        }
    }

    struct Rig {
        _dir: tempfile::TempDir,
        client: HelperClient,
        backend: Arc<FakeBackend>,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    fn rig(devices: Vec<DeviceEntry>, names: Vec<String>, uid: Option<u32>) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: geteuid sans effet de bord.
        let me = unsafe { libc::geteuid() };
        let sock_dir = dir.path().join("run");
        let backend = FakeBackend::new(devices);
        let log = Arc::new(Logger::open(Some(&dir.path().join("test.log"))));
        let mut srv = Server::bind(
            ServerConfig {
                socket_dir: sock_dir.clone(),
                socket_name: "s.sock".into(),
                allowed_uid: uid.unwrap_or(me),
                allowed_names: names,
                max_sessions: 2,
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
            _dir: dir,
            backend,
            stop,
            thread: Some(thread),
        }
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

    // Le nom d'exécutable du test n'est pas « fvctl » : on lève ce contrôle (liste vide) sauf
    // dans le test dédié.
    #[test]
    fn hello_et_liste() {
        let r = rig(vec![dev(0x21c4, 0x0809, 3, &[2, 3])], vec![], None);
        let (v, p) = r.client.hello().unwrap();
        assert_eq!(v, HELPER_VERSION);
        assert_eq!(p, PROTOCOL_VERSION);
        let l = r.client.list().unwrap();
        assert_eq!(l.len(), 1);
        assert!(l[0].refused.is_none());
    }

    #[test]
    fn capture_puis_fermeture_cote_qemu() {
        let r = rig(vec![dev(0x21c4, 0x0809, 3, &[2, 3])], vec![], None);
        let cap = r
            .client
            .capture(0x21c4, 0x0809, 3, &[2, 3], "win11-test")
            .unwrap();
        assert_eq!(cap.id, "cap-1");
        assert_eq!(r.client.sessions().unwrap().len(), 1);
        // Même appareil deux fois : refusé
        let e = r
            .client
            .capture(0x21c4, 0x0809, 3, &[2, 3], "win11-test")
            .unwrap_err();
        assert!(e.to_string().contains("déjà capturé"), "{e}");
        // QEMU meurt (ferme son extrémité) : l'appareil est rendu tout seul
        drop(cap);
        assert!(wait_for(|| r.backend.released.lock().unwrap().len() == 1));
        assert!(wait_for(|| r.client.sessions().unwrap().is_empty()));
    }

    #[test]
    fn release_explicite() {
        let r = rig(vec![dev(0x21c4, 0x0809, 3, &[2, 3])], vec![], None);
        let cap = r.client.capture(0x21c4, 0x0809, 3, &[2, 3], "vm").unwrap();
        r.client.release(&cap.id).unwrap();
        assert_eq!(r.backend.released.lock().unwrap().len(), 1);
        assert!(r.client.release(&cap.id).is_err());
        drop(cap);
    }

    #[test]
    fn refus_de_politique() {
        let mut kb = dev(0x046d, 0xc31c, 3, &[1]);
        kb.info.interfaces.push(IfaceInfo {
            class: 3,
            subclass: 1,
            protocol: 1,
        });
        let mut apple = dev(0x05ac, 0x8600, 3, &[2]);
        apple.info.interfaces.clear();
        let mut net = dev(0x0b95, 0x1790, 3, &[3]);
        net.info.network_interfaces = vec!["en7".into()];
        let mut disk = dev(0x21c4, 0x0809, 3, &[4]);
        disk.info.mounted = vec!["/Volumes/X".into()];
        let r = rig(vec![kb, apple, net, disk], vec![], None);
        for (vid, pid, ports, mot) in [
            (0x046d, 0xc31c, vec![1], "clavier"),
            (0x05ac, 0x8600, vec![2], "Apple"),
            (0x0b95, 0x1790, vec![3], "réseau"),
            (0x21c4, 0x0809, vec![4], "montés"),
        ] {
            let e = r.client.capture(vid, pid, 3, &ports, "vm").unwrap_err();
            assert!(e.to_string().contains(mot), "{e}");
        }
        assert!(r.client.sessions().unwrap().is_empty());
        // la liste porte les raisons
        assert!(r.client.list().unwrap().iter().all(|d| d.refused.is_some()));
    }

    #[test]
    fn diagnostic_borne_et_refuse_comme_la_capture() {
        let mut kb = dev(0x046d, 0xc31c, 3, &[1]);
        kb.info.interfaces.push(IfaceInfo {
            class: 3,
            subclass: 1,
            protocol: 1,
        });
        let r = rig(vec![dev(0x21c4, 0x0809, 3, &[2, 3]), kb], vec![], None);
        let lines = r.client.diagnose(0x21c4, 0x0809, 3, &[2, 3]).unwrap();
        assert!(lines[0].contains("21c4:0809"));
        // borné : la dernière ligne signale l'omission, la réponse tient dans une ligne de 4 Kio
        assert!(lines.last().unwrap().contains("omise"), "{lines:?}");
        assert!(lines.len() < 60);
        // refus de politique et appareil absent : comme la capture
        let e = r.client.diagnose(0x046d, 0xc31c, 3, &[1]).unwrap_err();
        assert!(e.to_string().contains("clavier"), "{e}");
        assert!(r.client.diagnose(0x21c4, 0x0809, 3, &[9]).is_err());
        assert!(r.client.diagnose(0x21c4, 0x0809, 3, &[]).is_err());
        // appareil déjà capturé : refusé (on ne touche pas à une session en cours)
        let cap = r.client.capture(0x21c4, 0x0809, 3, &[2, 3], "vm").unwrap();
        let e = r.client.diagnose(0x21c4, 0x0809, 3, &[2, 3]).unwrap_err();
        assert!(e.to_string().contains("déjà capturé"), "{e}");
        drop(cap);
    }

    #[test]
    fn diagnostic_exige_le_bon_executable() {
        let r = rig(
            vec![dev(0x21c4, 0x0809, 3, &[2, 3])],
            vec!["fvctl".into()],
            None,
        );
        let e = r.client.diagnose(0x21c4, 0x0809, 3, &[2, 3]).unwrap_err();
        assert!(matches!(e, ClientError::Refused(_)), "{e}");
    }

    #[test]
    fn requetes_malformees() {
        let r = rig(vec![dev(0x21c4, 0x0809, 3, &[2, 3])], vec![], None);
        // appareil inexistant, mauvais emplacement
        assert!(r.client.capture(0x21c4, 0x0809, 3, &[9], "vm").is_err());
        // chemin de ports invalide, nom de VM invalide
        assert!(r.client.capture(0x21c4, 0x0809, 3, &[], "vm").is_err());
        assert!(r.client.capture(0x21c4, 0x0809, 3, &[2, 3], "a b").is_err());
        assert!(r.client.capture(0x21c4, 0x0809, 3, &[2, 20], "vm").is_err());
        // JSON brut hostile : l'assistant répond (ou ferme) sans planter
        let path = r.client_path();
        for raw in [
            &b"{\"op\":\"exec\",\"cmd\":\"id\"}\n"[..],
            b"pas du json\n",
            b"{\"op\":\"capture\"}\n",
            b"\xff\xfe\n",
        ] {
            let mut s = UnixStream::connect(&path).unwrap();
            s.write_all(raw).unwrap();
            let (l, _) = recv_line(s.as_raw_fd(), Duration::from_secs(2)).unwrap();
            assert!(String::from_utf8_lossy(&l).contains("\"ok\":false"));
        }
        // ligne démesurée : connexion fermée, serveur toujours vivant
        let mut s = UnixStream::connect(&path).unwrap();
        let _ = s.write_all(&vec![b'a'; 20_000]);
        drop(s);
        // capture sans descripteur
        let mut s = UnixStream::connect(&path).unwrap();
        s.write_all(
            b"{\"op\":\"capture\",\"vid\":8644,\"pid\":2057,\"bus\":3,\"ports\":[2,3],\"vm\":\"vm\"}\n",
        )
        .unwrap();
        let (l, _) = recv_line(s.as_raw_fd(), Duration::from_secs(2)).unwrap();
        assert!(String::from_utf8_lossy(&l).contains("descripteur"));
        assert!(r.client.hello().is_ok());
    }

    #[test]
    fn descripteur_non_socket_refuse() {
        let r = rig(vec![dev(0x21c4, 0x0809, 3, &[2, 3])], vec![], None);
        let path = r.client_path();
        let s = UnixStream::connect(&path).unwrap();
        let f = std::fs::File::open("/dev/null").unwrap();
        send_line(
            s.as_raw_fd(),
            "{\"op\":\"capture\",\"vid\":8644,\"pid\":2057,\"bus\":3,\"ports\":[2,3],\"vm\":\"vm\"}",
            Some(f.as_raw_fd()),
        )
        .unwrap();
        let (l, _) = recv_line(s.as_raw_fd(), Duration::from_secs(2)).unwrap();
        assert!(String::from_utf8_lossy(&l).contains("pas un socket"));
    }

    #[test]
    fn limite_de_sessions() {
        let r = rig(
            vec![
                dev(0x21c4, 1, 3, &[1]),
                dev(0x21c4, 2, 3, &[2]),
                dev(0x21c4, 3, 3, &[3]),
            ],
            vec![],
            None,
        );
        let a = r.client.capture(0x21c4, 1, 3, &[1], "vm").unwrap();
        let b = r.client.capture(0x21c4, 2, 3, &[2], "vm").unwrap();
        let e = r.client.capture(0x21c4, 3, 3, &[3], "vm").unwrap_err();
        assert!(e.to_string().contains("trop"), "{e}");
        drop((a, b));
    }

    #[test]
    fn mauvais_uid_et_mauvais_executable() {
        // (le refus d'un autre uid est couvert par policy::caller_allowed : sans root, on ne peut
        // pas se connecter sous un autre uid)
        // bon uid mais exécutable qui n'est pas un client Ferrovisor
        let r = rig(vec![], vec!["fvctl".into()], None);
        let e = r.client.hello().unwrap_err();
        assert!(matches!(e, ClientError::Refused(_)), "{e}");
        // et si le nom est celui du test, accepté
        let me_name = exe_name_of(std::process::id() as i32).unwrap();
        let r = rig(vec![], vec![me_name], None);
        assert!(r.client.hello().is_ok());
    }

    #[test]
    fn le_client_refuse_un_serveur_qui_n_est_pas_root() {
        // Le serveur de test tourne sous notre uid : un client qui attend root refuse de parler.
        let r = rig(vec![], vec![], None);
        let c = HelperClient::new(r.client_path(), 0);
        assert!(matches!(c.hello().unwrap_err(), ClientError::Untrusted(_)));
    }

    #[test]
    fn dossier_modifiable_refuse() {
        let dir = tempfile::tempdir().unwrap();
        let sock_dir = dir.path().join("run");
        std::fs::create_dir(&sock_dir).unwrap();
        std::fs::set_permissions(&sock_dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let me = unsafe { libc::geteuid() };
        let c = HelperClient::new(sock_dir.join("s.sock"), me);
        assert!(matches!(c.hello().unwrap_err(), ClientError::Untrusted(_)));
    }

    #[test]
    fn arret_relache_tout_et_supprime_le_socket() {
        let dir = tempfile::tempdir().unwrap();
        let me = unsafe { libc::geteuid() };
        let backend = FakeBackend::new(vec![dev(0x21c4, 0x0809, 3, &[2, 3])]);
        let log = Arc::new(Logger::open(None));
        let mut srv = Server::bind(
            ServerConfig {
                socket_dir: dir.path().join("run"),
                socket_name: "s.sock".into(),
                allowed_uid: me,
                allowed_names: vec![],
                max_sessions: 2,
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
        let cap = client.capture(0x21c4, 0x0809, 3, &[2, 3], "vm").unwrap();
        stop.store(true, Ordering::SeqCst);
        t.join().unwrap();
        assert_eq!(backend.released.lock().unwrap().len(), 1);
        assert!(!path.exists());
        drop(cap);
        let _ = Mutex::new(0);
    }

    impl Rig {
        fn client_path(&self) -> PathBuf {
            self._dir.path().join("run").join("s.sock")
        }
    }

    #[test]
    fn socket_en_0600_et_dossier_en_0755() {
        let r = rig(vec![], vec![], None);
        let m = std::fs::metadata(r.client_path()).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
        let d = std::fs::metadata(r.client_path().parent().unwrap()).unwrap();
        assert_eq!(d.permissions().mode() & 0o777, 0o755);
    }
}
