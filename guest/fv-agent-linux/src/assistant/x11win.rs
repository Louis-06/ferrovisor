//! Cohérence sous X11 : liste et commande des fenêtres par les conventions EWMH, communes à tous les gestionnaires (Xfce,
//! MATE, Cinnamon, LXQt…).
//!
//! Les barres du bureau (fenêtres `DOCK`) sont retirées de l'écran, et une fenêtre d'un pixel réserve les bords à leur
//! place. La liste des barres retirées est gardée dans une propriété de la racine : si l'assistant s'arrête brutalement, le
//! suivant les remet.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _,
    CreateWindowAux, EventMask, MapState, PropMode, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::NONE;

use fv_agent_proto::{Margins, Rect, WindowInfo, WindowKind};

use super::coherence::WindowAction;

/// Barres retirées de l'écran (identifiants de fenêtres), sur la racine.
const HIDDEN: &str = "_FERROVISOR_HIDDEN";
/// Bordure invisible utile au redimensionnement, au plus.
const GRAB: u32 = 8;
const MAX_WINDOWS: usize = 200;
/// Côté maximal de l'icône envoyée.
const MAX_ICON: u32 = 256;

pub struct Windows {
    conn: Arc<RustConnection>,
    root: Window,
    atoms: HashMap<&'static str, Atom>,
    /// Fenêtre qui réserve les bords ; `None` : mode inactif.
    edges: Option<Window>,
    /// Cadre du gestionnaire de fenêtres autour de chaque fenêtre.
    frames: HashMap<Window, Window>,
    apps: Option<Vec<Desktop>>,
}

/// Fichier `.desktop` d'une application.
struct Desktop {
    file: String,
    class: String,
    name: String,
}

/// Le dessus de l'écran, lu en une passe.
struct Facts {
    types: Vec<u32>,
    state: Vec<u32>,
    title: String,
    class: String,
    pid: u32,
    owner: Window,
    gtk: Option<[u32; 4]>,
}

impl Windows {
    pub fn new(conn: Arc<RustConnection>, root: Window) -> Self {
        let mut me = Self {
            conn,
            root,
            atoms: HashMap::new(),
            edges: None,
            frames: HashMap::new(),
            apps: None,
        };
        me.show_bars();
        me
    }

    fn atom(&mut self, name: &'static str) -> Atom {
        if let Some(a) = self.atoms.get(name) {
            return *a;
        }
        let cookie = self.conn.intern_atom(false, name.as_bytes()).ok();
        let a = cookie.and_then(|c| c.reply().ok()).map_or(NONE, |r| r.atom);
        if a != NONE {
            self.atoms.insert(name, a);
        }
        a
    }

    fn bytes(&self, w: Window, prop: Atom, max_words: u32) -> Vec<u8> {
        self.conn
            .get_property(false, w, prop, AtomEnum::ANY, 0, max_words)
            .ok()
            .and_then(|c| c.reply().ok())
            .filter(|r| r.format == 8)
            .map(|r| r.value)
            .unwrap_or_default()
    }

