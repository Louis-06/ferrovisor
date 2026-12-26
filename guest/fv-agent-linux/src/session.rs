//! Côté service (root) de l'assistant de session (étape 16d).
//!
//! Le service ne voit ni le presse-papiers ni l'écran de l'utilisateur. Un assistant par session
//! graphique (`fv-agent session`, lancé par le démarrage XDG) se relie à la socket Unix
//! [`SOCKET`] ; le service :
//!
//! - **vérifie l'identité du pair** (`SO_PEERCRED`) : seul l'utilisateur de la session graphique
//!   active au siège `seat0` (voir `seat`) est accepté ; l'écran de connexion, un autre
//!   utilisateur ou un processus quelconque sont refusés. La socket est en mode 0666 (la
//!   vérification est celle des identifiants du noyau, pas des droits du fichier) ;
//! - transmet à l'assistant les messages « de session » de l'hôte (presse-papiers, résolution,
//!   échelle…) et relaie ses réponses à l'hôte ; sans assistant, l'hôte reçoit un échec explicite
//!   (jamais le silence) ;
//! - annonce à l'hôte l'état de la session (`GuestMessage::Session`) à chaque changement.
//!
//! Le protocole du lien est celui de l'hôte : des lignes JSON de `HostMessage` (service vers
//! assistant) et de `GuestMessage` (assistant vers service).

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Mutex, OnceLock};

use fv_agent_core::absent::session_unavailable;
use fv_agent_proto::{decode, encode, GuestMessage, HostMessage, LineSplitter, SessionInfo};

use crate::log::log;
use crate::seat;

/// Socket du service pour l'assistant de session.
pub const SOCKET: &str = "/run/ferrovisor/agent.sock";
const SOCKET_DIR: &str = "/run/ferrovisor";

/// Raison donnée à l'hôte quand aucune session graphique n'est reliée.
pub const ABSENT: &str =
    "aucune session graphique reliée à l'agent (bureau non installé ou utilisateur non connecté)";

struct Link {
    id: u64,
    uid: u32,
    out: SyncSender<String>,
    stream: UnixStream,
}

#[derive(Default)]
struct State {
    host: Option<SyncSender<GuestMessage>>,
    link: Option<Link>,
    info: SessionInfo,
    /// Réglage du presse-papiers de la VM (`None` : l'hôte ne l'a pas encore transmis).
    sharing: Option<bool>,
    next_id: u64,
}

fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(State::default()))
}

fn lock() -> std::sync::MutexGuard<'static, State> {
    state().lock().unwrap_or_else(|e| e.into_inner())
}

/// État de la session tel que l'hôte le voit : celui de l'assistant relié, complété par
/// l'installation du bureau.
pub fn current_info() -> SessionInfo {
    let (mut info, linked) = {
        let s = lock();
        (s.info.clone(), s.link.is_some())
    };
    if !linked {
        // Pas de session reliée : état vide (la raison est donnée à chaque demande refusée).
        info = SessionInfo::default();
    }
    let d = crate::desktop::read_state();
    info.install_state = d.state;
    info.install_detail = d.detail;
    let (p, pd) = crate::provision::current();
    info.provision = p.to_string();
    info.provision_detail = pd;
    if info.desktop.is_empty() {
        info.desktop = d.kind;
    }
    info
}

/// Un assistant est-il relié ?
pub fn available() -> bool {
    lock().link.is_some()
}

/// Port de l'hôte (`None` : perdu). Un hôte qui se (re)connecte reçoit l'état de la session.
pub fn set_host(tx: Option<SyncSender<GuestMessage>>) {
    let is_some = tx.is_some();
    lock().host = tx;
    if is_some {
        publish();
    }
}

/// Envoie l'état courant à l'hôte.
pub fn publish() {
    let info = current_info();
    let host = lock().host.clone();
    if let Some(h) = host {
        let _ = h.try_send(GuestMessage::Session(Box::new(info)));
    }
}

