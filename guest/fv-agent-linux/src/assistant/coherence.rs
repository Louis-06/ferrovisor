//! Mode Cohérence sous Linux : bail de l'hôte, liste des fenêtres et icônes. Le travail propre au bureau est dans `x11win` (Xfce
//! et autres bureaux X11) et `gnome` (extension GNOME Shell).

use std::collections::HashSet;
use std::time::{Duration, Instant};

use fv_agent_proto::{app_key, base64_encode, GuestMessage, HostMessage, Rect, Size, WindowInfo};

use super::Backend;
use crate::log::log;

/// Relecture au repos : le bureau prévient des mouvements (`Event::Windows`), pas toujours d'un titre qui change.
const IDLE: Duration = Duration::from_millis(500);
const DEFAULT_LEASE: Duration = Duration::from_secs(8);

/// Action sur une fenêtre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAction {
    Activate,
    Close,
    Minimize,
    Restore,
}

struct Active {
    area: Rect,
    deadline: Instant,
    restore: Option<Size>,
}

#[derive(Default)]
pub struct Coherence {
    active: Option<Active>,
    seq: u64,
    last: Option<Vec<WindowInfo>>,
    /// Applications dont l'icône est partie.
    icons: HashSet<String>,
}

type Desk = Option<Box<dyn Backend>>;

fn result(ok: bool, enabled: bool, message: &str) -> GuestMessage {
    GuestMessage::CoherenceResult {
        ok,
        enabled,
        message: message.into(),
    }
}

impl Coherence {
    /// Délai avant le prochain passage de [`tick`](Self::tick) ; `None` : mode inactif.
    pub fn wait(&self) -> Option<Duration> {
        self.active.as_ref().map(|_| IDLE)
    }

    /// L'écran a changé : les bords réservés sont à recalculer.
    pub fn screen_changed(&mut self, desk: &mut Desk) {
        if let (Some(a), Some(b)) = (&self.active, desk) {
            if let Err(e) = b.coherence_on(a.area) {
                log(
                    "WARN",
                    &format!("Cohérence après un changement d'écran : {e}"),
                );
            }
        }
    }

    /// Traite un message de l'hôte ; `None` : il ne concerne pas ce mode.
    pub fn handle(&mut self, msg: &HostMessage, desk: &mut Desk) -> Option<Vec<GuestMessage>> {
        let act = |desk: &mut Desk, id: u64, action| {
            if let Some(Err(e)) = desk.as_mut().map(|b| b.window_action(id, action)) {
                log("WARN", &format!("fenêtre {id} : {e}"));
            }
            Some(Vec::new())
        };
        match msg {
            HostMessage::Coherence {
                enabled: true,
                work_area,
                lease_ms,
                restore_size,
            } => {
                let lease = match lease_ms {
                    0 => DEFAULT_LEASE,
                    ms => Duration::from_millis(u64::from(*ms).clamp(1000, 60_000)),
                };
                Some(self.enable(desk, *work_area, Instant::now() + lease, *restore_size))
            }
            HostMessage::Coherence { enabled: false, .. } => {
                let was = self.active.is_some();
                self.stop(desk, false);
                if was {
                    log("INFO", "Cohérence terminée");
                }
                Some(vec![result(true, false, "")])
            }
            HostMessage::WindowActivate { id } => act(desk, *id, WindowAction::Activate),
            HostMessage::WindowClose { id } => act(desk, *id, WindowAction::Close),
            HostMessage::WindowMinimize { id } => act(desk, *id, WindowAction::Minimize),
            HostMessage::WindowRestore { id } => act(desk, *id, WindowAction::Restore),
            HostMessage::ListWindows => {
                self.last = None;
                let list = desk.as_mut().map(|b| b.windows()).unwrap_or_default();
                Some(self.publish(list, desk))
            }
            HostMessage::StartMenu => {
                if let Some(Err(e)) = desk.as_mut().map(|b| b.start_menu()) {
                    log("WARN", &format!("menu des applications : {e}"));
                }
                Some(Vec::new())
            }
            HostMessage::LaunchApp { target } => Some(vec![launch(target)]),
            _ => None,
        }
    }

    fn enable(
        &mut self,
        desk: &mut Desk,
        area: Option<Rect>,
        deadline: Instant,
        restore: Option<Size>,
    ) -> Vec<GuestMessage> {
        let Some(b) = desk else {
            return vec![result(false, false, "aucun accès au bureau")];
        };
        let area = area
            .or_else(|| self.active.as_ref().map(|a| a.area))
            .or_else(|| {
                b.screen().map(|s| Rect {
                    x: 0,
                    y: 0,
                    width: s.width,
                    height: s.height,
                })
            })
            .unwrap_or_default();
        if let Some(a) = self.active.as_mut().filter(|a| a.area == area) {
            // Battement de l'hôte.
            a.deadline = deadline;
            return Vec::new();
        }
        let first = self.active.is_none();
        if let Err(e) = b.coherence_on(area) {
            log("WARN", &format!("Cohérence impossible : {e}"));
            self.stop(desk, false);
            return vec![result(false, false, &e)];
        }
        self.active = Some(Active {
            area,
            deadline,
            restore,
        });
        if !first {
            return Vec::new();
        }
        log("INFO", "Cohérence activée");
        self.last = None;
        self.icons.clear();
        let mut out = vec![result(true, true, "")];
        out.extend(self.tick(desk));
        out
    }

