//! Règles du mode Cohérence, du redimensionnement, des groupes d'applications, des transferts de
//! fichiers et de la capture, descendues de Swift (étape 19h, lot 3). La logique est dans
//! `fv_core::logic` ; ici, seulement les enregistrements UniFFI, leurs conversions et les objets
//! qui portent un état (un `Mutex` par objet : l'app les appelle depuis le thread principal et
//! depuis des tâches).

use std::collections::BTreeSet;
use std::sync::Mutex;

use fv_core::logic::app_groups as ag;
use fv_core::logic::capture as cp;
use fv_core::logic::coherence as co;
use fv_core::logic::file_transfer as ft;
use fv_core::logic::resize as rz;

use crate::agent::{PixelMargins, PixelRect, WinInfo, WinKind};
use crate::display::{DisplaySize, FrameSize};

// ------------------------------------------------------------------ conversions de base

fn core_size(s: DisplaySize) -> rz::Size {
    rz::Size::new(s.width, s.height)
}
fn ffi_size(s: rz::Size) -> DisplaySize {
    DisplaySize {
        width: s.width,
        height: s.height,
    }
}
fn core_rect(r: PixelRect) -> fv_core::agent::Rect {
    fv_core::agent::Rect {
        x: r.x,
        y: r.y,
        width: r.width,
        height: r.height,
    }
}
fn ffi_rect(r: fv_core::agent::Rect) -> PixelRect {
    PixelRect {
        x: r.x,
        y: r.y,
        width: r.width,
        height: r.height,
    }
}
fn core_margins(m: PixelMargins) -> fv_agent_proto::Margins {
    fv_agent_proto::Margins {
        left: m.left,
        top: m.top,
        right: m.right,
        bottom: m.bottom,
    }
}
fn core_kind(k: WinKind) -> fv_core::agent::WindowKind {
    use fv_core::agent::WindowKind as K;
    match k {
        WinKind::Normal => K::Normal,
        WinKind::Popup => K::Popup,
        WinKind::Menu => K::Menu,
        WinKind::Tooltip => K::Tooltip,
        WinKind::Dialog => K::Dialog,
    }
}
fn ffi_kind(k: fv_core::agent::WindowKind) -> WinKind {
    use fv_core::agent::WindowKind as K;
    match k {
        K::Normal => WinKind::Normal,
        K::Popup => WinKind::Popup,
        K::Menu => WinKind::Menu,
        K::Tooltip => WinKind::Tooltip,
        K::Dialog => WinKind::Dialog,
    }
}
fn core_window(w: WinInfo) -> fv_core::agent::WindowInfo {
    fv_core::agent::WindowInfo {
        id: w.id,
        pid: w.pid,
        title: w.title,
        rect: core_rect(w.rect),
        z: w.z,
        kind: core_kind(w.kind),
        owner: w.owner,
        topmost: w.topmost,
        foreground: w.foreground,
        minimized: w.minimized,
        grab: core_margins(w.grab),
        exe_path: w.exe_path,
        app_name: w.app_name,
        app_id: w.app_id,
    }
}

// ------------------------------------------------------------------ géométrie (Cohérence)

/// Rectangle en points du Mac (origine en bas à gauche, comme `CGRect`).
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct MacRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Point en points du Mac.
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct MacPoint {
    pub x: f64,
    pub y: f64,
}

/// Point en pixels de l'écran de Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct WinPoint {
    pub x: i32,
    pub y: i32,
}

