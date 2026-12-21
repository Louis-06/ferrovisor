//! Le service : possède le port virtio-série, lit les lignes JSON de l'hôte et répond.
//!
//! - **Reconnexion** : si le port disparaît ou se ferme, l'agent le rouvre en boucle (le port
//!   n'existe pas tant que la VM n'a pas de canal d'agent, et un `EOF` signale seulement que
//!   l'hôte n'est pas (plus) relié) ;
//! - **robustesse** : une ligne invalide, trop longue ou d'un type inconnu est journalisée et
//!   ignorée, jamais fatale ; un traitement qui panique n'arrête pas la boucle ;
//! - **écriture** : un fil unique écrit les réponses (une écriture sur un port virtio dont l'hôte
//!   est absent bloque : elle ne doit jamais bloquer la lecture).

use std::io::{Read, Write};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::OnceLock;
use std::time::Duration;

use fv_agent_proto::{
    decode, encode, GpuDriverStatus, GuestMessage, HostMessage, LineSplitter, ProtoError,
};

use crate::log::{log, recent};
use crate::{exec, port, session, sysinfo, update, AGENT_VERSION};

/// Messages en attente d'écriture avant d'en jeter (hôte absent depuis longtemps).
const OUT_QUEUE: usize = 256;
const REOPEN_DELAY: Duration = Duration::from_secs(2);
const IDLE_DELAY: Duration = Duration::from_millis(500);

/// Empreinte SHA-256 de l'exécutable en cours (calculée une fois).
pub fn agent_build() -> &'static str {
    static BUILD: OnceLock<String> = OnceLock::new();
    BUILD.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| crate::install::sha256_file(&p).ok())
            .unwrap_or_default()
    })
}

pub fn hello() -> GuestMessage {
    GuestMessage::Hello {
        agent_version: AGENT_VERSION.to_string(),
        os_version: sysinfo::os_release().pretty_name,
        hostname: sysinfo::hostname(),
        user: sysinfo::user_name(),
        agent_build: agent_build().to_string(),
        os: "linux".to_string(),
        features: crate::share::features(),
    }
}

/// Boucle du service (ne rend jamais la main).
pub fn run() -> i32 {
    log(
        "INFO",
        &format!(
            "agent Ferrovisor {AGENT_VERSION} (protocole v{}) démarré",
            fv_agent_proto::PROTOCOL_VERSION
        ),
    );
    // Une mise à jour par l'hôte remplace seulement l'exécutable : le démarrage XDG de
    // l'assistant (et l'extension GNOME Shell) sont (ré)écrits ici, de façon idempotente.
    if let Err(e) = crate::install::install_session_files(None) {
        log("WARN", &format!("fichiers de session : {e}"));
    }
    session::start();
    crate::share::start();
    crate::provision::start();
    crate::netcfg::start();
    let mut waiting_logged = false;
    loop {
        let Some(path) = port::find() else {
            if !waiting_logged {
                log("WARN", "port virtio-série de l'agent absent : attente");
                waiting_logged = true;
            }
            std::thread::sleep(REOPEN_DELAY);
            continue;
        };
        match port::open(&path) {
            Ok(file) => {
                waiting_logged = false;
                log("INFO", &format!("port ouvert : {}", path.display()));
                serve(file);
                log("WARN", "port fermé : réouverture");
            }
            Err(e) => {
                log("WARN", &format!("ouverture de {} : {e}", path.display()));
            }
        }
        std::thread::sleep(REOPEN_DELAY);
    }
}

/// Sert un port ouvert jusqu'à sa perte.
fn serve(file: std::fs::File) {
    let writer = match file.try_clone() {
        Ok(w) => w,
        Err(e) => {
            log("ERROR", &format!("duplication du port : {e}"));
            return;
        }
    };
    let (tx, rx) = sync_channel::<GuestMessage>(OUT_QUEUE);
    let writer_thread = std::thread::Builder::new()
        .name("fv-write".into())
        .spawn(move || write_loop(writer, rx));
    let _ = tx.try_send(hello());
    session::set_host(Some(tx.clone()));
    read_loop(file, &tx);
    session::set_host(None);
    drop(tx);
    if let Ok(t) = writer_thread {
        // Le fil d'écriture peut être bloqué dans `write` (hôte absent) : on ne l'attend pas.
        drop(t);
    }
}

