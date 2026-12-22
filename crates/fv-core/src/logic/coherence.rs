//! Logique pure du mode Cohérence (phase 6a), descendue de Swift (étape 19h, lot 3) :
//! correspondance des coordonnées Windows ↔ Mac, différences de listes de fenêtres, ordre Z,
//! déroulement de l'entrée dans le mode, raccourcis réservés au Mac, souris, bordures de
//! redimensionnement invisibles. Aucun accès à AppKit : l'app ne fait que traduire ses types
//! (`CGRect`, `NSWindow`) vers ceux-ci.

use std::collections::{HashMap, HashSet};

use fv_agent_proto::{Margins, Rect as PixelRect, WindowInfo, WindowKind};

use super::resize::Size;

// ------------------------------------------------------------------ Géométrie du Mac

/// Rectangle en points du Mac (`CGRect` : origine en bas à gauche, y vers le haut).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub const ZERO: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };

    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn max_x(&self) -> f64 {
        self.x + self.width
    }

    pub fn max_y(&self) -> f64 {
        self.y + self.height
    }

    /// Intersection ; `None` si les deux rectangles ne se touchent pas.
    pub fn intersection(&self, o: &Rect) -> Option<Rect> {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = self.max_x().min(o.max_x());
        let y1 = self.max_y().min(o.max_y());
        (x1 >= x0 && y1 >= y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
    }

    /// Comme `CGRect.contains` : les bords minimum sont dedans, les bords maximum dehors, sur le
    /// rectangle « standardisé » (une largeur ou une hauteur négative est retournée).
    pub fn contains(&self, p: Point) -> bool {
        let (x0, x1) = (
            self.x.min(self.x + self.width),
            self.x.max(self.x + self.width),
        );
        let (y0, y1) = (
            self.y.min(self.y + self.height),
            self.y.max(self.y + self.height),
        );
        p.x >= x0 && p.x < x1 && p.y >= y0 && p.y < y1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// Point de l'écran Windows, en pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsPoint {
    pub x: i32,
    pub y: i32,
}

/// Position globale du pointeur : point global du Mac (points, origine en bas à gauche de
/// l'écran principal) pour un point Quartz (`CGEvent.location` : origine en haut à gauche).
pub fn mac_point_from_quartz(p: Point, primary_height: f64) -> Point {
    Point {
        x: p.x,
        y: primary_height - p.y,
    }
}

// ------------------------------------------------------------------ Bordures invisibles

/// Marges (points, y vers le haut : `top` est en haut de la fenêtre côté Mac) d'une fenêtre de
/// Cohérence qui dépassent de la fenêtre Windows visible : ses bordures de redimensionnement
/// invisibles. Transparentes à l'affichage, elles reçoivent la souris.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GrabInsets {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl GrabInsets {
    pub fn is_zero(&self) -> bool {
        self.left == 0.0 && self.top == 0.0 && self.right == 0.0 && self.bottom == 0.0
    }

    /// `visible` (fenêtre visible) élargi de ces marges.
    pub fn expanding(&self, visible: Rect) -> Rect {
        Rect::new(
            visible.x - self.left,
            visible.y - self.bottom,
            visible.width + self.left + self.right,
            visible.height + self.top + self.bottom,
        )
    }

    /// Fenêtre visible dans une vue de cadre `bounds` (le cadre élargi).
    pub fn visible_in(&self, bounds: Rect) -> Rect {
        Rect::new(
            bounds.x + self.left,
            bounds.y + self.bottom,
            (bounds.width - self.left - self.right).max(0.0),
            (bounds.height - self.top - self.bottom).max(0.0),
        )
    }
}

/// Bordure maximale acceptée (pixels) : au-delà, la mesure de l'agent est jugée aberrante.
pub const GRAB_MAX_PIXELS: u32 = 48;

/// Marges de saisie à donner à la fenêtre de `w` : seulement une fenêtre ordinaire ou une boîte
/// de dialogue (l'agent n'en annonce que pour les fenêtres redimensionnables et non maximisées ;
/// on ne se fie pas à lui pour le reste), plafonnées.
pub fn grab_margins(w: &WindowInfo) -> Margins {
    if !matches!(w.kind, WindowKind::Normal | WindowKind::Dialog) || w.minimized {
        return Margins::default();
    }
    Margins {
        left: w.grab.left.min(GRAB_MAX_PIXELS),
        top: w.grab.top.min(GRAB_MAX_PIXELS),
        right: w.grab.right.min(GRAB_MAX_PIXELS),
        bottom: w.grab.bottom.min(GRAB_MAX_PIXELS),
    }
}

/// Forme du pointeur sur une poignée de redimensionnement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeCursorKind {
    /// Bords gauche et droit.
    Horizontal,
    /// Bords haut et bas.
    Vertical,
    /// Coins haut-gauche et bas-droit (↖↘).
    DiagonalNwse,
    /// Coins haut-droit et bas-gauche (↗↙).
    DiagonalNesw,
}

/// Zones de pointeur de redimensionnement d'une vue de cadre `bounds` (y vers le haut) dont les
/// marges transparentes sont `insets` : les marges plus `inside` points à l'intérieur de la
/// fenêtre visible, coins d'au moins `corner` points. Sans marge : aucune (fenêtre non
/// redimensionnable ou maximisée). Les zones ne se recouvrent pas.
pub fn cursor_rects(
    bounds: Rect,
    insets: GrabInsets,
    inside: f64,
    corner: f64,
) -> Vec<(Rect, ResizeCursorKind)> {
    if insets.is_zero() {
        return Vec::new();
    }
    let l = insets.left + inside;
    let r = insets.right + inside;
    let t = insets.top + inside;
    let b = insets.bottom + inside;
    let cl = l.max(corner);
    let cr = r.max(corner);
    let ct = t.max(corner);
    let cb = b.max(corner);
    let (x0, x1, y0, y1) = (bounds.x, bounds.max_x(), bounds.y, bounds.max_y());
    let mut out = Vec::with_capacity(8);
    let mut add = |rect: Rect, kind: ResizeCursorKind| {
        // Comme `CGRect.width` : la taille d'un rectangle retourné compte en valeur absolue.
        if rect.width.abs() > 0.0 && rect.height.abs() > 0.0 {
            out.push((rect, kind));
        }
    };
    use ResizeCursorKind::*;
    add(Rect::new(x0, y1 - ct, cl, ct), DiagonalNwse);
    add(Rect::new(x1 - cr, y1 - ct, cr, ct), DiagonalNesw);
    add(Rect::new(x0, y0, cl, cb), DiagonalNesw);
    add(Rect::new(x1 - cr, y0, cr, cb), DiagonalNwse);
    add(Rect::new(x0 + cl, y1 - t, x1 - x0 - cl - cr, t), Vertical);
    add(Rect::new(x0 + cl, y0, x1 - x0 - cl - cr, b), Vertical);
    add(Rect::new(x0, y0 + cb, l, y1 - y0 - ct - cb), Horizontal);
    add(Rect::new(x1 - r, y0 + cb, r, y1 - y0 - ct - cb), Horizontal);
    out
}

/// Forme du pointeur au point `p` de la vue (`None` : pas une poignée).
pub fn cursor_kind(p: Point, bounds: Rect, insets: GrabInsets) -> Option<ResizeCursorKind> {
    cursor_rects(bounds, insets, 3.0, 12.0)
        .into_iter()
        .find(|(rect, _)| rect.contains(p))
        .map(|(_, kind)| kind)
}

// ------------------------------------------------------------------ Disposition

/// Correspondance 1:1 entre le bureau de Windows (`framebuffer`, en pixels, origine en haut à
/// gauche) et l'écran principal du Mac (`screen_frame`, en points, origine en bas à gauche).
///
/// Le facteur n'est pas forcément le facteur Retina de l'écran : la largeur est arrondie à un
/// multiple de 8 et la surface plafonnée (3840×2400) ; on utilise donc le rapport réel
/// `framebuffer / écran`, séparément en x et en y.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoherenceLayout {
    pub screen_frame: Rect,
    pub framebuffer: Size,
}

impl CoherenceLayout {
    pub fn is_valid(&self) -> bool {
        self.screen_frame.width > 0.0
            && self.screen_frame.height > 0.0
            && self.framebuffer.width > 0
            && self.framebuffer.height > 0
    }

    /// Pixels Windows par point du Mac.
    pub fn scale_x(&self) -> f64 {
        f64::from(self.framebuffer.width) / self.screen_frame.width
    }

    pub fn scale_y(&self) -> f64 {
        f64::from(self.framebuffer.height) / self.screen_frame.height
    }

    /// Cadre Mac (points, y vers le haut) de la fenêtre Windows `rect`.
    pub fn mac_frame(&self, rect: PixelRect) -> Rect {
        if !self.is_valid() {
            return Rect::ZERO;
        }
        let (sx, sy) = (self.scale_x(), self.scale_y());
        let w = f64::from(rect.width) / sx;
        let h = f64::from(rect.height) / sy;
        let x = self.screen_frame.x + f64::from(rect.x) / sx;
        let y =
            self.screen_frame.max_y() - (i64::from(rect.y) + i64::from(rect.height)) as f64 / sy;
        Rect::new(x, y, w, h)
    }

