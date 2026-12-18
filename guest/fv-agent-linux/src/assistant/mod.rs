//! L'assistant de session (`fv-agent session`), lancé dans la session graphique de l'utilisateur
//! par le démarrage XDG (`/etc/xdg/autostart/ferrovisor-session.desktop`, voir `install`).
//!
//! Il se relie à la socket Unix du service (`/run/ferrovisor/agent.sock`, voir `session`), reçoit
//! les messages « de session » de l'hôte et y répond :
//!
//! - presse-papiers texte, dans les deux sens ([`clipsync`] pour la logique, un [`Backend`] par
//!   famille de bureau pour l'accès : `x11` (x11rb) et `gnome` (D-Bus : Mutter et l'extension
//!   GNOME Shell livrée avec l'agent)) ;
//! - repli de résolution (`SetResolution`) et échelle d'affichage (`SetDisplayScale`).
//!
//! Le redimensionnement lui-même ne passe pas par l'assistant : l'hôte change l'EDID de
//! `virtio-gpu` et le bureau suit seul (mesuré, `docs/phase-16d.md`). L'assistant ne fait que
//! compléter (échelle 200 %, bureaux qui ne changent pas de mode d'eux-mêmes).

pub mod clipsync;
pub mod gnome;
pub mod x11;

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use fv_agent_proto::{
    decode, encode, GuestMessage, HostMessage, LineSplitter, LogLevel, SessionInfo,
};

use crate::log::log;
use crate::session::SOCKET;

use clipsync::ClipSync;

/// Ce que l'assistant sait de l'écran.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Screen {
    pub width: u32,
    pub height: u32,
    pub scale_percent: u32,
}

/// Événement venu d'un bureau.
#[derive(Debug)]
pub enum Event {
    /// Le presse-papiers de l'invité contient ce texte.
    Clipboard(String),
    /// La configuration des écrans a changé (résolution, échelle, branchement).
    Display,
    /// La voie du presse-papiers (dés)apparaît : l'état annoncé à l'hôte est à rafraîchir.
    Capabilities,
}

/// Accès à un bureau (une famille : X11, GNOME). Les méthodes sont appelées depuis le fil
/// principal de l'assistant ; les événements arrivent par le canal donné à la création.
pub trait Backend: Send {
    /// Nom court : `x11`, `gnome`.
    fn name(&self) -> &'static str;
    /// Bureau (`gnome`, `xfce`…) et serveur d'affichage (`wayland`, `x11`).
    fn desktop(&self) -> (String, String);
    /// Le presse-papiers est utilisable maintenant ; sinon la raison.
    fn clipboard_ready(&self) -> Result<(), String>;
    fn set_clipboard(&mut self, text: &str) -> Result<(), String>;
    /// Résolution et échelle courantes, si lisibles.
    fn screen(&mut self) -> Option<Screen>;
    /// Change la résolution (repli) ; renvoie la résolution obtenue.
    fn set_resolution(&mut self, width: u32, height: u32) -> Result<(u32, u32), String>;
    /// Règle l'échelle (en %) ; renvoie celle obtenue.
    fn set_scale(&mut self, percent: u32) -> Result<u32, String>;
    /// L'écran a changé : réagit (applique le mode préféré, rétablit l'échelle voulue).
    fn on_display_changed(&mut self, desired_scale: Option<u32>);
    fn can_resize(&self) -> bool;
    fn can_scale(&self) -> bool;
}

/// Environnement graphique d'après les variables de la session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
    pub session_type: String,
    pub current_desktop: String,
    pub wayland_display: bool,
    pub x_display: bool,
}

impl Env {
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Self {
        let non_empty = |k: &str| get(k).filter(|v| !v.is_empty());
        Self {
            session_type: non_empty("XDG_SESSION_TYPE")
                .unwrap_or_default()
                .to_lowercase(),
            current_desktop: non_empty("XDG_CURRENT_DESKTOP")
                .unwrap_or_default()
                .to_lowercase(),
            wayland_display: non_empty("WAYLAND_DISPLAY").is_some(),
            x_display: non_empty("DISPLAY").is_some(),
        }
    }

    pub fn current() -> Self {
        Self::from_vars(|k| std::env::var(k).ok())
    }

    pub fn is_gnome(&self) -> bool {
        self.current_desktop.split(':').any(|d| d == "gnome")
            || self.current_desktop.contains("ubuntu")
    }

