//! Bureau X11 (Xfce, GNOME sur Xorg, Xwayland des autres bureaux) en Rust pur (`x11rb`) :
//!
//! - **presse-papiers** : sélection `CLIPBOARD`. Changement vu par XFixes (`SelectionNotify`),
//!   lecture par `ConvertSelection` (`UTF8_STRING`, protocole `INCR` pour les gros textes) ;
//!   écriture en devenant propriétaire de la sélection et en répondant aux `SelectionRequest`
//!   (`TARGETS`, `UTF8_STRING`, `STRING`…) ;
//! - **écran** (RandR) : l'EDID de l'hôte ajoute un mode préféré à la taille de la fenêtre du Mac,
//!   mais Xorg ne bascule pas seul (mesuré sous Xfce/Kali) : l'assistant passe au mode préféré
//!   quand celui-ci change, comme `xrandr --auto`. Repli `SetResolution` : mode existant ou mode
//!   créé à la volée (timings à blanking réduit) ;
//! - **échelle** : Xfce, par `xfconf` (D-Bus, `xsettings`) : `Gdk/WindowScalingFactor` et `Xft/DPI`.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xfixes::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    self, Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, Window,
    WindowClass,
};
use x11rb::protocol::Event as XEvent;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

use fv_agent_proto::{Rect, WindowInfo};

use super::coherence::WindowAction;
use super::x11win::Windows;
use super::{Backend, Env, Event, Screen};
use crate::log::log;

/// Atomes utilisés.
#[derive(Clone, Copy)]
struct Atoms {
    clipboard: Atom,
    utf8: Atom,
    targets: Atom,
    text: Atom,
    plain_utf8: Atom,
    plain: Atom,
    incr: Atom,
    prop: Atom,
    atom: Atom,
    uri_list: Atom,
    gnome_files: Atom,
}

fn intern(conn: &RustConnection, name: &str) -> Result<Atom, String> {
    conn.intern_atom(false, name.as_bytes())
        .map_err(|e| e.to_string())?
        .reply()
        .map(|r| r.atom)
        .map_err(|e| e.to_string())
}

impl Atoms {
    fn load(conn: &RustConnection) -> Result<Self, String> {
        Ok(Self {
            clipboard: intern(conn, "CLIPBOARD")?,
            utf8: intern(conn, "UTF8_STRING")?,
            targets: intern(conn, "TARGETS")?,
            text: intern(conn, "TEXT")?,
            plain_utf8: intern(conn, "text/plain;charset=utf-8")?,
            plain: intern(conn, "text/plain")?,
            incr: intern(conn, "INCR")?,
            prop: intern(conn, "FV_CLIPBOARD")?,
            atom: AtomEnum::ATOM.into(),
            uri_list: intern(conn, "text/uri-list")?,
            gnome_files: intern(conn, "x-special/gnome-copied-files")?,
        })
    }
}

/// État partagé entre le fil des événements et l'assistant.
#[derive(Default)]
struct Shared {
    /// Texte dont nous sommes propriétaires (`None` : nous ne le sommes pas).
    owned: Option<Vec<u8>>,
    /// Fichiers copiés (`text/uri-list`, `x-special/gnome-copied-files`) dont nous sommes
    /// propriétaires ; exclusif avec `owned`.
    files: Option<(Vec<u8>, Vec<u8>)>,
}

pub struct X11 {
    conn: Arc<RustConnection>,
    root: Window,
    win: Window,
    atoms: Atoms,
    shared: Arc<Mutex<Shared>>,
    desktop: String,
    /// Dernier mode préféré vu (largeur, hauteur) : on ne bascule que quand il change.
    last_preferred: Option<(u16, u16)>,
    /// Tailles préférées appliquées en dernier, avec plusieurs écrans.
    last_layout: Vec<(u16, u16)>,
    /// Bus de session, gardé d'un appel à l'autre.
    bus: OnceLock<zbus::blocking::Connection>,
    /// Dernière réponse sur la présence d'xfconf, et sa date.
    xfconf: Mutex<Option<(bool, Instant)>>,
    /// Fenêtres du mode Cohérence.
    windows: Windows,
}