    /// Cadre Mac de la fenêtre Windows `rect` élargi de ses bordures de saisie invisibles `grab`
    /// (pixels Windows) : le cadre de la fenêtre Mac, et les marges (points) à y laisser
    /// transparentes.
    pub fn mac_frame_grab(&self, rect: PixelRect, grab: Margins) -> (Rect, GrabInsets) {
        let visible = self.mac_frame(rect);
        if !self.is_valid() || visible == Rect::ZERO {
            return (visible, GrabInsets::default());
        }
        let (sx, sy) = (self.scale_x(), self.scale_y());
        let insets = GrabInsets {
            left: f64::from(grab.left) / sx,
            top: f64::from(grab.top) / sy,
            right: f64::from(grab.right) / sx,
            bottom: f64::from(grab.bottom) / sy,
        };
        (insets.expanding(visible), insets)
    }

    /// Point de l'écran Windows (pixels) sous un point global du Mac (`NSEvent.mouseLocation`).
    /// Borné à l'écran Windows.
    pub fn windows_point(&self, p: Point) -> WindowsPoint {
        if !self.is_valid() {
            return WindowsPoint { x: 0, y: 0 };
        }
        let x = ((p.x - self.screen_frame.x) * self.scale_x()).floor() as i64;
        let y = ((self.screen_frame.max_y() - p.y) * self.scale_y()).floor() as i64;
        WindowsPoint {
            x: x.clamp(0, i64::from(self.framebuffer.width) - 1) as i32,
            y: y.clamp(0, i64::from(self.framebuffer.height) - 1) as i32,
        }
    }

    /// Zone de travail de Windows (pixels) correspondant à la zone utile du Mac (`visibleFrame`
    /// : hors barre des menus, encoche et Dock).
    pub fn work_area(&self, metrics: &ScreenMetrics) -> PixelRect {
        self.work_area_visible(usable_frame(metrics))
    }

    pub fn work_area_visible(&self, visible_frame: Rect) -> PixelRect {
        let empty = PixelRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        if !self.is_valid() {
            return empty;
        }
        let whole = PixelRect {
            x: 0,
            y: 0,
            width: self.framebuffer.width,
            height: self.framebuffer.height,
        };
        let Some(v) = visible_frame
            .intersection(&self.screen_frame)
            .filter(|v| v.width > 0.0 && v.height > 0.0)
        else {
            return whole;
        };
        let (sx, sy) = (self.scale_x(), self.scale_y());
        let s = &self.screen_frame;
        let x0 = ((v.x - s.x) * sx).round() as i64;
        let y0 = ((s.max_y() - v.max_y()) * sy).round() as i64;
        let x1 = ((v.max_x() - s.x) * sx).round() as i64;
        let y1 = ((s.max_y() - v.y) * sy).round() as i64;
        let (fw, fh) = (
            i64::from(self.framebuffer.width),
            i64::from(self.framebuffer.height),
        );
        PixelRect {
            x: x0.max(0) as i32,
            y: y0.max(0) as i32,
            width: (fw.min(x1) - x0.max(0)).max(0) as u32,
            height: (fh.min(y1) - y0.max(0)).max(0) as u32,
        }
    }

    /// Échelle d'affichage de Windows (%) pour que l'interface ait la même taille que sur le Mac.
    pub fn display_scale_percent(&self) -> u32 {
        ((self.scale_x() * 100.0).round() as i64).max(100) as u32
    }

    /// Position (en points, dans une vue dont le cadre est `window_frame`) du coin bas-gauche du
    /// framebuffer entier : sert à ne montrer dans chaque fenêtre que sa part du même bureau.
    pub fn framebuffer_origin(&self, window_frame: Rect) -> Point {
        Point {
            x: self.screen_frame.x - window_frame.x,
            y: self.screen_frame.y - window_frame.y,
        }
    }
}

/// Ce que l'on sait de l'écran principal du Mac pour calculer la zone utile de Windows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenMetrics {
    pub frame: Rect,
    /// `NSScreen.visibleFrame` : peut être transitoirement faux (barre des menus masquée ou
    /// application inactive, Dock en cours d'apparition).
    pub visible_frame: Rect,
    /// `NSScreen.safeAreaInsets.top` (encoche), 0 sans encoche.
    pub safe_area_top: f64,
    /// Hauteur mesurée de la barre des menus (`NSMenu.menuBarHeight`), 0 si inconnue.
    pub menu_bar_height: f64,
    /// Dock en masquage automatique : il ne réserve alors aucune place.
    pub dock_auto_hide: bool,
}

/// Hauteur minimale réservée en haut de l'écran principal (barre des menus standard).
pub const MINIMUM_MENU_BAR: f64 = 24.0;

/// Zone utile (points, y vers le haut) : l'écran moins la barre des menus (jamais 0 : le plus
/// grand de l'écart `visible_frame`, de l'encoche, de la barre mesurée et de 24 pt) et moins le
/// Dock seulement s'il n'est pas en masquage automatique.
pub fn usable_frame(m: &ScreenMetrics) -> Rect {
    let f = m.frame;
    if !(f.width > 0.0 && f.height > 0.0) {
        return f;
    }
    let v = m
        .visible_frame
        .intersection(&f)
        .filter(|v| v.width > 0.0 && v.height > 0.0);
    let top = v
        .map_or(0.0, |v| (f.max_y() - v.max_y()).max(0.0))
        .max(m.safe_area_top)
        .max(m.menu_bar_height)
        .max(MINIMUM_MENU_BAR);
    let (mut left, mut right, mut bottom) = (0.0_f64, 0.0_f64, 0.0_f64);
    if let (Some(v), false) = (v, m.dock_auto_hide) {
        left = (v.x - f.x).max(0.0);
        right = (f.max_x() - v.max_x()).max(0.0);
        bottom = (v.y - f.y).max(0.0);
    }
    let r = Rect::new(
        f.x + left,
        f.y + bottom,
        f.width - left - right,
        f.height - bottom - top,
    );
    if r.width > 0.0 && r.height > 0.0 {
        r
    } else {
        f
    }
}

// ------------------------------------------------------------------ Fenêtres à afficher

/// Niveau d'une fenêtre côté Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowLevelKind {
    Normal,
    /// Toujours au-dessus des fenêtres ordinaires (fenêtre Windows « toujours dessus »).
    Floating,
    /// Menus, info-bulles, menu Démarrer : au-dessus de tout (niveau des menus).
    PopUp,
}

/// Description d'une fenêtre Windows à afficher sur le Mac.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowSpec {
    pub id: u64,
    pub title: String,
    pub frame: Rect,
    pub level: WindowLevelKind,
    /// 0 = au-dessus de toutes les autres.
    pub z: u32,
    pub kind: WindowKind,
    pub foreground: bool,
    /// Marges (points) de `frame` qui prolongent la fenêtre visible : bordures de
    /// redimensionnement invisibles de Windows. Transparentes à l'affichage, elles reçoivent la
    /// souris.
    pub insets: GrabInsets,
}

impl WindowSpec {
    /// Une fenêtre de menu ou d'info-bulle ne prend jamais le clavier ni l'activation du Mac.
    pub fn can_become_key(&self) -> bool {
        !matches!(self.kind, WindowKind::Menu | WindowKind::Tooltip)
    }

    /// Une info-bulle laisse passer la souris.
    pub fn ignores_mouse(&self) -> bool {
        self.kind == WindowKind::Tooltip
    }
}

pub fn level_for(kind: WindowKind, topmost: bool) -> WindowLevelKind {
    match kind {
        WindowKind::Menu | WindowKind::Tooltip => WindowLevelKind::PopUp,
        WindowKind::Popup => {
            if topmost {
                WindowLevelKind::PopUp
            } else {
                WindowLevelKind::Normal
            }
        }
        WindowKind::Normal | WindowKind::Dialog => {
            if topmost {
                WindowLevelKind::Floating
            } else {
                WindowLevelKind::Normal
            }
        }
    }
}

/// Fenêtres retenues, triées de la plus haute (z = 0) à la plus basse. Les fenêtres vides ou
/// minimisées sont écartées (l'agent le fait déjà ; ceinture et bretelles).
pub fn specs_from(windows: &[WindowInfo], layout: &CoherenceLayout) -> Vec<WindowSpec> {
    let mut kept: Vec<&WindowInfo> = windows
        .iter()
        .filter(|w| !w.minimized && w.rect.width > 0 && w.rect.height > 0)
        .collect();
    kept.sort_by_key(|w| w.z);
    kept.into_iter()
        .map(|w| {
            let (frame, insets) = layout.mac_frame_grab(w.rect, grab_margins(w));
            WindowSpec {
                id: w.id,
                title: w.title.clone(),
                frame,
                level: level_for(w.kind, w.topmost),
                z: w.z,
                kind: w.kind,
                foreground: w.foreground,
                insets,
            }
        })
        .collect()
}