    fn words(&mut self, w: Window, name: &'static str, max: u32) -> Vec<u32> {
        let prop = self.atom(name);
        self.conn
            .get_property(false, w, prop, AtomEnum::ANY, 0, max)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().map(|v| v.collect()))
            .unwrap_or_default()
    }

    fn children(&self, w: Window) -> Vec<Window> {
        let tree = self.conn.query_tree(w).ok().and_then(|c| c.reply().ok());
        tree.map(|t| t.children).unwrap_or_default()
    }

    // ----- Entrée et sortie -----

    /// Masque les barres et ne laisse que `area` aux fenêtres.
    pub fn on(&mut self, area: Rect) -> Result<(), String> {
        let clients = self.words(self.root, "_NET_CLIENT_LIST", 4096);
        if clients.is_empty()
            && self
                .words(self.root, "_NET_SUPPORTING_WM_CHECK", 1)
                .is_empty()
        {
            return Err("aucun gestionnaire de fenêtres compatible".into());
        }
        let dock = self.atom("_NET_WM_WINDOW_TYPE_DOCK");
        let edges = self.edges;
        let bars: Vec<Window> = clients
            .into_iter()
            .filter(|w| Some(*w) != edges)
            .filter(|w| self.words(*w, "_NET_WM_WINDOW_TYPE", 8).contains(&dock))
            .collect();
        let hidden = self.atom(HIDDEN);
        self.conn
            .change_property32(PropMode::APPEND, self.root, hidden, AtomEnum::WINDOW, &bars)
            .map_err(|e| e.to_string())?;
        for b in bars {
            let _ = self.conn.unmap_window(b);
        }
        let g = self
            .conn
            .get_geometry(self.root)
            .map_err(|e| e.to_string())?;
        let g = g.reply().map_err(|e| e.to_string())?;
        self.reserve(area, g.width.into(), g.height.into())?;
        // Tout mouvement de fenêtre réveille l'assistant (voir `event_loop`).
        self.listen(EventMask::SUBSTRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE);
        self.conn.flush().map_err(|e| e.to_string())
    }

    fn listen(&self, mask: EventMask) {
        let aux = ChangeWindowAttributesAux::new().event_mask(mask);
        let _ = self.conn.change_window_attributes(self.root, &aux);
    }

    fn reserve(&mut self, area: Rect, width: u32, height: u32) -> Result<(), String> {
        let new = self.edges.is_none();
        let w = match self.edges {
            Some(w) => w,
            None => {
                let w = self.conn.generate_id().map_err(|e| e.to_string())?;
                self.conn
                    .create_window(
                        0,
                        w,
                        self.root,
                        0,
                        0,
                        1,
                        1,
                        0,
                        WindowClass::INPUT_OUTPUT,
                        0,
                        &CreateWindowAux::new(),
                    )
                    .map_err(|e| e.to_string())?;
                self.edges = Some(w);
                w
            }
        };
        let kind = self.atom("_NET_WM_WINDOW_TYPE");
        let dock = self.atom("_NET_WM_WINDOW_TYPE_DOCK");
        let strut = self.atom("_NET_WM_STRUT");
        let partial = self.atom("_NET_WM_STRUT_PARTIAL");
        let v = struts(area, width, height);
        let set = |prop, ty: AtomEnum, data: &[u32]| {
            self.conn
                .change_property32(PropMode::REPLACE, w, prop, ty, data)
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        set(kind, AtomEnum::ATOM, &[dock])?;
        set(strut, AtomEnum::CARDINAL, &v[..4])?;
        set(partial, AtomEnum::CARDINAL, &v)?;
        if new {
            self.conn.map_window(w).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn off(&mut self) {
        let Some(w) = self.edges.take() else { return };
        self.listen(EventMask::NO_EVENT);
        let _ = self.conn.destroy_window(w);
        self.show_bars();
        self.frames.clear();
    }

    /// Remet les barres notées sur la racine.
    fn show_bars(&mut self) {
        let bars = self.words(self.root, HIDDEN, 64);
        let hidden = self.atom(HIDDEN);
        for b in bars {
            let _ = self.conn.map_window(b);
        }
        let _ = self.conn.delete_property(self.root, hidden);
        let _ = self.conn.flush();
    }

    // ----- Liste -----

    /// Fenêtre de premier niveau (cadre du gestionnaire) qui contient `w`.
    fn frame(&mut self, w: Window, top: &HashSet<Window>) -> Option<Window> {
        if let Some(f) = self.frames.get(&w).filter(|f| top.contains(f)) {
            return Some(*f);
        }
        let mut cur = w;
        for _ in 0..8 {
            if top.contains(&cur) {
                self.frames.insert(w, cur);
                return Some(cur);
            }
            cur = self.conn.query_tree(cur).ok()?.reply().ok()?.parent;
        }
        None
    }

    fn facts(&mut self, w: Window) -> Facts {
        let name = self.atom("_NET_WM_NAME");
        let mut title = self.bytes(w, name, 256);
        if title.is_empty() {
            title = self.bytes(w, AtomEnum::WM_NAME.into(), 256);
        }
        let class = self.bytes(w, AtomEnum::WM_CLASS.into(), 128);
        let class = class.split(|b| *b == 0).nth(1).unwrap_or_default();
        Facts {
            types: self.words(w, "_NET_WM_WINDOW_TYPE", 8),
            state: self.words(w, "_NET_WM_STATE", 16),
            title: String::from_utf8_lossy(&title).into_owned(),
            class: String::from_utf8_lossy(class).into_owned(),
            pid: self
                .words(w, "_NET_WM_PID", 1)
                .first()
                .copied()
                .unwrap_or(0),
            owner: self
                .words(w, "WM_TRANSIENT_FOR", 1)
                .first()
                .copied()
                .unwrap_or(NONE),
            gtk: self.words(w, "_GTK_FRAME_EXTENTS", 4).try_into().ok(),
        }
    }

    /// Rectangle de la fenêtre elle-même (sans son cadre), en coordonnées de l'écran.
    fn place(&self, w: Window) -> Option<Rect> {
        let geo = self.conn.get_geometry(w).ok()?;
        let pos = self.conn.translate_coordinates(w, self.root, 0, 0).ok()?;
        let (geo, pos) = (geo.reply().ok()?, pos.reply().ok()?);
        Some(Rect {
            x: pos.dst_x.into(),
            y: pos.dst_y.into(),
            width: geo.width.into(),
            height: geo.height.into(),
        })
    }

    pub fn list(&mut self) -> Vec<WindowInfo> {
        if self.edges.is_none() {
            return Vec::new();
        }
        let mut order = self.children(self.root);
        order.reverse();
        let top: HashSet<Window> = order.iter().copied().collect();
        let clients = self.words(self.root, "_NET_CLIENT_LIST", 4096);
        self.frames.retain(|w, _| clients.contains(w));
        let mut by_frame = HashMap::new();
        for c in clients {
            if let Some(f) = self.frame(c, &top) {
                by_frame.insert(f, c);
            }
        }
        let active = self.words(self.root, "_NET_ACTIVE_WINDOW", 1);
        let desktop = self.words(self.root, "_NET_CURRENT_DESKTOP", 1);
        // Fenêtres sans gestionnaire (menus, info-bulles) : seulement celles affichées.
        let mut loose = HashSet::new();
        let asked: Vec<_> = order
            .iter()
            .filter(|w| !by_frame.contains_key(w))
            .filter_map(|w| Some((*w, self.conn.get_window_attributes(*w).ok()?)))
            .collect();
        for (w, cookie) in asked {
            let Ok(a) = cookie.reply() else { continue };
            if a.override_redirect
                && a.map_state == MapState::VIEWABLE
                && a.class == WindowClass::INPUT_OUTPUT
            {
                loose.insert(w);
            }
        }
        let mut out: Vec<WindowInfo> = Vec::new();
        for f in order {
            if out.len() >= MAX_WINDOWS {
                break;
            }
            let info = match by_frame.get(&f) {
                Some(c) => self.managed(*c, active.first() == Some(c), desktop.first().copied()),
                None if loose.contains(&f) => self.unmanaged(f),
                None => None,
            };
            if let Some(mut i) = info {
                i.z = out.len() as u32;
                out.push(i);
            }
        }
        out
    }

    fn managed(&mut self, w: Window, active: bool, desktop: Option<u32>) -> Option<WindowInfo> {
        let f = self.facts(w);
        let skip = ["_NET_WM_WINDOW_TYPE_DOCK", "_NET_WM_WINDOW_TYPE_DESKTOP"];
        if skip.iter().any(|t| f.types.contains(&self.atom(t))) {
            return None;
        }
        let on = self.words(w, "_NET_WM_DESKTOP", 1).first().copied();
        if on.is_some_and(|d| d != u32::MAX && Some(d) != desktop) {
            return None;
        }
        let kind = match self.kind(&f.types) {
            Some(WindowKind::Normal) | None if f.owner != NONE && f.owner != self.root => {
                WindowKind::Dialog
            }
            // Menu tenu par le gestionnaire (menu des applications de Xfce) : on y écrit, il lui faut le clavier.
            Some(WindowKind::Menu) => WindowKind::Popup,
            Some(k) => k,
            None => WindowKind::Normal,
        };
        let inner = self.place(w)?;
        let borders: Option<[u32; 4]> = self.words(w, "_NET_FRAME_EXTENTS", 4).try_into().ok();
        let has = |me: &mut Self, s| f.state.contains(&me.atom(s));
        let full = has(self, "_NET_WM_STATE_MAXIMIZED_VERT")
            || has(self, "_NET_WM_STATE_MAXIMIZED_HORZ")
            || has(self, "_NET_WM_STATE_FULLSCREEN");
        let grab = match f.gtk {
            Some([l, r, t, b]) if !full => Margins {
                left: l.min(GRAB),
                top: t.min(GRAB),
                right: r.min(GRAB),
                bottom: b.min(GRAB),
            },
            _ => Margins::default(),
        };
        let exe = std::fs::read_link(format!("/proc/{}/exe", f.pid));
        let exe_path = exe.map(|p| p.display().to_string()).unwrap_or_default();
        let app_name = self.app_name(&f.class);
        Some(WindowInfo {
            id: w.into(),
            pid: f.pid,
            title: f.title,
            rect: visible(inner, f.gtk, borders),
            z: 0,
            kind,
            owner: f.owner.into(),
            topmost: kind == WindowKind::Popup
                || f.state.contains(&self.atom("_NET_WM_STATE_ABOVE")),
            foreground: active,
            minimized: f.state.contains(&self.atom("_NET_WM_STATE_HIDDEN")),
            grab,
            exe_path,
            app_name,
            app_id: f.class,
        })
    }

    fn unmanaged(&mut self, w: Window) -> Option<WindowInfo> {
        let f = self.facts(w);
        // Ni type ni classe : fenêtre interne du gestionnaire (composition, bords actifs).
        if f.types.is_empty() && f.class.is_empty() {
            return None;
        }
        let rect = visible(self.place(w)?, f.gtk, None);
        // Trop petite, ou gardée hors de l'écran par le gestionnaire.
        let end = |at: i32, size: u32| i64::from(at) + i64::from(size);
        if rect.width < 2
            || rect.height < 2
            || end(rect.x, rect.width) <= 0
            || end(rect.y, rect.height) <= 0
        {
            return None;
        }
        Some(WindowInfo {
            id: w.into(),
            pid: f.pid,
            title: f.title,
            rect,
            z: 0,
            kind: match self.kind(&f.types) {
                Some(WindowKind::Normal) | None => WindowKind::Menu,
                Some(k) => k,
            },
            owner: f.owner.into(),
            topmost: true,
            foreground: false,
            minimized: false,
            grab: Margins::default(),
            exe_path: String::new(),
            app_name: String::new(),
            app_id: String::new(),
        })
    }

    fn kind(&mut self, types: &[u32]) -> Option<WindowKind> {
        const KINDS: [(&str, WindowKind); 9] = [
            ("_NET_WM_WINDOW_TYPE_NORMAL", WindowKind::Normal),
            ("_NET_WM_WINDOW_TYPE_DIALOG", WindowKind::Dialog),
            ("_NET_WM_WINDOW_TYPE_MENU", WindowKind::Menu),
            ("_NET_WM_WINDOW_TYPE_DROPDOWN_MENU", WindowKind::Menu),
            ("_NET_WM_WINDOW_TYPE_POPUP_MENU", WindowKind::Menu),
            ("_NET_WM_WINDOW_TYPE_COMBO", WindowKind::Menu),
            ("_NET_WM_WINDOW_TYPE_TOOLTIP", WindowKind::Tooltip),
            ("_NET_WM_WINDOW_TYPE_NOTIFICATION", WindowKind::Popup),
            ("_NET_WM_WINDOW_TYPE_SPLASH", WindowKind::Popup),
        ];
        // Types par ordre de préférence de l'application.
        types.iter().find_map(|t| {
            let known = KINDS.iter().find(|(n, _)| self.atom(n) == *t);
            known.map(|(_, k)| *k)
        })
    }

    // ----- Actions -----

    fn ask(&mut self, w: Window, message: &'static str, data: [u32; 5]) -> Result<(), String> {
        let ev = ClientMessageEvent::new(32, w, self.atom(message), data);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        self.conn
            .send_event(false, self.root, mask, ev)
            .map_err(|e| e.to_string())?;
        self.conn.flush().map_err(|e| e.to_string())
    }

    pub fn act(&mut self, id: u64, action: WindowAction) -> Result<(), String> {
        let w = Window::try_from(id).map_err(|_| "identifiant inconnu".to_string())?;
        // 2 : demande d'une barre des tâches, toujours suivie ; 3 : IconicState.
        match action {
            WindowAction::Activate => self.ask(w, "_NET_ACTIVE_WINDOW", [2, 0, 0, 0, 0]),
            WindowAction::Close => self.ask(w, "_NET_CLOSE_WINDOW", [0, 2, 0, 0, 0]),
            WindowAction::Minimize => self.ask(w, "WM_CHANGE_STATE", [3, 0, 0, 0, 0]),
            WindowAction::Restore => {
                let hidden = self.atom("_NET_WM_STATE_HIDDEN");
                if self.words(w, "_NET_WM_STATE", 16).contains(&hidden) {
                    return self.ask(w, "_NET_ACTIVE_WINDOW", [2, 0, 0, 0, 0]);
                }
                let v = self.atom("_NET_WM_STATE_MAXIMIZED_VERT");
                let h = self.atom("_NET_WM_STATE_MAXIMIZED_HORZ");
                self.ask(w, "_NET_WM_STATE", [0, v, h, 2, 0])
            }
        }
    }

    // ----- Applications -----

    pub fn icon(&mut self, id: u64) -> Option<Vec<u8>> {
        let w = Window::try_from(id).ok()?;
        let data = self.words(w, "_NET_WM_ICON", 1 << 20);
        let (width, height, argb) = best_icon(&data)?;
        let rgba: Vec<u8> = argb
            .iter()
            .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, (p >> 24) as u8])
            .collect();
        Some(fv_agent_core::png::png_encode_rgba(width, height, &rgba))
    }

    /// Nom affiché de l'application, d'après son fichier `.desktop`, sinon sa classe.
    fn app_name(&mut self, class: &str) -> String {
        let apps = self.apps.get_or_insert_with(installed_apps);
        let is = |s: &str| !s.is_empty() && s.eq_ignore_ascii_case(class);
        let found = apps.iter().find(|a| is(&a.class)).or_else(|| {
            apps.iter()
                .find(|a| is(&a.file) || a.file.rsplit('.').next().is_some_and(is))
        });
        found.map_or_else(|| class.to_string(), |a| a.name.clone())
    }
}