    /// Famille de backend à utiliser.
    pub fn choose(&self) -> Choice {
        if self.is_gnome() && (self.session_type == "wayland" || self.wayland_display) {
            Choice::Gnome
        } else if self.x_display {
            Choice::X11
        } else if self.is_gnome() {
            Choice::Gnome
        } else {
            Choice::None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Gnome,
    X11,
    None,
}

/// Sous-commande `fv-agent session`.
pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--probe") {
        return probe();
    }
    let env = Env::current();
    log(
        "INFO",
        &format!(
            "assistant de session {} (bureau « {} », session {}, wayland {}, x11 {})",
            crate::AGENT_VERSION,
            env.current_desktop,
            env.session_type,
            env.wayland_display,
            env.x_display
        ),
    );
    let (tx, rx) = channel::<Event>();
    let mut backend = open_backend(&env, &tx);
    let mut app = App::new();
    loop {
        match UnixStream::connect(SOCKET) {
            Ok(stream) => {
                log("INFO", "relié au service");
                app.serve(stream, &mut backend, &env, &rx);
                log("WARN", "lien avec le service perdu : reconnexion");
            }
            Err(_) => {
                // Service absent ou refus (session non active) : on réessaie.
            }
        }
        std::thread::sleep(Duration::from_secs(2));
        if backend.is_none() {
            backend = open_backend(&env, &tx);
        }
    }
}

fn open_backend(env: &Env, tx: &Sender<Event>) -> Option<Box<dyn Backend>> {
    match env.choose() {
        Choice::Gnome => match gnome::Gnome::open(env, tx.clone()) {
            Ok(b) => Some(Box::new(b)),
            Err(e) => {
                log("WARN", &format!("bureau GNOME indisponible : {e}"));
                None
            }
        },
        Choice::X11 => match x11::X11::open(env, tx.clone()) {
            Ok(b) => Some(Box::new(b)),
            Err(e) => {
                log("WARN", &format!("serveur X11 indisponible : {e}"));
                None
            }
        },
        Choice::None => {
            log("WARN", "aucun affichage reconnu (ni GNOME, ni X11)");
            None
        }
    }
}

/// `fv-agent session --probe` : affiche ce que l'assistant verrait (sans se relier au service).
fn probe() -> i32 {
    let env = Env::current();
    println!("environnement : {env:?} -> {:?}", env.choose());
    let (tx, _rx) = channel();
    match open_backend(&env, &tx) {
        Some(mut b) => {
            let (d, s) = b.desktop();
            println!("backend {} : bureau {d}, serveur {s}", b.name());
            println!("presse-papiers : {:?}", b.clipboard_ready());
            println!("écran : {:?}", b.screen());
            println!(
                "redimensionnement {} échelle {}",
                b.can_resize(),
                b.can_scale()
            );
            0
        }
        None => {
            println!("aucun backend");
            1
        }
    }
}

struct App {
    clip: ClipSync,
    desired_scale: Option<u32>,
    last_info: Option<SessionInfo>,
}

impl App {
    fn new() -> Self {
        Self {
            clip: ClipSync::new(),
            desired_scale: None,
            last_info: None,
        }
    }

    fn info(&self, env: &Env, backend: &mut Option<Box<dyn Backend>>) -> SessionInfo {
        let mut s = SessionInfo {
            assistant: true,
            user: crate::sysinfo::user_name(),
            server: if env.session_type == "wayland" || (env.wayland_display && !env.x_display) {
                "wayland".into()
            } else if env.x_display {
                "x11".into()
            } else {
                String::new()
            },
            desktop: env
                .current_desktop
                .rsplit(':')
                .next()
                .unwrap_or("")
                .to_string(),
            ..Default::default()
        };
        match backend {
            Some(b) => {
                let (d, srv) = b.desktop();
                if !d.is_empty() {
                    s.desktop = d;
                }
                if !srv.is_empty() {
                    s.server = srv;
                }
                s.clipboard = b.name().to_string();
                match b.clipboard_ready() {
                    Ok(()) => s.clipboard_ok = self.clip.enabled(),
                    Err(e) => s.note = e,
                }
                if !self.clip.enabled() && s.note.is_empty() {
                    s.note = "presse-papiers partagé désactivé pour cette VM".into();
                }
                s.resize = b.can_resize();
                s.scale = b.can_scale();
                if let Some(sc) = b.screen() {
                    s.width = sc.width;
                    s.height = sc.height;
                    s.scale_percent = sc.scale_percent;
                }
            }
            None => s.note = "aucun accès au bureau (ni GNOME, ni X11)".into(),
        }
        s
    }