impl X11 {
    pub fn open(env: &Env, tx: Sender<Event>) -> Result<Self, String> {
        let (conn, screen) = x11rb::connect(None).map_err(|e| format!("connexion X11 : {e}"))?;
        let conn = Arc::new(conn);
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::load(&conn)?;
        let win = conn.generate_id().map_err(|e| e.to_string())?;
        conn.create_window(
            0,
            win,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(|e| e.to_string())?;
        // XFixes : changements de propriétaire de CLIPBOARD (sans avoir à interroger).
        xfixes::query_version(&*conn, 5, 0)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| format!("extension XFixes : {e}"))?;
        conn.xfixes_select_selection_input(
            win,
            atoms.clipboard,
            xfixes::SelectionEventMask::SET_SELECTION_OWNER
                | xfixes::SelectionEventMask::SELECTION_WINDOW_DESTROY
                | xfixes::SelectionEventMask::SELECTION_CLIENT_CLOSE,
        )
        .map_err(|e| e.to_string())?;
        // RandR : changements d'écran.
        let has_randr = randr::query_version(&*conn, 1, 5)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();
        if has_randr {
            let _ = conn.randr_select_input(
                root,
                randr::NotifyMask::SCREEN_CHANGE
                    | randr::NotifyMask::OUTPUT_CHANGE
                    | randr::NotifyMask::CRTC_CHANGE,
            );
        }
        conn.flush().map_err(|e| e.to_string())?;
        let shared = Arc::new(Mutex::new(Shared::default()));
        let loop_conn = conn.clone();
        let windows = Windows::new(conn.clone(), root);
        let loop_shared = shared.clone();
        std::thread::Builder::new()
            .name("fv-x11".into())
            .spawn(move || event_loop(loop_conn, (root, win), atoms, loop_shared, tx))
            .map_err(|e| e.to_string())?;
        let desktop = env
            .current_desktop
            .split(':')
            .next_back()
            .filter(|d| !d.is_empty())
            .unwrap_or("x11")
            .to_string();
        let mut me = Self {
            conn,
            root,
            win,
            atoms,
            shared,
            desktop,
            last_preferred: None,
            last_layout: Vec::new(),
            bus: OnceLock::new(),
            xfconf: Mutex::new(None),
            windows,
        };
        // À la connexion : l'écran doit déjà suivre le mode préféré (l'EDID de l'hôte).
        me.follow_preferred();
        Ok(me)
    }

    /// Plusieurs écrans : allumés à leur taille préférée et côte à côte, quand l'une des tailles a changé ou qu'un écran est
    /// éteint. Par `xrandr`, qui calcule l'écran virtuel et associe les cartes entre elles.
    fn follow_layout(&mut self, outs: &[Output]) {
        let wanted: Vec<_> = outs.iter().map(|o| o.preferred).collect();
        let fine = outs.iter().all(|o| (o.rect.2, o.rect.3) == o.preferred);
        if fine || wanted == self.last_layout {
            self.last_layout = wanted;
            return;
        }
        self.last_layout = wanted;
        let mut cmd = std::process::Command::new("xrandr");
        for (i, o) in outs.iter().enumerate() {
            cmd.args(["--output", &o.name, "--preferred"]);
            if i > 0 {
                cmd.args(["--right-of", &outs[i - 1].name]);
            } else {
                cmd.args(["--primary", "--pos", "0x0"]);
            }
        }
        run_xrandr(cmd, "disposition des écrans refaite");
    }

    /// Passe l'écran au mode préféré (celui de l'EDID) si celui-ci a changé depuis la dernière
    /// fois, ou au premier appel s'il diffère du mode courant.
    fn follow_preferred(&mut self) {
        let outs = outputs(&self.conn, self.root).unwrap_or_default();
        if outs.len() > 1 {
            return self.follow_layout(&outs);
        }
        let Ok(out) = primary_output(&self.conn, self.root) else {
            return;
        };
        let Some(pref) = out.preferred else { return };
        let first = self.last_preferred.is_none();
        let changed = self.last_preferred != Some((pref.width, pref.height));
        self.last_preferred = Some((pref.width, pref.height));
        let current = (out.current_w, out.current_h);
        if (first || changed) && current != (pref.width, pref.height) {
            match set_mode(
                &self.conn,
                self.root,
                &out,
                pref.id,
                pref.width,
                pref.height,
            ) {
                Ok(()) => log(
                    "INFO",
                    &format!("écran passé au mode préféré {}x{}", pref.width, pref.height),
                ),
                Err(e) => log("WARN", &format!("mode préféré refusé : {e}")),
            }
        }
    }

