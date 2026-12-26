//! Serveur VNC (RFB 3.8) sur socket Unix : l'écran, le clavier et le pointeur d'une VM native
//! pour l'app Ferrovisor, au même endroit et avec les mêmes extensions que le VNC de QEMU.
//!
//! Prise en charge : sécurité « None », encodage Raw (le serveur ne propose rien de plus : sur un
//! socket local le coût est négligeable), pseudo-encodages ExtendedDesktopSize (et
//! `SetDesktopSize` du client, transmis à l'invité), DesktopSize, QEMU Extended Key Event et QEMU
//! LED State. Le curseur que l'invité confie à la carte graphique (Linux) part par le
//! pseudo-encodage « Cursor With Alpha » : le client l'affiche à la place de celui du Mac. Les entrées sont des événements absolus (tablette) ou des touches (clavier).
//!
//! Chaque client a son thread : il lit les messages (délai court) et envoie les mises à jour
//! quand une requête est en attente et que l'image a changé (comparaison ligne par ligne avec ce
//! que ce client a déjà reçu : seules les bandes modifiées partent).

use std::collections::BTreeSet;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::console::{Console, CursorShape, FrameRef};
use crate::keymap;

pub const ENC_RAW: i32 = 0;
pub const ENC_DESKTOP_SIZE: i32 = -223;
pub const ENC_EXT_DESKTOP_SIZE: i32 = -308;
pub const ENC_QEMU_EXT_KEY: i32 = -258;
pub const ENC_QEMU_LED_STATE: i32 = -261;
/// « Cursor With Alpha » : encodage (Raw) puis pixels R, G, B, A prémultipliés.
pub const ENC_CURSOR_ALPHA: i32 = -314;
/// Propre à Ferrovisor : le client lit les images de la carte 3D par `image.sock` (voir `direct.rs`) et ne veut
/// pas de leurs pixels ici.
pub const ENC_FV_DIRECT: i32 = 0x4656_0001;

/// Taille annoncée tant que la machine n'a pas d'écran.
const DEFAULT_SIZE: (u32, u32) = (640, 480);
/// Période de scrutation d'un client (lecture avec délai).
const POLL: Duration = Duration::from_millis(12);
/// Même chose quand rien n'a bougé depuis [`REST_AFTER`] ; une entrée du client réveille aussitôt.
const REST_POLL: Duration = Duration::from_millis(33);
const REST_AFTER: Duration = Duration::from_millis(500);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Délai maximal pour recevoir la fin d'un message commencé.
const MESSAGE_TIMEOUT: Duration = Duration::from_secs(10);
/// Écart maximal (lignes) entre deux lignes modifiées d'une même bande.
const BAND_GAP: usize = 8;
const MAX_RECTS: usize = 12;
/// Intervalle minimal entre deux comparaisons d'image pour une source sans compteur.
const NO_GEN_INTERVAL: Duration = Duration::from_millis(40);

/// Format de pixel demandé par le client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PixelFormat {
    bpp: u8,
    big_endian: bool,
    max: [u16; 3],
    shift: [u8; 3],
}

impl PixelFormat {
    /// 32 bits, R<<16 | G<<8 | B, petit-boutiste : les octets B, G, R, X de la mémoire.
    const NATIVE: Self = Self {
        bpp: 32,
        big_endian: false,
        max: [255, 255, 255],
        shift: [16, 8, 0],
    };

    fn bytes(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0] = self.bpp;
        b[1] = if self.bpp == 32 { 24 } else { self.bpp };
        b[2] = u8::from(self.big_endian);
        b[3] = 1;
        for i in 0..3 {
            b[4 + 2 * i..6 + 2 * i].copy_from_slice(&self.max[i].to_be_bytes());
            b[10 + i] = self.shift[i];
        }
        b
    }

    fn parse(b: &[u8; 16]) -> Option<Self> {
        let bpp = b[0];
        let true_colour = b[3] != 0;
        if !true_colour || !matches!(bpp, 16 | 32) {
            return None;
        }
        let max = [
            u16::from_be_bytes([b[4], b[5]]),
            u16::from_be_bytes([b[6], b[7]]),
            u16::from_be_bytes([b[8], b[9]]),
        ];
        if max.contains(&0) {
            return None;
        }
        Some(Self {
            bpp,
            big_endian: b[2] != 0,
            max,
            shift: [b[10], b[11], b[12]],
        })
    }

    /// Convertit une ligne BGRX vers le format du client et l'ajoute à `out`.
    fn convert_row(&self, row: &[u8], out: &mut Vec<u8>) {
        if *self == Self::NATIVE {
            out.extend_from_slice(row);
            return;
        }
        for px in row.chunks_exact(4) {
            let (b, g, r) = (u32::from(px[0]), u32::from(px[1]), u32::from(px[2]));
            let v = (r * u32::from(self.max[0]) / 255) << self.shift[0]
                | (g * u32::from(self.max[1]) / 255) << self.shift[1]
                | (b * u32::from(self.max[2]) / 255) << self.shift[2];
            match (self.bpp, self.big_endian) {
                (32, false) => out.extend_from_slice(&v.to_le_bytes()),
                (32, true) => out.extend_from_slice(&v.to_be_bytes()),
                (_, false) => out.extend_from_slice(&(v as u16).to_le_bytes()),
                (_, true) => out.extend_from_slice(&(v as u16).to_be_bytes()),
            }
        }
    }
}

/// Un rectangle à envoyer : en-tête et charge utile déjà encodée.
struct OutRect {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    enc: i32,
    data: Vec<u8>,
}

fn encode_update(rects: &[OutRect]) -> Vec<u8> {
    // Réservé d'un coup : une image 4K fait 33 Mo, à ne pas recopier à chaque agrandissement.
    let len = 4 + rects.iter().map(|r| 12 + r.data.len()).sum::<usize>();
    let mut m = Vec::with_capacity(len);
    m.extend_from_slice(&[0u8, 0]);
    m.extend_from_slice(&(rects.len() as u16).to_be_bytes());
    for r in rects {
        for v in [r.x, r.y, r.w, r.h] {
            m.extend_from_slice(&v.to_be_bytes());
        }
        m.extend_from_slice(&r.enc.to_be_bytes());
        m.extend_from_slice(&r.data);
    }
    m
}

