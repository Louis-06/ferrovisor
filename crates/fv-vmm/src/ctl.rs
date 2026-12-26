//! Socket de contrôle de la machine, au protocole QMP de QEMU (JSON ligne à ligne) : le backend
//! de l'app et `fvctl` s'en servent comme avec un QEMU (`qmp_capabilities`, `query-status`,
//! `system_powerdown`, `system_reset`, `quit`, `screendump`, `send-key`).
//!
//! `system_powerdown` appuie sur le bouton d'alimentation ACPI (GED) : l'invité s'éteint
//! proprement ; `quit` arrête la machine tout de suite.

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{json, Value};

use crate::console::{bgrx_to_rgb, Console};
use crate::dev::ramfb::{write_png, Frame};
use crate::keymap;

/// Demande de sauvegarde de l'état de la machine (commande `fv-save-state`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveRequest {
    /// Fichier d'état (en-tête, vCPU, GIC, périphériques).
    pub state: PathBuf,
    /// Fichier creux de la RAM invitée.
    pub ram: PathBuf,
    /// Où cloner (`clonefile`) le disque brut à l'arrêt des vCPU, VM en pause.
    pub disk_clone: Option<PathBuf>,
}

/// Résultat d'une sauvegarde.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveInfo {
    pub state_bytes: u64,
    /// Octets de RAM réellement écrits (blocs non nuls).
    pub ram_bytes: u64,
    /// Durées des étapes en millisecondes (`pause`, `etat`, `ram`, `disque`, `total`).
    pub steps: Vec<(String, u64)>,
}

/// Demande de chargement d'un état (commande `fv-load-state`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadRequest {
    pub state: PathBuf,
    pub ram: PathBuf,
}

fn unsupported<T>() -> Result<T, String> {
    Err("instantanés à chaud non pris en charge par ce contrôle".into())
}

/// Actions sur la machine elle-même.
pub trait Control: Send + Sync {
    /// Arrête les vCPU et les acteurs asynchrones (`stop` de QMP) : l'invité est figé.
    fn pause(&self) -> Result<(), String> {
        unsupported()
    }
    /// Reprend l'exécution (`cont`).
    fn resume(&self) -> Result<(), String> {
        unsupported()
    }
    /// La machine est-elle en pause ?
    fn paused(&self) -> bool {
        false
    }
    /// Sauvegarde l'état complet (machine en pause) : `fv-save-state`.
    fn save_state(&self, _req: &SaveRequest) -> Result<SaveInfo, String> {
        unsupported()
    }
    /// Charge un état dans une machine neuve démarrée en pause : `fv-load-state`.
    fn load_state(&self, _req: &LoadRequest) -> Result<(), String> {
        unsupported()
    }
    /// Appuie sur le bouton d'alimentation virtuel.
    fn powerdown(&self) -> Result<(), String>;
    /// Redémarre la machine (équivalent d'un bouton « reset »).
    fn reset(&self);
    /// Arrête la machine immédiatement.
    fn quit(&self);
    fn running(&self) -> bool;
}

/// Durée pendant laquelle `send-key` maintient les touches enfoncées.
const DEFAULT_HOLD_MS: u64 = 100;

fn greeting() -> Value {
    json!({"QMP": {
        "version": {"qemu": {"major": 0, "minor": 0, "micro": 0}, "package": "fv-vmm"},
        "capabilities": []
    }})
}

fn error(class: &str, desc: impl Into<String>) -> Value {
    json!({"error": {"class": class, "desc": desc.into()}})
}

/// Résultat d'une commande : la réponse et une action à exécuter après l'avoir envoyée.
struct Outcome {
    reply: Value,
    after: Option<fn(&dyn Control)>,
}

impl Outcome {
    fn ret(v: Value) -> Self {
        Self {
            reply: json!({ "return": v }),
            after: None,
        }
    }
    fn err(class: &str, desc: impl Into<String>) -> Self {
        Self {
            reply: error(class, desc),
            after: None,
        }
    }
}