    fn session_bus(&self) -> Result<&zbus::blocking::Connection, String> {
        if let Some(c) = self.bus.get() {
            return Ok(c);
        }
        let c = zbus::blocking::Connection::session().map_err(|e| e.to_string())?;
        Ok(self.bus.get_or_init(|| c))
    }

    fn xfconf_set(&self, property: &str, value: i32) -> Result<(), String> {
        let conn = self.session_bus()?;
        let p = zbus::blocking::Proxy::new(
            conn,
            "org.xfce.Xfconf",
            "/org/xfce/Xfconf",
            "org.xfce.Xfconf",
        )
        .map_err(|e| e.to_string())?;
        p.call::<_, _, ()>(
            "SetProperty",
            &("xsettings", property, zbus::zvariant::Value::I32(value)),
        )
        .map_err(|e| format!("xfconf : {e}"))
    }

    /// Présence d'xfconf : une réponse positive est gardée, une négative revérifiée après
    /// 30 s (le service peut démarrer après la session).
    fn xfconf_available(&self) -> bool {
        let mut known = self.xfconf.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((found, at)) = *known {
            if found || at.elapsed() < Duration::from_secs(30) {
                return found;
            }
        }
        let found = self
            .session_bus()
            .ok()
            .and_then(|c| {
                let d = zbus::blocking::fdo::DBusProxy::new(c).ok()?;
                let n = zbus::names::BusName::try_from("org.xfce.Xfconf").ok()?;
                d.name_has_owner(n).ok()
            })
            .unwrap_or(false);
        *known = Some((found, Instant::now()));
        found
    }
}

/// Réglages XSETTINGS d'une échelle d'affichage : (facteur entier de GDK, DPI de police).
pub fn xsettings_for(percent: u32) -> (i32, i32) {
    let percent = percent.clamp(100, 400);
    let factor = (percent / 100).max(1);
    let dpi = (96 * percent / 100 / factor).max(96);
    (factor as i32, dpi as i32)
}