fn installed_apps() -> Vec<Desktop> {
    let lang = std::env::var("LANG").unwrap_or_default();
    let lang = lang
        .split(['_', '.'])
        .next()
        .unwrap_or_default()
        .to_string();
    let dirs = ["/usr/share/applications", "/usr/local/share/applications"];
    let files = dirs
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten();
    files
        .flatten()
        .filter_map(|e| {
            let file = e
                .file_name()
                .to_str()?
                .strip_suffix(".desktop")?
                .to_string();
            let (name, class) = desktop_entry(&std::fs::read_to_string(e.path()).ok()?, &lang)?;
            Some(Desktop { file, class, name })
        })
        .collect()
}

/// Nom (dans la langue de la session si possible) et classe de fenêtre d'un fichier `.desktop`.
fn desktop_entry(text: &str, lang: &str) -> Option<(String, String)> {
    let local = format!("Name[{lang}]");
    let (mut name, mut translated, mut class) = (None, None, String::new());
    let main = text
        .lines()
        .skip_while(|l| l.trim() != "[Desktop Entry]")
        .skip(1);
    for line in main.take_while(|l| !l.starts_with('[')) {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim().to_string();
        match k.trim() {
            "Name" => name = Some(v),
            "StartupWMClass" => class = v,
            k if k == local => translated = Some(v),
            _ => {}
        }
    }
    Some((translated.or(name)?, class))
}