fn write_loop(mut port: std::fs::File, rx: Receiver<GuestMessage>) {
    while let Ok(msg) = rx.recv() {
        let line = match encode(&msg) {
            Ok(l) => l,
            Err(e) => {
                log("WARN", &format!("message non envoyé : {e}"));
                continue;
            }
        };
        if let Err(e) = port.write_all(line.as_bytes()).and_then(|()| port.flush()) {
            log("WARN", &format!("écriture sur le port : {e}"));
            return;
        }
    }
}

fn read_loop(mut port: std::fs::File, tx: &SyncSender<GuestMessage>) {
    let mut splitter = LineSplitter::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut bad_frames = 0u32;
    loop {
        match port.read(&mut buf) {
            // EOF : l'hôte n'est pas relié. On garde le port ouvert et on réessaie.
            Ok(0) => std::thread::sleep(IDLE_DELAY),
            Ok(n) => {
                for line in splitter.push(&buf[..n]) {
                    match line {
                        Ok(line) => {
                            if !handle_line(&line, tx) {
                                bad_frames += 1;
                                if bad_frames <= 5 {
                                    log("WARN", "trame invalide ignorée");
                                }
                            }
                        }
                        Err(e) => log("WARN", &format!("ligne ignorée : {e}")),
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                log("WARN", &format!("lecture du port : {e}"));
                return;
            }
        }
    }
}

/// Traite une ligne ; `false` si elle n'est pas un message valide. Un panique est contenue.
fn handle_line(line: &str, tx: &SyncSender<GuestMessage>) -> bool {
    let msg = match decode::<HostMessage>(line) {
        Ok(m) => m,
        Err(ProtoError::UnsupportedVersion(v)) => {
            log("WARN", &format!("version de protocole {v} non gérée"));
            return false;
        }
        Err(e) => {
            // Un type de message que cet agent ne connaît pas (hôte plus récent) arrive ici.
            log("DEBUG", &format!("message ignoré : {e}"));
            return false;
        }
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dispatch(&msg, tx)));
    if result.is_err() {
        log(
            "ERROR",
            "panique pendant le traitement d'un message (ignorée)",
        );
    }
    true
}

fn send(tx: &SyncSender<GuestMessage>, msg: GuestMessage) {
    // File pleine (hôte absent depuis longtemps) : le message est jeté, jamais d'attente.
    let _ = tx.try_send(msg);
}

/// Réponses d'un message de l'hôte (hors exécution et mise à jour, asynchrones).
pub fn dispatch(msg: &HostMessage, tx: &SyncSender<GuestMessage>) {
    match msg {
        HostMessage::Hello { .. } => {
            send(tx, hello());
            send(tx, GuestMessage::Session(Box::new(session::current_info())));
        }
        HostMessage::Ping { id } => send(tx, GuestMessage::Pong { id: *id }),
        HostMessage::Info => {
            let mut info = sysinfo::guest_info();
            info.session = Some(Box::new(session::current_info()));
            send(tx, GuestMessage::Info(info));
        }
        HostMessage::Shutdown { reboot } => shutdown(*reboot),
        HostMessage::SyncClock { unix_ms } => sync_clock(*unix_ms),
        HostMessage::Diagnose => send(
            tx,
            GuestMessage::Diagnostics {
                text: diagnostics(),
            },
        ),
        HostMessage::Exec { .. } => exec::handle(msg, tx),
        HostMessage::SetIdentity { .. } => crate::identity::handle(msg, tx),
        HostMessage::UpdateAgentChunk { .. } | HostMessage::UpdateAgentCommit { .. } => {
            update::handle(msg, tx)
        }
        m if crate::share::handle(m, tx) => {}
        HostMessage::GpuDriverFile { .. } => send(tx, gpu_unsupported(0)),
        HostMessage::GpuDriver { id, .. } => send(tx, gpu_unsupported(*id)),
        other => {
            // Messages de session : transmis à l'assistant, ou refus explicite sans assistant.
            session::handle(other, tx);
        }
    }
}

fn gpu_unsupported(id: u64) -> GuestMessage {
    GuestMessage::GpuDriverResult {
        id,
        ok: false,
        step: "non-supporte".into(),
        message: "pas de pilote 3D à installer sous Linux (noyau virtio_gpu et Mesa suffisent)"
            .into(),
        reboot_required: false,
        status: GpuDriverStatus::default(),
    }
}

/// `systemctl poweroff|reboot` ; repli sur `shutdown`. Lancé dans un fil : la réponse de l'hôte
/// (qui n'en attend pas) ne dépend pas de la fin de la commande.
/// Remet l'horloge murale à l'heure de l'hôte (après une restauration d'instantané à chaud).
/// Sans effet sous une seconde d'écart ; les erreurs sont journalisées, jamais fatales.
fn sync_clock(unix_ms: u64) {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY : `now` est une structure valide écrite par le noyau.
    if unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut now) } != 0 {
        log("WARN", "horloge : lecture impossible");
        return;
    }
    let local_ms = now.tv_sec as i128 * 1000 + (now.tv_nsec / 1_000_000) as i128;
    let diff = unix_ms as i128 - local_ms;
    if diff.abs() < 1000 {
        return;
    }
    let target = libc::timespec {
        tv_sec: (unix_ms / 1000) as _,
        tv_nsec: ((unix_ms % 1000) * 1_000_000) as _,
    };
    // SAFETY : `target` est une structure valide, lue seulement par le noyau.
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &target) } == 0 {
        log(
            "INFO",
            &format!(
                "horloge remise à l'heure de l'hôte (écart {} s)",
                diff / 1000
            ),
        );
    } else {
        log(
            "WARN",
            &format!(
                "horloge : clock_settime refusé ({})",
                std::io::Error::last_os_error()
            ),
        );
    }
}