    /// Rend le bureau à son état normal ; `size` : aussi la résolution d'avant (hôte perdu).
    fn stop(&mut self, desk: &mut Desk, size: bool) {
        let active = self.active.take();
        self.last = None;
        let Some(b) = desk else { return };
        b.coherence_off();
        if let Some(s) = active.and_then(|a| a.restore).filter(|_| size) {
            let _ = b.set_resolution(s.width, s.height);
        }
    }

    /// Lien avec le service perdu : l'hôte ne peut plus rien demander.
    pub fn link_lost(&mut self, desk: &mut Desk) {
        if self.active.is_some() {
            self.stop(desk, true);
        }
    }

    /// Passage périodique : bail, puis fenêtres.
    pub fn tick(&mut self, desk: &mut Desk) -> Vec<GuestMessage> {
        let Some(a) = &self.active else {
            return Vec::new();
        };
        let lost = if Instant::now() > a.deadline {
            Some("l'hôte ne répond plus")
        } else if desk.as_mut().is_some_and(|b| b.coherence_lost()) {
            Some("le bureau a quitté le mode Cohérence (session verrouillée ?)")
        } else {
            None
        };
        if let Some(why) = lost {
            log("WARN", &format!("Cohérence arrêtée : {why}"));
            self.stop(desk, true);
            return vec![result(false, false, why)];
        }
        let list = desk.as_mut().map(|b| b.windows()).unwrap_or_default();
        self.publish(list, desk)
    }

    fn publish(&mut self, list: Vec<WindowInfo>, desk: &mut Desk) -> Vec<GuestMessage> {
        if self.last.as_ref() == Some(&list) {
            return Vec::new();
        }
        self.seq += 1;
        let mut out = vec![GuestMessage::WindowsUpdate {
            seq: self.seq,
            windows: list.clone(),
        }];
        for w in &list {
            let Some(key) = app_key(&w.app_id, &w.exe_path) else {
                continue;
            };
            if !self.icons.insert(key) {
                continue;
            }
            if let Some(png) = desk.as_mut().and_then(|b| b.app_icon(w)) {
                let png_b64 = base64_encode(&png);
                out.push(GuestMessage::WindowIcon {
                    id: w.id,
                    png_b64: png_b64.clone(),
                });
                out.push(GuestMessage::AppIcon {
                    app_id: w.app_id.clone(),
                    exe_path: w.exe_path.clone(),
                    png_b64,
                });
            }
        }
        self.last = Some(list);
        out
    }
}