    /// Sert un lien jusqu'à sa perte.
    fn serve(
        &mut self,
        stream: UnixStream,
        backend: &mut Option<Box<dyn Backend>>,
        env: &Env,
        events: &Receiver<Event>,
    ) {
        let Ok(mut writer) = stream.try_clone() else {
            return;
        };
        let (htx, hrx) = channel::<Option<HostMessage>>();
        let reader = std::thread::Builder::new()
            .name("fv-session-read".into())
            .spawn(move || read_host(stream, htx));
        if reader.is_err() {
            return;
        }
        // Événements du bureau accumulés pendant l'absence du lien : sans objet.
        while events.try_recv().is_ok() {}
        let mut published = false;
        let mut last_publish = Instant::now();
        loop {
            // Messages de l'hôte.
            match hrx.recv_timeout(Duration::from_millis(100)) {
                Ok(Some(msg)) => {
                    let replies = self.handle_host(&msg, backend, env);
                    for r in replies {
                        if send(&mut writer, &r).is_err() {
                            return;
                        }
                    }
                    published = false;
                }
                Ok(None) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
            // Événements du bureau.
            let mut display = false;
            let mut caps = false;
            while let Ok(ev) = events.try_recv() {
                match ev {
                    Event::Clipboard(text) => {
                        if let Some(out) = self.clip.on_guest_text(&text, Instant::now()) {
                            log(
                                "DEBUG",
                                &format!("presse-papiers invité -> hôte ({} octets)", out.len()),
                            );
                            if send(&mut writer, &GuestMessage::ClipboardChanged { text: out })
                                .is_err()
                            {
                                return;
                            }
                        }
                    }
                    Event::Display => display = true,
                    Event::Capabilities => caps = true,
                }
            }
            if display {
                if let Some(b) = backend.as_mut() {
                    b.on_display_changed(self.desired_scale);
                }
            }
            // Publication de l'état : à la connexion, après un changement, et au plus toutes
            // les 5 s (l'échelle ou la voie du presse-papiers peut changer sans événement).
            if !published || display || caps || last_publish.elapsed() > Duration::from_secs(5) {
                let info = self.info(env, backend);
                if Some(&info) != self.last_info.as_ref() || !published {
                    if send(&mut writer, &GuestMessage::Session(Box::new(info.clone()))).is_err() {
                        return;
                    }
                    self.last_info = Some(info);
                }
                published = true;
                last_publish = Instant::now();
            }
        }
    }

    /// Traite un message de l'hôte ; renvoie les réponses.
    fn handle_host(
        &mut self,
        msg: &HostMessage,
        backend: &mut Option<Box<dyn Backend>>,
        env: &Env,
    ) -> Vec<GuestMessage> {
        let _ = env;
        match msg {
            HostMessage::ClipboardSharing { enabled } => {
                // L'hôte répète ce réglage à chaque connexion : ne journaliser que les changements.
                if self.clip.set_enabled(*enabled) {
                    log(
                        "INFO",
                        &format!(
                            "presse-papiers partagé {}",
                            if *enabled { "activé" } else { "désactivé" }
                        ),
                    );
                }
                Vec::new()
            }
            HostMessage::ClipboardSet { text } => {
                let Some(text) = self.clip.on_host_text(text, Instant::now()) else {
                    return Vec::new();
                };
                match backend {
                    Some(b) => match b.set_clipboard(&text) {
                        Ok(()) => {
                            log(
                                "DEBUG",
                                &format!("presse-papiers hôte -> invité ({} octets)", text.len()),
                            );
                            Vec::new()
                        }
                        Err(e) => vec![warn(&format!("presse-papiers : {e}"))],
                    },
                    None => vec![warn("presse-papiers : aucun accès au bureau")],
                }
            }
            HostMessage::SetResolution { width, height } => match backend {
                Some(b) => match b.set_resolution(*width, *height) {
                    Ok((w, h)) => vec![GuestMessage::ResolutionResult {
                        ok: true,
                        width: w,
                        height: h,
                        message: String::new(),
                    }],
                    Err(e) => vec![
                        GuestMessage::ResolutionResult {
                            ok: false,
                            width: 0,
                            height: 0,
                            message: e.clone(),
                        },
                        warn(&format!("résolution {width}x{height} refusée : {e}")),
                    ],
                },
                None => vec![GuestMessage::ResolutionResult {
                    ok: false,
                    width: 0,
                    height: 0,
                    message: "aucun accès au bureau".into(),
                }],
            },
            HostMessage::SetDisplayScale { percent } => {
                self.desired_scale = Some(*percent);
                match backend {
                    Some(b) => match b.set_scale(*percent) {
                        Ok(p) => vec![GuestMessage::ScaleResult {
                            ok: true,
                            percent: p,
                        }],
                        Err(e) => vec![
                            GuestMessage::ScaleResult {
                                ok: false,
                                percent: 0,
                            },
                            warn(&format!("échelle {percent} % refusée : {e}")),
                        ],
                    },
                    None => vec![GuestMessage::ScaleResult {
                        ok: false,
                        percent: 0,
                    }],
                }
            }
            other => fv_agent_core::absent::session_unavailable(
                other,
                "non pris en charge par l'assistant de session Linux (dossiers partagés : étape 16e)",
            )
            .unwrap_or_default(),
        }
    }
}

fn warn(text: &str) -> GuestMessage {
    GuestMessage::Log {
        level: LogLevel::Warn,
        text: text.to_string(),
    }
}

fn send(w: &mut UnixStream, msg: &GuestMessage) -> std::io::Result<()> {
    let line = encode(msg).map_err(|e| std::io::Error::other(e.to_string()))?;
    w.write_all(line.as_bytes())?;
    w.flush()
}

/// Lit les lignes du service ; `None` signale la fin du lien.
fn read_host(mut s: UnixStream, tx: Sender<Option<HostMessage>>) {
    let mut splitter = LineSplitter::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => {
                let _ = tx.send(None);
                return;
            }
            Ok(n) => {
                for line in splitter.push(&buf[..n]).into_iter().flatten() {
                    if let Ok(m) = decode::<HostMessage>(&line) {
                        if tx.send(Some(m)).is_err() {
                            return;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(vars: &[(&str, &str)]) -> Env {
        Env::from_vars(|k| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        })
    }

    #[test]
    fn choix_du_backend() {
        let gnome = env(&[
            ("XDG_SESSION_TYPE", "wayland"),
            ("XDG_CURRENT_DESKTOP", "ubuntu:GNOME"),
            ("WAYLAND_DISPLAY", "wayland-0"),
            ("DISPLAY", ":0"),
        ]);
        assert_eq!(gnome.choose(), Choice::Gnome);
        let xfce = env(&[
            ("XDG_SESSION_TYPE", "x11"),
            ("XDG_CURRENT_DESKTOP", "XFCE"),
            ("DISPLAY", ":0.0"),
        ]);
        assert_eq!(xfce.choose(), Choice::X11);
        // GNOME sur X11 (session « GNOME sur Xorg ») : X11 suffit, la voie D-Bus n'est pas nécessaire.
        let gnome_x = env(&[
            ("XDG_SESSION_TYPE", "x11"),
            ("XDG_CURRENT_DESKTOP", "GNOME"),
            ("DISPLAY", ":0"),
        ]);
        assert_eq!(gnome_x.choose(), Choice::X11);
        assert_eq!(env(&[]).choose(), Choice::None);
        // Wayland d'un autre bureau, avec Xwayland : repli X11.
        let sway = env(&[
            ("XDG_SESSION_TYPE", "wayland"),
            ("XDG_CURRENT_DESKTOP", "sway"),
            ("WAYLAND_DISPLAY", "wayland-1"),
            ("DISPLAY", ":1"),
        ]);
        assert_eq!(sway.choose(), Choice::X11);
    }

    #[test]
    fn messages_non_pris_en_charge_recoivent_une_reponse() {
        let mut app = App::new();
        let mut backend: Option<Box<dyn Backend>> = None;
        let e = env(&[]);
        let r = app.handle_host(
            &HostMessage::MountShare {
                unc: "x".into(),
                user: "u".into(),
                password: fv_agent_proto::Secret::new("p"),
                letter: "Z".into(),
                label: "Mac".into(),
            },
            &mut backend,
            &e,
        );
        assert!(matches!(&r[0], GuestMessage::MountResult { ok: false, .. }));
        assert!(app
            .handle_host(&HostMessage::Ping { id: 1 }, &mut backend, &e)
            .is_empty());
    }

    #[test]
    fn sans_bureau_les_demandes_echouent_explicitement() {
        let mut app = App::new();
        let mut backend: Option<Box<dyn Backend>> = None;
        let e = env(&[]);
        let r = app.handle_host(
            &HostMessage::SetResolution {
                width: 800,
                height: 600,
            },
            &mut backend,
            &e,
        );
        assert!(matches!(
            &r[0],
            GuestMessage::ResolutionResult { ok: false, .. }
        ));
        let r = app.handle_host(
            &HostMessage::SetDisplayScale { percent: 200 },
            &mut backend,
            &e,
        );
        assert!(matches!(&r[0], GuestMessage::ScaleResult { ok: false, .. }));
        assert_eq!(app.desired_scale, Some(200));
    }
}