/// Marges invisibles de redimensionnement, en points du Mac.
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct GrabInsetsInfo {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

/// Mesures d'un écran du Mac pour calculer la zone de travail de Windows.
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct ScreenMetricsInfo {
    pub frame: MacRect,
    pub visible_frame: MacRect,
    pub safe_area_top: f64,
    pub menu_bar_height: f64,
    pub dock_auto_hide: bool,
}

/// Correspondance entre l'écran du Mac et le framebuffer de Windows.
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct LayoutInfo {
    pub screen_frame: MacRect,
    pub framebuffer: DisplaySize,
}

/// Cadre d'une fenêtre Windows côté Mac, avec ses marges de redimensionnement.
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct MacFrameGrab {
    pub frame: MacRect,
    pub insets: GrabInsetsInfo,
}

impl From<co::Rect> for MacRect {
    fn from(r: co::Rect) -> Self {
        Self {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
        }
    }
}
impl From<MacRect> for co::Rect {
    fn from(r: MacRect) -> Self {
        co::Rect::new(r.x, r.y, r.width, r.height)
    }
}
impl From<co::Point> for MacPoint {
    fn from(p: co::Point) -> Self {
        Self { x: p.x, y: p.y }
    }
}
impl From<MacPoint> for co::Point {
    fn from(p: MacPoint) -> Self {
        Self { x: p.x, y: p.y }
    }
}
impl From<co::GrabInsets> for GrabInsetsInfo {
    fn from(i: co::GrabInsets) -> Self {
        Self {
            left: i.left,
            top: i.top,
            right: i.right,
            bottom: i.bottom,
        }
    }
}
impl From<GrabInsetsInfo> for co::GrabInsets {
    fn from(i: GrabInsetsInfo) -> Self {
        Self {
            left: i.left,
            top: i.top,
            right: i.right,
            bottom: i.bottom,
        }
    }
}
impl From<ScreenMetricsInfo> for co::ScreenMetrics {
    fn from(m: ScreenMetricsInfo) -> Self {
        Self {
            frame: m.frame.into(),
            visible_frame: m.visible_frame.into(),
            safe_area_top: m.safe_area_top,
            menu_bar_height: m.menu_bar_height,
            dock_auto_hide: m.dock_auto_hide,
        }
    }
}
impl From<LayoutInfo> for co::CoherenceLayout {
    fn from(l: LayoutInfo) -> Self {
        Self {
            screen_frame: l.screen_frame.into(),
            framebuffer: core_size(l.framebuffer),
        }
    }
}

/// Le calque est-il utilisable (écran et framebuffer non vides) ?
#[uniffi::export]
pub fn layout_is_valid(layout: LayoutInfo) -> bool {
    co::CoherenceLayout::from(layout).is_valid()
}

/// Rapport framebuffer / écran (points) : `(horizontal, vertical)`.
#[uniffi::export]
pub fn layout_scale(layout: LayoutInfo) -> MacPoint {
    let l = co::CoherenceLayout::from(layout);
    MacPoint {
        x: l.scale_x(),
        y: l.scale_y(),
    }
}

/// Cadre Mac d'une fenêtre Windows.
#[uniffi::export]
pub fn layout_mac_frame(layout: LayoutInfo, rect: PixelRect) -> MacRect {
    co::CoherenceLayout::from(layout)
        .mac_frame(core_rect(rect))
        .into()
}

/// Cadre Mac d'une fenêtre Windows étendu à ses bordures de redimensionnement.
#[uniffi::export]
pub fn layout_mac_frame_grab(
    layout: LayoutInfo,
    rect: PixelRect,
    grab: PixelMargins,
) -> MacFrameGrab {
    let (frame, insets) =
        co::CoherenceLayout::from(layout).mac_frame_grab(core_rect(rect), core_margins(grab));
    MacFrameGrab {
        frame: frame.into(),
        insets: insets.into(),
    }
}

/// Point de l'écran de Windows sous un point du Mac.
#[uniffi::export]
pub fn layout_windows_point(layout: LayoutInfo, point: MacPoint) -> WinPoint {
    let p = co::CoherenceLayout::from(layout).windows_point(point.into());
    WinPoint { x: p.x, y: p.y }
}

/// Zone de travail de Windows pour un écran du Mac.
#[uniffi::export]
pub fn layout_work_area(layout: LayoutInfo, metrics: ScreenMetricsInfo) -> PixelRect {
    ffi_rect(co::CoherenceLayout::from(layout).work_area(&metrics.into()))
}

/// Facteur d'affichage (pour cent) à demander à Windows.
#[uniffi::export]
pub fn layout_scale_percent(layout: LayoutInfo) -> u32 {
    co::CoherenceLayout::from(layout).display_scale_percent()
}

/// Origine du framebuffer dans une fenêtre du Mac.
#[uniffi::export]
pub fn layout_framebuffer_origin(layout: LayoutInfo, window_frame: MacRect) -> MacPoint {
    co::CoherenceLayout::from(layout)
        .framebuffer_origin(window_frame.into())
        .into()
}

/// Point du Mac correspondant à un point en coordonnées Quartz (origine en haut à gauche).
#[uniffi::export]
pub fn mac_point_from_quartz(point: MacPoint, primary_height: f64) -> MacPoint {
    co::mac_point_from_quartz(point.into(), primary_height).into()
}

// ------------------------------------------------------------------ fenêtres, plan, raccourcis

/// Niveau d'une fenêtre relais côté Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum WindowLevel {
    Normal,
    Floating,
    PopUp,
}

/// Fenêtre Windows à montrer côté Mac.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct WindowSpecInfo {
    pub id: u64,
    pub title: String,
    pub frame: MacRect,
    pub level: WindowLevel,
    pub z: u32,
    pub kind: WinKind,
    pub foreground: bool,
    pub insets: GrabInsetsInfo,
    /// Les menus et les info-bulles ne prennent jamais le focus.
    pub can_become_key: bool,
    /// Les info-bulles laissent passer la souris.
    pub ignores_mouse: bool,
}

/// Différences entre deux listes de fenêtres.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct CoherencePlanInfo {
    pub created: Vec<WindowSpecInfo>,
    pub updated: Vec<WindowSpecInfo>,
    pub removed: Vec<u64>,
    pub order_front: Vec<u64>,
    pub new_foreground: Option<u64>,
}

impl From<co::WindowSpec> for WindowSpecInfo {
    fn from(s: co::WindowSpec) -> Self {
        Self {
            can_become_key: s.can_become_key(),
            ignores_mouse: s.ignores_mouse(),
            id: s.id,
            title: s.title,
            frame: s.frame.into(),
            level: match s.level {
                co::WindowLevelKind::Normal => WindowLevel::Normal,
                co::WindowLevelKind::Floating => WindowLevel::Floating,
                co::WindowLevelKind::PopUp => WindowLevel::PopUp,
            },
            z: s.z,
            kind: ffi_kind(s.kind),
            foreground: s.foreground,
            insets: s.insets.into(),
        }
    }
}
impl From<WindowSpecInfo> for co::WindowSpec {
    fn from(s: WindowSpecInfo) -> Self {
        Self {
            id: s.id,
            title: s.title,
            frame: s.frame.into(),
            level: match s.level {
                WindowLevel::Normal => co::WindowLevelKind::Normal,
                WindowLevel::Floating => co::WindowLevelKind::Floating,
                WindowLevel::PopUp => co::WindowLevelKind::PopUp,
            },
            z: s.z,
            kind: core_kind(s.kind),
            foreground: s.foreground,
            insets: s.insets.into(),
        }
    }
}