/// Message de session de l'hôte : transmis à l'assistant ou refusé explicitement. `None` : ce
/// n'est pas un message de session (traité par le service).
pub fn handle(msg: &HostMessage, tx: &SyncSender<GuestMessage>) -> bool {
    if let HostMessage::ClipboardSharing { enabled } = msg {
        let line = encode(msg).ok();
        let mut s = lock();
        s.sharing = Some(*enabled);
        if let (Some(l), Some(line)) = (&s.link, line) {
            let _ = l.out.try_send(line);
        }
        return true;
    }
    let Some(refusals) = session_unavailable(msg, ABSENT) else {
        return false;
    };
    // Réglage désactivé : le texte de l'hôte n'est même pas remis à l'assistant.
    if matches!(msg, HostMessage::ClipboardSet { .. }) && lock().sharing == Some(false) {
        return true;
    }
    let delivered = (|| {
        let s = lock();
        let l = s.link.as_ref()?;
        // La session a pu changer depuis la connexion (changement d'utilisateur actif).
        if seat::active_user_uid() != Some(l.uid) {
            return None;
        }
        let line = encode(msg).ok()?;
        l.out.try_send(line).ok()
    })();
    if delivered.is_none() {
        for r in refusals {
            let _ = tx.try_send(r);
        }
    }
    true
}

/// Place les fichiers `paths` (déjà copiés chez l'utilisateur) dans le presse-papiers de sa
/// session graphique, sous forme d'URI. `false` : aucune session reliée ou presse-papiers désactivé.
pub fn put_file_uris(id: &str, paths: &[std::path::PathBuf]) -> bool {
    let s = lock();
    if s.sharing == Some(false) {
        return false;
    }
    let Some(l) = s.link.as_ref() else {
        return false;
    };
    if seat::active_user_uid() != Some(l.uid) {
        return false;
    }
    let msg = HostMessage::ClipboardPutFiles {
        id: id.to_string(),
        paths: paths.iter().map(|p| p.display().to_string()).collect(),
    };
    encode(&msg)
        .ok()
        .is_some_and(|line| l.out.try_send(line).is_ok())
}

/// Lance l'écoute de la socket (un fil ; ne rend pas la main).
pub fn start() {
    let _ = std::thread::Builder::new()
        .name("fv-session-sock".into())
        .spawn(listen);
}