fn screendump(console: &dyn Console, args: &Value) -> Outcome {
    let Some(file) = args.get("filename").and_then(Value::as_str) else {
        return Outcome::err("GenericError", "paramètre « filename » manquant");
    };
    let format = args.get("format").and_then(Value::as_str).unwrap_or("png");
    if format != "png" {
        return Outcome::err(
            "GenericError",
            format!("format « {format} » non géré (png)"),
        );
    }
    let mut frame = None;
    console.with_frame(&mut |f| {
        frame = Some(Frame {
            width: f.width,
            height: f.height,
            rgb: bgrx_to_rgb(&f),
        });
    });
    match frame {
        Some(f) => match write_png(Path::new(file), &f) {
            Ok(()) => Outcome::ret(json!({})),
            Err(e) => Outcome::err("GenericError", e),
        },
        None => Outcome::err("GenericError", "aucun écran actif"),
    }
}

fn send_key(console: &dyn Console, args: &Value) -> Outcome {
    let Some(keys) = args.get("keys").and_then(Value::as_array) else {
        return Outcome::err("GenericError", "paramètre « keys » manquant");
    };
    let mut codes = Vec::new();
    for k in keys {
        let (ty, data) = (k.get("type").and_then(Value::as_str), k.get("data"));
        match (ty, data) {
            (Some("qcode"), Some(Value::String(name))) => match keymap::qcode_to_evdev(name) {
                Some(c) => codes.push(c),
                None => {
                    return Outcome::err("GenericError", format!("touche inconnue « {name} »"));
                }
            },
            (Some("number"), Some(n)) => match n.as_u64().and_then(|n| u16::try_from(n).ok()) {
                // Numéro de touche QEMU : on accepte les codes XT d'un octet.
                Some(n) => match keymap::xt_to_evdev(u32::from(n)) {
                    Some(c) => codes.push(c),
                    None => return Outcome::err("GenericError", format!("numéro {n} inconnu")),
                },
                None => return Outcome::err("GenericError", "numéro de touche invalide"),
            },
            _ => return Outcome::err("GenericError", "touche invalide"),
        }
    }
    let hold = args
        .get("hold-time")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_HOLD_MS)
        .min(10_000);
    for c in &codes {
        console.key(*c, true);
    }
    std::thread::sleep(Duration::from_millis(hold));
    for c in codes.iter().rev() {
        console.key(*c, false);
    }
    Outcome::ret(json!({}))
}

