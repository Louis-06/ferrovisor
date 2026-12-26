//! Bureau GNOME (Mutter / GNOME Shell) par le bus de session, en Rust pur (`zbus`) :
//!
//! - **écran** : `org.gnome.Mutter.DisplayConfig` (`GetCurrentState`, `ApplyMonitorsConfig`, signal
//!   `MonitorsChanged`). Le mode vient de l'EDID de l'hôte (Mutter le suit seul) ; l'assistant ne
//!   règle que l'échelle (200 % Retina), qu'il rétablit après chaque changement de mode ;
//! - **presse-papiers** : l'extension GNOME Shell livrée avec l'agent (`io.github.ferrovisor.Clipboard`).
//!   Mutter n'offre pas `ext-data-control` et le portail `RemoteDesktop` exige une autorisation
//!   puis affiche en permanence l'indicateur de partage d'écran (mesuré, `docs/phase-16d.md`).
//!
//! La logique (choix de l'échelle, construction de la configuration) est pure et testée sur des
//! états Mutter réels.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedValue, Value};

use fv_agent_proto::{Rect, WindowInfo};

use super::coherence::WindowAction;
use super::{Backend, Env, Event, Screen};
use crate::log::log;

pub use crate::install::EXT_UUID;
pub const EXT_BUS: &str = "io.github.ferrovisor.Clipboard";
const EXT_PATH: &str = "/io/github/ferrovisor/Clipboard";

const DC_BUS: &str = "org.gnome.Mutter.DisplayConfig";
const DC_PATH: &str = "/org/gnome/Mutter/DisplayConfig";

type Spec = (String, String, String, String);
type RawMode = (
    String,
    i32,
    i32,
    f64,
    f64,
    Vec<f64>,
    HashMap<String, OwnedValue>,
);
type RawMonitor = (Spec, Vec<RawMode>, HashMap<String, OwnedValue>);
type RawLogical = (
    i32,
    i32,
    f64,
    u32,
    bool,
    Vec<Spec>,
    HashMap<String, OwnedValue>,
);
type RawState = (
    u32,
    Vec<RawMonitor>,
    Vec<RawLogical>,
    HashMap<String, OwnedValue>,
);

/// Mode d'un écran.
#[derive(Debug, Clone, PartialEq)]
pub struct ModeInfo {
    pub id: String,
    pub width: i32,
    pub height: i32,
    pub refresh: f64,
    pub scales: Vec<f64>,
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MonitorInfo {
    pub connector: String,
    /// Numéro de l'écran (0 : principal), lu dans son nom.
    pub index: usize,
    pub modes: Vec<ModeInfo>,
}

/// Écran logique (disposition courante).
#[derive(Debug, Clone, PartialEq)]
pub struct LogicalInfo {
    pub x: i32,
    pub y: i32,
    pub scale: f64,
    pub transform: u32,
    pub primary: bool,
    pub connectors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub serial: u32,
    pub monitors: Vec<MonitorInfo>,
    pub logical: Vec<LogicalInfo>,
}

impl Snapshot {
    fn from_raw(raw: RawState) -> Self {
        let monitors = raw
            .1
            .into_iter()
            .map(|(spec, modes, _)| MonitorInfo {
                connector: spec.0,
                index: super::screen_index(&spec.2),
                modes: modes
                    .into_iter()
                    .map(|(id, w, h, refresh, _pref, scales, props)| ModeInfo {
                        id,
                        width: w,
                        height: h,
                        refresh,
                        scales,
                        current: props
                            .get("is-current")
                            .and_then(|v| bool::try_from(v).ok())
                            .unwrap_or(false),
                    })
                    .collect(),
            })
            .collect();
        let logical = raw
            .2
            .into_iter()
            .map(|(x, y, scale, transform, primary, specs, _)| LogicalInfo {
                x,
                y,
                scale,
                transform,
                primary,
                connectors: specs.into_iter().map(|s| s.0).collect(),
            })
            .collect();
        Self {
            serial: raw.0,
            monitors,
            logical,
        }
    }