/// Rectangle ExtendedDesktopSize : `reason` 0 serveur, 1 ce client ; `status` 0 ou 1 à 4.
fn ext_size_rect(reason: u16, status: u16, w: u32, h: u32) -> OutRect {
    let mut d = vec![1u8, 0, 0, 0];
    d.extend_from_slice(&0u32.to_be_bytes()); // id de l'écran
    d.extend_from_slice(&[0, 0, 0, 0]); // x, y
    d.extend_from_slice(&(w as u16).to_be_bytes());
    d.extend_from_slice(&(h as u16).to_be_bytes());
    d.extend_from_slice(&0u32.to_be_bytes()); // drapeaux
    OutRect {
        x: reason,
        y: status,
        w: w as u16,
        h: h as u16,
        enc: ENC_EXT_DESKTOP_SIZE,
        data: d,
    }
}

/// Rectangle « Cursor With Alpha » : point actif en x, y ; 0 × 0 si l'invité masque son curseur.
fn cursor_rect(c: &CursorShape) -> OutRect {
    let mut data = Vec::with_capacity(4 + c.pixels.len());
    data.extend_from_slice(&ENC_RAW.to_be_bytes());
    for px in c.pixels.chunks_exact(4) {
        data.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    OutRect {
        x: c.hot_x as u16,
        y: c.hot_y as u16,
        w: c.width as u16,
        h: c.height as u16,
        enc: ENC_CURSOR_ALPHA,
        data,
    }
}

/// Bandes de lignes différentes entre `frame` et `shadow` (même largeur), avec leur étendue en
/// colonnes : `(x, y, w, h)` en pixels.
fn diff_bands(
    frame: &[u8],
    shadow: &[u8],
    w: usize,
    h: usize,
) -> Vec<(usize, usize, usize, usize)> {
    let stride = w * 4;
    let mut bands: Vec<(usize, usize)> = Vec::new(); // (première ligne, dernière ligne incluse)
    for y in 0..h {
        let a = &frame[y * stride..(y + 1) * stride];
        let b = &shadow[y * stride..(y + 1) * stride];
        if a != b {
            match bands.last_mut() {
                Some(last) if y - last.1 <= BAND_GAP => last.1 = y,
                _ => bands.push((y, y)),
            }
        }
    }
    if bands.len() > MAX_RECTS {
        let (first, last) = (bands[0].0, bands[bands.len() - 1].1);
        bands = vec![(first, last)];
    }
    bands
        .into_iter()
        .map(|(y0, y1)| {
            let (mut x0, mut x1) = (w, 0usize);
            for y in y0..=y1 {
                let a = &frame[y * stride..(y + 1) * stride];
                let b = &shadow[y * stride..(y + 1) * stride];
                if let Some(i) = a.iter().zip(b).position(|(p, q)| p != q) {
                    x0 = x0.min(i / 4);
                    let j = a.iter().zip(b).rposition(|(p, q)| p != q).unwrap_or(i);
                    x1 = x1.max(j / 4 + 1);
                }
            }
            if x1 <= x0 {
                (0, y0, w, y1 - y0 + 1)
            } else {
                (x0, y0, x1 - x0, y1 - y0 + 1)
            }
        })
        .collect()
}

struct Client {
    stream: UnixStream,
    console: Arc<dyn Console>,
    stop: Arc<AtomicBool>,
    pf: PixelFormat,
    enc_ext_size: bool,
    enc_desktop_size: bool,
    enc_ext_key: bool,
    enc_led: bool,
    enc_cursor: bool,
    enc_direct: bool,
    /// Images de la carte 3D : l'écran principal seulement.
    direct: Option<&'static crate::direct::Direct>,
    /// Pixels non envoyés en ce moment : l'app lit l'image elle-même.
    quiet: bool,
    /// Dernière forme de curseur envoyée.
    last_cursor: Option<Arc<CursorShape>>,
    ext_announced: bool,
    ext_key_sent: bool,
    last_leds: Option<u8>,
    /// Requête de mise à jour en attente (vrai : non incrémentale).
    pending: Option<bool>,
    force_full: bool,
    /// Taille de l'écran telle que ce client la connaît, et ce qu'il a reçu (BGRX).
    size: (u32, u32),
    shadow: Vec<u8>,
    last_gen: Option<u64>,
    last_poll: Instant,
    keys_down: BTreeSet<u16>,
    buttons: u8,
    last_pos: (u32, u32),
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    )
}