impl Backend for X11 {
    fn name(&self) -> &'static str {
        "x11"
    }

    fn desktop(&self) -> (String, String) {
        (self.desktop.clone(), "x11".into())
    }

    fn clipboard_ready(&self) -> Result<(), String> {
        Ok(())
    }

    fn set_clipboard(&mut self, text: &str) -> Result<(), String> {
        let mut data = text.as_bytes().to_vec();
        let max = self.conn.maximum_request_bytes().saturating_sub(1024);
        if data.len() > max {
            // Au-delà de ce que le serveur accepte en une requête : tronqué à une frontière de
            // caractère (BIG-REQUESTS donne d'ordinaire 16 Mio, plus que la limite du protocole).
            let mut cut = max;
            while cut > 0 && (data[cut] & 0xC0) == 0x80 {
                cut -= 1;
            }
            data.truncate(cut);
        }
        {
            let mut sh = self.shared.lock().map_err(|e| e.to_string())?;
            sh.owned = Some(data);
            sh.files = None;
        }
        self.conn
            .set_selection_owner(self.win, self.atoms.clipboard, CURRENT_TIME)
            .map_err(|e| e.to_string())?;
        self.conn.flush().map_err(|e| e.to_string())?;
        let owner = self
            .conn
            .get_selection_owner(self.atoms.clipboard)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?
            .owner;
        if owner == self.win {
            Ok(())
        } else {
            Err("la propriété du presse-papiers n'a pas été obtenue".into())
        }
    }

    fn set_clipboard_files(&mut self, paths: &[std::path::PathBuf]) -> Result<(), String> {
        let uris: Vec<String> = paths.iter().map(|p| super::file_uri(p)).collect();
        {
            let mut sh = self.shared.lock().map_err(|e| e.to_string())?;
            sh.files = Some((
                super::uri_list(&uris).into_bytes(),
                super::gnome_copied_files(&uris).into_bytes(),
            ));
            sh.owned = None;
        }
        self.conn
            .set_selection_owner(self.win, self.atoms.clipboard, CURRENT_TIME)
            .map_err(|e| e.to_string())?;
        self.conn.flush().map_err(|e| e.to_string())?;
        let owner = self
            .conn
            .get_selection_owner(self.atoms.clipboard)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?
            .owner;
        if owner == self.win {
            Ok(())
        } else {
            Err("la propriété du presse-papiers n'a pas été obtenue".into())
        }
    }

    fn screen(&mut self) -> Option<Screen> {
        let g = self.conn.get_geometry(self.root).ok()?.reply().ok()?;
        // La racine couvre tous les écrans : la taille annoncée est celle du principal.
        let main = outputs(&self.conn, self.root).ok();
        let main = main.and_then(|o| o.into_iter().next().map(|o| o.rect));
        let (width, height) = match main {
            Some((_, _, w, h)) if w > 0 => (w, h),
            _ => (g.width, g.height),
        };
        let dpi = self.xfconf_scale().unwrap_or(100);
        Some(Screen {
            width: width.into(),
            height: height.into(),
            scale_percent: dpi,
        })
    }

    fn screens(&mut self) -> Vec<Rect> {
        let outs = outputs(&self.conn, self.root).unwrap_or_default();
        let on = outs.into_iter().filter(|o| o.rect.2 > 0);
        super::ordered(
            on.map(|o| {
                let (x, y, width, height) = o.rect;
                let rect = Rect {
                    x: x.into(),
                    y: y.into(),
                    width: width.into(),
                    height: height.into(),
                };
                (o.index, rect)
            })
            .collect(),
        )
    }

    fn set_resolution(&mut self, width: u32, height: u32) -> Result<(u32, u32), String> {
        let (w, h) = (
            u16::try_from(width).map_err(|_| "largeur trop grande")?,
            u16::try_from(height).map_err(|_| "hauteur trop grande")?,
        );
        let out = primary_output(&self.conn, self.root)?;
        if (out.current_w, out.current_h) == (w, h) {
            return Ok((width, height));
        }
        let mode = match out.modes.iter().find(|m| m.width == w && m.height == h) {
            Some(m) => m.id,
            None => create_mode(&self.conn, self.root, out.output, w, h)?,
        };
        set_mode(&self.conn, self.root, &out, mode, w, h)?;
        Ok((width, height))
    }

    fn set_scale(&mut self, percent: u32) -> Result<u32, String> {
        if !self.xfconf_available() {
            return Err("échelle : xfconf (Xfce) absent de ce bureau".into());
        }
        let (factor, dpi) = xsettings_for(percent);
        self.xfconf_set("/Gdk/WindowScalingFactor", factor)?;
        self.xfconf_set("/Xft/DPI", dpi)?;
        Ok(percent.clamp(100, 400) / 100 * 100)
    }

    fn on_display_changed(&mut self, _desired: Option<u32>) {
        self.follow_preferred();
    }

    fn can_resize(&self) -> bool {
        true
    }

    fn can_scale(&self) -> bool {
        self.xfconf_available()
    }

    fn coherence_on(&mut self, area: Rect) -> Result<(), String> {
        // Sa barre et son dock ne sont pas des fenêtres : seule l'extension (session Wayland) sait les masquer.
        if self.desktop.eq_ignore_ascii_case("gnome") {
            return Err("sous GNOME, la Cohérence demande une session Wayland".into());
        }
        self.windows.on(area)
    }

    fn coherence_off(&mut self) {
        self.windows.off();
    }

    fn windows(&mut self) -> Vec<WindowInfo> {
        self.windows.list()
    }

    fn window_action(&mut self, id: u64, action: WindowAction) -> Result<(), String> {
        self.windows.act(id, action)
    }

    /// Menu du bureau s'il en a un connu, sinon une recherche d'applications.
    fn start_menu(&mut self) -> Result<(), String> {
        const MENUS: [(&str, &[&str]); 4] = [
            ("xfce4-popup-whiskermenu", &["-p"]),
            ("xfce4-appfinder", &[]),
            ("mate-panel", &["--run-dialog"]),
            ("rofi", &["-show", "drun"]),
        ];
        for (program, args) in MENUS {
            let Ok(mut child) = std::process::Command::new(program)
                .args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            else {
                continue;
            };
            std::thread::spawn(move || child.wait());
            return Ok(());
        }
        Err("aucun menu connu sur ce bureau".into())
    }

    fn app_icon(&mut self, window: &WindowInfo) -> Option<Vec<u8>> {
        self.windows.icon(window.id)
    }
}