/// Travail à faire sur les fenêtres Mac pour passer d'une liste à la suivante.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CoherencePlan {
    pub created: Vec<WindowSpec>,
    pub updated: Vec<WindowSpec>,
    pub removed: Vec<u64>,
    /// Fenêtres à ramener devant, **dans l'ordre à appliquer** (de la plus basse à la plus
    /// haute) : seulement à partir de la première dont la place relative a changé.
    pub order_front: Vec<u64>,
    /// Fenêtre au premier plan de Windows, si elle a changé depuis la liste précédente.
    pub new_foreground: Option<u64>,
}

impl CoherencePlan {
    pub fn is_empty(&self) -> bool {
        self.created.is_empty()
            && self.updated.is_empty()
            && self.removed.is_empty()
            && self.order_front.is_empty()
            && self.new_foreground.is_none()
    }
}

/// Différence entre l'ancienne liste (`old`, du dessus au dessous) et la nouvelle.
pub fn plan(old: &[WindowSpec], new: &[WindowSpec]) -> CoherencePlan {
    let mut plan = CoherencePlan::default();
    let mut old_by_id: HashMap<u64, &WindowSpec> = HashMap::with_capacity(old.len());
    for s in old {
        old_by_id.entry(s.id).or_insert(s);
    }
    let new_ids: HashSet<u64> = new.iter().map(|s| s.id).collect();
    for spec in new {
        match old_by_id.get(&spec.id) {
            Some(prev) => {
                if prev.frame != spec.frame
                    || prev.insets != spec.insets
                    || prev.title != spec.title
                    || prev.level != spec.level
                    || prev.kind != spec.kind
                {
                    plan.updated.push(spec.clone());
                }
            }
            None => plan.created.push(spec.clone()),
        }
    }
    plan.removed = old
        .iter()
        .map(|s| s.id)
        .filter(|id| !new_ids.contains(id))
        .collect();

    // Ordre Z, du bas vers le haut. Les fenêtres conservées gardent-elles leur ordre relatif ?
    // Sinon (ou si une fenêtre apparaît), on ramène devant, du plus bas rang modifié jusqu'en
    // haut, ce qui rétablit l'ordre sans toucher aux fenêtres du dessous.
    let new_bottom_up: Vec<u64> = new.iter().rev().map(|s| s.id).collect();
    let old_survivors: Vec<u64> = old
        .iter()
        .rev()
        .map(|s| s.id)
        .filter(|id| new_ids.contains(id))
        .collect();
    let new_survivors: Vec<u64> = new_bottom_up
        .iter()
        .copied()
        .filter(|id| old_by_id.contains_key(id))
        .collect();
    let mut first_change: Option<usize> = None;
    if old_survivors != new_survivors {
        // Premier rang (dans la nouvelle liste) où l'ordre des survivants diverge.
        let divergence = old_survivors
            .iter()
            .zip(&new_survivors)
            .position(|(a, b)| a != b);
        let pivot = divergence.map(|i| new_survivors[i]);
        first_change = pivot.and_then(|p| new_bottom_up.iter().position(|id| *id == p));
    }
    if let Some(first_created) = new_bottom_up
        .iter()
        .position(|id| !old_by_id.contains_key(id))
    {
        first_change = Some(first_change.map_or(first_created, |c| c.min(first_created)));
    }
    if let Some(from) = first_change {
        plan.order_front = new_bottom_up[from..].to_vec();
    }
    let old_fg = old.iter().find(|s| s.foreground).map(|s| s.id);
    let new_fg = new.iter().find(|s| s.foreground).map(|s| s.id);
    if new_fg != old_fg {
        plan.new_foreground = new_fg;
    }
    plan
}

/// Fenêtres Mac à fermer parce que la liste complète de l'agent ne les contient plus (fenêtre
/// fantôme : info-bulle ou menu disparu côté Windows dont la fermeture aurait été perdue).
pub fn ghosts(open: &[u64], wanted: &[WindowSpec]) -> Vec<u64> {
    let ids: HashSet<u64> = wanted.iter().map(|s| s.id).collect();
    let mut out: Vec<u64> = open
        .iter()
        .copied()
        .filter(|id| !ids.contains(id))
        .collect();
    out.sort_unstable();
    out
}

/// Raccourcis qui restent au Mac en Cohérence : ⌘Q, ⌘H, ⌘Espace, ⌘Tab, ⌘`, ⌃⌘C (entrer/sortir
/// du mode), ⌃⌘F (plein écran). Tout le reste, ⌘ compris, part vers Windows.
///
/// Variante par caractère : sur un clavier AZERTY, la touche « A » a le code de la position Q
/// (0x0C) : ⌘A ne doit pas être pris pour ⌘Q, ni ⌘Q (code 0x00) pour ⌘A. Les touches sans lettre
/// (Espace, Tab, accent grave) gardent leur code.
pub fn reserved_by_mac(
    key_code: u16,
    characters: Option<&str>,
    command: bool,
    control: bool,
) -> bool {
    if !command {
        return false;
    }
    if let Some(chars) = characters {
        let mut it = chars.chars();
        if let (Some(c), None) = (it.next(), it.next()) {
            if c.is_ascii_alphabetic() {
                return match c.to_ascii_lowercase() {
                    'q' | 'h' => true,
                    'c' | 'f' => control,
                    _ => false,
                };
            }
        }
    }
    // Espace, Tab, accent grave ou pas de lettre latine : positions ANSI, comme macOS.
    reserved_by_key_code(key_code, command, control)
}

pub fn reserved_by_key_code(key_code: u16, command: bool, control: bool) -> bool {
    if !command {
        return false;
    }
    match key_code {
        0x0C | 0x04 | 0x31 | 0x30 | 0x32 => true, // Q, H, Espace, Tab, `
        0x08 | 0x03 => control,                   // ⌃⌘C, ⌃⌘F
        _ => false,
    }
}

// ------------------------------------------------------------------ Entrée dans le mode

/// Étape du déroulement de l'entrée dans le mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowPhase {
    Off,
    Resizing,
    Enabling,
    On,
}

/// Ce que l'appelant doit faire après un `poll`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowAction {
    /// Envoyer `coherence { enabled: true, … }` (première fois ou battement).
    SendEnable,
    /// Réveiller l'écran de l'invité (appui-relâchement de Maj) puis refaire la demande de
    /// résolution si elle avait été refusée.
    Wake,
    /// Le mode est établi : montrer les fenêtres.
    Activated,
    /// Arrêter le mode (restaurer côté Mac ; l'agent restaure seul à la fin du bail ou à
    /// `coherence off`). Le texte dit pourquoi.
    Abort(String),
}

pub const HEARTBEAT: f64 = 2.0;
/// Bail demandé à l'agent : quatre battements.
pub const LEASE_MS: u32 = 8000;
pub const RESIZE_TIMEOUT: f64 = 20.0;
/// Instants (depuis le début de l'étape de redimensionnement) où l'écran de l'invité est réveillé
/// et la demande de résolution refaite : Windows éteint l'écran après quelques minutes
/// d'inactivité et n'y applique alors pas les changements de résolution. Le premier réveil est
/// fait par l'appelant à l'entrée (avant toute demande), `begin` le compte.
pub const WAKE_DELAYS: [f64; 4] = [0.0, 3.5, 7.0, 10.5];
pub const ENABLE_TIMEOUT: f64 = 10.0;
/// Durée pendant laquelle le framebuffer doit rester à la taille voulue avant `coherence on` : un
/// redimensionnement antérieur (fenêtre Écran) peut encore arriver juste après.
pub const STABLE_DELAY: f64 = 0.6;
/// Reprises permises si Windows change de résolution pendant l'entrée.
pub const MAX_RETRIES: u32 = 1;

fn size_text(s: Size) -> String {
    format!("{}×{}", s.width, s.height)
}

/// Déroulement de l'entrée dans le mode et de son maintien (le temps est fourni par l'appelant
/// en secondes).
///
/// 1. `begin` : l'écran de Windows doit prendre la taille de l'écran du Mac (`Resizing`) ;
/// 2. quand le framebuffer a cette taille, on envoie `coherence on` (`Enabling`) ;
/// 3. sur réponse favorable de l'agent, le mode est établi (`On`) ; un battement renouvelle le
///    bail de l'agent toutes les 2 s ;
/// 4. tout accroc (agent déconnecté, taille perdue, réponse négative, bail perdu) arrête le mode.
#[derive(Debug, Clone)]
pub struct CoherenceFlow {
    phase: FlowPhase,
    target: Size,
    phase_since: f64,
    last_send: f64,
    result: Option<(bool, bool, String)>,
    stable_since: Option<f64>,
    retries: u32,
    wakes_done: usize,
}

impl Default for CoherenceFlow {
    fn default() -> Self {
        Self {
            phase: FlowPhase::Off,
            target: Size::new(0, 0),
            phase_since: 0.0,
            last_send: -1000.0,
            result: None,
            stable_since: None,
            retries: 0,
            wakes_done: 0,
        }
    }
}

impl CoherenceFlow {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn phase(&self) -> FlowPhase {
        self.phase
    }

    pub fn target(&self) -> Size {
        self.target
    }