/// Fenêtres à montrer côté Mac pour la liste de Windows.
#[uniffi::export]
pub fn coherence_specs(windows: Vec<WinInfo>, layout: LayoutInfo) -> Vec<WindowSpecInfo> {
    let list: Vec<_> = windows.into_iter().map(core_window).collect();
    co::specs_from(&list, &layout.into())
        .into_iter()
        .map(Into::into)
        .collect()
}

/// Ce qu'il faut créer, mettre à jour, retirer et ramener devant pour passer de `old` à `new`.
#[uniffi::export]
pub fn coherence_plan(old: Vec<WindowSpecInfo>, new: Vec<WindowSpecInfo>) -> CoherencePlanInfo {
    let old: Vec<co::WindowSpec> = old.into_iter().map(Into::into).collect();
    let new: Vec<co::WindowSpec> = new.into_iter().map(Into::into).collect();
    let p = co::plan(&old, &new);
    CoherencePlanInfo {
        created: p.created.into_iter().map(Into::into).collect(),
        updated: p.updated.into_iter().map(Into::into).collect(),
        removed: p.removed,
        order_front: p.order_front,
        new_foreground: p.new_foreground,
    }
}

/// Fenêtres Mac ouvertes qui ne correspondent plus à aucune fenêtre voulue (triées).
#[uniffi::export]
pub fn coherence_ghosts(open: Vec<u64>, wanted: Vec<WindowSpecInfo>) -> Vec<u64> {
    let wanted: Vec<co::WindowSpec> = wanted.into_iter().map(Into::into).collect();
    co::ghosts(&open, &wanted)
}

/// Ce raccourci est-il réservé à macOS (il ne doit pas partir vers Windows) ?
#[uniffi::export]
pub fn shortcut_reserved_by_mac(
    key_code: u16,
    characters: Option<String>,
    command: bool,
    control: bool,
) -> bool {
    co::reserved_by_mac(key_code, characters.as_deref(), command, control)
}

/// Les marges sont-elles toutes nulles (fenêtre sans bordure de redimensionnement) ?
#[uniffi::export]
pub fn grab_insets_is_zero(insets: GrabInsetsInfo) -> bool {
    co::GrabInsets::from(insets).is_zero()
}

/// Partie visible d'une fenêtre dont `bounds` inclut ses marges de redimensionnement.
#[uniffi::export]
pub fn grab_visible_in(insets: GrabInsetsInfo, bounds: MacRect) -> MacRect {
    co::GrabInsets::from(insets)
        .visible_in(bounds.into())
        .into()
}

/// Sens du curseur de redimensionnement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ResizeCursorKind {
    Horizontal,
    Vertical,
    DiagonalNwse,
    DiagonalNesw,
}

impl From<co::ResizeCursorKind> for ResizeCursorKind {
    fn from(k: co::ResizeCursorKind) -> Self {
        match k {
            co::ResizeCursorKind::Horizontal => Self::Horizontal,
            co::ResizeCursorKind::Vertical => Self::Vertical,
            co::ResizeCursorKind::DiagonalNwse => Self::DiagonalNwse,
            co::ResizeCursorKind::DiagonalNesw => Self::DiagonalNesw,
        }
    }
}

/// Une zone de la fenêtre où le curseur devient une poignée de redimensionnement.
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct CursorZone {
    pub rect: MacRect,
    pub kind: ResizeCursorKind,
}

/// Zones de curseur d'une fenêtre (bordures de `insets` plus 3 points à l'intérieur, coins de 12).
#[uniffi::export]
pub fn grab_cursor_zones(bounds: MacRect, insets: GrabInsetsInfo) -> Vec<CursorZone> {
    co::cursor_rects(bounds.into(), insets.into(), 3.0, 12.0)
        .into_iter()
        .map(|(r, k)| CursorZone {
            rect: r.into(),
            kind: k.into(),
        })
        .collect()
}

/// Sens du curseur au point donné, s'il est sur une poignée.
#[uniffi::export]
pub fn grab_cursor_kind(
    point: MacPoint,
    bounds: MacRect,
    insets: GrabInsetsInfo,
) -> Option<ResizeCursorKind> {
    co::cursor_kind(point.into(), bounds.into(), insets.into()).map(Into::into)
}

// ------------------------------------------------------------------ déroulement du mode

/// Étape du mode Cohérence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FlowPhaseInfo {
    Off,
    Resizing,
    Enabling,
    On,
}

/// Ce que l'app doit faire après un `poll`.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FlowActionInfo {
    SendEnable,
    Wake,
    Activated,
    Abort { message: String },
}

/// Constantes du déroulement (durée du bail, battement…).
#[uniffi::export]
pub fn coherence_lease_ms() -> u32 {
    co::LEASE_MS
}

/// Déroulement de l'activation du mode Cohérence.
#[derive(uniffi::Object)]
pub struct CoherenceFlow {
    inner: Mutex<co::CoherenceFlow>,
}