impl X11 {
    /// Échelle en vigueur d'après xfconf (facteur GDK x 100), si xfconf répond.
    fn xfconf_scale(&self) -> Option<u32> {
        let conn = self.session_bus().ok()?;
        let p = zbus::blocking::Proxy::new(
            conn,
            "org.xfce.Xfconf",
            "/org/xfce/Xfconf",
            "org.xfce.Xfconf",
        )
        .ok()?;
        let v: zbus::zvariant::OwnedValue = p
            .call("GetProperty", &("xsettings", "/Gdk/WindowScalingFactor"))
            .ok()?;
        i32::try_from(&v).ok().map(|f| (f.max(1) as u32) * 100)
    }
}

fn run_xrandr(mut cmd: std::process::Command, done: &str) {
    match cmd.output() {
        Ok(o) if o.status.success() => log("INFO", done),
        Ok(o) => log(
            "WARN",
            &format!("xrandr : {}", String::from_utf8_lossy(&o.stderr).trim()),
        ),
        Err(e) => log("WARN", &format!("xrandr impossible : {e}")),
    }
}

/// Écran branché, allumé ou non.
struct Output {
    name: String,
    /// Numéro de l'écran (0 : principal), lu dans l'EDID.
    index: usize,
    /// Position et taille ; nulles s'il est éteint.
    rect: (i16, i16, u16, u16),
    preferred: (u16, u16),
}

/// Écrans branchés, le principal d'abord.
fn outputs(conn: &RustConnection, root: Window) -> Result<Vec<Output>, String> {
    let text = |e: &dyn std::fmt::Display| e.to_string();
    let res = conn
        .randr_get_screen_resources_current(root)
        .map_err(|e| text(&e))?
        .reply()
        .map_err(|e| text(&e))?;
    let edid = intern(conn, "EDID")?;
    let mut out = Vec::new();
    for &id in &res.outputs {
        let info = conn
            .randr_get_output_info(id, res.config_timestamp)
            .map_err(|e| text(&e))?
            .reply()
            .map_err(|e| text(&e))?;
        if info.connection != randr::Connection::CONNECTED {
            continue;
        }
        let rect = if info.crtc == NONE {
            (0, 0, 0, 0)
        } else {
            let c = conn
                .randr_get_crtc_info(info.crtc, res.config_timestamp)
                .map_err(|e| text(&e))?
                .reply()
                .map_err(|e| text(&e))?;
            (c.x, c.y, c.width, c.height)
        };
        let mode = info.modes.first().filter(|_| info.num_preferred > 0);
        let mode = mode.and_then(|m| res.modes.iter().find(|r| r.id == *m));
        let name = conn
            .randr_get_output_property(id, edid, AtomEnum::ANY, 0, 32, false, false)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|p| edid_name(&p.data))
            .unwrap_or_default();
        out.push(Output {
            name: String::from_utf8_lossy(&info.name).into_owned(),
            index: super::screen_index(&name),
            rect,
            preferred: mode.map_or((rect.2, rect.3), |m| (m.width, m.height)),
        });
    }
    out.sort_by_key(|o| o.index);
    Ok(out)
}

/// Nom du moniteur (descripteur 0xfc) d'un EDID ; vide s'il n'en a pas.
pub fn edid_name(edid: &[u8]) -> String {
    let blocks = edid.get(54..126).unwrap_or_default().chunks_exact(18);
    blocks
        .filter(|d| d[..4] == [0, 0, 0, 0xfc])
        .map(|d| String::from_utf8_lossy(&d[5..]).trim().to_string())
        .next()
        .unwrap_or_default()
}

/// Sortie principale et son état.
struct OutputState {
    output: randr::Output,
    crtc: randr::Crtc,
    current_w: u16,
    current_h: u16,
    modes: Vec<Mode>,
    preferred: Option<Mode>,
    config_timestamp: u32,
    timestamp: u32,
}

#[derive(Clone, Copy)]
struct Mode {
    id: randr::Mode,
    width: u16,
    height: u16,
}