fn listen() {
    loop {
        match bind() {
            Ok(l) => {
                log(
                    "INFO",
                    &format!("socket de l'assistant de session : {SOCKET}"),
                );
                for c in l.incoming() {
                    match c {
                        Ok(s) => {
                            let _ = std::thread::Builder::new()
                                .name("fv-session-link".into())
                                .spawn(move || serve(s));
                        }
                        Err(e) => {
                            log("WARN", &format!("accept : {e}"));
                            break;
                        }
                    }
                }
            }
            Err(e) => log("WARN", &format!("socket {SOCKET} : {e}")),
        }
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
}

fn bind() -> std::io::Result<UnixListener> {
    std::fs::create_dir_all(SOCKET_DIR)?;
    std::fs::set_permissions(SOCKET_DIR, std::fs::Permissions::from_mode(0o755))?;
    let _ = std::fs::remove_file(SOCKET);
    let l = UnixListener::bind(SOCKET)?;
    std::fs::set_permissions(SOCKET, std::fs::Permissions::from_mode(0o666))?;
    Ok(l)
}

/// Identifiants du pair (`SO_PEERCRED`) : (uid, gid, pid).
#[cfg(target_os = "linux")]
pub fn peer_cred(s: &UnixStream) -> std::io::Result<(u32, u32, i32)> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` et `len` sont valides pour la durée de l'appel ; le descripteur est ouvert.
    let r = unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if r != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((cred.uid, cred.gid, cred.pid))
}

/// Même contrat sous macOS (essais sur le poste de développement : `getpeereid`, pid inconnu).
#[cfg(not(target_os = "linux"))]
pub fn peer_cred(s: &UnixStream) -> std::io::Result<(u32, u32, i32)> {
    let (mut uid, mut gid): (libc::uid_t, libc::gid_t) = (0, 0);
    // SAFETY: pointeurs valides pour la durée de l'appel ; le descripteur est ouvert.
    let r = unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) };
    if r != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((uid, gid, 0))
}

/// Le programme du pair est-il l'agent installé ? Un processus de l'utilisateur qui se ferait
/// passer pour l'assistant (pour lire le presse-papiers de l'hôte ou y écrire) n'a pas ce
/// programme : l'agent est lié statiquement (`LD_PRELOAD` sans effet) et appartient à root.
/// `exe` : cible de `/proc/<pid>/exe` ; un agent remplacé par une mise à jour se lit avec le
/// suffixe « (deleted) ».
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn is_agent_exe(exe: &str) -> bool {
    exe.strip_suffix(" (deleted)").unwrap_or(exe) == installed_exe()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn installed_exe() -> String {
    format!("{}/{}", crate::install::BIN_DIR, crate::install::BIN_NAME)
}

#[cfg(target_os = "linux")]
fn peer_is_agent(pid: i32) -> bool {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|p| p.to_str().map(is_agent_exe))
        .unwrap_or(false)
}

#[cfg(not(target_os = "linux"))]
fn peer_is_agent(_pid: i32) -> bool {
    true
}

/// Le pair `uid` est-il l'utilisateur de la session graphique active ?
pub fn authorized(peer_uid: u32, active_uid: Option<u32>) -> bool {
    active_uid == Some(peer_uid)
}

fn serve(stream: UnixStream) {
    let Ok((uid, _gid, pid)) = peer_cred(&stream) else {
        return;
    };
    if !authorized(uid, seat::active_user_uid()) {
        static LAST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);
        if LAST.swap(uid, std::sync::atomic::Ordering::Relaxed) != uid {
            log(
                "INFO",
                &format!(
                    "assistant de session refusé (uid {uid}, pid {pid}) : pas la session active"
                ),
            );
        }
        return;
    }
    if !peer_is_agent(pid) {
        log(
            "WARN",
            &format!("lien refusé (uid {uid}, pid {pid}) : ce n'est pas l'agent installé"),
        );
        return;
    }
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let Ok(keep) = stream.try_clone() else {
        return;
    };
    let (out, rx) = sync_channel::<String>(64);
    let id = {
        let mut s = lock();
        s.next_id += 1;
        let id = s.next_id;
        if let Some(old) = s.link.take() {
            let _ = old.stream.shutdown(std::net::Shutdown::Both);
        }
        s.link = Some(Link {
            id,
            uid,
            out: out.clone(),
            stream: keep,
        });
        s.info = SessionInfo::default();
        if let Some(on) = s.sharing {
            if let Ok(line) = encode(&HostMessage::ClipboardSharing { enabled: on }) {
                let _ = out.try_send(line);
            }
        }
        id
    };
    log(
        "INFO",
        &format!("assistant de session relié (uid {uid}, pid {pid})"),
    );
    let _ = std::thread::Builder::new()
        .name("fv-session-write".into())
        .spawn(move || {
            while let Ok(line) = rx.recv() {
                if writer
                    .write_all(line.as_bytes())
                    .and_then(|()| writer.flush())
                    .is_err()
                {
                    return;
                }
            }
        });
    publish();
    let mut reader = stream;
    let mut splitter = LineSplitter::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                // Après un changement d'utilisateur, l'ancien assistant ne parle plus au Mac.
                let active = authorized(uid, crate::seat::active_user_uid());
                for line in splitter
                    .push(&buf[..n])
                    .into_iter()
                    .flatten()
                    .filter(|_| active)
                {
                    relay_up(&line);
                }
            }
        }
    }
    let mut s = lock();
    if s.link.as_ref().is_some_and(|l| l.id == id) {
        s.link = None;
        s.info = SessionInfo::default();
        drop(s);
        log("INFO", "assistant de session déconnecté");
        publish();
    }
}

/// Messages qu'un assistant de session a le droit d'émettre (les autres, comme un résultat
/// d'exécution ou de mise à jour, n'ont pas à venir d'un processus de l'utilisateur).
fn allowed_from_assistant(msg: &GuestMessage) -> bool {
    matches!(
        msg,
        GuestMessage::Session(_)
            | GuestMessage::ClipboardChanged { .. }
            | GuestMessage::ResolutionResult { .. }
            | GuestMessage::ScaleResult { .. }
            | GuestMessage::MountResult { .. }
            | GuestMessage::CoherenceResult { .. }
            | GuestMessage::WindowsUpdate { .. }
            | GuestMessage::WindowIcon { .. }
            | GuestMessage::AppIcon { .. }
            | GuestMessage::LaunchResult { .. }
            | GuestMessage::Log { .. }
    )
}

/// Message de l'assistant : état de session mémorisé, le reste relayé à l'hôte.
fn relay_up(line: &str) {
    let Ok(msg) = decode::<GuestMessage>(line) else {
        return;
    };
    if !allowed_from_assistant(&msg) {
        return;
    }
    if matches!(msg, GuestMessage::ClipboardChanged { .. }) && lock().sharing == Some(false) {
        return;
    }
    let host = lock().host.clone();
    match msg {
        GuestMessage::Session(info) => {
            lock().info = *info;
            publish();
        }
        other => {
            if let Some(h) = host {
                let _ = h.try_send(other);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn seule_la_session_active_est_autorisee() {
        assert!(authorized(1000, Some(1000)));
        assert!(!authorized(1001, Some(1000)));
        assert!(!authorized(0, Some(1000)));
        assert!(!authorized(1000, None), "aucune session active : refus");
    }

    #[test]
    fn seul_l_agent_installe_est_reconnu() {
        assert!(is_agent_exe(&installed_exe()));
        assert!(is_agent_exe(&format!("{} (deleted)", installed_exe())));
        assert!(!is_agent_exe("/usr/bin/python3"));
        assert!(!is_agent_exe("/home/louis/fv-agent"));
        assert!(!is_agent_exe(""));
    }

    #[test]
    fn l_assistant_ne_peut_emettre_que_des_messages_de_session() {
        assert!(allowed_from_assistant(&GuestMessage::ClipboardChanged {
            text: "x".into()
        }));
        assert!(allowed_from_assistant(&GuestMessage::Session(
            Box::default()
        )));
        assert!(!allowed_from_assistant(&GuestMessage::UpdateResult {
            ok: true,
            message: String::new()
        }));
        assert!(!allowed_from_assistant(&GuestMessage::Pong { id: 1 }));
    }

    #[test]
    fn identifiants_du_pair_sont_ceux_du_processus() {
        let (a, _b) = UnixStream::pair().unwrap();
        let (uid, gid, pid) = peer_cred(&a).unwrap();
        // SAFETY: appels sans argument qui ne peuvent pas échouer.
        let (u, g, p) = unsafe { (libc::geteuid(), libc::getegid(), libc::getpid()) };
        assert_eq!((uid, gid), (u, g));
        if cfg!(target_os = "linux") {
            assert_eq!(pid, p);
        }
    }

    #[test]
    fn sans_assistant_l_hote_recoit_un_echec_explicite() {
        let (tx, rx) = sync_channel(8);
        assert!(handle(&HostMessage::SetDisplayScale { percent: 200 }, &tx));
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuestMessage::ScaleResult { ok: false, .. }
        ));
        assert!(matches!(rx.try_recv().unwrap(), GuestMessage::Log { .. }));
        assert!(handle(
            &HostMessage::SetResolution {
                width: 800,
                height: 600
            },
            &tx
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuestMessage::ResolutionResult { ok: false, message, .. } if message.contains("session graphique")
        ));
        assert!(matches!(rx.try_recv().unwrap(), GuestMessage::Log { .. }));
        // Messages du service : pas de session.
        assert!(!handle(&HostMessage::Ping { id: 1 }, &tx));
        assert!(!handle(&HostMessage::Info, &tx));
        // Le réglage du presse-papiers est retenu même sans assistant.
        assert!(handle(
            &HostMessage::ClipboardSharing { enabled: false },
            &tx
        ));
        assert_eq!(lock().sharing, Some(false));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn etat_de_session_sans_assistant() {
        let i = current_info();
        assert!(!i.assistant);
        assert!(i.note.is_empty());
    }
}