    fn monitor(&self, connector: &str) -> Option<&MonitorInfo> {
        self.monitors.iter().find(|m| m.connector == connector)
    }

    /// Écran logique de la fenêtre principale de l'hôte, sinon celui que GNOME dit principal, sinon le premier.
    fn main_logical(&self) -> Option<&LogicalInfo> {
        let main = |l: &&LogicalInfo| {
            let m = l.connectors.first().and_then(|c| self.monitor(c));
            m.is_some_and(|m| m.index == 0)
        };
        let mut mains = self.logical.iter().filter(main);
        let first = mains.clone().find(|l| l.primary).or(mains.next());
        first
            .or(self.logical.iter().find(|l| l.primary))
            .or(self.logical.first())
    }

    /// Place des écrans en coordonnées logiques (celles de la tablette sous Mutter).
    pub fn screens(&self) -> Vec<Rect> {
        let found = self.logical.iter().filter_map(|l| {
            let m = self.monitor(l.connectors.first()?)?;
            let mode = m.modes.iter().find(|m| m.current)?;
            let size = |v: i32| (f64::from(v) / l.scale.max(0.1)).round() as u32;
            let rect = Rect {
                x: l.x,
                y: l.y,
                width: size(mode.width),
                height: size(mode.height),
            };
            Some((m.index, rect))
        });
        super::ordered(found.collect())
    }

    /// Mode courant de l'écran principal.
    pub fn current_mode(&self) -> Option<(&MonitorInfo, &ModeInfo)> {
        let first = self
            .main_logical()
            .and_then(|l| l.connectors.first())
            .and_then(|c| self.monitor(c))
            .or(self.monitors.first())?;
        let mode = first.modes.iter().find(|m| m.current)?;
        Some((first, mode))
    }

    pub fn screen(&self) -> Option<Screen> {
        let (_, m) = self.current_mode()?;
        let scale = self.main_logical().map_or(1.0, |l| l.scale);
        Some(Screen {
            width: m.width as u32,
            height: m.height as u32,
            scale_percent: (scale * 100.0).round() as u32,
        })
    }
}

/// Échelle prise en charge la plus proche de `percent` (égalité : la plus grande).
pub fn choose_scale(supported: &[f64], percent: u32) -> Option<f64> {
    let want = percent as f64 / 100.0;
    supported.iter().copied().min_by(|a, b| {
        let (da, db) = ((a - want).abs(), (b - want).abs());
        da.partial_cmp(&db)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal))
    })
}

/// Un écran logique à appliquer : (x, y, échelle, transformation, principal, [(connecteur, mode)]).
pub type LogicalCfg = (i32, i32, f64, u32, bool, Vec<(String, String)>);