fn primary_output(conn: &RustConnection, root: Window) -> Result<OutputState, String> {
    let res = conn
        .randr_get_screen_resources_current(root)
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?;
    let mode_of = |id: randr::Mode| {
        res.modes.iter().find(|m| m.id == id).map(|m| Mode {
            id,
            width: m.width,
            height: m.height,
        })
    };
    for &output in &res.outputs {
        let info = conn
            .randr_get_output_info(output, res.config_timestamp)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?;
        if info.connection != randr::Connection::CONNECTED || info.crtc == NONE {
            continue;
        }
        let crtc = conn
            .randr_get_crtc_info(info.crtc, res.config_timestamp)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?;
        let modes: Vec<Mode> = info.modes.iter().filter_map(|&m| mode_of(m)).collect();
        let preferred = if info.num_preferred > 0 {
            modes.first().copied()
        } else {
            None
        };
        return Ok(OutputState {
            output,
            crtc: info.crtc,
            current_w: crtc.width,
            current_h: crtc.height,
            modes,
            preferred,
            config_timestamp: res.config_timestamp,
            timestamp: res.timestamp,
        });
    }
    Err("aucun écran connecté".into())
}

/// Change le mode de la sortie, en ordonnant écran et CRTC pour que le CRTC tienne toujours dans
/// l'écran (agrandir : écran d'abord ; réduire : CRTC d'abord).
fn set_mode(
    conn: &RustConnection,
    root: Window,
    out: &OutputState,
    mode: randr::Mode,
    w: u16,
    h: u16,
) -> Result<(), String> {
    let mm = |px: u16| (px as u32 * 254 / 960).max(1);
    let grow = w > out.current_w || h > out.current_h;
    let set_screen = || -> Result<(), String> {
        conn.randr_set_screen_size(root, w, h, mm(w), mm(h))
            .map_err(|e| e.to_string())?
            .check()
            .map_err(|e| format!("taille d'écran : {e}"))
    };
    if grow {
        set_screen()?;
    }
    let r = conn
        .randr_set_crtc_config(
            out.crtc,
            out.timestamp,
            out.config_timestamp,
            0,
            0,
            mode,
            randr::Rotation::ROTATE0,
            &[out.output],
        )
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?;
    if r.status != randr::SetConfig::SUCCESS {
        return Err(format!("mode refusé (état {:?})", r.status));
    }
    if !grow {
        set_screen()?;
    }
    conn.flush().map_err(|e| e.to_string())
}

/// Timings à blanking réduit d'un mode `w`x`h` à 60 Hz : (horloge en Hz, htotal, vtotal, décalages).
pub fn reduced_blanking(w: u16, h: u16) -> (u32, u16, u16, u16, u16, u16, u16) {
    let (hb, vb) = (160u32, 40u32);
    let htotal = w as u32 + hb;
    let vtotal = h as u32 + vb;
    let clock = htotal * vtotal * 60;
    let (hso, hsw, vso, vsw) = (48u32, 32u32, 3u32, 5u32);
    (
        clock,
        htotal as u16,
        vtotal as u16,
        (w as u32 + hso) as u16,
        (w as u32 + hso + hsw) as u16,
        (h as u32 + vso) as u16,
        (h as u32 + vso + vsw) as u16,
    )
}

fn create_mode(
    conn: &RustConnection,
    root: Window,
    output: randr::Output,
    w: u16,
    h: u16,
) -> Result<randr::Mode, String> {
    let (clock, htotal, vtotal, hs, he, vs, ve) = reduced_blanking(w, h);
    let name = format!("{w}x{h}_fv");
    let info = randr::ModeInfo {
        id: 0,
        width: w,
        height: h,
        dot_clock: clock,
        hsync_start: hs,
        hsync_end: he,
        htotal,
        hskew: 0,
        vsync_start: vs,
        vsync_end: ve,
        vtotal,
        name_len: name.len() as u16,
        mode_flags: randr::ModeFlag::HSYNC_POSITIVE | randr::ModeFlag::VSYNC_NEGATIVE,
    };
    let mode = conn
        .randr_create_mode(root, info, name.as_bytes())
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| format!("création du mode {w}x{h} : {e}"))?
        .mode;
    conn.randr_add_output_mode(output, mode)
        .map_err(|e| e.to_string())?
        .check()
        .map_err(|e| format!("ajout du mode {w}x{h} : {e}"))?;
    Ok(mode)
}