/// Lance un programme (chemin absolu) ou une application (`nom.desktop`), sans interpréteur de commandes.
fn launch(target: &str) -> GuestMessage {
    use std::process::{Command, Stdio};
    let mut cmd = if target.ends_with(".desktop") {
        let mut c = Command::new("gtk-launch");
        c.arg(target.rsplit('/').next().unwrap_or(target));
        c
    } else if target.starts_with('/') {
        Command::new(target)
    } else {
        return GuestMessage::LaunchResult {
            ok: false,
            message: "chemin absolu ou nom d'application (.desktop) attendu".into(),
        };
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            let _ = std::thread::Builder::new()
                .name("fv-launch".into())
                .spawn(move || child.wait());
            GuestMessage::LaunchResult {
                ok: true,
                message: format!("{target} lancé"),
            }
        }
        Err(e) => GuestMessage::LaunchResult {
            ok: false,
            message: format!("{target} : {e}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::super::Screen;
    use super::*;
    use fv_agent_proto::WindowKind;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct State {
        area: Option<Rect>,
        size: Option<(u32, u32)>,
        lost: bool,
        list: Vec<WindowInfo>,
        actions: Vec<(u64, WindowAction)>,
    }
    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<State>>);

    impl Backend for Fake {
        fn name(&self) -> &'static str {
            "essai"
        }
        fn desktop(&self) -> (String, String) {
            Default::default()
        }
        fn clipboard_ready(&self) -> Result<(), String> {
            Ok(())
        }
        fn set_clipboard(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn screen(&mut self) -> Option<Screen> {
            None
        }
        fn set_resolution(&mut self, w: u32, h: u32) -> Result<(u32, u32), String> {
            self.0.lock().unwrap().size = Some((w, h));
            Ok((w, h))
        }
        fn set_scale(&mut self, p: u32) -> Result<u32, String> {
            Ok(p)
        }
        fn on_display_changed(&mut self, _: Option<u32>) {}
        fn can_resize(&self) -> bool {
            true
        }
        fn can_scale(&self) -> bool {
            true
        }
        fn coherence_on(&mut self, area: Rect) -> Result<(), String> {
            self.0.lock().unwrap().area = Some(area);
            Ok(())
        }
        fn coherence_off(&mut self) {
            self.0.lock().unwrap().area = None;
        }
        fn coherence_lost(&mut self) -> bool {
            self.0.lock().unwrap().lost
        }
        fn windows(&mut self) -> Vec<WindowInfo> {
            self.0.lock().unwrap().list.clone()
        }
        fn window_action(&mut self, id: u64, a: WindowAction) -> Result<(), String> {
            self.0.lock().unwrap().actions.push((id, a));
            Ok(())
        }
        fn app_icon(&mut self, _: &WindowInfo) -> Option<Vec<u8>> {
            Some(vec![1])
        }
    }

    fn window(id: u64) -> WindowInfo {
        WindowInfo {
            id,
            pid: 1,
            title: "t".into(),
            rect: Rect::default(),
            z: 0,
            kind: WindowKind::Normal,
            owner: 0,
            topmost: false,
            foreground: true,
            minimized: false,
            grab: Default::default(),
            exe_path: String::new(),
            app_name: "A".into(),
            app_id: "a.desktop".into(),
        }
    }

    fn on(lease_ms: u32) -> HostMessage {
        HostMessage::Coherence {
            enabled: true,
            work_area: Some(Rect {
                x: 0,
                y: 60,
                width: 800,
                height: 540,
            }),
            lease_ms,
            restore_size: Some(Size {
                width: 640,
                height: 480,
            }),
        }
    }

    #[test]
    fn cycle_de_la_coherence() {
        let fake = Fake::default();
        let state = fake.0.clone();
        state.lock().unwrap().list = vec![window(7)];
        let mut desk: Desk = Some(Box::new(fake));
        let mut co = Coherence::default();
        assert!(co.wait().is_none() && co.tick(&mut desk).is_empty());

        let out = co.handle(&on(0), &mut desk).unwrap();
        assert!(matches!(
            &out[0],
            GuestMessage::CoherenceResult {
                ok: true,
                enabled: true,
                ..
            }
        ));
        assert!(
            matches!(&out[1], GuestMessage::WindowsUpdate { seq: 1, windows } if windows.len() == 1)
        );
        assert!(matches!(&out[2], GuestMessage::WindowIcon { id: 7, .. }));
        assert!(matches!(&out[3], GuestMessage::AppIcon { app_id, .. } if app_id == "a.desktop"));
        assert_eq!(state.lock().unwrap().area.unwrap().y, 60);

        // Battement et liste inchangée : rien ; une seconde fenêtre de la même application : pas d'icône.
        assert!(co.handle(&on(0), &mut desk).unwrap().is_empty());
        assert!(co.tick(&mut desk).is_empty());
        state.lock().unwrap().list.push(window(8));
        assert_eq!(co.tick(&mut desk).len(), 1);
        // Liste demandée : renvoyée même inchangée.
        assert_eq!(
            co.handle(&HostMessage::ListWindows, &mut desk)
                .unwrap()
                .len(),
            1
        );
        co.handle(&HostMessage::WindowClose { id: 8 }, &mut desk);
        assert_eq!(state.lock().unwrap().actions, [(8, WindowAction::Close)]);

        // Bail écoulé : bureau et résolution rendus.
        co.active.as_mut().unwrap().deadline = Instant::now() - Duration::from_secs(1);
        let out = co.tick(&mut desk);
        assert!(matches!(
            &out[0],
            GuestMessage::CoherenceResult {
                ok: false,
                enabled: false,
                ..
            }
        ));
        assert!(state.lock().unwrap().area.is_none());
        assert_eq!(state.lock().unwrap().size, Some((640, 480)));

        // Arrêt demandé : la résolution revient à l'hôte.
        state.lock().unwrap().size = None;
        co.handle(&on(0), &mut desk);
        let off = HostMessage::Coherence {
            enabled: false,
            work_area: None,
            lease_ms: 0,
            restore_size: None,
        };
        assert!(matches!(
            co.handle(&off, &mut desk).unwrap()[..],
            [GuestMessage::CoherenceResult {
                ok: true,
                enabled: false,
                ..
            }]
        ));
        assert_eq!(state.lock().unwrap().size, None);

        // Bureau qui quitte le mode (verrouillage).
        co.handle(&on(0), &mut desk);
        state.lock().unwrap().lost = true;
        assert!(matches!(
            co.tick(&mut desk)[..],
            [GuestMessage::CoherenceResult { ok: false, .. }]
        ));
        assert!(co.active.is_none());
    }

    #[test]
    fn lancement_sans_interpreteur() {
        let ok = |m: GuestMessage| matches!(m, GuestMessage::LaunchResult { ok: true, .. });
        assert!(ok(launch("/usr/bin/true")));
        assert!(!ok(launch("true; id")) && !ok(launch("/absent/programme")));
    }
}