    pub fn is_active(&self) -> bool {
        self.phase != FlowPhase::Off
    }

    pub fn begin(&mut self, target: Size, now: f64) {
        self.target = target;
        self.phase = FlowPhase::Resizing;
        self.phase_since = now;
        self.last_send = -1000.0;
        self.result = None;
        self.stable_since = None;
        self.retries = 0;
        // L'appelant réveille l'écran à l'entrée, avant toute demande de résolution.
        self.wakes_done = 1;
    }

    /// Nouvelle taille d'écran pendant le mode : on repasse par le redimensionnement (les
    /// fenêtres restent affichées, l'agent garde son bail grâce aux battements).
    pub fn retarget(&mut self, new_target: Size, now: f64) {
        if self.phase == FlowPhase::Off || new_target == self.target {
            return;
        }
        self.target = new_target;
        self.phase = FlowPhase::Resizing;
        self.phase_since = now;
        self.stable_since = None;
        self.wakes_done = 0;
    }

    /// Réponse `CoherenceResult` de l'agent.
    pub fn agent_result(&mut self, ok: bool, enabled: bool, message: &str) {
        self.result = Some((ok, enabled, message.to_string()));
    }

    pub fn end(&mut self) {
        self.phase = FlowPhase::Off;
        self.result = None;
    }

    /// Une reprise (une seule) : on repasse par le redimensionnement, puis `coherence on` repart.
    fn retry(&mut self, now: f64) -> bool {
        if self.retries >= MAX_RETRIES {
            return false;
        }
        self.retries += 1;
        self.phase = FlowPhase::Resizing;
        self.phase_since = now;
        self.stable_since = None;
        self.result = None;
        self.wakes_done = 0;
        true
    }

    /// `resizer_busy` : une demande de redimensionnement est encore en vol (celle de la fenêtre
    /// Écran, par exemple) ; `coherence on` attend qu'elle soit terminée.
    pub fn poll(
        &mut self,
        now: f64,
        frame: Size,
        agent_connected: bool,
        resizer_busy: bool,
    ) -> Option<FlowAction> {
        if self.phase == FlowPhase::Off {
            return None;
        }
        if !agent_connected {
            return Some(FlowAction::Abort("l'agent Windows est déconnecté".into()));
        }
        if frame == self.target {
            if self.stable_since.is_none() {
                self.stable_since = Some(now);
            }
        } else {
            self.stable_since = None;
        }
        if let Some((ok, enabled, message)) = self.result.take() {
            if !ok {
                return Some(FlowAction::Abort(if message.is_empty() {
                    "l'agent a refusé la Cohérence".into()
                } else {
                    message
                }));
            }
            if !enabled && matches!(self.phase, FlowPhase::On | FlowPhase::Enabling) {
                return Some(FlowAction::Abort(if message.is_empty() {
                    "l'agent a quitté la Cohérence".into()
                } else {
                    format!("l'agent a quitté la Cohérence ({message})")
                }));
            }
            if enabled && self.phase == FlowPhase::Enabling {
                self.phase = FlowPhase::On;
                self.phase_since = now;
                return Some(FlowAction::Activated);
            }
        }
        match self.phase {
            FlowPhase::Off => None,
            FlowPhase::Resizing => {
                if frame == self.target && !resizer_busy {
                    if let Some(since) = self.stable_since {
                        if now - since >= STABLE_DELAY {
                            self.phase = FlowPhase::Enabling;
                            self.phase_since = now;
                            self.last_send = now;
                            return Some(FlowAction::SendEnable);
                        }
                    }
                }
                if now - self.phase_since >= RESIZE_TIMEOUT {
                    return Some(FlowAction::Abort(format!(
                        "Windows n'a pas pris la résolution {} (en vigueur : {})",
                        size_text(self.target),
                        size_text(frame)
                    )));
                }
                // Écran de l'invité en veille : le réveiller (puis redemander la résolution)
                // tant que la taille n'est pas prise, avant d'abandonner.
                if frame != self.target
                    && self.wakes_done < WAKE_DELAYS.len()
                    && now - self.phase_since >= WAKE_DELAYS[self.wakes_done]
                {
                    self.wakes_done += 1;
                    return Some(FlowAction::Wake);
                }
                None
            }
            FlowPhase::Enabling => {
                if frame != self.target {
                    // Windows a changé de résolution entre-temps (redimensionnement tardif).
                    if self.retry(now) {
                        return None;
                    }
                    return Some(FlowAction::Abort(format!(
                        "la résolution de Windows a changé ({})",
                        size_text(frame)
                    )));
                }
                if now - self.phase_since >= ENABLE_TIMEOUT {
                    return Some(FlowAction::Abort("l'agent Windows n'a pas répondu".into()));
                }
                if now - self.last_send >= HEARTBEAT {
                    self.last_send = now;
                    return Some(FlowAction::SendEnable);
                }
                None
            }
            FlowPhase::On => {
                if frame != self.target {
                    // Résolution changée de l'extérieur (Windows, ou un autre client).
                    if now - self.phase_since >= 3.0 {
                        if self.retry(now) {
                            return None;
                        }
                        return Some(FlowAction::Abort(format!(
                            "la résolution de Windows a changé ({})",
                            size_text(frame)
                        )));
                    }
                    return None;
                }
                self.phase_since = now;
                if now - self.last_send >= HEARTBEAT {
                    self.last_send = now;
                    return Some(FlowAction::SendEnable);
                }
                None
            }
        }
    }
}

// ------------------------------------------------------------------ Souris

/// Un événement de pointeur à envoyer à Windows (RFB `PointerEvent`) : position en pixels de
/// l'écran Windows et boutons enfoncés (bit 0 gauche, 1 milieu, 2 droit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointerStep {
    pub x: i32,
    pub y: i32,
    pub buttons: u8,
}

/// Déroulement des événements souris envoyés à Windows. Règles :
/// - un appui est **toujours précédé** d'un événement de position (mêmes boutons) : Windows a
///   ainsi déjà déplacé le pointeur et survolé l'élément quand le bouton descend ;
/// - le relâchement part à la position du relâchement, après un événement de position boutons
///   maintenus (fin de glisser au bon endroit) ;
/// - l'ordre est strictement déplacement → appui → relâchement ;
/// - un état incohérent (appui reçu alors que le bouton est déjà enfoncé, ou déplacement sans
///   bouton alors que l'on en croit un enfoncé : relâchement perdu parce qu'une fenêtre a été
///   fermée sous le pointeur) est corrigé par un relâchement explicite plutôt que de laisser un
///   bouton coincé dans Windows.
#[derive(Debug, Clone, Copy, Default)]
pub struct PointerSequencer {
    buttons: u8,
}

impl PointerSequencer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn buttons(&self) -> u8 {
        self.buttons
    }

    pub fn mov(&mut self, x: i32, y: i32, dragged: bool) -> Vec<PointerStep> {
        if !dragged && self.buttons != 0 {
            self.buttons = 0;
            return vec![PointerStep { x, y, buttons: 0 }];
        }
        vec![PointerStep {
            x,
            y,
            buttons: self.buttons,
        }]
    }

    pub fn press(&mut self, bit: u8, x: i32, y: i32) -> Vec<PointerStep> {
        let mut out = Vec::with_capacity(3);
        if self.buttons & bit != 0 {
            self.buttons &= !bit;
            out.push(PointerStep {
                x,
                y,
                buttons: self.buttons,
            });
        }
        out.push(PointerStep {
            x,
            y,
            buttons: self.buttons,
        });
        self.buttons |= bit;
        out.push(PointerStep {
            x,
            y,
            buttons: self.buttons,
        });
        out
    }

    pub fn release(&mut self, bit: u8, x: i32, y: i32) -> Vec<PointerStep> {
        if self.buttons & bit == 0 {
            return vec![PointerStep {
                x,
                y,
                buttons: self.buttons,
            }];
        }
        let mut out = vec![PointerStep {
            x,
            y,
            buttons: self.buttons,
        }];
        self.buttons &= !bit;
        out.push(PointerStep {
            x,
            y,
            buttons: self.buttons,
        });
        out
    }

    /// Relâche tout (sortie de la Cohérence, application désactivée).
    pub fn release_all(&mut self, x: i32, y: i32) -> Vec<PointerStep> {
        if self.buttons == 0 {
            return Vec::new();
        }
        self.buttons = 0;
        vec![PointerStep { x, y, buttons: 0 }]
    }
}

/// Suivi d'un glisser (bouton enfoncé) : tant qu'un bouton est tenu, la suite des événements
/// (mouvements, relâchement) est relayée à l'invité **où que soit le pointeur** (autre fenêtre
/// Cohérence, bureau ou fenêtre du Mac), par des moniteurs d'événements installés pour la durée
/// du glisser. Quand le pointeur est dans la fenêtre d'appui, AppKit livre aussi l'événement à la
/// vue : `accept_*` écarte ce doublon (même horodatage, même nature).
/// Boutons : bits 1 gauche, 2 milieu, 4 droit (comme `PointerSequencer`).
#[derive(Debug, Clone, Copy, Default)]
pub struct DragRelay {
    held: u8,
    last: Option<(f64, u8, bool)>,
}