/// `_NET_WM_STRUT_PARTIAL` : bords à réserver pour ne laisser que `area` dans un écran `width` × `height`.
fn struts(area: Rect, width: u32, height: u32) -> [u32; 12] {
    let left = area.x.max(0) as u32;
    let top = area.y.max(0) as u32;
    let right = width.saturating_sub(left + area.width);
    let bottom = height.saturating_sub(top + area.height);
    let (w, h) = (width.saturating_sub(1), height.saturating_sub(1));
    [left, right, top, bottom, 0, h, 0, h, 0, w, 0, w]
}

/// Rectangle vu par l'utilisateur : cadre du gestionnaire compris, ombre dessinée par l'application exclue.
/// Marges dans l'ordre gauche, droite, haut, bas.
fn visible(inner: Rect, shadow: Option<[u32; 4]>, borders: Option<[u32; 4]>) -> Rect {
    if let Some([l, r, t, b]) = shadow {
        return Rect {
            x: inner.x.saturating_add_unsigned(l),
            y: inner.y.saturating_add_unsigned(t),
            width: inner.width.saturating_sub(l.saturating_add(r)),
            height: inner.height.saturating_sub(t.saturating_add(b)),
        };
    }
    let [l, r, t, b] = borders.unwrap_or_default();
    Rect {
        x: inner.x.saturating_sub_unsigned(l),
        y: inner.y.saturating_sub_unsigned(t),
        width: inner.width.saturating_add(l).saturating_add(r),
        height: inner.height.saturating_add(t).saturating_add(b),
    }
}