impl Client {
    /// Lit exactement `buf.len()` octets (la lecture a un délai court : on réessaie).
    fn read_full(&mut self, buf: &mut [u8]) -> io::Result<()> {
        let start = Instant::now();
        let mut at = 0;
        while at < buf.len() {
            match self.stream.read(&mut buf[at..]) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => at += n,
                Err(e) if is_timeout(&e) => {
                    if self.stop.load(Ordering::Relaxed) || start.elapsed() > MESSAGE_TIMEOUT {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn skip(&mut self, mut n: usize) -> io::Result<()> {
        let mut buf = [0u8; 4096];
        while n > 0 {
            let k = n.min(buf.len());
            self.read_full(&mut buf[..k])?;
            n -= k;
        }
        Ok(())
    }

    fn u8(&mut self) -> io::Result<u8> {
        let mut b = [0u8; 1];
        self.read_full(&mut b)?;
        Ok(b[0])
    }
    fn u16(&mut self) -> io::Result<u16> {
        let mut b = [0u8; 2];
        self.read_full(&mut b)?;
        Ok(u16::from_be_bytes(b))
    }
    fn u32(&mut self) -> io::Result<u32> {
        let mut b = [0u8; 4];
        self.read_full(&mut b)?;
        Ok(u32::from_be_bytes(b))
    }

    fn handshake(&mut self, name: &str) -> io::Result<()> {
        self.stream.write_all(b"RFB 003.008\n")?;
        let mut ver = [0u8; 12];
        self.read_full(&mut ver)?;
        if &ver[..4] != b"RFB " || ver[11] != b'\n' {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bannière RFB invalide",
            ));
        }
        let minor: u32 = std::str::from_utf8(&ver[8..11])
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(3);
        if minor >= 7 {
            self.stream.write_all(&[1, 1])?; // un type : None
            if self.u8()? != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "sécurité refusée",
                ));
            }
            if minor >= 8 {
                self.stream.write_all(&0u32.to_be_bytes())?;
            }
        } else {
            self.stream.write_all(&1u32.to_be_bytes())?; // RFB 3.3 : serveur impose None
        }
        let _shared = self.u8()?;
        // ServerInit : taille courante (ou celle par défaut), format natif, nom.
        let (w, h) = {
            let mut s = DEFAULT_SIZE;
            self.console.with_frame(&mut |f| s = (f.width, f.height));
            s
        };
        self.size = (w, h);
        self.shadow = vec![0; w as usize * h as usize * 4];
        let mut init = Vec::new();
        init.extend_from_slice(&(w as u16).to_be_bytes());
        init.extend_from_slice(&(h as u16).to_be_bytes());
        init.extend_from_slice(&PixelFormat::NATIVE.bytes());
        init.extend_from_slice(&(name.len() as u32).to_be_bytes());
        init.extend_from_slice(name.as_bytes());
        self.stream.write_all(&init)
    }

    fn run(&mut self) -> io::Result<()> {
        let (mut last_activity, mut last_gen, mut resting) =
            (Instant::now(), self.console.generation(), false);
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let mut t = [0u8; 1];
            match self.stream.read(&mut t) {
                Ok(0) => return Ok(()),
                Ok(_) => {
                    last_activity = Instant::now();
                    self.message(t[0])?;
                }
                Err(e) if is_timeout(&e) => {}
                Err(e) => return Err(e),
            }
            self.try_update()?;
            let gen = self.console.generation();
            if gen != last_gen {
                last_gen = gen;
                last_activity = Instant::now();
            }
            let rest = last_activity.elapsed() >= REST_AFTER;
            if rest != resting {
                resting = rest;
                let _ = self
                    .stream
                    .set_read_timeout(Some(if rest { REST_POLL } else { POLL }));
            }
        }
    }

    fn message(&mut self, kind: u8) -> io::Result<()> {
        match kind {
            0 => {
                self.skip(3)?;
                let mut b = [0u8; 16];
                self.read_full(&mut b)?;
                if let Some(pf) = PixelFormat::parse(&b) {
                    self.pf = pf;
                    self.force_full = true;
                }
            }
            2 => {
                self.skip(1)?;
                let n = self.u16()?;
                let (mut ext, mut dsk, mut key, mut led) = (false, false, false, false);
                let (mut cursor, mut direct) = (false, false);
                for _ in 0..n {
                    match self.u32()? as i32 {
                        ENC_EXT_DESKTOP_SIZE => ext = true,
                        ENC_DESKTOP_SIZE => dsk = true,
                        ENC_QEMU_EXT_KEY => key = true,
                        ENC_QEMU_LED_STATE => led = true,
                        ENC_CURSOR_ALPHA => cursor = true,
                        ENC_FV_DIRECT => direct = true,
                        _ => {}
                    }
                }
                self.enc_ext_size = ext;
                self.enc_desktop_size = dsk;
                self.enc_ext_key = key;
                self.enc_led = led;
                self.enc_cursor = cursor;
                if direct != self.enc_direct {
                    self.enc_direct = direct;
                    if let Some(d) = self.direct {
                        d.watch(!direct);
                    }
                }
            }
            3 => {
                let incremental = self.u8()? != 0;
                self.skip(8)?; // x, y, largeur, hauteur : toute la surface est servie
                self.pending = Some(!incremental);
                if !incremental {
                    self.force_full = true;
                }
            }
            4 => {
                let down = self.u8()? != 0;
                self.skip(2)?;
                let sym = self.u32()?;
                if let Some(k) = keymap::keysym_to_evdev(sym) {
                    self.key(k, down);
                }
            }
            5 => {
                let buttons = self.u8()?;
                let x = u32::from(self.u16()?);
                let y = u32::from(self.u16()?);
                self.buttons = buttons;
                self.last_pos = (x, y);
                self.console
                    .pointer(x, y, buttons, self.size.0, self.size.1);
            }
            6 => {
                self.skip(3)?;
                let n = self.u32()? as usize;
                self.skip(n)?;
            }
            248 => {
                // ClientFence : ignoré (pas de synchronisation à garantir ici).
                self.skip(3 + 4)?;
                let n = usize::from(self.u8()?);
                self.skip(n)?;
            }
            251 => {
                self.skip(1)?;
                let w = u32::from(self.u16()?);
                let h = u32::from(self.u16()?);
                let n = usize::from(self.u8()?);
                self.skip(1 + 16 * n)?;
                let ok = self.console.request_resize(w, h);
                // 4 : demande transmise à l'invité (la taille changera si et quand il l'applique) ;
                // 1 : refusé (source sans redimensionnement).
                let status = if ok { 4 } else { 1 };
                let r = ext_size_rect(1, status, self.size.0, self.size.1);
                self.stream.write_all(&encode_update(&[r]))?;
            }
            255 => match self.u8()? {
                0 => {
                    let down = self.u16()? != 0;
                    let _sym = self.u32()?;
                    let code = self.u32()?;
                    if let Some(k) = keymap::xt_to_evdev(code) {
                        self.key(k, down);
                    }
                }
                1 => self.skip(2)?, // audio : ignoré
                s => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("message QEMU inconnu {s}"),
                    ))
                }
            },
            t => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("message client inconnu {t}"),
                ))
            }
        }
        Ok(())
    }

    fn key(&mut self, code: u16, down: bool) {
        if down {
            self.keys_down.insert(code);
        } else {
            self.keys_down.remove(&code);
        }
        self.console.key(code, down);
    }

    /// Relâche tout ce que ce client tenait enfoncé (déconnexion).
    fn release_all(&mut self) {
        for k in std::mem::take(&mut self.keys_down) {
            self.console.key(k, false);
        }
        if self.buttons != 0 {
            self.buttons = 0;
            let (x, y) = self.last_pos;
            self.console.pointer(x, y, 0, self.size.0, self.size.1);
        }
    }

    /// Envoie une mise à jour si une requête attend et qu'il y a quelque chose à dire.
    fn try_update(&mut self) -> io::Result<()> {
        let Some(_) = self.pending else {
            return Ok(());
        };
        let quiet = self.enc_direct && self.direct.is_some_and(|d| d.showing());
        if self.quiet && !quiet {
            // L'écran repasse par ici : ce client n'a pas vu les dernières images.
            self.force_full = true;
        }
        self.quiet = quiet;
        let gen = self.console.generation();
        let leds = self.console.leds();
        let led_change = self.enc_led && leds.is_some() && leds != self.last_leds;
        // Une forme oubliée (machine réinitialisée) s'annonce comme un curseur masqué.
        let cursor = match self.console.cursor().1 {
            None if self.last_cursor.is_some() => Some(Arc::new(CursorShape::default())),
            c => c,
        };
        let cursor_change = self.enc_cursor && cursor != self.last_cursor;
        let announce_ext = self.enc_ext_size && !self.ext_announced;
        let announce_key = self.enc_ext_key && !self.ext_key_sent;
        let unchanged = !self.force_full && gen.is_some() && gen == self.last_gen;
        if unchanged && !led_change && !cursor_change && !announce_ext && !announce_key {
            return Ok(());
        }

        // Sources sans compteur (ramfb) : on ne compare l'image que de temps en temps.
        if gen.is_none() && !self.force_full && self.last_poll.elapsed() < NO_GEN_INTERVAL {
            if !(led_change || cursor_change || announce_ext || announce_key) {
                return Ok(());
            }
        } else {
            self.last_poll = Instant::now();
        }

        let console = self.console.clone();
        let mut rects: Vec<OutRect> = Vec::new();
        let mut size_changed = false;
        let force_full = self.force_full;
        let cur_size = self.size;
        let black;
        {
            let mut process = |fr: FrameRef<'_>| {
                let (w, h) = (fr.width, fr.height);
                let resized = (w, h) != self.size;
                if resized {
                    self.size = (w, h);
                    self.shadow = vec![0; w as usize * h as usize * 4];
                    size_changed = true;
                }
                let full = resized || force_full;
                let regions: Vec<(usize, usize, usize, usize)> = if quiet {
                    Vec::new()
                } else if full {
                    vec![(0, 0, w as usize, h as usize)]
                } else if unchanged {
                    Vec::new()
                } else {
                    diff_bands(fr.pixels, &self.shadow, w as usize, h as usize)
                };
                let stride = w as usize * 4;
                for (x, y, rw, rh) in regions {
                    let mut data = Vec::with_capacity(rw * rh * 4);
                    for row in y..y + rh {
                        let src = &fr.pixels[row * stride + x * 4..row * stride + (x + rw) * 4];
                        self.shadow[row * stride + x * 4..row * stride + (x + rw) * 4]
                            .copy_from_slice(src);
                        self.pf.convert_row(src, &mut data);
                    }
                    rects.push(OutRect {
                        x: x as u16,
                        y: y as u16,
                        w: rw as u16,
                        h: rh as u16,
                        enc: ENC_RAW,
                        data,
                    });
                }
            };
            if !console.with_frame(&mut process) {
                // Pas d'écran : image noire à la taille connue du client.
                black = vec![0u8; cur_size.0 as usize * cur_size.1 as usize * 4];
                if force_full {
                    process(FrameRef {
                        width: cur_size.0,
                        height: cur_size.1,
                        pixels: &black,
                    });
                }
            }
        }
        self.last_gen = gen;
        self.force_full = false;

        // Pseudo-rectangles d'abord (le client doit redimensionner avant de recevoir les pixels).
        let mut out: Vec<OutRect> = Vec::new();
        if announce_key {
            self.ext_key_sent = true;
            out.push(OutRect {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
                enc: ENC_QEMU_EXT_KEY,
                data: Vec::new(),
            });
        }
        if self.enc_ext_size && (announce_ext || size_changed) {
            self.ext_announced = true;
            out.push(ext_size_rect(0, 0, self.size.0, self.size.1));
        } else if self.enc_desktop_size && size_changed {
            out.push(OutRect {
                x: 0,
                y: 0,
                w: self.size.0 as u16,
                h: self.size.1 as u16,
                enc: ENC_DESKTOP_SIZE,
                data: Vec::new(),
            });
        }
        if led_change {
            self.last_leds = leds;
            out.push(OutRect {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
                enc: ENC_QEMU_LED_STATE,
                data: vec![leds.unwrap_or(0)],
            });
        }
        if cursor_change {
            if let Some(c) = &cursor {
                out.push(cursor_rect(c));
            }
            self.last_cursor = cursor;
        }
        out.append(&mut rects);
        if out.is_empty() {
            // Requête non incrémentale sans changement : le client attend une réponse.
            if self.pending == Some(true) {
                out.push(OutRect {
                    x: 0,
                    y: 0,
                    w: 0,
                    h: 0,
                    enc: ENC_RAW,
                    data: Vec::new(),
                });
            } else {
                return Ok(());
            }
        }
        self.pending = None;
        self.stream.write_all(&encode_update(&out))
    }
}