/// Configuration qui garde la disposition et les modes courants mais change l'échelle (celle
/// demandée, ramenée à une échelle prise en charge par le mode de chaque écran).
pub fn scale_config(s: &Snapshot, percent: u32) -> Option<Vec<LogicalCfg>> {
    let mut out = Vec::new();
    for l in &s.logical {
        let mut mons = Vec::new();
        let mut supported: Option<Vec<f64>> = None;
        for c in &l.connectors {
            let m = s.monitor(c)?;
            let mode = m.modes.iter().find(|m| m.current)?;
            mons.push((c.clone(), mode.id.clone()));
            supported = Some(match supported {
                None => mode.scales.clone(),
                Some(prev) => prev
                    .into_iter()
                    .filter(|p| mode.scales.iter().any(|q| (q - p).abs() < 1e-6))
                    .collect(),
            });
        }
        let scale = choose_scale(&supported?, percent)?;
        out.push((l.x, l.y, scale, l.transform, l.primary, mons));
    }
    side_by_side(s, &mut out);
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Une échelle ou un mode nouveau change la largeur logique d'un écran : Mutter refuse les écrans qui se recouvrent ou ne se
/// touchent plus. Ils sont donc remis côte à côte, dans le même ordre.
fn side_by_side(s: &Snapshot, cfg: &mut [LogicalCfg]) {
    if cfg.len() < 2 {
        return;
    }
    cfg.sort_by_key(|l| l.0);
    let mut x = 0;
    for l in cfg {
        let mode = l.5.first().and_then(|(c, id)| {
            let m = s.monitor(c)?;
            m.modes.iter().find(|m| &m.id == id)
        });
        (l.0, l.1) = (x, 0);
        x += mode.map_or(0, |m| (f64::from(m.width) / l.2).round() as i32);
    }
}

/// Configuration qui passe l'écran principal au mode `width`x`height` (meilleure fréquence),
/// en gardant l'échelle si ce mode la permet (sinon 1).
pub fn resolution_config(s: &Snapshot, width: u32, height: u32) -> Result<Vec<LogicalCfg>, String> {
    let mut out = Vec::new();
    let mut done = false;
    for l in &s.logical {
        let mut mons = Vec::new();
        let mut scale = l.scale;
        for c in &l.connectors {
            let m = s.monitor(c).ok_or("écran inconnu")?;
            if m.index == 0 && !done {
                let mode = m
                    .modes
                    .iter()
                    .filter(|m| m.width as u32 == width && m.height as u32 == height)
                    .max_by(|a, b| {
                        a.refresh
                            .partial_cmp(&b.refresh)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .ok_or_else(|| {
                        format!(
                            "mode {width}x{height} absent de la liste de Mutter (l'EDID de l'hôte le crée)"
                        )
                    })?;
                if !mode.scales.iter().any(|q| (q - scale).abs() < 1e-6) {
                    scale = 1.0;
                }
                mons.push((c.clone(), mode.id.clone()));
                done = true;
            } else {
                let mode = m
                    .modes
                    .iter()
                    .find(|m| m.current)
                    .ok_or("pas de mode courant")?;
                mons.push((c.clone(), mode.id.clone()));
            }
        }
        out.push((l.x, l.y, scale, l.transform, l.primary, mons));
    }
    if done {
        side_by_side(s, &mut out);
        Ok(out)
    } else {
        Err("aucun écran".into())
    }
}

pub struct Gnome {
    conn: Connection,
    ext_ok: Arc<AtomicBool>,
    desktop: String,
    last_apply: Instant,
    streak: u32,
    co: Arc<Co>,
}

/// Cohérence, tenue par l'extension : active, et dernière liste de fenêtres reçue.
#[derive(Default)]
struct Co {
    on: AtomicBool,
    list: Mutex<Vec<WindowInfo>>,
}

impl Gnome {
    pub fn open(env: &Env, tx: Sender<Event>) -> Result<Self, String> {
        let conn = Connection::session().map_err(|e| format!("bus de session : {e}"))?;
        // Attend GNOME Shell (démarrage de session : le bus est prêt avant l'écran).
        let t0 = Instant::now();
        loop {
            let up = state_of(&conn).is_ok();
            if up {
                break;
            }
            if t0.elapsed() > Duration::from_secs(60) {
                return Err("Mutter (DisplayConfig) ne répond pas".into());
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        let ext_ok = Arc::new(AtomicBool::new(false));
        let co = Arc::new(Co::default());
        spawn_windows_signals(conn.clone(), tx.clone(), co.clone());
        spawn_clipboard_watch(conn.clone(), tx.clone(), ext_ok.clone(), co.clone());
        spawn_display_watch(conn.clone(), tx);
        let desktop = env
            .current_desktop
            .split(':')
            .find(|d| *d == "gnome")
            .unwrap_or("gnome")
            .to_string();
        Ok(Self {
            conn,
            ext_ok,
            desktop,
            last_apply: Instant::now() - Duration::from_secs(10),
            streak: 0,
            co,
        })
    }

    /// Appelle une méthode de l'extension.
    fn extension<A, R>(&self, method: &str, args: &A) -> Result<R, String>
    where
        A: zbus::export::serde::Serialize + zbus::zvariant::DynamicType,
        R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
    {
        Proxy::new(&self.conn, EXT_BUS, EXT_PATH, EXT_BUS)
            .and_then(|p| p.call(method, args))
            .map_err(|e| format!("extension : {e}"))
    }

    fn snapshot(&self) -> Result<Snapshot, String> {
        state_of(&self.conn)
    }

    fn apply(&self, serial: u32, cfg: Vec<LogicalCfg>) -> Result<(), String> {
        type Monitor<'a> = (String, String, HashMap<String, Value<'a>>);
        type Logical<'a> = (i32, i32, f64, u32, bool, Vec<Monitor<'a>>);
        let logical: Vec<Logical<'_>> = cfg
            .into_iter()
            .map(|(x, y, s, t, p, mons)| {
                (
                    x,
                    y,
                    s,
                    t,
                    p,
                    mons.into_iter()
                        .map(|(c, m)| (c, m, HashMap::new()))
                        .collect(),
                )
            })
            .collect();
        let props: HashMap<String, Value<'_>> = HashMap::new();
        let p = Proxy::new(&self.conn, DC_BUS, DC_PATH, DC_BUS).map_err(|e| e.to_string())?;
        // Méthode 1 : temporaire (rien n'est écrit dans monitors.xml ; l'assistant la rétablit
        // lui-même après chaque changement de mode).
        p.call::<_, _, ()>("ApplyMonitorsConfig", &(serial, 1u32, logical, props))
            .map_err(|e| e.to_string())
    }
}

fn state_of(conn: &Connection) -> Result<Snapshot, String> {
    let p = Proxy::new(conn, DC_BUS, DC_PATH, DC_BUS).map_err(|e| e.to_string())?;
    let raw: RawState = p
        .call("GetCurrentState", &())
        .map_err(|e| format!("GetCurrentState : {e}"))?;
    Ok(Snapshot::from_raw(raw))
}

fn spawn_display_watch(conn: Connection, tx: Sender<Event>) {
    let _ = std::thread::Builder::new()
        .name("fv-gnome-display".into())
        .spawn(move || loop {
            let Ok(p) = Proxy::new(&conn, DC_BUS, DC_PATH, DC_BUS) else {
                std::thread::sleep(Duration::from_secs(2));
                continue;
            };
            let Ok(it) = p.receive_signal("MonitorsChanged") else {
                std::thread::sleep(Duration::from_secs(2));
                continue;
            };
            for _ in it {
                if tx.send(Event::Display).is_err() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        });
}

/// Essais d'activation de l'extension, tant qu'elle n'a jamais été reliée.
const ENABLE_TRIES: u32 = 6;

/// Attente après l'essai numéro `tries` (à partir de 1) : 20 s doublées, plafonnées à 5 min ;
/// `None` quand il n'y en a plus.
fn enable_delay(tries: u32) -> Option<Duration> {
    (tries < ENABLE_TRIES).then(|| Duration::from_secs((20 << tries.saturating_sub(1)).min(300)))
}

/// Active l'extension, livrée dans /usr/share/gnome-shell/extensions (équivalent de
/// `gnome-extensions enable`) : prise en compte tout de suite si GNOME Shell la connaît déjà
/// (installée avant la connexion).
fn enable_extension() -> String {
    let r = std::process::Command::new("gnome-extensions")
        .args(["enable", EXT_UUID])
        .stdin(std::process::Stdio::null())
        .output();
    match &r {
        Ok(o) if o.status.success() => "ok".to_string(),
        Ok(o) => format!("code {:?}", o.status.code()),
        Err(e) => e.to_string(),
    }
}

/// Propriétaire actuel du nom de l'extension.
fn ext_owner(bus: &zbus::blocking::fdo::DBusProxy<'_>) -> Option<String> {
    let name = zbus::names::BusName::try_from(EXT_BUS).ok()?;
    bus.get_name_owner(name).ok().map(|o| o.to_string())
}

/// Signaux de l'extension. Le flux suit les changements de propriétaire du nom : il reste valable
/// quand l'extension disparaît puis revient, seul l'abonnement est à refaire.
fn spawn_clipboard_signals(conn: Connection, tx: Sender<Event>) {
    let _ = std::thread::Builder::new()
        .name("fv-gnome-signals".into())
        .spawn(move || loop {
            let it = Proxy::new(&conn, EXT_BUS, EXT_PATH, EXT_BUS)
                .and_then(|p| p.receive_signal("Changed"));
            if let Ok(it) = it {
                for m in it {
                    if let Ok(text) = m.body().deserialize::<String>() {
                        if tx.send(Event::Clipboard(text)).is_err() {
                            return;
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        });
}

/// Liste des fenêtres pendant la Cohérence.
fn spawn_windows_signals(conn: Connection, tx: Sender<Event>, co: Arc<Co>) {
    let _ = std::thread::Builder::new()
        .name("fv-gnome-windows".into())
        .spawn(move || loop {
            let it = Proxy::new(&conn, EXT_BUS, EXT_PATH, EXT_BUS)
                .and_then(|p| p.receive_signal("Windows"));
            for m in it.into_iter().flatten() {
                let Ok(json) = m.body().deserialize::<String>() else {
                    continue;
                };
                match fv_agent_proto::parse_windows(&json) {
                    Ok(l) => *co.list.lock().unwrap_or_else(|e| e.into_inner()) = l,
                    Err(e) => log("WARN", &format!("liste de fenêtres illisible : {e}")),
                }
                if tx.send(Event::Windows).is_err() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        });
}

/// Abonnement, refait à chaque nouveau propriétaire du nom (l'extension est désactivée au
/// verrouillage de l'écran puis réactivée).
fn spawn_clipboard_watch(conn: Connection, tx: Sender<Event>, ok: Arc<AtomicBool>, co: Arc<Co>) {
    spawn_clipboard_signals(conn.clone(), tx.clone());
    let _ = std::thread::Builder::new()
        .name("fv-gnome-clip".into())
        .spawn(move || {
            let pause = |s| std::thread::sleep(Duration::from_secs(s));
            let (bus, mut changes) = loop {
                // Écoute en place avant de lire le propriétaire : aucun changement n'est manqué.
                let watch = zbus::blocking::fdo::DBusProxy::new(&conn).and_then(|bus| {
                    let it = bus.receive_name_owner_changed_with_args(&[(0, EXT_BUS)])?;
                    Ok((bus, it))
                });
                match watch {
                    Ok(w) => break w,
                    Err(_) => pause(2),
                }
            };
            let mut subscribed: Option<String> = None;
            let mut linked = false;
            let (mut tries, mut next_try) = (0, Some(Instant::now()));
            loop {
                let owner = ext_owner(&bus);
                if subscribed.is_some() && subscribed != owner {
                    subscribed = None;
                    // L'extension a remis le bureau en s'arrêtant.
                    co.on.store(false, Ordering::SeqCst);
                    if ok.swap(false, Ordering::SeqCst) {
                        let _ = tx.send(Event::Capabilities);
                    }
                }
                if owner.is_some() && subscribed != owner {
                    // L'extension n'envoie les changements (en direct, jamais en diffusion) qu'à
                    // l'agent installé qui le demande.
                    let r = Proxy::new(&conn, EXT_BUS, EXT_PATH, EXT_BUS)
                        .and_then(|p| p.call::<_, _, ()>("Subscribe", &()));
                    if let Err(e) = r {
                        log("WARN", &format!("extension GNOME : abonnement refusé : {e}"));
                        pause(5);
                        continue;
                    }
                    subscribed = owner.clone();
                    linked = true;
                    if !ok.swap(true, Ordering::SeqCst) {
                        log("INFO", "extension GNOME Shell du presse-papiers reliée");
                        let _ = tx.send(Event::Capabilities);
                    }
                }
                // Jamais reliée : quelques activations, de plus en plus espacées. Une extension
                // vue puis retirée n'est pas réactivée (l'utilisateur a pu la couper).
                if let Some(at) = next_try.filter(|_| !linked) {
                    if Instant::now() >= at {
                        tries += 1;
                        let r = enable_extension();
                        if tries == 1 {
                            log(
                                "INFO",
                                &format!("extension GNOME Shell {EXT_UUID} absente du bus : activation demandée ({r})"),
                            );
                        }
                        next_try = enable_delay(tries).map(|d| Instant::now() + d);
                    }
                    if next_try.is_some() {
                        pause(2);
                        continue;
                    }
                }
                if changes.next().is_none() {
                    return;
                }
            }
        });
}

impl Backend for Gnome {
    fn name(&self) -> &'static str {
        "gnome-extension"
    }

    fn desktop(&self) -> (String, String) {
        (self.desktop.clone(), "wayland".into())
    }

    fn clipboard_ready(&self) -> Result<(), String> {
        if self.ext_ok.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err("extension GNOME Shell de Ferrovisor non active (elle se charge à l'ouverture de session : fermer puis rouvrir la session)".into())
        }
    }

    fn set_clipboard(&mut self, text: &str) -> Result<(), String> {
        self.clipboard_ready()?;
        let p = Proxy::new(&self.conn, EXT_BUS, EXT_PATH, EXT_BUS).map_err(|e| e.to_string())?;
        p.call::<_, _, ()>("SetText", &(text,))
            .map_err(|e| format!("extension : {e}"))
    }

    fn set_clipboard_files(&mut self, paths: &[std::path::PathBuf]) -> Result<(), String> {
        self.clipboard_ready()?;
        let uris: Vec<String> = paths.iter().map(|p| super::file_uri(p)).collect();
        let p = Proxy::new(&self.conn, EXT_BUS, EXT_PATH, EXT_BUS).map_err(|e| e.to_string())?;
        p.call::<_, _, ()>("SetFiles", &(uris,)).map_err(|e| {
            format!("extension (mise à jour de l'extension, puis nouvelle session ?) : {e}")
        })
    }

    fn screen(&mut self) -> Option<Screen> {
        self.snapshot().ok()?.screen()
    }

    fn screens(&mut self) -> Vec<Rect> {
        self.snapshot().map(|s| s.screens()).unwrap_or_default()
    }

    fn set_resolution(&mut self, width: u32, height: u32) -> Result<(u32, u32), String> {
        let s = self.snapshot()?;
        if let Some(cur) = s.screen() {
            if cur.width == width && cur.height == height {
                return Ok((width, height));
            }
        }
        let cfg = resolution_config(&s, width, height)?;
        self.apply(s.serial, cfg)?;
        Ok((width, height))
    }

    fn set_scale(&mut self, percent: u32) -> Result<u32, String> {
        let s = self.snapshot()?;
        let cfg = scale_config(&s, percent).ok_or("aucune échelle prise en charge")?;
        let got = (cfg[0].2 * 100.0).round() as u32;
        let current = s.screen().map_or(0, |c| c.scale_percent);
        if current == got {
            return Ok(got);
        }
        self.apply(s.serial, cfg)?;
        Ok(got)
    }

    fn on_display_changed(&mut self, desired: Option<u32>) {
        let Some(want) = desired else { return };
        let Ok(s) = self.snapshot() else { return };
        let Some(cfg) = scale_config(&s, want) else {
            return;
        };
        let target = (cfg[0].2 * 100.0).round() as u32;
        let current = s.screen().map_or(0, |c| c.scale_percent);
        if current == target {
            self.streak = 0;
            return;
        }
        // Garde-fou contre toute boucle : au plus 3 essais consécutifs, espacés d'une demi-seconde.
        if self.last_apply.elapsed() < Duration::from_millis(500) || self.streak >= 3 {
            return;
        }
        self.last_apply = Instant::now();
        self.streak += 1;
        match self.apply(s.serial, cfg) {
            Ok(()) => log("INFO", &format!("échelle rétablie à {target} %")),
            Err(e) => log("WARN", &format!("échelle {target} % refusée : {e}")),
        }
    }

    fn can_resize(&self) -> bool {
        true
    }

    fn can_scale(&self) -> bool {
        true
    }

    fn coherence_on(&mut self, area: Rect) -> Result<(), String> {
        self.clipboard_ready()?;
        let v = |n: u32| i32::try_from(n).unwrap_or(i32::MAX);
        let args = (true, area.x, area.y, v(area.width), v(area.height));
        self.extension::<_, ()>("Coherence", &args).map_err(|e| {
            if e.contains("UnknownMethod") || e.contains("No such method") {
                "fermez puis rouvrez la session Linux : GNOME n'a pas encore chargé la nouvelle extension Ferrovisor".into()
            } else {
                e
            }
        })?;
        self.co.on.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn coherence_off(&mut self) {
        if self.co.on.swap(false, Ordering::SeqCst) {
            if let Err(e) = self.extension::<_, ()>("Coherence", &(false, 0, 0, 0, 0)) {
                log("WARN", &format!("fin de la Cohérence : {e}"));
            }
        }
    }

    fn coherence_lost(&mut self) -> bool {
        !self.co.on.load(Ordering::SeqCst)
    }

    fn windows(&mut self) -> Vec<WindowInfo> {
        self.co
            .list
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn window_action(&mut self, id: u64, action: WindowAction) -> Result<(), String> {
        let name = match action {
            WindowAction::Activate => "activate",
            WindowAction::Close => "close",
            WindowAction::Minimize => "minimize",
            WindowAction::Restore => "restore",
        };
        self.extension("WindowAction", &(id, name))
    }

    fn start_menu(&mut self) -> Result<(), String> {
        self.extension("ShowApps", &())
    }

    fn app_icon(&mut self, window: &WindowInfo) -> Option<Vec<u8>> {
        let png: String = self.extension("Icon", &(&window.app_id,)).ok()?;
        fv_agent_proto::base64_decode(&png)
            .ok()
            .filter(|p| !p.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activations_espacees_et_limitees() {
        let delays: Vec<u64> = (1..).map_while(enable_delay).map(|d| d.as_secs()).collect();
        assert_eq!(delays, [20, 40, 80, 160, 300]);
    }

    fn mode(id: &str, w: i32, h: i32, refresh: f64, scales: &[f64], current: bool) -> ModeInfo {
        ModeInfo {
            id: id.into(),
            width: w,
            height: h,
            refresh,
            scales: scales.to_vec(),
            current,
        }
    }

    /// État relevé sur Ubuntu 26.04 / GNOME 50 après une demande 2880x1800 (EDID de l'hôte).
    fn ubuntu_state() -> Snapshot {
        let all = [1.0, 1.25, 1.5, 1.75, 2.0];
        Snapshot {
            serial: 2,
            monitors: vec![MonitorInfo {
                connector: "Virtual-1".into(),
                index: 0,
                modes: vec![
                    mode(
                        "2880x1800@59.999",
                        2880,
                        1800,
                        59.999,
                        &[1.0, 1.25, 1.5, 2.0, 2.5, 3.0],
                        true,
                    ),
                    mode("1920x1200@59.885", 1920, 1200, 59.885, &all, false),
                    mode("1920x1080@60.000", 1920, 1080, 60.0, &all, false),
                    mode("1920x1080@59.5", 1920, 1080, 59.5, &all, false),
                    mode("800x600@60.317", 800, 600, 60.317, &[1.0], false),
                ],
            }],
            logical: vec![LogicalInfo {
                x: 0,
                y: 0,
                scale: 1.0,
                transform: 0,
                primary: true,
                connectors: vec!["Virtual-1".into()],
            }],
        }
    }

    #[test]
    fn echelle_la_plus_proche_prise_en_charge() {
        let s = [1.0, 1.25, 1.5, 2.0];
        assert_eq!(choose_scale(&s, 200), Some(2.0));
        assert_eq!(choose_scale(&s, 100), Some(1.0));
        assert_eq!(choose_scale(&s, 175), Some(2.0), "égalité : la plus grande");
        assert_eq!(choose_scale(&s, 130), Some(1.25));
        assert_eq!(choose_scale(&[1.0], 200), Some(1.0));
        assert_eq!(choose_scale(&[], 200), None);
    }

    #[test]
    fn ecran_courant() {
        let s = ubuntu_state();
        assert_eq!(
            s.screen(),
            Some(Screen {
                width: 2880,
                height: 1800,
                scale_percent: 100
            })
        );
    }

    #[test]
    fn configuration_d_echelle_garde_mode_et_disposition() {
        let s = ubuntu_state();
        let cfg = scale_config(&s, 200).unwrap();
        assert_eq!(
            cfg,
            vec![(
                0,
                0,
                2.0,
                0,
                true,
                vec![("Virtual-1".to_string(), "2880x1800@59.999".to_string())]
            )]
        );
        // Une échelle que le mode ne permet pas est ramenée à la plus proche permise.
        let mut small = s.clone();
        small.monitors[0].modes[0].scales = vec![1.0];
        assert_eq!(scale_config(&small, 200).unwrap()[0].2, 1.0);
    }

    #[test]
    fn configuration_de_resolution() {
        let s = ubuntu_state();
        let cfg = resolution_config(&s, 1920, 1080).unwrap();
        // Meilleure fréquence ; l'échelle 1 est permise par le nouveau mode.
        assert_eq!(cfg[0].5[0].1, "1920x1080@60.000");
        assert_eq!(cfg[0].2, 1.0);
        let err = resolution_config(&s, 1234, 567).unwrap_err();
        assert!(err.contains("1234x567"));
        // Échelle 2 conservée si le mode cible la permet, ramenée à 1 sinon.
        let mut s2 = s.clone();
        s2.logical[0].scale = 2.0;
        assert_eq!(resolution_config(&s2, 1920, 1080).unwrap()[0].2, 2.0);
        assert_eq!(resolution_config(&s2, 800, 600).unwrap()[0].2, 1.0);
    }

    #[test]
    fn deux_ecrans_logiques_gardes() {
        let mut s = ubuntu_state();
        s.monitors.push(MonitorInfo {
            connector: "Virtual-2".into(),
            index: 1,
            modes: vec![mode("1920x1080@60", 1920, 1080, 60.0, &[1.0, 2.0], true)],
        });
        s.logical.push(LogicalInfo {
            x: 2880,
            y: 0,
            scale: 1.0,
            transform: 0,
            primary: false,
            connectors: vec!["Virtual-2".into()],
        });
        let cfg = scale_config(&s, 200).unwrap();
        assert_eq!(cfg.len(), 2);
        // Deux fois moins large à 200 % : le second se rapproche d'autant.
        assert_eq!((cfg[1].0, cfg[1].2, cfg[1].4), (1440, 2.0, false));
        let r = |x, width, height| Rect {
            x,
            y: 0,
            width,
            height,
        };
        let main = s.screen().unwrap();
        assert_eq!(
            s.screens(),
            [
                r(
                    0,
                    main.width * 100 / main.scale_percent,
                    main.height * 100 / main.scale_percent
                ),
                r(2880, 1920, 1080)
            ]
        );
    }
}