/// Plus grande image d'au plus [`MAX_ICON`] pixels de côté dans `_NET_WM_ICON` (largeur, hauteur, pixels ARGB, répétés).
fn best_icon(mut data: &[u32]) -> Option<(u32, u32, &[u32])> {
    let mut best: Option<(u32, u32, &[u32])> = None;
    while let [w, h, rest @ ..] = data {
        let n = (*w as usize).checked_mul(*h as usize)?;
        let Some(pixels) = rest.get(..n) else { break };
        let fits = (1..=MAX_ICON).contains(w) && (1..=MAX_ICON).contains(h);
        if fits && best.map_or(true, |b| *w > b.0) {
            best = Some((*w, *h, pixels));
        }
        data = &rest[n..];
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn bords_reserves() {
        let s = struts(rect(0, 66, 3024, 1800), 3024, 1964);
        assert_eq!(&s[..4], &[0, 0, 66, 98]);
        assert_eq!(&s[8..], &[0, 3023, 0, 3023]);
        assert_eq!(&struts(rect(0, 0, 9000, 9000), 800, 600)[..4], &[0; 4]);
    }

    #[test]
    fn rectangle_visible() {
        let inner = rect(100, 100, 400, 300);
        assert_eq!(
            visible(inner, None, Some([1, 1, 24, 2])),
            rect(99, 76, 402, 326)
        );
        assert_eq!(
            visible(inner, Some([20, 20, 10, 30]), None),
            rect(120, 110, 360, 260)
        );
        assert_eq!(visible(inner, None, None), inner);
        // Valeurs aberrantes d'une application : jamais de débordement.
        assert_eq!(visible(inner, Some([u32::MAX; 4]), None).width, 0);
        visible(inner, None, Some([u32::MAX; 4]));
    }

    #[test]
    fn meilleure_icone() {
        let mut d = vec![1, 1, 0xFF00_0000, 2, 2];
        d.extend([0xFFFF_FFFF; 4]);
        d.extend([300, 1]);
        d.extend([0; 300]);
        assert_eq!(
            best_icon(&d).map(|i| (i.0, i.1, i.2.len())),
            Some((2, 2, 4))
        );
        assert!(best_icon(&[5, 5, 0]).is_none() && best_icon(&[u32::MAX, u32::MAX, 1]).is_none());
        assert!(best_icon(&[0, 0, 0, 0]).is_none() && best_icon(&[]).is_none());
    }

    #[test]
    fn fichier_desktop() {
        let t = "# x\n[Desktop Entry]\nName=Files\nName[fr]=Fichiers\nStartupWMClass=Thunar\n[Desktop Action a]\nName=Autre\n";
        assert_eq!(
            desktop_entry(t, "fr"),
            Some(("Fichiers".into(), "Thunar".into()))
        );
        assert_eq!(desktop_entry(t, "de").unwrap().0, "Files");
        assert!(desktop_entry("rien", "fr").is_none());
    }
}