fn shutdown(reboot: bool) {
    let (verb, flag) = if reboot {
        ("reboot", "-r")
    } else {
        ("poweroff", "-h")
    };
    log("INFO", &format!("demande de {verb} de l'hôte"));
    let _ = std::thread::Builder::new()
        .name("fv-power".into())
        .spawn(move || {
            let attempts: [(&str, Vec<&str>); 2] =
                [("systemctl", vec![verb]), ("shutdown", vec![flag, "now"])];
            for (prog, args) in attempts {
                for dir in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
                    let p = std::path::Path::new(dir).join(prog);
                    if !p.is_file() {
                        continue;
                    }
                    match std::process::Command::new(&p).args(&args).status() {
                        Ok(s) if s.success() => return,
                        Ok(s) => log("WARN", &format!("{} {} : {s}", p.display(), args.join(" "))),
                        Err(e) => log("WARN", &format!("{} : {e}", p.display())),
                    }
                }
            }
            log(
                "ERROR",
                "arrêt impossible : ni systemctl ni shutdown n'ont réussi",
            );
        });
}

/// Rapport de diagnostic (réponse à `Diagnose`).
pub fn diagnostics() -> String {
    let i = sysinfo::guest_info();
    let mut t = String::new();
    t.push_str(&format!(
        "Agent Ferrovisor Linux {AGENT_VERSION} (empreinte {})\n",
        agent_build()
    ));
    t.push_str(&format!(
        "Système : {} ({}), noyau {} {}, hôte {}, en marche depuis {} s\n",
        i.distro, i.distro_id, i.kernel, i.arch, i.hostname, i.uptime_s
    ));
    t.push_str(&format!("Mémoire de l'agent : {} Kio\n", i.agent_rss_kib));
    t.push_str(&format!(
        "Port : {}\n",
        port::find().map_or("absent".into(), |p| p.display().to_string())
    ));
    for n in &i.interfaces {
        t.push_str(&format!(
            "Carte {} {} {} {} {}\n",
            n.name,
            n.mac,
            if n.up { "UP" } else { "DOWN" },
            n.ipv4.join(","),
            n.ipv6.join(",")
        ));
    }
    let si = session::current_info();
    t.push_str(&format!(
        "Assistant de session : {}\n",
        if session::available() {
            format!(
                "relié (utilisateur {}, bureau {} sur {}, presse-papiers {}{}, écran {}x{} à {} %)",
                si.user,
                si.desktop,
                si.server,
                si.clipboard,
                if si.clipboard_ok {
                    " actif"
                } else {
                    " indisponible"
                },
                si.width,
                si.height,
                si.scale_percent
            )
        } else {
            "absent".to_string()
        }
    ));
    if !si.note.is_empty() {
        t.push_str(&format!("Remarque : {}\n", si.note));
    }
    if si.install_state != "none" {
        t.push_str(&format!(
            "Installation du bureau : {} {}\n",
            si.install_state, si.install_detail
        ));
    }
    t.push_str("\nJournal de l'agent :\n");
    for l in recent(40) {
        t.push_str(&l);
        t.push('\n');
    }
    fv_agent_proto::truncate_to_fit(&t).unwrap_or(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rig() -> (SyncSender<GuestMessage>, Receiver<GuestMessage>) {
        sync_channel(64)
    }

    #[test]
    fn ping_hello_info() {
        let (tx, rx) = rig();
        dispatch(&HostMessage::Ping { id: 9 }, &tx);
        assert_eq!(rx.try_recv().unwrap(), GuestMessage::Pong { id: 9 });
        dispatch(
            &HostMessage::Hello {
                host_version: "0".into(),
            },
            &tx,
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuestMessage::Hello { os, .. } if os == "linux"
        ));
        // L'état de la session suit le Hello.
        assert!(matches!(rx.try_recv().unwrap(), GuestMessage::Session(_)));
        dispatch(&HostMessage::Info, &tx);
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuestMessage::Info(i) if i.os == "linux" && i.session.is_some()
        ));
    }

    #[test]
    fn messages_de_session_recoivent_un_echec_explicite() {
        let (tx, rx) = rig();
        dispatch(&HostMessage::SetDisplayScale { percent: 200 }, &tx);
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuestMessage::ScaleResult { ok: false, .. }
        ));
        assert!(matches!(rx.try_recv().unwrap(), GuestMessage::Log { .. }));
        dispatch(
            &HostMessage::GpuDriver {
                id: 4,
                action: fv_agent_proto::GpuDriverAction::Status,
                files: vec![],
                testsigning: false,
                remove_ci_policy: false,
            },
            &tx,
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuestMessage::GpuDriverResult {
                id: 4,
                ok: false,
                ..
            }
        ));
    }

    #[test]
    fn trames_invalides_jamais_fatales() {
        let (tx, rx) = rig();
        for bad in [
            "pas du json",
            "{}",
            r#"{"v":1}"#,
            r#"{"v":9,"type":"ping","id":1}"#,
            r#"{"v":1,"type":"inconnu_du_futur"}"#,
            r#"{"v":1,"type":"ping"}"#,
            "[1,2,3]",
            "\u{0}\u{1}",
        ] {
            assert!(!handle_line(bad, &tx), "{bad}");
        }
        assert!(rx.try_recv().is_err());
        assert!(handle_line(r#"{"v":1,"type":"ping","id":3}"#, &tx));
        assert_eq!(rx.try_recv().unwrap(), GuestMessage::Pong { id: 3 });
    }

    #[test]
    fn file_pleine_jette_sans_bloquer() {
        let (tx, _rx) = sync_channel(1);
        for i in 0..10 {
            send(&tx, GuestMessage::Pong { id: i });
        }
    }

    #[test]
    fn diagnostic_lisible() {
        let t = diagnostics();
        assert!(t.contains("Agent Ferrovisor Linux") && t.contains("Journal de l'agent"));
    }
}