#[uniffi::export]
impl CoherenceFlow {
    #[uniffi::constructor]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(co::CoherenceFlow::new()),
        }
    }
    pub fn phase(&self) -> FlowPhaseInfo {
        match self.inner.lock().unwrap().phase() {
            co::FlowPhase::Off => FlowPhaseInfo::Off,
            co::FlowPhase::Resizing => FlowPhaseInfo::Resizing,
            co::FlowPhase::Enabling => FlowPhaseInfo::Enabling,
            co::FlowPhase::On => FlowPhaseInfo::On,
        }
    }
    pub fn target(&self) -> DisplaySize {
        ffi_size(self.inner.lock().unwrap().target())
    }
    pub fn is_active(&self) -> bool {
        self.inner.lock().unwrap().is_active()
    }
    pub fn begin(&self, target: DisplaySize, now: f64) {
        self.inner.lock().unwrap().begin(core_size(target), now);
    }
    pub fn retarget(&self, new_target: DisplaySize, now: f64) {
        self.inner
            .lock()
            .unwrap()
            .retarget(core_size(new_target), now);
    }
    pub fn agent_result(&self, ok: bool, enabled: bool, message: String) {
        self.inner
            .lock()
            .unwrap()
            .agent_result(ok, enabled, &message);
    }
    pub fn end(&self) {
        self.inner.lock().unwrap().end();
    }
    pub fn poll(
        &self,
        now: f64,
        frame: DisplaySize,
        agent_connected: bool,
        resizer_busy: bool,
    ) -> Option<FlowActionInfo> {
        self.inner
            .lock()
            .unwrap()
            .poll(now, core_size(frame), agent_connected, resizer_busy)
            .map(|a| match a {
                co::FlowAction::SendEnable => FlowActionInfo::SendEnable,
                co::FlowAction::Wake => FlowActionInfo::Wake,
                co::FlowAction::Activated => FlowActionInfo::Activated,
                co::FlowAction::Abort(m) => FlowActionInfo::Abort {
                    message: fv_i18n::tr(m),
                },
            })
    }
}

impl Default for CoherenceFlow {
    fn default() -> Self {
        Self::new()
    }
}

// ------------------------------------------------------------------ souris

/// Un évènement souris à envoyer à Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct PointerStepInfo {
    pub x: i32,
    pub y: i32,
    pub buttons: u8,
}

fn steps(v: Vec<co::PointerStep>) -> Vec<PointerStepInfo> {
    v.into_iter()
        .map(|s| PointerStepInfo {
            x: s.x,
            y: s.y,
            buttons: s.buttons,
        })
        .collect()
}

/// Suite d'évènements souris cohérente (un déplacement ne perd jamais l'état des boutons).
#[derive(uniffi::Object)]
pub struct PointerSequencer {
    inner: Mutex<co::PointerSequencer>,
}

#[uniffi::export]
impl PointerSequencer {
    #[uniffi::constructor]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(co::PointerSequencer::new()),
        }
    }
    pub fn buttons(&self) -> u8 {
        self.inner.lock().unwrap().buttons()
    }
    pub fn move_to(&self, x: i32, y: i32, dragged: bool) -> Vec<PointerStepInfo> {
        steps(self.inner.lock().unwrap().mov(x, y, dragged))
    }
    pub fn press(&self, bit: u8, x: i32, y: i32) -> Vec<PointerStepInfo> {
        steps(self.inner.lock().unwrap().press(bit, x, y))
    }
    pub fn release(&self, bit: u8, x: i32, y: i32) -> Vec<PointerStepInfo> {
        steps(self.inner.lock().unwrap().release(bit, x, y))
    }
    pub fn release_all(&self, x: i32, y: i32) -> Vec<PointerStepInfo> {
        steps(self.inner.lock().unwrap().release_all(x, y))
    }
}

impl Default for PointerSequencer {
    fn default() -> Self {
        Self::new()
    }
}

/// Relais d'un glisser démarré dans une fenêtre Mac jusqu'au relâchement.
#[derive(uniffi::Object)]
pub struct DragRelay {
    inner: Mutex<co::DragRelay>,
}

#[uniffi::export]
impl DragRelay {
    #[uniffi::constructor]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(co::DragRelay::new()),
        }
    }
    pub fn held(&self) -> u8 {
        self.inner.lock().unwrap().held()
    }
    pub fn is_active(&self) -> bool {
        self.inner.lock().unwrap().is_active()
    }
    pub fn press(&self, bit: u8) {
        self.inner.lock().unwrap().press(bit);
    }
    pub fn accept_drag(&self, stamp: f64) -> bool {
        self.inner.lock().unwrap().accept_drag(stamp)
    }
    pub fn accept_release(&self, bit: u8, stamp: f64) -> bool {
        self.inner.lock().unwrap().accept_release(bit, stamp)
    }
    pub fn lost(&self, pressed: u8) -> u8 {
        self.inner.lock().unwrap().lost(pressed)
    }
    pub fn reset(&self) {
        self.inner.lock().unwrap().reset();
    }
}

impl Default for DragRelay {
    fn default() -> Self {
        Self::new()
    }
}

/// Écarte les listes de fenêtres arrivées dans le désordre.
#[derive(uniffi::Object)]
pub struct WindowsSeqGate {
    inner: Mutex<co::WindowsSeqGate>,
}

#[uniffi::export]
impl WindowsSeqGate {
    #[uniffi::constructor]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(co::WindowsSeqGate::new()),
        }
    }
    pub fn accept(&self, seq: u64) -> bool {
        self.inner.lock().unwrap().accept(seq)
    }
}

impl Default for WindowsSeqGate {
    fn default() -> Self {
        Self::new()
    }
}

/// Limite la fréquence des réveils de l'écran de Windows.
#[derive(uniffi::Object)]
pub struct WakeThrottle {
    inner: Mutex<co::WakeThrottle>,
}

#[uniffi::export]
impl WakeThrottle {
    #[uniffi::constructor]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(co::WakeThrottle::new()),
        }
    }
    pub fn allow(&self, now: f64, min_interval: f64) -> bool {
        self.inner.lock().unwrap().allow(now, min_interval)
    }
}