fn execute(cmd: &str, args: &Value, ctl: &dyn Control, console: &dyn Console) -> Outcome {
    match cmd {
        "qmp_capabilities" => Outcome::ret(json!({})),
        "query-status" => {
            let running = ctl.running() && !ctl.paused();
            Outcome::ret(json!({
                "status": if running { "running" } else { "paused" },
                "running": running,
                "disk-full": !running && crate::diskfull::paused(),
                "singlestep": false
            }))
        }
        "query-version" => Outcome::ret(json!({
            "qemu": {"major": 0, "minor": 0, "micro": 0}, "package": "fv-vmm"
        })),
        "system_powerdown" => match ctl.powerdown() {
            Ok(()) => Outcome::ret(json!({})),
            Err(e) => Outcome::err("GenericError", e),
        },
        "system_reset" => Outcome {
            reply: json!({"return": {}}),
            after: Some(|c| c.reset()),
        },
        "quit" => Outcome {
            reply: json!({"return": {}}),
            after: Some(|c| c.quit()),
        },
        "stop" => match ctl.pause() {
            Ok(()) => Outcome::ret(json!({})),
            Err(e) => Outcome::err("GenericError", e),
        },
        "cont" => {
            crate::diskfull::resumed();
            match ctl.resume() {
                Ok(()) => Outcome::ret(json!({})),
                Err(e) => Outcome::err("GenericError", e),
            }
        }
        "fv-save-state" => {
            let path = |k: &str| args.get(k).and_then(Value::as_str).map(PathBuf::from);
            let (Some(state), Some(ram)) = (path("state"), path("ram")) else {
                return Outcome::err("GenericError", "paramètres « state » et « ram » requis");
            };
            let req = SaveRequest {
                state,
                ram,
                disk_clone: path("disk-clone"),
            };
            if !crate::usbhub::attached().is_empty() {
                return Outcome::err("GenericError", "un appareil USB est branché à la VM");
            }
            match ctl.save_state(&req) {
                Ok(i) => Outcome::ret(json!({
                    "state-bytes": i.state_bytes,
                    "ram-bytes": i.ram_bytes,
                    "steps-ms": i.steps.iter().map(|(k, v)| (k.clone(), json!(v)))
                        .collect::<serde_json::Map<_, _>>(),
                })),
                Err(e) => Outcome::err("GenericError", e),
            }
        }
        "fv-load-state" => {
            let path = |k: &str| args.get(k).and_then(Value::as_str).map(PathBuf::from);
            let (Some(state), Some(ram)) = (path("state"), path("ram")) else {
                return Outcome::err("GenericError", "paramètres « state » et « ram » requis");
            };
            match ctl.load_state(&LoadRequest { state, ram }) {
                Ok(()) => Outcome::ret(json!({})),
                Err(e) => Outcome::err("GenericError", e),
            }
        }
        // Câble d'une carte réseau (même commande que QEMU) : `name` = identifiant `netN`.
        "set_link" => {
            let (Some(name), Some(up)) = (
                args.get("name").and_then(Value::as_str),
                args.get("up").and_then(Value::as_bool),
            ) else {
                return Outcome::err("GenericError", "paramètres « name » et « up » requis");
            };
            match crate::dev::virtio_net::set_link(name, up) {
                Ok(()) => Outcome::ret(json!({})),
                Err(e) => Outcome::err("DeviceNotFound", e),
            }
        }
        // Place des écrans sur le bureau de l'invité : `screens` = [[x, y, largeur, hauteur], …], principal d'abord.
        "fv-screens" => {
            let rects = args.get("screens").cloned().unwrap_or(Value::Null);
            let Ok(rects) = serde_json::from_value::<Vec<(i32, i32, u32, u32)>>(rects) else {
                return Outcome::err("GenericError", "paramètre « screens » invalide");
            };
            let rects = rects
                .into_iter()
                .map(|(x, y, width, height)| crate::screens::Rect {
                    x,
                    y,
                    width,
                    height,
                });
            match crate::screens::set_layout(rects.collect()) {
                Ok(()) => Outcome::ret(json!({})),
                Err(e) => Outcome::err("GenericError", e),
            }
        }
        // Appareils USB du Mac : `id` vient de `fvctl usb list`.
        "fv-usb-list" => Outcome::ret(json!(crate::usbhub::attached())),
        "fv-usb-attach" | "fv-usb-detach" => {
            let Some(id) = args.get("id").and_then(Value::as_str) else {
                return Outcome::err("GenericError", "paramètre « id » requis");
            };
            let r = if ctl.paused() {
                // Le branchement attendrait la reprise en bloquant les autres commandes USB.
                Err("la VM est en pause : reprenez-la d'abord".into())
            } else if cmd == "fv-usb-attach" {
                crate::usbhub::attach(id)
            } else {
                crate::usbhub::detach(id)
            };
            match r {
                Ok(()) => Outcome::ret(json!({})),
                Err(e) => Outcome::err("GenericError", e),
            }
        }
        "fv-resize" => fv_resize(console, args),
        "screendump" => screendump(console, args),
        "send-key" => send_key(console, args),
        other => Outcome::err(
            "CommandNotFound",
            format!("The command {other} has not been found"),
        ),
    }
}