/// Conversion Latin-1 (cible `STRING`) : `?` pour ce qui n'y tient pas.
pub fn latin1(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| {
            if (c as u32) < 256 {
                c as u32 as u8
            } else {
                b'?'
            }
        })
        .collect()
}

/// Lecture d'un transfert en cours.
struct Incoming {
    buf: Vec<u8>,
    incr: bool,
    started: Instant,
}

const MAX_INCOMING: usize = 16 * 1024 * 1024;
const INCOMING_TIMEOUT: Duration = Duration::from_secs(10);

fn event_loop(
    conn: Arc<RustConnection>,
    (root, win): (Window, Window),
    a: Atoms,
    shared: Arc<Mutex<Shared>>,
    tx: Sender<Event>,
) {
    let mut incoming: Option<Incoming> = None;
    loop {
        let ev = match conn.wait_for_event() {
            Ok(e) => e,
            Err(e) => {
                log("WARN", &format!("connexion X11 perdue : {e}"));
                return;
            }
        };
        if let Some(i) = &incoming {
            if i.started.elapsed() > INCOMING_TIMEOUT {
                incoming = None;
            }
        }
        match ev {
            // Reçus seulement pendant la Cohérence (voir `x11win`).
            XEvent::ConfigureNotify(_)
            | XEvent::MapNotify(_)
            | XEvent::UnmapNotify(_)
            | XEvent::DestroyNotify(_)
            | XEvent::ReparentNotify(_) => {
                if tx.send(Event::Windows).is_err() {
                    return;
                }
            }
            XEvent::PropertyNotify(e) if e.window == root => {
                if tx.send(Event::Windows).is_err() {
                    return;
                }
            }
            XEvent::XfixesSelectionNotify(e) if e.selection == a.clipboard => {
                if e.owner == win || e.owner == NONE {
                    continue;
                }
                incoming = None;
                let _ = conn.convert_selection(win, a.clipboard, a.utf8, a.prop, e.timestamp);
                let _ = conn.flush();
            }
            XEvent::SelectionNotify(e) if e.requestor == win && e.selection == a.clipboard => {
                if e.property == NONE {
                    continue;
                }
                let Ok(cookie) =
                    conn.get_property(true, win, a.prop, AtomEnum::ANY, 0, u32::MAX / 4)
                else {
                    continue;
                };
                let Ok(r) = cookie.reply() else { continue };
                if r.type_ == a.incr {
                    incoming = Some(Incoming {
                        buf: Vec::new(),
                        incr: true,
                        started: Instant::now(),
                    });
                } else if r.type_ == a.utf8 || r.type_ == u32::from(AtomEnum::STRING) {
                    emit(&tx, r.value, r.type_ == a.utf8);
                }
            }
            XEvent::PropertyNotify(e)
                if e.window == win
                    && e.atom == a.prop
                    && e.state == xproto::Property::NEW_VALUE =>
            {
                let Some(inc) = incoming.as_mut() else {
                    continue;
                };
                if !inc.incr {
                    continue;
                }
                let Ok(cookie) =
                    conn.get_property(true, win, a.prop, AtomEnum::ANY, 0, u32::MAX / 4)
                else {
                    continue;
                };
                let Ok(r) = cookie.reply() else { continue };
                if r.value.is_empty() {
                    let done = incoming.take().unwrap();
                    emit(&tx, done.buf, true);
                } else if inc.buf.len() + r.value.len() > MAX_INCOMING {
                    incoming = None;
                } else {
                    inc.buf.extend_from_slice(&r.value);
                }
            }
            XEvent::SelectionRequest(e) => {
                answer_request(&conn, &a, &shared, e);
            }
            XEvent::SelectionClear(e) if e.selection == a.clipboard => {
                if let Ok(mut s) = shared.lock() {
                    s.owned = None;
                    s.files = None;
                }
            }
            XEvent::RandrScreenChangeNotify(_) | XEvent::RandrNotify(_)
                if tx.send(Event::Display).is_err() =>
            {
                return;
            }
            _ => {}
        }
    }
}

fn emit(tx: &Sender<Event>, bytes: Vec<u8>, utf8: bool) {
    let text = if utf8 {
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        bytes.iter().map(|&b| b as char).collect()
    };
    if !text.is_empty() {
        let _ = tx.send(Event::Clipboard(text));
    }
}