impl Default for WakeThrottle {
    fn default() -> Self {
        Self::new()
    }
}

/// Une fenêtre Mac masquée pour l'instant : son opacité et son état d'ignorance de la souris.
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct SavedWindowInfo {
    pub id: u64,
    pub alpha: f64,
    pub ignores_mouse: bool,
}

/// Masque les fenêtres d'une application le temps d'une capture et les remet ensuite.
#[derive(uniffi::Object)]
pub struct AppWindowHider {
    inner: Mutex<co::AppWindowHider>,
}

#[uniffi::export]
impl AppWindowHider {
    #[uniffi::constructor]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(co::AppWindowHider::new()),
        }
    }
    pub fn is_hiding(&self) -> bool {
        self.inner.lock().unwrap().is_hiding()
    }
    /// Renvoie les identifiants à masquer (vide si déjà masquées).
    pub fn hide(&self, windows: Vec<SavedWindowInfo>) -> Vec<u64> {
        let list: Vec<co::SavedWindow> = windows
            .into_iter()
            .map(|w| co::SavedWindow {
                id: w.id,
                alpha: w.alpha,
                ignores_mouse: w.ignores_mouse,
            })
            .collect();
        self.inner.lock().unwrap().hide(&list)
    }
    pub fn restore(&self) -> Vec<SavedWindowInfo> {
        self.inner
            .lock()
            .unwrap()
            .restore()
            .into_iter()
            .map(|w| SavedWindowInfo {
                id: w.id,
                alpha: w.alpha,
                ignores_mouse: w.ignores_mouse,
            })
            .collect()
    }
}

impl Default for AppWindowHider {
    fn default() -> Self {
        Self::new()
    }
}

// ------------------------------------------------------------------ redimensionnement

/// Chemin utilisé pour changer la résolution de l'invité.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ResizePathKind {
    Virtio,
    Agent,
}

impl From<ResizePathKind> for rz::ResizePath {
    fn from(p: ResizePathKind) -> Self {
        match p {
            ResizePathKind::Virtio => Self::Virtio,
            ResizePathKind::Agent => Self::Agent,
        }
    }
}
impl From<rz::ResizePath> for ResizePathKind {
    fn from(p: rz::ResizePath) -> Self {
        match p {
            rz::ResizePath::Virtio => Self::Virtio,
            rz::ResizePath::Agent => Self::Agent,
        }
    }
}

/// Envoi à effectuer pour atteindre la taille voulue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ResizeActionInfo {
    SendVirtio { size: DisplaySize },
    SendAgent { size: DisplaySize },
}

/// Taille la plus proche respectant la limite de pixels du pilote.
#[uniffi::export]
pub fn reduced_display_size(size: DisplaySize, limit: u64) -> DisplaySize {
    ffi_size(rz::reduced(core_size(size), limit))
}

/// Limite de surface du pilote d'affichage de Windows, en pixels.
#[uniffi::export]
pub fn driver_pixel_limit() -> u64 {
    rz::DRIVER_PIXEL_LIMIT
}

/// Planificateur de redimensionnement et ses évènements (tick de 150 ms).
#[derive(uniffi::Object)]
pub struct ResizeDriver {
    inner: Mutex<rz::ResizeDriver>,
}

#[uniffi::export]
impl ResizeDriver {
    #[uniffi::constructor]
    pub fn new(
        remembered: Option<ResizePathKind>,
        virtio_only: bool,
        pixel_limit: Option<u64>,
    ) -> Self {
        Self {
            inner: Mutex::new(rz::ResizeDriver::new(rz::ResizePlanner::new(
                remembered.map(Into::into),
                virtio_only,
                pixel_limit,
            ))),
        }
    }
    pub fn remembered(&self) -> Option<ResizePathKind> {
        self.inner
            .lock()
            .unwrap()
            .planner
            .remembered
            .map(Into::into)
    }
    pub fn pixel_limit(&self) -> Option<u64> {
        self.inner.lock().unwrap().planner.pixel_limit
    }
    pub fn is_busy(&self) -> bool {
        self.inner.lock().unwrap().planner.is_busy()
    }
    pub fn want(&self, size: DisplaySize, now: f64) {
        self.inner
            .lock()
            .unwrap()
            .planner
            .want(core_size(size), now);
    }
    pub fn retry_rejected(&self, now: f64) {
        self.inner.lock().unwrap().planner.retry_rejected(now);
    }
    pub fn clear_wanted(&self) {
        self.inner.lock().unwrap().planner.clear_wanted();
    }
    pub fn agent_resolution_result(&self, ok: bool, now: f64) {
        self.inner
            .lock()
            .unwrap()
            .planner
            .agent_resolution_result(ok, now);
    }
    pub fn attach(&self, now: f64, agent_connected: bool, failures: u64) {
        self.inner
            .lock()
            .unwrap()
            .attach(now, agent_connected, failures);
    }
    pub fn tick(
        &self,
        now: f64,
        frame: FrameSize,
        agent_connected: bool,
        failures: u64,
        virtio_only: bool,
        allows_reduction: bool,
    ) -> Option<ResizeActionInfo> {
        let f = rz::FrameState {
            size: rz::Size::new(frame.width, frame.height),
            resize_count: frame.resize_count,
        };
        self.inner
            .lock()
            .unwrap()
            .tick(
                now,
                f,
                agent_connected,
                failures,
                virtio_only,
                allows_reduction,
            )
            .map(|a| match a {
                rz::ResizeAction::SendVirtio(s) => {
                    ResizeActionInfo::SendVirtio { size: ffi_size(s) }
                }
                rz::ResizeAction::SendAgent(s) => ResizeActionInfo::SendAgent { size: ffi_size(s) },
            })
    }
    /// Phrases du journal produites depuis le dernier appel (l'app y ajoute son préfixe).
    pub fn take_notes(&self) -> Vec<String> {
        self.inner.lock().unwrap().planner.take_notes()
    }
}