impl DragRelay {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn held(&self) -> u8 {
        self.held
    }

    /// Un glisser est en cours : les moniteurs doivent être installés.
    pub fn is_active(&self) -> bool {
        self.held != 0
    }

    /// Appui dans une fenêtre Cohérence.
    pub fn press(&mut self, bit: u8) {
        self.held |= bit;
    }

    /// Mouvement bouton(s) maintenu(s) : faux si déjà relayé, ou si aucun glisser n'est suivi.
    pub fn accept_drag(&mut self, stamp: f64) -> bool {
        if self.held == 0 {
            return true; // glisser non suivi (état déjà corrigé ailleurs)
        }
        self.fresh(stamp, 0, false)
    }

    /// Relâchement : faux si déjà relayé. Le bouton cesse d'être suivi.
    pub fn accept_release(&mut self, bit: u8, stamp: f64) -> bool {
        if !self.fresh(stamp, bit, true) {
            return false;
        }
        self.held &= !bit;
        true
    }

    /// Garde-fou : boutons suivis mais plus enfoncés d'après le système (relâchement manqué).
    /// Retourne ces boutons et cesse de les suivre ; l'appelant envoie un relâchement.
    pub fn lost(&mut self, pressed: u8) -> u8 {
        let gone = self.held & !pressed;
        self.held &= pressed;
        gone
    }

    pub fn reset(&mut self) {
        self.held = 0;
        self.last = None;
    }

    fn fresh(&mut self, stamp: f64, bit: u8, up: bool) -> bool {
        if let Some((s, b, u)) = self.last {
            if s == stamp && b == bit && u == up {
                return false;
            }
        }
        self.last = Some((stamp, bit, up));
        true
    }
}

/// Écarte les listes de fenêtres de l'agent arrivées dans le désordre (les livraisons vers le
/// fil principal ne garantissent pas l'ordre) : une liste plus ancienne que la dernière
/// appliquée ne doit pas ressusciter une fenêtre disparue. L'agent numérote ses listes à partir
/// de 1 ; la numérotation repart de 1 si l'assistant redémarre (le mode s'arrête alors).
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsSeqGate {
    last: u64,
}

impl WindowsSeqGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn accept(&mut self, seq: u64) -> bool {
        if seq <= self.last {
            return false;
        }
        self.last = seq;
        true
    }
}

// ------------------------------------------------------------------ Réveil, fenêtres de l'app

/// Limite la fréquence des réveils de l'écran de l'invité déclenchés par l'interface (ouverture
/// de la fenêtre Écran, survol).
#[derive(Debug, Clone, Copy, Default)]
pub struct WakeThrottle {
    last: Option<f64>,
}

impl WakeThrottle {
    pub fn new() -> Self {
        Self::default()
    }

    /// `true` si un réveil peut partir maintenant (et l'enregistre).
    pub fn allow(&mut self, now: f64, min_interval: f64) -> bool {
        if let Some(last) = self.last {
            if now - last < min_interval {
                return false;
            }
        }
        self.last = Some(now);
        true
    }
}

/// État mémorisé d'une fenêtre de l'app masquée.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SavedWindow {
    pub id: u64,
    pub alpha: f64,
    pub ignores_mouse: bool,
}

/// Mémoire des fenêtres de l'app (Écran, liste des VM…) rendues transparentes pendant la
/// Cohérence. Toute sortie du mode (normale, abandon, erreur, déconnexion, VM arrêtée) doit les
/// rendre toutes : `restore` est idempotent, ne rend jamais une fenêtre transparente (une valeur
/// mémorisée quasi nulle vient d'une fenêtre déjà masquée) et `hide` n'écrase jamais l'état
/// mémorisé d'une fenêtre déjà masquée.
#[derive(Debug, Clone, Default)]
pub struct AppWindowHider {
    saved: Vec<SavedWindow>,
}

impl AppWindowHider {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_hiding(&self) -> bool {
        !self.saved.is_empty()
    }

    /// Mémorise les fenêtres données ; renvoie celles à masquer (pas déjà masquées).
    pub fn hide(&mut self, windows: &[SavedWindow]) -> Vec<u64> {
        let mut out = Vec::new();
        for w in windows {
            if !self.saved.iter().any(|s| s.id == w.id) {
                self.saved.push(*w);
                out.push(w.id);
            }
        }
        out
    }