fn answer_request(
    conn: &RustConnection,
    a: &Atoms,
    shared: &Mutex<Shared>,
    e: xproto::SelectionRequestEvent,
) {
    let property = if e.property == NONE {
        e.target
    } else {
        e.property
    };
    let (data, files) = shared
        .lock()
        .ok()
        .map(|s| (s.owned.clone(), s.files.clone()))
        .unwrap_or_default();
    let mut reply_property = NONE;
    if let (true, Some((list, gnome))) = (e.selection == a.clipboard, &files) {
        if e.target == a.targets {
            let t = [a.targets, a.uri_list, a.gnome_files];
            if conn
                .change_property32(PropMode::REPLACE, e.requestor, property, a.atom, &t)
                .is_ok()
            {
                reply_property = property;
            }
        } else if e.target == a.uri_list || e.target == a.gnome_files {
            let (bytes, ty) = if e.target == a.uri_list {
                (list, a.uri_list)
            } else {
                (gnome, a.gnome_files)
            };
            if conn
                .change_property8(PropMode::REPLACE, e.requestor, property, ty, bytes)
                .is_ok()
            {
                reply_property = property;
            }
        }
    } else if e.selection == a.clipboard {
        if let Some(data) = &data {
            if e.target == a.targets {
                let list = [
                    a.targets,
                    a.utf8,
                    AtomEnum::STRING.into(),
                    a.text,
                    a.plain_utf8,
                    a.plain,
                ];
                if conn
                    .change_property32(PropMode::REPLACE, e.requestor, property, a.atom, &list)
                    .is_ok()
                {
                    reply_property = property;
                }
            } else if e.target == a.utf8 || e.target == a.plain_utf8 || e.target == a.text {
                if conn
                    .change_property8(PropMode::REPLACE, e.requestor, property, a.utf8, data)
                    .is_ok()
                {
                    reply_property = property;
                }
            } else if e.target == u32::from(AtomEnum::STRING) || e.target == a.plain {
                let latin = latin1(&String::from_utf8_lossy(data));
                if conn
                    .change_property8(
                        PropMode::REPLACE,
                        e.requestor,
                        property,
                        AtomEnum::STRING,
                        &latin,
                    )
                    .is_ok()
                {
                    reply_property = property;
                }
            }
        }
    }
    let notify = xproto::SelectionNotifyEvent {
        response_type: xproto::SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: e.time,
        requestor: e.requestor,
        selection: e.selection,
        target: e.target,
        property: reply_property,
    };
    let _ = conn.send_event(false, e.requestor, EventMask::NO_EVENT, notify);
    let _ = conn.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reglages_xsettings_par_echelle() {
        assert_eq!(xsettings_for(100), (1, 96));
        assert_eq!(xsettings_for(200), (2, 96));
        assert_eq!(xsettings_for(150), (1, 144));
        assert_eq!(xsettings_for(300), (3, 96));
        assert_eq!(xsettings_for(50), (1, 96), "pas d'échelle sous 100 %");
        assert_eq!(xsettings_for(900), (4, 96));
    }

    #[test]
    fn latin1_remplace_ce_qui_n_y_tient_pas() {
        assert_eq!(latin1("é à"), vec![0xe9, b' ', 0xe0]);
        assert_eq!(latin1("a😀b"), b"a?b".to_vec());
    }

    #[test]
    fn timings_a_blanking_reduit_coherents() {
        let (clock, ht, vt, hs, he, vs, ve) = reduced_blanking(1600, 900);
        assert_eq!((ht, vt), (1760, 940));
        assert_eq!(clock, 1760 * 940 * 60);
        assert!(1600 < hs && hs < he && he <= ht);
        assert!(900 < vs && vs < ve && ve <= vt);
    }

    #[test]
    fn emission_de_texte_utf8_et_latin1() {
        let (tx, rx) = std::sync::mpsc::channel();
        emit(&tx, "é😀".as_bytes().to_vec(), true);
        emit(&tx, vec![0xe9], false);
        emit(&tx, Vec::new(), true);
        assert!(matches!(rx.try_recv().unwrap(), Event::Clipboard(t) if t == "é😀"));
        assert!(matches!(rx.try_recv().unwrap(), Event::Clipboard(t) if t == "é"));
        assert!(rx.try_recv().is_err());
    }
}