// ------------------------------------------------------------------ groupes d'applications

/// Une fenêtre d'un groupe d'application.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AppWindowInfo {
    pub id: u64,
    pub title: String,
    pub z: u32,
    pub minimized: bool,
    pub owned: bool,
    pub foreground: bool,
}

/// Fenêtres d'une même application.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AppGroupInfo {
    pub key: String,
    pub name: String,
    pub exe_path: String,
    pub app_id: String,
    pub windows: Vec<AppWindowInfo>,
    /// Fenêtres proposées dans le menu du Dock (hors fenêtres appartenant à une autre).
    pub menu_windows: Vec<AppWindowInfo>,
    /// Fenêtre à activer d'un clic sur l'icône.
    pub activation: Option<ActivationInfo>,
    /// Ordre de fermeture (fenêtres appartenant à d'autres d'abord).
    pub close_order: Vec<u64>,
}

/// Fenêtre à activer, et s'il faut d'abord la restaurer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct ActivationInfo {
    pub id: u64,
    pub restore: bool,
}

fn app_window(w: ag::AppWindow) -> AppWindowInfo {
    AppWindowInfo {
        id: w.id,
        title: w.title,
        z: w.z,
        minimized: w.minimized,
        owned: w.owned,
        foreground: w.foreground,
    }
}

/// Regroupe les fenêtres de Windows par application.
#[uniffi::export]
pub fn app_groups(windows: Vec<WinInfo>) -> Vec<AppGroupInfo> {
    let list: Vec<_> = windows.into_iter().map(core_window).collect();
    ag::groups_from(&list)
        .into_iter()
        .map(|g| AppGroupInfo {
            menu_windows: g.menu_windows().into_iter().map(app_window).collect(),
            activation: g.activation_target().map(|t| ActivationInfo {
                id: t.id,
                restore: t.restore,
            }),
            close_order: g.close_order(),
            key: g.key,
            // Seul le nom de repli est un texte ; les autres sont des noms d'applications.
            name: if g.name == "Application Windows" {
                fv_i18n::tr(g.name)
            } else {
                g.name
            },
            exe_path: g.exe_path,
            app_id: g.app_id,
            windows: g.windows.into_iter().map(app_window).collect(),
        })
        .collect()
}

/// Clé de regroupement d'une application Windows (`None` : fenêtre sans application).
#[uniffi::export]
pub fn app_key(app_id: String, exe_path: String) -> Option<String> {
    fv_agent_proto::app_key(&app_id, &exe_path)
}

/// Action sur un relais du Dock.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum ProxyActionInfo {
    Launch { key: String },
    Quit { key: String },
}

/// Décide quand lancer et arrêter les relais du Dock.
#[derive(uniffi::Object)]
pub struct ProxyPlanner {
    inner: Mutex<ag::ProxyPlanner>,
}

#[uniffi::export]
impl ProxyPlanner {
    #[uniffi::constructor]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(ag::ProxyPlanner::new()),
        }
    }
    pub fn running(&self) -> Vec<String> {
        self.inner.lock().unwrap().running()
    }
    pub fn step(
        &self,
        now: f64,
        present: Vec<String>,
        icon_ready: Vec<String>,
    ) -> Vec<ProxyActionInfo> {
        let ready: BTreeSet<String> = icon_ready.into_iter().collect();
        self.inner
            .lock()
            .unwrap()
            .step(now, &present, &ready)
            .into_iter()
            .map(|a| match a {
                ag::ProxyAction::Launch(key) => ProxyActionInfo::Launch { key },
                ag::ProxyAction::Quit(key) => ProxyActionInfo::Quit { key },
            })
            .collect()
    }
    pub fn exited(&self, key: String) {
        self.inner.lock().unwrap().exited(&key);
    }
    pub fn stop_all(&self) -> Vec<String> {
        self.inner.lock().unwrap().stop_all()
    }
}

impl Default for ProxyPlanner {
    fn default() -> Self {
        Self::new()
    }
}

// ------------------------------------------------------------------ transferts de fichiers

/// Au-delà de cette taille, un fichier glissé vers le Mac n'est pas copié d'avance.
#[uniffi::export]
pub fn transfer_should_precopy(total_size: u64) -> bool {
    ft::should_precopy(total_size)
}

/// Délai maximal d'une exportation, en secondes.
#[uniffi::export]
pub fn transfer_export_timeout() -> f64 {
    ft::EXPORT_TIMEOUT
}

/// Délai avant d'afficher la fenêtre de progression, en secondes.
#[uniffi::export]
pub fn transfer_progress_delay() -> f64 {
    ft::PROGRESS_DELAY
}

/// Taille lisible (« 1,5 Mo »).
#[uniffi::export]
pub fn transfer_size_text(bytes: u64) -> String {
    fv_i18n::tr(ft::size_text(bytes))
}

/// Texte de progression (« 3 Mo sur 12 Mo »).
#[uniffi::export]
pub fn transfer_progress_text(done: u64, total: u64) -> String {
    fv_i18n::tr(ft::progress_text(done, total))
}

/// Avancement entre 0 et 1, s'il est connu.
#[uniffi::export]
pub fn transfer_fraction(done: u64, total: u64) -> Option<f64> {
    ft::fraction(done, total)
}