/// Traite une ligne de commande JSON ; renvoie la réponse et l'action à faire ensuite.
/// `fv-resize {width, height}` : demande à l'invité de changer de résolution (même chemin que le
/// `SetDesktopSize` du VNC : nouvelle taille dans `GET_DISPLAY_INFO` et l'EDID, puis évènement de
/// changement de configuration du GPU virtio). Sert à `fvctl display` quand l'app n'est pas là.
fn fv_resize(console: &dyn Console, args: &Value) -> Outcome {
    let dim = |k: &str| {
        args.get(k)
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
    };
    let (Some(w), Some(h)) = (dim("width"), dim("height")) else {
        return Outcome::err("GenericError", "paramètres « width » et « height » requis");
    };
    if console.request_resize(w, h) {
        Outcome::ret(json!({}))
    } else {
        Outcome::err(
            "GenericError",
            format!("taille {w}x{h} refusée (hors bornes ou écran sans GPU virtio)"),
        )
    }
}

fn handle_line(line: &str, ctl: &dyn Control, console: &dyn Console) -> Outcome {
    let v: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return Outcome::err("GenericError", format!("JSON invalide : {e}")),
    };
    let Some(cmd) = v.get("execute").and_then(Value::as_str) else {
        return Outcome::err("GenericError", "membre « execute » manquant");
    };
    let args = v.get("arguments").cloned().unwrap_or(Value::Null);
    let mut out = execute(cmd, &args, ctl, console);
    if let Some(id) = v.get("id") {
        out.reply["id"] = id.clone();
    }
    out
}

fn serve_client(stream: UnixStream, ctl: Arc<dyn Control>, console: Arc<dyn Console>) {
    let Ok(mut w) = stream.try_clone() else {
        return;
    };
    let _ = w.set_write_timeout(Some(Duration::from_secs(5)));
    let send = |w: &mut UnixStream, v: &Value| -> io::Result<()> {
        let mut s = v.to_string();
        s.push('\n');
        w.write_all(s.as_bytes())
    };
    if send(&mut w, &greeting()).is_err() {
        return;
    }
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        let out = handle_line(&line, ctl.as_ref(), console.as_ref());
        if send(&mut w, &out.reply).is_err() {
            return;
        }
        if let Some(act) = out.after {
            act(ctl.as_ref());
        }
    }
}

/// Attend une connexion (ou `limit`) sans réveils à vide.
pub(crate) fn wait_readable(fd: &impl std::os::fd::AsRawFd, limit: Duration) {
    let mut p = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: un seul pollfd valide, sur un descripteur emprunté pendant l'appel.
    unsafe { libc::poll(&mut p, 1, limit.as_millis() as libc::c_int) };
}

/// Attente maximale d'une connexion ; l'arrêt du serveur la coupe en se connectant lui-même.
pub(crate) const ACCEPT_WAIT: Duration = Duration::from_secs(2);