/// Serveur en écoute sur un socket Unix.
pub struct VncServer {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl VncServer {
    /// Écoute sur `path` (un socket existant est remplacé) ; `name` : nom annoncé aux clients ; `main` : écran principal.
    pub fn serve(
        path: &Path,
        console: Arc<dyn Console>,
        name: &str,
        main: bool,
    ) -> io::Result<Self> {
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let (st, nm) = (stop.clone(), name.to_string());
        let thread = std::thread::Builder::new()
            .name("vnc-accept".into())
            .spawn(move || {
                while !st.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let (console, stop, name) = (console.clone(), st.clone(), nm.clone());
                            let _ = std::thread::Builder::new()
                                .name("vnc-client".into())
                                .spawn(move || serve_client(stream, console, stop, &name, main));
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            crate::ctl::wait_readable(&listener, crate::ctl::ACCEPT_WAIT);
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

    /// Arrête l'écoute et supprime le socket.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = UnixStream::connect(&self.path);
            let _ = t.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for VncServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn serve_client(
    stream: UnixStream,
    console: Arc<dyn Console>,
    stop: Arc<AtomicBool>,
    name: &str,
    main: bool,
) {
    let direct = crate::direct::direct().filter(|_| main);
    let _ = stream.set_read_timeout(Some(POLL));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let mut c = Client {
        stream,
        console,
        stop,
        pf: PixelFormat::NATIVE,
        enc_ext_size: false,
        enc_desktop_size: false,
        enc_ext_key: false,
        enc_led: false,
        enc_cursor: false,
        enc_direct: false,
        direct,
        quiet: false,
        last_cursor: None,
        ext_announced: false,
        ext_key_sent: false,
        last_leds: None,
        pending: None,
        force_full: true,
        size: DEFAULT_SIZE,
        shadow: Vec::new(),
        last_gen: None,
        last_poll: Instant::now(),
        keys_down: BTreeSet::new(),
        buttons: 0,
        last_pos: (0, 0),
    };
    if c.handshake(name).is_ok() {
        let watch = |on| {
            if let Some(d) = direct {
                d.watch(on);
            }
        };
        watch(true);
        let _ = c.run();
        if !c.enc_direct {
            watch(false);
        }
    }
    c.release_all();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::sync::Mutex;

    /// Console d'essai : image modifiable, entrées enregistrées.
    /// Appel `pointer` : (x, y, boutons, largeur, hauteur).
    type PointerCall = (u32, u32, u8, u32, u32);

    struct Mock {
        frame: Mutex<(u32, u32, Vec<u8>)>,
        gen: AtomicU64,
        keys: Mutex<Vec<(u16, bool)>>,
        pointer: Mutex<Vec<PointerCall>>,
        resizes: Mutex<Vec<(u32, u32)>>,
        resizable: AtomicBool,
        leds: Mutex<Option<u8>>,
        cursor: Mutex<(u64, Option<Arc<CursorShape>>)>,
    }

    impl Mock {
        fn new(w: u32, h: u32) -> Arc<Self> {
            Arc::new(Self {
                frame: Mutex::new((w, h, vec![0; (w * h * 4) as usize])),
                gen: AtomicU64::new(1),
                keys: Mutex::new(Vec::new()),
                pointer: Mutex::new(Vec::new()),
                resizes: Mutex::new(Vec::new()),
                resizable: AtomicBool::new(true),
                leds: Mutex::new(None),
                cursor: Mutex::new((0, None)),
            })
        }
        fn set_pixel(&self, x: u32, y: u32, bgr: [u8; 3]) {
            let mut f = self.frame.lock().unwrap();
            let i = ((y * f.0 + x) * 4) as usize;
            f.2[i..i + 3].copy_from_slice(&bgr);
            self.gen.fetch_add(1, Ordering::SeqCst);
        }
        fn set_size(&self, w: u32, h: u32, fill: [u8; 3]) {
            let mut f = self.frame.lock().unwrap();
            *f = (
                w,
                h,
                (0..w * h)
                    .flat_map(|_| [fill[0], fill[1], fill[2], 0])
                    .collect(),
            );
            self.gen.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Console for Mock {
        fn generation(&self) -> Option<u64> {
            Some(self.gen.load(Ordering::SeqCst))
        }
        fn with_frame(&self, f: &mut dyn FnMut(FrameRef<'_>)) -> bool {
            let fr = self.frame.lock().unwrap();
            f(FrameRef {
                width: fr.0,
                height: fr.1,
                pixels: &fr.2,
            });
            true
        }
        fn request_resize(&self, w: u32, h: u32) -> bool {
            self.resizes.lock().unwrap().push((w, h));
            self.resizable.load(Ordering::SeqCst)
        }
        fn key(&self, evdev: u16, down: bool) {
            self.keys.lock().unwrap().push((evdev, down));
        }
        fn pointer(&self, x: u32, y: u32, buttons: u8, w: u32, h: u32) {
            self.pointer.lock().unwrap().push((x, y, buttons, w, h));
        }
        fn leds(&self) -> Option<u8> {
            *self.leds.lock().unwrap()
        }
        fn cursor(&self) -> (u64, Option<Arc<CursorShape>>) {
            self.cursor.lock().unwrap().clone()
        }
    }

    /// Client RFB d'essai écrit à la main (indépendant de fv-display).
    struct TestClient {
        s: UnixStream,
        size: (u16, u16),
    }

    #[derive(Debug, PartialEq)]
    struct Rect {
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        enc: i32,
        data: Vec<u8>,
    }

    impl TestClient {
        fn connect(path: &Path) -> Self {
            let s = UnixStream::connect(path).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut c = Self { s, size: (0, 0) };
            let mut ver = [0u8; 12];
            c.s.read_exact(&mut ver).unwrap();
            assert_eq!(&ver, b"RFB 003.008\n");
            c.s.write_all(b"RFB 003.008\n").unwrap();
            let mut sec = [0u8; 2];
            c.s.read_exact(&mut sec).unwrap();
            assert_eq!(sec, [1, 1]);
            c.s.write_all(&[1]).unwrap();
            let mut ok = [0u8; 4];
            c.s.read_exact(&mut ok).unwrap();
            assert_eq!(ok, [0; 4]);
            c.s.write_all(&[1]).unwrap();
            let mut init = [0u8; 24];
            c.s.read_exact(&mut init).unwrap();
            c.size = (
                u16::from_be_bytes([init[0], init[1]]),
                u16::from_be_bytes([init[2], init[3]]),
            );
            assert_eq!(&init[4..20], &PixelFormat::NATIVE.bytes());
            let n = u32::from_be_bytes(init[20..24].try_into().unwrap()) as usize;
            let mut name = vec![0u8; n];
            c.s.read_exact(&mut name).unwrap();
            assert_eq!(name, b"Ferrovisor test");
            c
        }

        fn encodings(&mut self, encs: &[i32]) {
            let mut m = vec![2u8, 0];
            m.extend_from_slice(&(encs.len() as u16).to_be_bytes());
            for e in encs {
                m.extend_from_slice(&e.to_be_bytes());
            }
            self.s.write_all(&m).unwrap();
        }

        fn request(&mut self, incremental: bool) {
            let mut m = vec![3u8, u8::from(incremental)];
            m.extend_from_slice(&[0, 0, 0, 0]);
            m.extend_from_slice(&self.size.0.to_be_bytes());
            m.extend_from_slice(&self.size.1.to_be_bytes());
            self.s.write_all(&m).unwrap();
        }

        fn update(&mut self) -> Vec<Rect> {
            let mut h = [0u8; 4];
            self.s.read_exact(&mut h).unwrap();
            assert_eq!(h[0], 0, "FramebufferUpdate");
            let n = u16::from_be_bytes([h[2], h[3]]);
            let mut out = Vec::new();
            for _ in 0..n {
                let mut r = [0u8; 12];
                self.s.read_exact(&mut r).unwrap();
                let g = |i: usize| u16::from_be_bytes([r[i], r[i + 1]]);
                let enc = i32::from_be_bytes(r[8..12].try_into().unwrap());
                let (x, y, w, h) = (g(0), g(2), g(4), g(6));
                let len = match enc {
                    ENC_RAW => usize::from(w) * usize::from(h) * 4,
                    ENC_EXT_DESKTOP_SIZE => 4 + 16,
                    ENC_QEMU_LED_STATE => 1,
                    ENC_CURSOR_ALPHA => 4 + usize::from(w) * usize::from(h) * 4,
                    _ => 0,
                };
                let mut data = vec![0u8; len];
                self.s.read_exact(&mut data).unwrap();
                if enc == ENC_EXT_DESKTOP_SIZE && y == 0 || enc == ENC_DESKTOP_SIZE {
                    self.size = (w, h);
                }
                out.push(Rect {
                    x,
                    y,
                    w,
                    h,
                    enc,
                    data,
                });
            }
            out
        }

        fn no_update_within(&mut self, ms: u64) -> bool {
            self.s
                .set_read_timeout(Some(Duration::from_millis(ms)))
                .unwrap();
            let mut b = [0u8; 1];
            let r = self.s.read(&mut b);
            self.s
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            matches!(r, Err(ref e) if is_timeout(e))
        }
    }

    fn server(mock: &Arc<Mock>) -> (VncServer, tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("vnc.sock");
        let s = VncServer::serve(&p, mock.clone(), "Ferrovisor test", true).unwrap();
        (s, d, p)
    }

    #[test]
    fn premiere_mise_a_jour_annonce_les_extensions_et_envoie_l_image() {
        let mock = Mock::new(8, 4);
        mock.set_pixel(3, 2, [10, 20, 30]);
        *mock.leds.lock().unwrap() = Some(0b100);
        let (_s, _d, p) = server(&mock);
        let mut c = TestClient::connect(&p);
        assert_eq!(c.size, (8, 4));
        c.encodings(&[
            ENC_QEMU_EXT_KEY,
            ENC_QEMU_LED_STATE,
            ENC_EXT_DESKTOP_SIZE,
            ENC_DESKTOP_SIZE,
            1,
            0,
        ]);
        c.request(false);
        let rects = c.update();
        let encs: Vec<i32> = rects.iter().map(|r| r.enc).collect();
        assert_eq!(
            encs,
            vec![
                ENC_QEMU_EXT_KEY,
                ENC_EXT_DESKTOP_SIZE,
                ENC_QEMU_LED_STATE,
                ENC_RAW
            ]
        );
        let ext = &rects[1];
        assert_eq!(
            (ext.x, ext.y, ext.w, ext.h),
            (0, 0, 8, 4),
            "raison 0, statut 0"
        );
        assert_eq!(ext.data[0], 1, "un écran");
        assert_eq!(rects[2].data, vec![0b100]);
        let raw = &rects[3];
        assert_eq!((raw.x, raw.y, raw.w, raw.h), (0, 0, 8, 4));
        assert_eq!(
            &raw.data[(2 * 8 + 3) * 4..(2 * 8 + 3) * 4 + 4],
            &[10, 20, 30, 0],
            "BGRX"
        );
    }

    #[test]
    fn curseur_de_l_invite_envoye_quand_il_change() {
        let mock = Mock::new(8, 4);
        let (_s, _d, p) = server(&mock);
        let mut c = TestClient::connect(&p);
        c.encodings(&[ENC_CURSOR_ALPHA, 0]);
        c.request(false);
        assert_eq!(c.update().len(), 1, "aucun curseur défini : image seule");
        c.request(true);
        assert!(c.no_update_within(80));
        let shape = CursorShape {
            width: 2,
            height: 1,
            hot_x: 1,
            hot_y: 0,
            pixels: vec![1, 2, 3, 4, 5, 6, 7, 8],
        };
        *mock.cursor.lock().unwrap() = (1, Some(Arc::new(shape)));
        let r = c.update();
        assert_eq!(r.len(), 1, "le curseur part sans changement d'image");
        assert_eq!((r[0].x, r[0].y, r[0].w, r[0].h), (1, 0, 2, 1));
        assert_eq!(r[0].data, vec![0, 0, 0, 0, 3, 2, 1, 4, 7, 6, 5, 8]);
        // Forme oubliée (redémarrage) : annoncée une seule fois, comme masquée.
        *mock.cursor.lock().unwrap() = (2, None);
        c.request(true);
        let r = c.update();
        assert_eq!((r[0].enc, r[0].w, r[0].h), (ENC_CURSOR_ALPHA, 0, 0));
        c.request(true);
        assert!(c.no_update_within(80));
        // Un client qui ne demande pas l'encodage ne reçoit rien.
        let mut old = TestClient::connect(&p);
        old.encodings(&[0]);
        old.request(false);
        assert!(old.update().iter().all(|r| r.enc == ENC_RAW));
    }

    #[test]
    fn mise_a_jour_incrementale_borne_aux_lignes_et_colonnes_modifiees() {
        let mock = Mock::new(16, 16);
        let (_s, _d, p) = server(&mock);
        let mut c = TestClient::connect(&p);
        c.encodings(&[ENC_EXT_DESKTOP_SIZE]);
        c.request(false);
        c.update();
        // Rien n'a changé : pas de réponse à une requête incrémentale.
        c.request(true);
        assert!(c.no_update_within(150));
        // Deux pixels modifiés dans la même bande : un seul rectangle englobant.
        mock.set_pixel(4, 5, [1, 2, 3]);
        mock.set_pixel(9, 7, [4, 5, 6]);
        let rects = c.update();
        assert_eq!(rects.len(), 1);
        let r = &rects[0];
        assert_eq!((r.x, r.y, r.w, r.h), (4, 5, 6, 3));
        assert_eq!(r.data.len(), 6 * 3 * 4);
        assert_eq!(&r.data[0..3], &[1, 2, 3]);
        // Deux bandes éloignées : deux rectangles.
        c.request(true);
        mock.set_pixel(0, 0, [9, 9, 9]);
        mock.set_pixel(15, 15, [8, 8, 8]);
        let rects = c.update();
        assert_eq!(rects.len(), 2);
        assert_eq!(
            (rects[0].x, rects[0].y, rects[0].w, rects[0].h),
            (0, 0, 1, 1)
        );
        assert_eq!(
            (rects[1].x, rects[1].y, rects[1].w, rects[1].h),
            (15, 15, 1, 1)
        );
        // Requête non incrémentale sans changement : image complète quand même.
        c.request(false);
        let rects = c.update();
        assert_eq!((rects[0].w, rects[0].h), (16, 16));
    }

    #[test]
    fn changement_de_taille_de_l_invite() {
        let mock = Mock::new(8, 8);
        let (_s, _d, p) = server(&mock);
        let mut c = TestClient::connect(&p);
        c.encodings(&[ENC_EXT_DESKTOP_SIZE]);
        c.request(false);
        c.update();
        mock.set_size(12, 6, [7, 8, 9]);
        c.request(true);
        let rects = c.update();
        assert_eq!(rects[0].enc, ENC_EXT_DESKTOP_SIZE);
        assert_eq!(
            (rects[0].x, rects[0].y, rects[0].w, rects[0].h),
            (0, 0, 12, 6)
        );
        assert_eq!(rects[1].enc, ENC_RAW);
        assert_eq!(
            (rects[1].w, rects[1].h),
            (12, 6),
            "image complète à la nouvelle taille"
        );
        assert_eq!(&rects[1].data[0..3], &[7, 8, 9]);
        assert_eq!(c.size, (12, 6));
    }

    #[test]
    fn anciens_clients_recoivent_desktop_size() {
        let mock = Mock::new(8, 8);
        let (_s, _d, p) = server(&mock);
        let mut c = TestClient::connect(&p);
        c.encodings(&[ENC_DESKTOP_SIZE]);
        c.request(false);
        let r = c.update();
        assert_eq!(r.len(), 1, "pas d'ExtendedDesktopSize pour ce client");
        mock.set_size(10, 10, [1, 1, 1]);
        c.request(true);
        let r = c.update();
        assert_eq!(r[0].enc, ENC_DESKTOP_SIZE);
        assert_eq!((r[0].w, r[0].h), (10, 10));
    }

    #[test]
    fn set_desktop_size_transmis_a_la_source() {
        let mock = Mock::new(8, 8);
        let (_s, _d, p) = server(&mock);
        let mut c = TestClient::connect(&p);
        c.encodings(&[ENC_EXT_DESKTOP_SIZE]);
        c.request(false);
        c.update();
        let msg = |w: u16, h: u16| {
            let mut m = vec![251u8, 0];
            m.extend_from_slice(&w.to_be_bytes());
            m.extend_from_slice(&h.to_be_bytes());
            m.extend_from_slice(&[1, 0]);
            m.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
            m.extend_from_slice(&w.to_be_bytes());
            m.extend_from_slice(&h.to_be_bytes());
            m.extend_from_slice(&[0, 0, 0, 0]);
            m
        };
        c.s.write_all(&msg(1280, 800)).unwrap();
        let r = c.update();
        assert_eq!(r.len(), 1);
        assert_eq!(
            (r[0].enc, r[0].x, r[0].y),
            (ENC_EXT_DESKTOP_SIZE, 1, 4),
            "raison 1, transmis"
        );
        assert_eq!(
            (r[0].w, r[0].h),
            (8, 8),
            "taille inchangée tant que l'invité n'a pas répondu"
        );
        assert_eq!(*mock.resizes.lock().unwrap(), vec![(1280, 800)]);
        mock.resizable.store(false, Ordering::SeqCst);
        c.s.write_all(&msg(640, 480)).unwrap();
        let r = c.update();
        assert_eq!(
            (r[0].x, r[0].y),
            (1, 1),
            "refusé : administrativement interdit"
        );
        // La connexion reste utilisable.
        c.request(true);
        mock.set_pixel(0, 0, [5, 5, 5]);
        assert_eq!(c.update().len(), 1);
    }

    #[test]
    fn clavier_etendu_pointeur_et_relachement_a_la_deconnexion() {
        let mock = Mock::new(8, 8);
        let (_s, _d, p) = server(&mock);
        let mut c = TestClient::connect(&p);
        // Extended Key Event : abaissé, keysym, scancode (A = 0x1e ; Windows gauche = E0 5B).
        let ext = |down: u16, xt: u32| {
            let mut m = vec![255u8, 0];
            m.extend_from_slice(&down.to_be_bytes());
            m.extend_from_slice(&0u32.to_be_bytes());
            m.extend_from_slice(&xt.to_be_bytes());
            m
        };
        c.s.write_all(&ext(1, 0x1e)).unwrap();
        c.s.write_all(&ext(0, 0x1e)).unwrap();
        c.s.write_all(&ext(1, 0x80 | 0x5b)).unwrap(); // reste enfoncée
                                                      // KeyEvent classique : 'b' (keysym 0x62).
        let mut k = vec![4u8, 1, 0, 0];
        k.extend_from_slice(&0x62u32.to_be_bytes());
        c.s.write_all(&k).unwrap();
        // PointerEvent : bouton gauche en (3, 4).
        let mut pe = vec![5u8, 1];
        pe.extend_from_slice(&3u16.to_be_bytes());
        pe.extend_from_slice(&4u16.to_be_bytes());
        c.s.write_all(&pe).unwrap();
        // Texte du presse-papiers et fence : consommés sans effet.
        c.s.write_all(&[6, 0, 0, 0, 0, 0, 0, 2, b'h', b'i'])
            .unwrap();
        // Attend la prise en compte.
        let t = Instant::now();
        while mock.pointer.lock().unwrap().is_empty() && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            *mock.keys.lock().unwrap(),
            vec![(30, true), (30, false), (125, true), (48, true)]
        );
        assert_eq!(*mock.pointer.lock().unwrap(), vec![(3, 4, 1, 8, 8)]);
        drop(c);
        let t = Instant::now();
        while mock.keys.lock().unwrap().len() < 6 && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let keys = mock.keys.lock().unwrap().clone();
        assert!(
            keys.contains(&(125, false)) && keys.contains(&(48, false)),
            "{keys:?}"
        );
        assert_eq!(
            mock.pointer.lock().unwrap().last(),
            Some(&(3, 4, 0, 8, 8)),
            "bouton relâché"
        );
    }

    #[test]
    fn format_de_pixel_16_bits() {
        let mock = Mock::new(2, 1);
        mock.set_pixel(0, 0, [0, 0, 255]); // rouge pur
        mock.set_pixel(1, 0, [255, 0, 0]); // bleu pur
        let (_s, _d, p) = server(&mock);
        let mut c = TestClient::connect(&p);
        // RGB565 petit-boutiste.
        let mut m = vec![0u8, 0, 0, 0, 16, 16, 0, 1];
        m.extend_from_slice(&31u16.to_be_bytes());
        m.extend_from_slice(&63u16.to_be_bytes());
        m.extend_from_slice(&31u16.to_be_bytes());
        m.extend_from_slice(&[11, 5, 0, 0, 0, 0]);
        c.s.write_all(&m).unwrap();
        c.request(false);
        let mut h = [0u8; 4];
        c.s.read_exact(&mut h).unwrap();
        let mut r = [0u8; 12];
        c.s.read_exact(&mut r).unwrap();
        let mut px = [0u8; 4];
        c.s.read_exact(&mut px).unwrap();
        assert_eq!(u16::from_le_bytes([px[0], px[1]]), 31 << 11, "rouge");
        assert_eq!(u16::from_le_bytes([px[2], px[3]]), 31, "bleu");
    }

    #[test]
    fn plusieurs_clients_et_arret_propre() {
        let mock = Mock::new(4, 4);
        let (mut s, _d, p) = server(&mock);
        let mut a = TestClient::connect(&p);
        let mut b = TestClient::connect(&p);
        for c in [&mut a, &mut b] {
            c.encodings(&[ENC_EXT_DESKTOP_SIZE]);
            c.request(false);
            c.update();
            c.request(true);
        }
        mock.set_pixel(1, 1, [3, 3, 3]);
        assert_eq!(a.update().len(), 1);
        assert_eq!(b.update().len(), 1);
        s.shutdown();
        assert!(!p.exists(), "socket supprimé");
    }

    #[test]
    fn version_3_3_acceptee() {
        let mock = Mock::new(4, 4);
        let (_s, _d, p) = server(&mock);
        let mut s = UnixStream::connect(&p).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut ver = [0u8; 12];
        s.read_exact(&mut ver).unwrap();
        s.write_all(b"RFB 003.003\n").unwrap();
        let mut sec = [0u8; 4];
        s.read_exact(&mut sec).unwrap();
        assert_eq!(u32::from_be_bytes(sec), 1, "sécurité None imposée");
        s.write_all(&[1]).unwrap();
        let mut init = [0u8; 24];
        s.read_exact(&mut init).unwrap();
        assert_eq!(u16::from_be_bytes([init[0], init[1]]), 4);
    }

    #[test]
    fn bandes_de_difference() {
        let (w, h) = (10usize, 40usize);
        let a = vec![0u8; w * h * 4];
        let mut b = a.clone();
        assert!(diff_bands(&b, &a, w, h).is_empty());
        b[(3 * w + 2) * 4] = 1;
        b[(5 * w + 7) * 4 + 3] = 1;
        b[(30 * w) * 4] = 1;
        assert_eq!(diff_bands(&b, &a, w, h), vec![(2, 3, 6, 3), (0, 30, 1, 1)]);
        // Au-delà de la limite de rectangles : un seul englobant.
        let mut c = a.clone();
        for y in (0..40).step_by(10) {
            c[(y * w) * 4] = 1;
        }
        assert_eq!(diff_bands(&c, &a, w, h).len(), 4);
        let big = (100usize, 400usize);
        let a2 = vec![0u8; big.0 * big.1 * 4];
        let mut c2 = a2.clone();
        for y in (0..400).step_by(20) {
            c2[(y * big.0) * 4] = 1;
        }
        assert_eq!(diff_bands(&c2, &a2, big.0, big.1).len(), 1);
    }
}