    /// État à rendre à chaque fenêtre masquée ; vide la mémoire.
    pub fn restore(&mut self) -> Vec<SavedWindow> {
        std::mem::take(&mut self.saved)
            .into_iter()
            .map(|s| {
                let was_hidden = s.alpha < 0.5;
                SavedWindow {
                    id: s.id,
                    alpha: if was_hidden { 1.0 } else { s.alpha },
                    ignores_mouse: if was_hidden { false } else { s.ignores_mouse },
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(id: u64, z: u32) -> WindowInfo {
        WindowInfo {
            id,
            pid: 1,
            title: format!("w{id}"),
            rect: PixelRect {
                x: 0,
                y: 0,
                width: 100,
                height: 50,
            },
            z,
            kind: WindowKind::Normal,
            owner: 0,
            topmost: false,
            foreground: false,
            minimized: false,
            grab: Margins::default(),
            exe_path: String::new(),
            app_name: String::new(),
            app_id: String::new(),
        }
    }
    fn at(mut w: WindowInfo, x: i32, y: i32) -> WindowInfo {
        w.rect.x = x;
        w.rect.y = y;
        w
    }
    fn sized(mut w: WindowInfo, width: u32, height: u32) -> WindowInfo {
        w.rect.width = width;
        w.rect.height = height;
        w
    }
    fn kind(mut w: WindowInfo, k: WindowKind) -> WindowInfo {
        w.kind = k;
        w
    }
    fn fg(mut w: WindowInfo) -> WindowInfo {
        w.foreground = true;
        w
    }
    fn mini(mut w: WindowInfo) -> WindowInfo {
        w.minimized = true;
        w
    }
    fn grabbed(mut w: WindowInfo, left: u32, top: u32, right: u32, bottom: u32) -> WindowInfo {
        w.grab = Margins {
            left,
            top,
            right,
            bottom,
        };
        w
    }

    fn layout() -> CoherenceLayout {
        CoherenceLayout {
            screen_frame: Rect::new(0.0, 0.0, 1440.0, 900.0),
            framebuffer: Size::new(2880, 1800),
        }
    }
    fn specs(ws: &[WindowInfo]) -> Vec<WindowSpec> {
        specs_from(ws, &layout())
    }
    fn ids(v: &[WindowSpec]) -> Vec<u64> {
        v.iter().map(|s| s.id).collect()
    }
    fn px(x: i32, y: i32, width: u32, height: u32) -> PixelRect {
        PixelRect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn cadre_mac_d_une_fenetre() {
        // Fenêtre à (200,100) de 400×300 px : 100,50 pt ; y inversé (haut de l'écran = 900).
        let f = layout().mac_frame(px(200, 100, 400, 300));
        assert_eq!(f, Rect::new(100.0, 900.0 - 50.0 - 150.0, 200.0, 150.0));
        // Écran dont l'origine n'est pas (0,0).
        let l2 = CoherenceLayout {
            screen_frame: Rect::new(10.0, 20.0, 1000.0, 500.0),
            framebuffer: Size::new(1000, 500),
        };
        assert_eq!(
            l2.mac_frame(px(0, 0, 1000, 500)),
            Rect::new(10.0, 20.0, 1000.0, 500.0)
        );
    }

    #[test]
    fn point_souris() {
        let l = layout();
        assert_eq!(
            l.windows_point(Point { x: 100.0, y: 850.0 }),
            WindowsPoint { x: 200, y: 100 }
        );
        assert_eq!(
            l.windows_point(Point {
                x: -50.0,
                y: 5000.0
            }),
            WindowsPoint { x: 0, y: 0 }
        );
        assert_eq!(
            l.windows_point(Point { x: 9999.0, y: -9.0 }),
            WindowsPoint { x: 2879, y: 1799 }
        );
    }

    #[test]
    fn zone_de_travail() {
        let l = layout();
        // Barre des menus de 25 pt en haut, Dock de 60 pt en bas.
        let visible = Rect::new(0.0, 60.0, 1440.0, 900.0 - 25.0 - 60.0);
        assert_eq!(l.work_area_visible(visible), px(0, 50, 2880, 1630));
        assert_eq!(l.work_area_visible(Rect::ZERO), px(0, 0, 2880, 1800));
        assert_eq!(l.display_scale_percent(), 200);
    }

    #[test]
    fn niveaux_et_specs() {
        assert_eq!(level_for(WindowKind::Menu, false), WindowLevelKind::PopUp);
        assert_eq!(
            level_for(WindowKind::Dialog, false),
            WindowLevelKind::Normal
        );
        assert_eq!(
            level_for(WindowKind::Normal, true),
            WindowLevelKind::Floating
        );
        let s = specs(&[
            win(2, 1),
            kind(win(1, 0), WindowKind::Menu),
            mini(win(3, 2)),
            sized(win(4, 3), 0, 50),
        ]);
        assert_eq!(ids(&s), [1, 2]);
        assert!(!s[0].can_become_key() && s[1].can_become_key());
    }

    #[test]
    fn differences() {
        let a = specs(&[win(1, 0), win(2, 1), win(3, 2)]);
        // Identique : rien à faire.
        assert!(plan(&a, &a).is_empty());
        // Disparition + déplacement + apparition au sommet.
        let b = specs(&[fg(win(9, 0)), at(win(1, 1), 10, 0), win(3, 2)]);
        let p = plan(&a, &b);
        assert_eq!(ids(&p.created), [9]);
        assert_eq!(ids(&p.updated), [1]);
        assert_eq!(p.removed, [2]);
        assert_eq!(p.order_front, [9]);
        assert_eq!(p.new_foreground, Some(9));
    }

    #[test]
    fn ordre_z() {
        let a = specs(&[win(1, 0), win(2, 1), win(3, 2)]);
        // 3 passe devant : de bas en haut 2, 1, 3 → on ramène 1 puis 3 au besoin.
        let b = specs(&[win(3, 0), win(1, 1), win(2, 2)]);
        let p = plan(&a, &b);
        assert_eq!(p.order_front.last(), Some(&3));
        assert!(!p.order_front.is_empty());
        // Le dessous inchangé n'est pas touché : 3 monte seule.
        let c = specs(&[win(3, 0), win(1, 1), win(2, 2)]);
        let d = specs(&[win(1, 0), win(2, 1), win(3, 2)]);
        let q = plan(&c, &d);
        assert!(q.order_front.contains(&1));
        // Sans changement d'ordre ni de fenêtre : vide.
        assert!(plan(&a, &a).order_front.is_empty());
    }

    #[test]
    fn raccourcis_reserves() {
        assert!(reserved_by_key_code(0x0C, true, false));
        assert!(reserved_by_key_code(0x30, true, false));
        assert!(reserved_by_key_code(0x08, true, true));
        assert!(!reserved_by_key_code(0x08, true, false));
        assert!(!reserved_by_key_code(0x0C, false, false));
        // Variante par caractère : AZERTY, la touche « A » a le code de la position Q.
        assert!(!reserved_by_mac(0x0C, Some("a"), true, false));
        assert!(reserved_by_mac(0x00, Some("q"), true, false));
        assert!(reserved_by_mac(0x00, Some("Q"), true, false));
        assert!(reserved_by_mac(0x00, Some("c"), true, true));
        assert!(!reserved_by_mac(0x08, Some("c"), true, false));
        // Sans lettre latine : position ANSI.
        assert!(reserved_by_mac(0x31, Some(" "), true, false));
        assert!(reserved_by_mac(0x30, None, true, false));
    }

    // ---- Entrée dans le mode

    const T: Size = Size {
        width: 2880,
        height: 1800,
    };
    const OLD: Size = Size {
        width: 1024,
        height: 768,
    };

    fn fl(f: &mut CoherenceFlow, now: f64, frame: Size) -> Option<FlowAction> {
        f.poll(now, frame, true, false)
    }
    fn is_abort(a: Option<FlowAction>) -> bool {
        matches!(a, Some(FlowAction::Abort(_)))
    }

    #[test]
    fn entree_nominale() {
        let mut f = CoherenceFlow::new();
        f.begin(T, 0.0);
        assert_eq!(fl(&mut f, 1.0, OLD), None);
        // La taille est atteinte : on attend qu'elle soit stable avant `coherence on`.
        assert_eq!(fl(&mut f, 2.0, T), None);
        assert_eq!(fl(&mut f, 2.7, T), Some(FlowAction::SendEnable));
        assert_eq!(fl(&mut f, 3.0, T), None);
        f.agent_result(true, true, "");
        assert_eq!(fl(&mut f, 3.5, T), Some(FlowAction::Activated));
        assert_eq!(f.phase(), FlowPhase::On);
        // Battement toutes les 2 s.
        assert_eq!(fl(&mut f, 4.0, T), None);
        assert_eq!(fl(&mut f, 4.8, T), Some(FlowAction::SendEnable));
    }

    #[test]
    fn attend_le_redimensionnement_en_vol() {
        let mut f = CoherenceFlow::new();
        f.begin(T, 0.0);
        assert_eq!(f.poll(1.0, T, true, true), None);
        assert_eq!(f.poll(3.0, T, true, true), None);
        assert_eq!(fl(&mut f, 3.1, T), Some(FlowAction::SendEnable));
    }

    #[test]
    fn taille_tardive_de_la_fenetre_ecran() {
        let mut f = CoherenceFlow::new();
        f.begin(T, 0.0);
        assert_eq!(fl(&mut f, 1.0, T), None);
        // Un redimensionnement antérieur arrive juste avant l'envoi : la stabilité repart.
        assert_eq!(fl(&mut f, 1.3, OLD), None);
        assert_eq!(fl(&mut f, 1.6, T), None);
        assert_eq!(fl(&mut f, 2.0, T), None);
        assert_eq!(fl(&mut f, 2.3, T), Some(FlowAction::SendEnable));
    }

    #[test]
    fn resolution_changee_pendant_l_entree_une_reprise() {
        let mut f = CoherenceFlow::new();
        f.begin(T, 0.0);
        fl(&mut f, 1.0, T);
        assert_eq!(fl(&mut f, 1.7, T), Some(FlowAction::SendEnable));
        // Windows reprend 1024×768 : reprise une fois.
        assert_eq!(fl(&mut f, 2.0, OLD), None);
        assert_eq!(f.phase(), FlowPhase::Resizing);
        assert_eq!(fl(&mut f, 3.0, T), None);
        assert_eq!(fl(&mut f, 3.7, T), Some(FlowAction::SendEnable));
        // Deuxième changement : abandon.
        assert!(is_abort(fl(&mut f, 4.0, OLD)));
    }

    #[test]
    fn resolution_changee_en_mode_etabli_une_reprise() {
        let mut f = CoherenceFlow::new();
        f.begin(T, 0.0);
        fl(&mut f, 1.0, T);
        fl(&mut f, 1.7, T);
        f.agent_result(true, true, "");
        assert_eq!(fl(&mut f, 2.0, T), Some(FlowAction::Activated));
        assert_eq!(fl(&mut f, 2.5, OLD), None);
        assert_eq!(fl(&mut f, 5.6, OLD), None);
        assert_eq!(f.phase(), FlowPhase::Resizing);
        assert_eq!(fl(&mut f, 6.0, T), None);
        assert_eq!(fl(&mut f, 6.7, T), Some(FlowAction::SendEnable));
    }

    #[test]
    fn ecran_en_veille_reveille_et_redemande() {
        let mut f = CoherenceFlow::new();
        f.begin(T, 0.0); // premier réveil fait par l'appelant
        assert_eq!(fl(&mut f, 1.0, OLD), None);
        assert_eq!(fl(&mut f, 3.4, OLD), None);
        assert_eq!(fl(&mut f, 3.5, OLD), Some(FlowAction::Wake));
        assert_eq!(fl(&mut f, 3.6, OLD), None);
        assert_eq!(fl(&mut f, 7.0, OLD), Some(FlowAction::Wake));
        assert_eq!(fl(&mut f, 10.5, OLD), Some(FlowAction::Wake));
        assert_eq!(fl(&mut f, 12.0, OLD), None); // plus de réveil
                                                 // La résolution est finalement prise : on continue normalement.
        assert_eq!(fl(&mut f, 13.0, T), None);
        assert_eq!(fl(&mut f, 13.7, T), Some(FlowAction::SendEnable));
        // Sans fin : abandon, mais après les réveils.
        f.begin(T, 0.0);
        assert!(is_abort(fl(&mut f, 20.0, OLD)));
    }

    #[test]
    fn pas_de_reveil_quand_la_taille_est_prise() {
        let mut f = CoherenceFlow::new();
        f.begin(T, 0.0);
        assert_eq!(fl(&mut f, 4.0, T), None);
        assert_eq!(fl(&mut f, 4.7, T), Some(FlowAction::SendEnable));
    }

    #[test]
    fn reprise_reveille_de_suite() {
        let mut f = CoherenceFlow::new();
        f.begin(T, 0.0);
        fl(&mut f, 1.0, T);
        fl(&mut f, 1.7, T);
        // Windows reprend l'ancienne résolution : reprise, avec réveil immédiat.
        assert_eq!(fl(&mut f, 2.0, OLD), None);
        assert_eq!(fl(&mut f, 2.1, OLD), Some(FlowAction::Wake));
    }

    #[test]
    fn accrocs() {
        let mut f = CoherenceFlow::new();
        f.begin(T, 0.0);
        assert!(is_abort(fl(&mut f, 21.0, OLD)), "délai");
        f.begin(T, 0.0);
        assert!(is_abort(f.poll(1.0, T, false, false)), "agent");
        f.begin(T, 0.0);
        fl(&mut f, 1.0, T);
        fl(&mut f, 1.7, T);
        f.agent_result(false, false, "non");
        assert_eq!(fl(&mut f, 2.0, T), Some(FlowAction::Abort("non".into())));
        // Sans réponse de l'agent.
        f.begin(T, 0.0);
        fl(&mut f, 1.0, T);
        fl(&mut f, 1.7, T);
        assert!(is_abort(fl(&mut f, 12.5, T)), "silence");
        // Bail perdu : l'agent annonce `enabled: false` en mode établi.
        f.begin(T, 0.0);
        fl(&mut f, 1.0, T);
        fl(&mut f, 1.7, T);
        f.agent_result(true, true, "");
        fl(&mut f, 1.5, T);
        f.agent_result(true, false, "bail");
        assert!(is_abort(fl(&mut f, 2.0, T)), "bail");
        f.end();
        assert_eq!(fl(&mut f, 3.0, T), None);
    }

    // ---- Zone utile de l'écran du Mac

    fn screen() -> Rect {
        Rect::new(0.0, 0.0, 1512.0, 982.0)
    }
    fn metrics(visible: Rect, safe: f64, menu: f64, auto_hide: bool) -> ScreenMetrics {
        ScreenMetrics {
            frame: screen(),
            visible_frame: visible,
            safe_area_top: safe,
            menu_bar_height: menu,
            dock_auto_hide: auto_hide,
        }
    }

    #[test]
    fn visible_frame_normale() {
        // Barre des menus 33 pt, Dock fixe de 48 pt en bas.
        let m = metrics(Rect::new(0.0, 48.0, 1512.0, 901.0), 0.0, 0.0, false);
        assert_eq!(usable_frame(&m), Rect::new(0.0, 48.0, 1512.0, 901.0));
    }

    #[test]
    fn barre_des_menus_absente_de_visible_frame() {
        // Cas observé : visibleFrame (0, 48, 1512, 934) sans barre des menus, Dock en masquage
        // automatique. Haut = encoche/barre mesurée (33), bas = 0.
        let m = metrics(Rect::new(0.0, 48.0, 1512.0, 934.0), 32.0, 33.0, true);
        assert_eq!(usable_frame(&m), Rect::new(0.0, 0.0, 1512.0, 949.0));
        let l = CoherenceLayout {
            screen_frame: screen(),
            framebuffer: Size::new(3024, 1964),
        };
        assert_eq!(l.work_area(&m), px(0, 66, 3024, 1898));
    }

    #[test]
    fn jamais_zero_en_haut() {
        let m = metrics(screen(), 0.0, 0.0, false);
        assert_eq!(
            usable_frame(&m).max_y(),
            screen().max_y() - MINIMUM_MENU_BAR
        );
    }

    #[test]
    fn dock_fixe_sans_barre_dans_visible_frame() {
        let m = metrics(Rect::new(0.0, 48.0, 1512.0, 934.0), 0.0, 33.0, false);
        assert_eq!(usable_frame(&m), Rect::new(0.0, 48.0, 1512.0, 901.0));
    }

    #[test]
    fn dock_lateral_fixe() {
        let m = metrics(Rect::new(60.0, 0.0, 1452.0, 949.0), 0.0, 33.0, false);
        assert_eq!(usable_frame(&m), Rect::new(60.0, 0.0, 1452.0, 949.0));
        let auto = metrics(Rect::new(60.0, 0.0, 1452.0, 949.0), 0.0, 33.0, true);
        assert_eq!(usable_frame(&auto), Rect::new(0.0, 0.0, 1512.0, 949.0));
    }

    #[test]
    fn visible_frame_invalide() {
        let m = metrics(Rect::ZERO, 0.0, 33.0, false);
        assert_eq!(usable_frame(&m), Rect::new(0.0, 0.0, 1512.0, 949.0));
    }

    // ---- Souris

    fn layout2() -> CoherenceLayout {
        CoherenceLayout {
            screen_frame: screen(),
            framebuffer: Size::new(3024, 1964),
        }
    }
    fn wp(x: i32, y: i32) -> WindowsPoint {
        WindowsPoint { x, y }
    }
    fn pt(x: f64, y: f64) -> Point {
        Point { x, y }
    }
    fn step(x: i32, y: i32, buttons: u8) -> PointerStep {
        PointerStep { x, y, buttons }
    }

    #[test]
    fn coins_et_centre() {
        let l = layout2();
        // Origine Mac en bas à gauche, Windows en haut à gauche.
        assert_eq!(l.windows_point(pt(0.0, 982.0)), wp(0, 0));
        assert_eq!(l.windows_point(pt(756.0, 491.0)), wp(1512, 982));
        assert_eq!(l.windows_point(pt(1511.9, 0.1)), wp(3023, 1963));
        assert_eq!(l.windows_point(pt(2000.0, -50.0)), wp(3023, 1963));
    }

    #[test]
    fn pointeur_sous_la_barre_des_menus() {
        let l = layout2();
        // La barre des menus (33 pt) fait partie de l'écran Windows : y = 982 - 16 → pixel 32.
        assert_eq!(l.windows_point(pt(10.0, 966.0)).y, 32);
        // Même point dans une fenêtre Windows placée à y = 66 (sous la barre des menus).
        let f = l.mac_frame(px(0, 66, 100, 100));
        assert_eq!(f.max_y(), 949.0);
        assert_eq!(l.windows_point(pt(0.0, f.max_y())), wp(0, 66));
    }

    #[test]
    fn appui_precede_d_une_position() {
        let mut seq = PointerSequencer::new();
        // Appui : position (boutons inchangés) puis appui, à la même position.
        assert_eq!(seq.press(1, 10, 20), [step(10, 20, 0), step(10, 20, 1)]);
        // Relâchement à une autre position : déplacement bouton maintenu, puis relâchement.
        assert_eq!(seq.release(1, 12, 21), [step(12, 21, 1), step(12, 21, 0)]);
        assert_eq!(seq.buttons(), 0);
    }

    #[test]
    fn double_clic_ordonne() {
        let mut seq = PointerSequencer::new();
        let mut all = Vec::new();
        for _ in 0..2 {
            all.extend(seq.press(1, 5, 5));
            all.extend(seq.release(1, 5, 5));
        }
        let buttons: Vec<u8> = all.iter().map(|s| s.buttons).collect();
        assert_eq!(buttons, [0, 1, 1, 0, 0, 1, 1, 0]);
        assert!(all.iter().all(|s| s.x == 5 && s.y == 5));
    }

    #[test]
    fn relachement_perdu_corrige() {
        let mut seq = PointerSequencer::new();
        seq.press(1, 1, 1);
        // Déplacement sans bouton alors qu'on en croit un enfoncé : relâché explicitement.
        assert_eq!(seq.mov(9, 9, false), [step(9, 9, 0)]);
        assert_eq!(seq.buttons(), 0);
        // Appui reçu alors que le bouton est déjà enfoncé : relâchement, position, appui.
        seq.press(1, 2, 2);
        let again: Vec<u8> = seq.press(1, 3, 3).iter().map(|s| s.buttons).collect();
        assert_eq!(again, [0, 0, 1]);
        // Glisser : le bouton reste enfoncé.
        assert_eq!(seq.mov(4, 4, true), [step(4, 4, 1)]);
        assert_eq!(seq.release_all(4, 4), [step(4, 4, 0)]);
        assert!(seq.release_all(4, 4).is_empty());
        // Relâchement sans appui : simple position.
        assert_eq!(seq.release(4, 7, 7), [step(7, 7, 0)]);
    }

    #[test]
    fn listes_dans_le_desordre_ecartees() {
        let mut gate = WindowsSeqGate::new();
        let r: Vec<bool> = [1, 3, 2, 3, 4].iter().map(|s| gate.accept(*s)).collect();
        assert_eq!(r, [true, true, false, false, true]);
    }

    #[test]
    fn fenetres_fantomes_purgees() {
        let wanted = specs(&[win(1, 0), win(3, 1)]);
        assert_eq!(ghosts(&[3, 2, 1, 9], &wanted), [2, 9]);
        assert!(ghosts(&[1], &wanted).is_empty());
    }

    #[test]
    fn changement_de_cadre_ne_recree_pas() {
        let a = specs(&[win(1, 0), win(2, 1)]);
        let b = specs(&[win(2, 0), at(win(1, 1), 40, 10)]);
        let p = plan(&a, &b);
        assert!(p.created.is_empty());
        assert!(p.removed.is_empty());
        assert_eq!(ids(&p.updated), [1]);
    }

    /// Glisser une fenêtre Windows de 125 pt vers le haut : la fenêtre Mac qui la reflète suit
    /// (cadre mis à jour en retard, et même dans le mauvais sens). Les points envoyés doivent
    /// suivre la souris, jamais le cadre.
    #[test]
    fn glisser_sans_derive_malgre_le_cadre_mouvant() {
        let l = layout2();
        let mut sent = Vec::new();
        // La souris monte de y = 817 à 942 (Mac, y vers le haut) = Quartz 165 -> 40.
        for step in 0..=25 {
            let quartz_y = 165.0 - f64::from(step) * 5.0;
            let mac = mac_point_from_quartz(pt(750.0, quartz_y), 982.0);
            sent.push(l.windows_point(mac));
        }
        assert_eq!(sent[0], wp(1500, 330));
        assert_eq!(*sent.last().unwrap(), wp(1500, 80));
        for w in sent.windows(2) {
            assert_eq!(w[1].x, w[0].x);
            assert_eq!(w[1].y, w[0].y - 10); // 5 pt = 10 px vers le haut, à chaque pas
        }
    }

    #[test]
    fn conversion_quartz() {
        assert_eq!(mac_point_from_quartz(pt(10.0, 0.0), 982.0), pt(10.0, 982.0));
    }

    // ---- Bordures de saisie

    const INS: GrabInsets = GrabInsets {
        left: 4.0,
        top: 0.0,
        right: 4.0,
        bottom: 4.0,
    };

    #[test]
    fn cadre_elargi_et_marges() {
        // 200 % : 8 px Windows = 4 pt.
        let (frame, insets) = layout().mac_frame_grab(
            px(200, 100, 400, 300),
            Margins {
                left: 8,
                top: 0,
                right: 8,
                bottom: 8,
            },
        );
        assert_eq!(insets, INS);
        assert_eq!(
            frame,
            Rect::new(96.0, 900.0 - 50.0 - 150.0 - 4.0, 208.0, 154.0)
        );
        assert_eq!(
            insets.visible_in(Rect::new(0.0, 0.0, frame.width, frame.height)),
            Rect::new(4.0, 4.0, 200.0, 150.0)
        );
        // Sans marge : cadre inchangé.
        let (f0, i0) = layout().mac_frame_grab(px(200, 100, 400, 300), Margins::default());
        assert!(i0.is_zero() && f0 == Rect::new(100.0, 700.0, 200.0, 150.0));
    }

    #[test]
    fn specs_portent_les_marges() {
        let s = specs(&[
            grabbed(sized(at(win(1, 0), 200, 100), 400, 300), 8, 0, 8, 8),
            grabbed(kind(win(2, 1), WindowKind::Menu), 8, 0, 8, 8),
            grabbed(mini(win(3, 2)), 8, 0, 8, 8),
        ]);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].insets, INS);
        // Un menu n'a jamais de marge, même si l'agent en annonçait.
        assert!(s[1].insets.is_zero());
        // Marge aberrante plafonnée (48 px = 24 pt).
        let big = specs(&[grabbed(win(4, 0), 900, 0, 0, 0)]);
        assert_eq!(big[0].insets.left, 24.0);
    }

    fn spec(id: u64, insets: GrabInsets) -> WindowSpec {
        WindowSpec {
            id,
            title: "a".into(),
            frame: Rect::new(0.0, 0.0, 10.0, 10.0),
            level: WindowLevelKind::Normal,
            z: 0,
            kind: WindowKind::Normal,
            foreground: false,
            insets,
        }
    }

    #[test]
    fn changement_de_marge_met_a_jour() {
        let a = spec(1, GrabInsets::default());
        let b = spec(1, INS);
        assert_eq!(plan(&[a], std::slice::from_ref(&b)).updated.len(), 1);
        assert!(plan(std::slice::from_ref(&b), std::slice::from_ref(&b)).is_empty());
    }

    #[test]
    fn zones_de_curseur() {
        let b = Rect::new(0.0, 0.0, 208.0, 154.0);
        let kind_at = |x: f64, y: f64| cursor_kind(pt(x, y), b, INS);
        use ResizeCursorKind::*;
        assert!(cursor_rects(b, GrabInsets::default(), 3.0, 12.0).is_empty());
        assert_eq!(kind_at(1.0, 80.0), Some(Horizontal));
        assert_eq!(kind_at(207.0, 80.0), Some(Horizontal));
        assert_eq!(kind_at(100.0, 1.0), Some(Vertical));
        assert_eq!(kind_at(100.0, 152.0), Some(Vertical));
        // Coins : haut-gauche et bas-droit ↖↘, haut-droit et bas-gauche ↗↙.
        assert_eq!(kind_at(2.0, 152.0), Some(DiagonalNwse));
        assert_eq!(kind_at(206.0, 2.0), Some(DiagonalNwse));
        assert_eq!(kind_at(206.0, 152.0), Some(DiagonalNesw));
        assert_eq!(kind_at(2.0, 2.0), Some(DiagonalNesw));
        // Centre de la fenêtre : pas une poignée.
        assert_eq!(kind_at(100.0, 80.0), None);
        // Les zones ne se recouvrent pas.
        let z = cursor_rects(b, INS, 3.0, 12.0);
        for i in 0..z.len() {
            for j in (i + 1)..z.len() {
                if let Some(o) = z[i].0.intersection(&z[j].0) {
                    assert!(o.width * o.height == 0.0);
                }
            }
        }
    }

    #[test]
    fn limite_de_frequence_du_reveil() {
        let mut t = WakeThrottle::new();
        let a = t.allow(100.0, 10.0);
        let b = t.allow(105.0, 10.0);
        let c = t.allow(110.0, 10.0);
        assert!(a && !b && c);
    }

    fn sw(id: u64, alpha: f64, ignores_mouse: bool) -> SavedWindow {
        SavedWindow {
            id,
            alpha,
            ignores_mouse,
        }
    }

    #[test]
    fn fenetres_de_l_app() {
        let mut h = AppWindowHider::new();
        let first = h.hide(&[sw(1, 1.0, false), sw(2, 0.9, true)]);
        // Un second masquage ne mémorise pas l'état « déjà masqué ».
        let second = h.hide(&[sw(1, 0.0, true), sw(3, 1.0, false)]);
        assert_eq!(first, [1, 2]);
        assert_eq!(second, [3]);
        let r = h.restore();
        assert_eq!(r.iter().map(|s| s.id).collect::<Vec<_>>(), [1, 2, 3]);
        assert!(r[0].alpha == 1.0 && !r[0].ignores_mouse);
        assert!(r[1].alpha == 0.9 && r[1].ignores_mouse);
        assert!(!h.is_hiding());
        assert!(h.restore().is_empty());
    }

    #[test]
    fn fenetre_deja_transparente_retrouve_sa_visibilite() {
        let mut h = AppWindowHider::new();
        // Reste d'une entrée avortée : fenêtre déjà à alpha 0 et sans souris.
        h.hide(&[sw(1, 0.0, true)]);
        let r = h.restore();
        assert!(r[0].alpha == 1.0 && !r[0].ignores_mouse);
    }

    #[test]
    fn glisser_hors_cadre_transmis_sans_doublons() {
        let mut d = DragRelay::new();
        d.press(1);
        assert!(d.is_active());
        // Dans la fenêtre : la vue et le moniteur livrent le même événement, un seul passe.
        assert!(d.accept_drag(1.0));
        assert!(!d.accept_drag(1.0));
        // Hors cadre (moniteur seul) : transmis, y compris plusieurs pas.
        assert!(d.accept_drag(1.3));
        assert!(d.accept_drag(1.6));
        // Relâchement hors cadre transmis une fois, le glisser s'achève.
        assert!(d.accept_release(1, 2.0));
        assert!(!d.accept_release(1, 2.0));
        assert!(!d.is_active());
    }

    #[test]
    fn glisser_relache_manque_corrige() {
        let mut d = DragRelay::new();
        d.press(1);
        d.press(4);
        assert_eq!(d.lost(1 | 4), 0);
        // Le système ne voit plus que le bouton droit : le gauche est à relâcher chez l'invité.
        assert_eq!(d.lost(4), 1);
        assert!(d.is_active());
        assert_eq!(d.lost(0), 4);
        assert!(!d.is_active());
        d.press(2);
        d.reset();
        assert!(!d.is_active());
    }

    #[test]
    fn tailles_de_resolution_dans_les_messages() {
        let mut f = CoherenceFlow::new();
        f.begin(T, 0.0);
        let Some(FlowAction::Abort(m)) = fl(&mut f, 21.0, OLD) else {
            panic!("abandon attendu");
        };
        assert_eq!(
            m,
            "Windows n'a pas pris la résolution 2880×1800 (en vigueur : 1024×768)"
        );
    }

    #[test]
    fn relancer_retire_le_refus_et_reessaie() {
        use super::super::resize::{FrameState, ResizeAction, ResizePlanner};
        let mut p = ResizePlanner::new(None, false, None);
        // Sous la limite de surface du pilote 2D (sinon le refus déclenche l'essai réduit).
        let target = Size::new(2400, 1500);
        let frame = FrameState {
            size: Size::new(1024, 768),
            resize_count: 1,
        };
        p.want(target, 0.0);
        let a1 = p.poll(1.0, frame, false);
        // Pas de réponse : refus.
        let a2 = p.poll(5.0, frame, false);
        let a3 = p.poll(9.0, frame, false);
        p.retry_rejected(10.0);
        let a4 = p.poll(10.1, frame, false); // anti-rebond
        let a5 = p.poll(10.4, frame, false);
        assert!(a1 == Some(ResizeAction::SendVirtio(target)) && a2.is_none());
        assert!(a3.is_none() && a4.is_none());
        assert_eq!(a5, Some(ResizeAction::SendVirtio(target)));
    }
}