/// Titre de la fenêtre de progression.
#[uniffi::export]
pub fn transfer_progress_title(count: u64) -> String {
    fv_i18n::tr(ft::progress_title(count))
}

/// Alerte à montrer pour un échec (vide pour une annulation).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FailureAlert {
    pub title: String,
    pub text: String,
}

/// Alerte à montrer pour le message d'échec d'une exportation, `None` si rien à dire.
#[uniffi::export]
pub fn transfer_failure_alert(message: String) -> Option<FailureAlert> {
    ft::failure_alert(&message).map(|(title, text)| FailureAlert {
        title: fv_i18n::tr(title),
        text: fv_i18n::tr(text),
    })
}

/// Ce que le presse-papiers du Mac contient de nouveau.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum LocalClipboardChange {
    Text { text: String },
    Files { paths: Vec<String> },
}

/// Synchronisation Mac vers Windows du presse-papiers (compteur `changeCount`).
#[derive(uniffi::Object)]
pub struct ClipboardSyncState {
    inner: Mutex<ft::ClipboardSyncState>,
}

#[uniffi::export]
impl ClipboardSyncState {
    #[uniffi::constructor]
    pub fn new(initial_change_count: i64) -> Self {
        Self {
            inner: Mutex::new(ft::ClipboardSyncState::new(initial_change_count)),
        }
    }
    pub fn local_change(
        &self,
        change_count: i64,
        text: Option<String>,
        files: Vec<String>,
    ) -> Option<LocalClipboardChange> {
        self.inner
            .lock()
            .unwrap()
            .local_change(change_count, text.as_deref(), &files)
            .map(|c| match c {
                ft::LocalClipboard::Text(text) => LocalClipboardChange::Text { text },
                ft::LocalClipboard::Files(paths) => LocalClipboardChange::Files { paths },
            })
    }
    pub fn record_own_write(&self, change_count: i64) {
        self.inner.lock().unwrap().record_own_write(change_count);
    }
}

/// Réponse à une sonde de glisser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum DragAnswerKind {
    BeginSession,
    Ignore,
}

/// Suivi d'un glisser Windows vers le Mac (sonde, réponse, début de session).
#[derive(uniffi::Object)]
pub struct DragOutState {
    inner: Mutex<ft::DragOutState>,
}

#[uniffi::export]
impl DragOutState {
    #[uniffi::constructor]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(ft::DragOutState::new()),
        }
    }
    pub fn pressed(&self) -> bool {
        self.inner.lock().unwrap().pressed()
    }
    pub fn probing(&self) -> Option<u64> {
        self.inner.lock().unwrap().probing()
    }
    pub fn mouse_down(&self) {
        self.inner.lock().unwrap().mouse_down();
    }
    pub fn mouse_dragged(&self, inside: bool) -> bool {
        self.inner.lock().unwrap().mouse_dragged(inside)
    }
    /// Cohérence : comme `mouse_dragged`, après un court délai hors des fenêtres.
    pub fn mouse_dragged_at(&self, inside: bool, now: f64) -> bool {
        self.inner.lock().unwrap().mouse_dragged_at(inside, now)
    }
    /// Cohérence : le pointeur de Windows doit rester sur la sonde.
    pub fn holds_pointer(&self, now: f64) -> bool {
        self.inner.lock().unwrap().holds_pointer(now)
    }
    pub fn probe_sent(&self, seq: u64) {
        self.inner.lock().unwrap().probe_sent(seq);
    }
    pub fn answered(&self, seq: u64, has_files: bool) -> DragAnswerKind {
        match self.inner.lock().unwrap().answered(seq, has_files) {
            ft::DragAnswer::BeginSession => DragAnswerKind::BeginSession,
            ft::DragAnswer::Ignore => DragAnswerKind::Ignore,
        }
    }
    pub fn mouse_up(&self) -> Option<u64> {
        self.inner.lock().unwrap().mouse_up()
    }
    pub fn session_started(&self) {
        self.inner.lock().unwrap().session_started();
    }
}

impl Default for DragOutState {
    fn default() -> Self {
        Self::new()
    }
}

// ------------------------------------------------------------------ capture

/// Teinte d'une ligne du tableau de capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CaptureTone {
    Plain,
    Dns,
    Web,
    Secure,
    Local,
    Icmp,
    Windows,
    Blocked,
    Cable,
    Lost,
}

impl From<cp::Tone> for CaptureTone {
    fn from(t: cp::Tone) -> Self {
        match t {
            cp::Tone::Plain => Self::Plain,
            cp::Tone::Dns => Self::Dns,
            cp::Tone::Web => Self::Web,
            cp::Tone::Secure => Self::Secure,
            cp::Tone::Local => Self::Local,
            cp::Tone::Icmp => Self::Icmp,
            cp::Tone::Windows => Self::Windows,
            cp::Tone::Blocked => Self::Blocked,
            cp::Tone::Cable => Self::Cable,
            cp::Tone::Lost => Self::Lost,
        }
    }
}

#[uniffi::export]
pub fn capture_tone(verdict: String, proto: String) -> CaptureTone {
    cp::tone(&verdict, &proto).into()
}

#[uniffi::export]
pub fn capture_relative_time(ts: u64, origin: u64) -> String {
    cp::relative_time(ts, origin)
}

#[uniffi::export]
pub fn capture_direction_text(dir: String) -> String {
    fv_i18n::tr(cp::direction_text(&dir))
}