/// Serveur de contrôle sur un socket Unix.
pub struct CtlServer {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl CtlServer {
    pub fn serve(
        path: &Path,
        ctl: Arc<dyn Control>,
        console: Arc<dyn Console>,
    ) -> io::Result<Self> {
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let st = stop.clone();
        let thread = std::thread::Builder::new()
            .name("ctl-accept".into())
            .spawn(move || {
                while !st.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let (ctl, console) = (ctl.clone(), console.clone());
                            let _ = std::thread::Builder::new()
                                .name("ctl-client".into())
                                .spawn(move || serve_client(stream, ctl, console));
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            wait_readable(&listener, ACCEPT_WAIT);
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(100)),
                    }
                }
            })?;
        Ok(Self {
            path: path.to_path_buf(),
            stop,
            thread: Some(thread),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = UnixStream::connect(&self.path);
            let _ = t.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for CtlServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::FrameRef;
    use std::io::Read;
    use std::sync::atomic::AtomicU32;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeCtl {
        power: AtomicU32,
        resets: AtomicU32,
        quits: AtomicU32,
        refuse_power: AtomicBool,
    }
    impl Control for FakeCtl {
        fn powerdown(&self) -> Result<(), String> {
            if self.refuse_power.load(Ordering::SeqCst) {
                return Err("pas d'ACPI".into());
            }
            self.power.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn reset(&self) {
            self.resets.fetch_add(1, Ordering::SeqCst);
        }
        fn quit(&self) {
            self.quits.fetch_add(1, Ordering::SeqCst);
        }
        fn running(&self) -> bool {
            true
        }
    }

    #[derive(Default)]
    struct FakeConsole {
        keys: Mutex<Vec<(u16, bool)>>,
        no_frame: AtomicBool,
    }
    impl Console for FakeConsole {
        fn generation(&self) -> Option<u64> {
            None
        }
        fn with_frame(&self, f: &mut dyn FnMut(FrameRef<'_>)) -> bool {
            if self.no_frame.load(Ordering::SeqCst) {
                return false;
            }
            let px: Vec<u8> = (0..6u8).flat_map(|i| [i, 2 * i, 3 * i, 0]).collect();
            f(FrameRef {
                width: 3,
                height: 2,
                pixels: &px,
            });
            true
        }
        fn request_resize(&self, w: u32, _: u32) -> bool {
            w >= 640
        }
        fn key(&self, evdev: u16, down: bool) {
            self.keys.lock().unwrap().push((evdev, down));
        }
        fn pointer(&self, _: u32, _: u32, _: u8, _: u32, _: u32) {}
        fn leds(&self) -> Option<u8> {
            None
        }
    }

    struct Session {
        r: BufReader<UnixStream>,
        w: UnixStream,
    }

    impl Session {
        fn open(path: &Path) -> Self {
            let s = UnixStream::connect(path).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut me = Self {
                r: BufReader::new(s.try_clone().unwrap()),
                w: s,
            };
            let g = me.read();
            assert!(g.get("QMP").is_some(), "salutation : {g}");
            me
        }
        fn read(&mut self) -> Value {
            let mut l = String::new();
            self.r.read_line(&mut l).unwrap();
            serde_json::from_str(&l).unwrap()
        }
        fn call(&mut self, v: Value) -> Value {
            self.w.write_all(format!("{v}\n").as_bytes()).unwrap();
            self.read()
        }
    }

    fn setup() -> (
        CtlServer,
        Arc<FakeCtl>,
        Arc<FakeConsole>,
        tempfile::TempDir,
        PathBuf,
    ) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("qmp.sock");
        let (c, k) = (
            Arc::new(FakeCtl::default()),
            Arc::new(FakeConsole::default()),
        );
        let s = CtlServer::serve(&p, c.clone(), k.clone()).unwrap();
        (s, c, k, d, p)
    }

    #[test]
    fn negociation_statut_et_commande_inconnue() {
        let (_s, _c, _k, _d, p) = setup();
        let mut q = Session::open(&p);
        assert_eq!(
            q.call(json!({"execute": "qmp_capabilities"})),
            json!({"return": {}})
        );
        let st = q.call(json!({"execute": "query-status", "id": 7}));
        assert_eq!(st["return"]["status"], "running");
        assert_eq!(st["return"]["running"], true);
        assert_eq!(st["id"], 7);
        let e = q.call(json!({"execute": "migrate"}));
        assert_eq!(e["error"]["class"], "CommandNotFound");
        assert_eq!(q.call(json!({"nope": 1}))["error"]["class"], "GenericError");
        q.w.write_all(b"pas du json\n").unwrap();
        assert!(q.read()["error"]["desc"].as_str().unwrap().contains("JSON"));
    }

    #[test]
    fn fv_resize_demande_une_taille_a_l_invite() {
        let (_s, _c, _k, _d, p) = setup();
        let mut q = Session::open(&p);
        q.call(json!({"execute": "qmp_capabilities"}));
        let ok =
            q.call(json!({"execute": "fv-resize", "arguments": {"width": 1280, "height": 800}}));
        assert_eq!(ok, json!({"return": {}}));
        let refus =
            q.call(json!({"execute": "fv-resize", "arguments": {"width": 100, "height": 100}}));
        assert_eq!(refus["error"]["class"], "GenericError");
        let manque = q.call(json!({"execute": "fv-resize", "arguments": {"width": 1280}}));
        assert!(manque["error"]["desc"].as_str().unwrap().contains("height"));
    }

    #[test]
    fn arret_reset_et_quit() {
        let (_s, c, _k, _d, p) = setup();
        let mut q = Session::open(&p);
        q.call(json!({"execute": "qmp_capabilities"}));
        assert_eq!(
            q.call(json!({"execute": "system_powerdown"})),
            json!({"return": {}})
        );
        assert_eq!(c.power.load(Ordering::SeqCst), 1);
        c.refuse_power.store(true, Ordering::SeqCst);
        let e = q.call(json!({"execute": "system_powerdown"}));
        assert_eq!(e["error"]["desc"], "pas d'ACPI");
        assert_eq!(
            q.call(json!({"execute": "system_reset"})),
            json!({"return": {}})
        );
        assert_eq!(q.call(json!({"execute": "quit"})), json!({"return": {}}));
        let t = std::time::Instant::now();
        while c.quits.load(Ordering::SeqCst) == 0 && t.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(c.resets.load(Ordering::SeqCst), 1);
        assert_eq!(c.quits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn capture_d_ecran_en_png() {
        let (_s, _c, k, d, p) = setup();
        let mut q = Session::open(&p);
        let out = d.path().join("shot.png");
        let r = q.call(json!({"execute": "screendump",
            "arguments": {"filename": out.to_string_lossy(), "format": "png"}}));
        assert_eq!(r, json!({"return": {}}));
        let mut bytes = Vec::new();
        std::fs::File::open(&out)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(&bytes[1..4], b"PNG");
        let dec = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = dec.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (3, 2));
        assert_eq!(
            &buf[3..6],
            &[3, 2, 1],
            "pixel 1 : octets B,G,R = 1,2,3 -> RVB 3,2,1"
        );
        // Sans écran, erreur claire ; format inconnu refusé.
        k.no_frame.store(true, Ordering::SeqCst);
        let e = q.call(json!({"execute": "screendump", "arguments": {"filename": "/x.png"}}));
        assert!(e["error"]["desc"].as_str().unwrap().contains("écran"));
        let e = q.call(
            json!({"execute": "screendump", "arguments": {"filename": "/x", "format": "ppm"}}),
        );
        assert_eq!(e["error"]["class"], "GenericError");
        let e = q.call(json!({"execute": "screendump"}));
        assert!(e["error"]["desc"].as_str().unwrap().contains("filename"));
    }

    #[test]
    fn envoi_de_touches() {
        let (_s, _c, k, _d, p) = setup();
        let mut q = Session::open(&p);
        let r = q.call(json!({"execute": "send-key", "arguments": {
            "keys": [{"type": "qcode", "data": "ctrl"}, {"type": "qcode", "data": "alt"},
                     {"type": "qcode", "data": "delete"}], "hold-time": 5}}));
        assert_eq!(r, json!({"return": {}}));
        assert_eq!(
            *k.keys.lock().unwrap(),
            vec![
                (29, true),
                (56, true),
                (111, true),
                (111, false),
                (56, false),
                (29, false)
            ]
        );
        let e = q.call(json!({"execute": "send-key", "arguments": {"keys": [{"type": "qcode", "data": "zzz"}]}}));
        assert!(e["error"]["desc"].as_str().unwrap().contains("zzz"));
        let e = q.call(json!({"execute": "send-key", "arguments": {"keys": [{"type": "x"}]}}));
        assert_eq!(e["error"]["class"], "GenericError");
        let r = q.call(json!({"execute": "send-key", "arguments": {
            "keys": [{"type": "number", "data": 30}], "hold-time": 1}}));
        assert_eq!(r, json!({"return": {}}));
        assert_eq!(k.keys.lock().unwrap()[6], (30, true));
    }

    #[test]
    fn arret_propre_supprime_le_socket() {
        let (mut s, _c, _k, _d, p) = setup();
        assert!(p.exists());
        s.shutdown();
        assert!(!p.exists());
    }
}