#[uniffi::export]
pub fn capture_verdict_text(verdict: String) -> Option<String> {
    fv_i18n::tr_opt(cp::verdict_text(&verdict).map(str::to_string))
}

#[uniffi::export]
pub fn capture_verdict_explanation(verdict: String) -> Option<String> {
    fv_i18n::tr_opt(cp::verdict_explanation(&verdict).map(str::to_string))
}

/// Texte de la ligne d'état d'une capture.
#[uniffi::export]
pub fn capture_status_text(status: crate::capture::CaptureStatus) -> String {
    fv_i18n::tr({
        cp::status_text(&cp::StatusSummary {
            running: status.running,
            seen: status.seen,
            matched: status.matched,
            blocked: status.blocked,
            overwritten: status.overwritten,
            file: status.file,
            file_packets: status.file_packets,
            file_dropped: status.file_dropped,
            file_error: status.file_error,
        })
    })
}

/// Entier avec séparateurs de milliers.
#[uniffi::export]
pub fn capture_grouped(n: u64) -> String {
    cp::grouped(n)
}

#[uniffi::export]
pub fn capture_is_tcp_flow(proto: String) -> bool {
    cp::is_tcp_flow(&proto)
}

#[uniffi::export]
pub fn capture_export_name(target: String) -> String {
    cp::export_name(&target)
}

/// Problème d'un filtre de capture saisi (vide ou valide : `None`).
#[uniffi::export]
pub fn capture_filter_problem(text: String) -> Option<String> {
    fv_i18n::tr_opt(cp::filter_problem(&text))
}

#[uniffi::export]
pub fn capture_start_block(vm_running: bool, is_network_scope: bool) -> Option<String> {
    fv_i18n::tr_opt(cp::start_block(vm_running, is_network_scope).map(str::to_string))
}

/// Un nœud de l'arbre de décodage d'un paquet.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CaptureTreeItem {
    pub id: u32,
    pub label: String,
    pub offset: u32,
    pub length: u32,
    pub children: Option<Vec<CaptureTreeItem>>,
}

fn tree_item(i: cp::TreeItem) -> CaptureTreeItem {
    CaptureTreeItem {
        id: i.id,
        label: i.label,
        offset: i.offset,
        length: i.length,
        children: i.children.map(|c| c.into_iter().map(tree_item).collect()),
    }
}

/// Arbre de décodage d'un paquet à partir des lignes à plat.
#[uniffi::export]
pub fn capture_tree(lines: Vec<crate::capture::CaptureTreeLine>) -> Vec<CaptureTreeItem> {
    let l: Vec<cp::TreeLine> = lines
        .into_iter()
        .map(|l| cp::TreeLine {
            label: l.label,
            offset: l.offset,
            len: l.len,
            depth: l.depth,
        })
        .collect();
    cp::tree(&l).into_iter().map(tree_item).collect()
}

/// Une ligne de la vue hexadécimale.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HexLineInfo {
    pub id: u32,
    pub offset: String,
    pub hex: String,
    pub ascii: String,
    /// Plage d'octets surlignée dans la ligne (début inclus, fin exclue), si elle en a.
    pub highlight_from: Option<u32>,
    pub highlight_to: Option<u32>,
}

/// Lignes hexadécimales d'un paquet ; `highlight` : plage d'octets surlignée.
#[uniffi::export]
pub fn capture_hex_lines(
    bytes: Vec<u8>,
    highlight_from: Option<u32>,
    highlight_to: Option<u32>,
) -> Vec<HexLineInfo> {
    let hl = match (highlight_from, highlight_to) {
        (Some(a), Some(b)) => Some((a, b)),
        _ => None,
    };
    cp::hex_lines(&bytes, hl)
        .into_iter()
        .map(|l| HexLineInfo {
            id: l.id,
            offset: l.offset,
            hex: l.hex,
            ascii: l.ascii,
            highlight_from: l.highlight.map(|h| h.0),
            highlight_to: l.highlight.map(|h| h.1),
        })
        .collect()
}

/// Un bloc de texte du suivi de flux.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct StreamBlockInfo {
    pub id: u32,
    pub dir: u8,
    pub text: String,
    pub gap_before: u64,
}

fn stream_chunks(info: &crate::capture::CaptureStreamInfo) -> Vec<cp::StreamChunk> {
    info.chunks
        .iter()
        .map(|c| cp::StreamChunk {
            dir: c.dir,
            data: c.data.clone(),
            gap_before: c.gap_before,
        })
        .collect()
}

/// Blocs de texte d'un flux (en hexadécimal si `hex`).
#[uniffi::export]
pub fn capture_stream_blocks(
    info: crate::capture::CaptureStreamInfo,
    hex: bool,
) -> Vec<StreamBlockInfo> {
    cp::stream_blocks(&stream_chunks(&info), hex)
        .into_iter()
        .map(|b| StreamBlockInfo {
            id: b.id,
            dir: b.dir,
            text: b.text,
            gap_before: b.gap_before,
        })
        .collect()
}

#[uniffi::export]
pub fn capture_stream_title(info: crate::capture::CaptureStreamInfo) -> String {
    fv_i18n::tr({
        cp::stream_title(&cp::StreamSummary {
            client: info.client.clone(),
            server: info.server.clone(),
            packets: info.packets,
            client_bytes: info.client_bytes,
            server_bytes: info.server_bytes,
            truncated: info.truncated,
        })
    })
}

#[uniffi::export]
pub fn capture_stream_plain_text(info: crate::capture::CaptureStreamInfo) -> String {
    cp::stream_plain_text(&stream_chunks(&info))
}
