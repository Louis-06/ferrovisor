//! Client RFB 3.8 minimal (sécurité « None », encodages Raw, CopyRect, DesktopSize,
//! ExtendedDesktopSize, QEMU Extended Key Event et QEMU LED State), en `std` + threads.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tracing::{debug, warn};

use crate::framebuffer::{FrameData, Framebuffer, Rect};
use crate::leds::LedTracker;
use crate::DisplayError;

pub const ENC_RAW: i32 = 0;
pub const ENC_COPYRECT: i32 = 1;
pub const ENC_DESKTOP_SIZE: i32 = -223;
pub const ENC_EXT_DESKTOP_SIZE: i32 = -308;
pub const ENC_QEMU_EXT_KEY: i32 = -258;
/// Pseudo-encodage QEMU « LED State » : un octet (bit 0 Scroll, bit 1 Num, bit 2 Caps).
pub const ENC_QEMU_LED_STATE: i32 = -261;

/// « Cursor With Alpha » : curseur que l'invité confie à la carte graphique.
pub const ENC_CURSOR_ALPHA: i32 = -314;
/// Propre à Ferrovisor, voir `encodings_message`.
pub const ENC_FV_DIRECT: i32 = 0x4656_0001;
/// Côté maximal accepté pour un curseur.
const MAX_CURSOR: u32 = 256;

/// Forme du curseur de l'invité (0 × 0 : masqué). Pixels R, G, B, A prémultipliés, serrés.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CursorShape {
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    pub pixels: Vec<u8>,
}

/// Bornes des tailles demandées au serveur (`SetDesktopSize`).
pub const MIN_DESKTOP: (u32, u32) = (640, 480);
pub const MAX_DESKTOP: (u32, u32) = (5120, 2880);

/// Surface maximale (pixels) : celle de la taille de démarrage de virtio-gpu (3840×2400). Le
/// pilote Windows viogpudo dimensionne sa mémoire d'écran au démarrage et refuse ensuite tout
/// mode plus grand (voir docs/phase-2c.md, « Diagnostic »).
pub const MAX_DESKTOP_PIXELS: u64 = 3840 * 2400;

/// Taille effectivement demandée pour `(w, h)` : réduite (proportions gardées) si elle dépasse
/// [`MAX_DESKTOP_PIXELS`], largeur arrondie vers le bas à un multiple de 8, puis les deux côtés
/// bornés à [640×480, 5120×2880].
pub fn clamp_desktop_size(w: u32, h: u32) -> (u32, u32) {
    let (mut w, mut h) = (w, h);
    let area = u64::from(w) * u64::from(h);
    if area > MAX_DESKTOP_PIXELS {
        let k = (MAX_DESKTOP_PIXELS as f64 / area as f64).sqrt();
        w = (f64::from(w) * k).floor() as u32;
        h = (f64::from(h) * k).floor() as u32;
    }
    let w = (w / 8 * 8).clamp(MIN_DESKTOP.0, MAX_DESKTOP.0);
    let h = h.clamp(MIN_DESKTOP.1, MAX_DESKTOP.1);
    (w, h)
}

/// Message client 251 (SetDesktopSize, ExtendedDesktopSize) : un écran d'identifiant 0, en
/// (0, 0), sans drapeaux. La taille est utilisée telle quelle (voir [`clamp_desktop_size`]).
pub fn set_desktop_size_message(w: u32, h: u32) -> [u8; 24] {
    let mut m = [0u8; 24];
    m[0] = 251;
    m[2..4].copy_from_slice(&(w as u16).to_be_bytes());
    m[4..6].copy_from_slice(&(h as u16).to_be_bytes());
    m[6] = 1; // nombre d'écrans
              // m[7] : remplissage ; écran : id (u32) = 0, x, y = 0
    m[16..18].copy_from_slice(&(w as u16).to_be_bytes());
    m[18..20].copy_from_slice(&(h as u16).to_be_bytes());
    // flags (u32) = 0
    m
}

/// Taille maximale acceptée pour un côté de l'écran, et pour le framebuffer (octets).
const MAX_DIM: u32 = 16384;
const MAX_FB_BYTES: u64 = 512 * 1024 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Format de pixel demandé : 32 bpp, profondeur 24, little-endian, R<<16 | G<<8 | B
/// (soit les octets B, G, R, X en mémoire).
pub const PIXEL_FORMAT: [u8; 16] = [
    32, 24, 0, 1, // bpp, depth, big-endian, true-colour
    0, 255, 0, 255, 0, 255, // red/green/blue max (u16 BE)
    16, 8, 0, // red/green/blue shift
    0, 0, 0, // padding
];

/// Côté écriture de la connexion (partagé entre l'appelant et le thread de lecture).
#[derive(Debug)]
pub struct Writer {
    stream: Mutex<UnixStream>,
    /// QEMU a confirmé l'extension Extended Key Event.
    pub ext_keys: AtomicBool,
    /// État des voyants de l'invité (pseudo-encodage LED State).
    pub leds: LedTracker,
    /// Le serveur a annoncé ExtendedDesktopSize (il accepte `SetDesktopSize`).
    pub ext_size: AtomicBool,
    /// Curseur de l'invité (`None` : il le dessine lui-même) et compteur de changements.
    pub cursor: Mutex<Option<CursorShape>>,
    pub cursor_changes: AtomicU64,
    /// Nombre de demandes de redimensionnement refusées par le serveur (statuts 1 à 3).
    pub resize_refusals: AtomicU32,
}

/// Message `SetEncodings`. `direct` : l'app lit elle-même les images de la carte 3D (`direct.rs`), leurs pixels
/// ne sont plus à envoyer. Un autre serveur ignore ce numéro.
fn encodings_message(direct: bool) -> Vec<u8> {
    let mut encodings = vec![
        ENC_QEMU_EXT_KEY,
        ENC_QEMU_LED_STATE,
        ENC_CURSOR_ALPHA,
        ENC_EXT_DESKTOP_SIZE,
        ENC_DESKTOP_SIZE,
        ENC_COPYRECT,
        ENC_RAW,
    ];
    if direct {
        encodings.push(ENC_FV_DIRECT);
    }
    let mut msg = vec![2, 0];
    msg.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
    for e in encodings {
        msg.extend_from_slice(&e.to_be_bytes());
    }
    msg
}

impl Writer {
    /// Suspend ou reprend l'envoi des pixels de la carte 3D.
    pub fn set_direct(&self, on: bool) -> io::Result<()> {
        self.send(&encodings_message(on))
    }

    fn send(&self, msg: &[u8]) -> io::Result<()> {
        let mut s = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        s.write_all(msg)
    }

    /// Touche : événement étendu (scancode) si disponible, sinon KeyEvent classique (keysym).
    pub fn key(&self, down: bool, keysym: u32, xt: Option<u32>) -> io::Result<()> {
        if self.ext_keys.load(Ordering::Acquire) {
            let Some(xt) = xt else { return Ok(()) };
            let mut m = [0u8; 12];
            m[0] = 255;
            m[1] = 0;
            m[2..4].copy_from_slice(&u16::from(down).to_be_bytes());
            m[4..8].copy_from_slice(&keysym.to_be_bytes());
            m[8..12].copy_from_slice(&xt.to_be_bytes());
            self.send(&m)
        } else if keysym != 0 {
            let mut m = [0u8; 8];
            m[0] = 4;
            m[1] = u8::from(down);
            m[4..8].copy_from_slice(&keysym.to_be_bytes());
            self.send(&m)
        } else {
            Ok(())
        }
    }

    /// Envoie `SetDesktopSize` pour `(w, h)` déjà bornés (un seul écran, id 0).
    pub fn set_desktop_size(&self, w: u32, h: u32) -> io::Result<()> {
        self.send(&set_desktop_size_message(w, h))
    }

    pub fn pointer(&self, x: u16, y: u16, buttons: u8) -> io::Result<()> {
        let mut m = [0u8; 6];
        m[0] = 5;
        m[1] = buttons;
        m[2..4].copy_from_slice(&x.to_be_bytes());
        m[4..6].copy_from_slice(&y.to_be_bytes());
        self.send(&m)
    }

    fn update_request(&self, incremental: bool, w: u32, h: u32) -> io::Result<()> {
        let mut m = [0u8; 10];
        m[0] = 3;
        m[1] = u8::from(incremental);
        m[6..8].copy_from_slice(&(w.min(0xFFFF) as u16).to_be_bytes());
        m[8..10].copy_from_slice(&(h.min(0xFFFF) as u16).to_be_bytes());
        self.send(&m)
    }

    pub fn shutdown(&self) {
        let s = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
}

fn read_u8(r: &mut impl Read) -> io::Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}
fn read_u16(r: &mut impl Read) -> io::Result<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(u16::from_be_bytes(b))
}
fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}
fn skip(r: &mut impl Read, mut n: u64) -> io::Result<()> {
    let mut buf = [0u8; 4096];
    while n > 0 {
        let k = n.min(buf.len() as u64) as usize;
        r.read_exact(&mut buf[..k])?;
        n -= k as u64;
    }
    Ok(())
}

fn check_size(w: u32, h: u32) -> Result<(), DisplayError> {
    if w == 0
        || h == 0
        || w > MAX_DIM
        || h > MAX_DIM
        || u64::from(w) * u64::from(h) * 4 > MAX_FB_BYTES
    {
        return Err(DisplayError::Protocol(format!(
            "taille d'écran invalide {w}x{h}"
        )));
    }
    Ok(())
}

/// Résultat de la poignée de main : connexion prête, lecteur à lancer dans un thread.
pub struct Handshake {
    pub writer: Arc<Writer>,
    pub reader: UnixStream,
    pub framebuffer: Framebuffer,
    pub name: String,
}

/// Effectue la poignée de main RFB 3.8 puis envoie SetPixelFormat, SetEncodings et la
/// première demande de mise à jour.
pub fn handshake(stream: UnixStream) -> Result<Handshake, DisplayError> {
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let mut rd = stream.try_clone()?;
    let mut wr = stream.try_clone()?;

    let mut ver = [0u8; 12];
    rd.read_exact(&mut ver)?;
    if &ver[..4] != b"RFB " || ver[11] != b'\n' {
        return Err(DisplayError::Protocol("bannière RFB invalide".into()));
    }
    let minor: u32 = std::str::from_utf8(&ver[8..11])
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if minor < 7 {
        return Err(DisplayError::Protocol(format!(
            "version RFB 3.{minor} non supportée (3.7 minimum)"
        )));
    }
    wr.write_all(b"RFB 003.008\n")?;

    // Sécurité : on exige « None » (1).
    let n = read_u8(&mut rd)?;
    if n == 0 {
        let len = read_u32(&mut rd)?;
        let mut why = vec![0u8; len.min(1024) as usize];
        rd.read_exact(&mut why)?;
        return Err(DisplayError::Protocol(format!(
            "connexion refusée : {}",
            String::from_utf8_lossy(&why)
        )));
    }
    let mut types = vec![0u8; n as usize];
    rd.read_exact(&mut types)?;
    if !types.contains(&1) {
        return Err(DisplayError::Protocol(format!(
            "aucun type de sécurité « None » (proposés : {types:?})"
        )));
    }
    wr.write_all(&[1])?;
    if read_u32(&mut rd)? != 0 {
        return Err(DisplayError::Protocol("échec de l'authentification".into()));
    }
    wr.write_all(&[1])?; // ClientInit : session partagée

    let w = u32::from(read_u16(&mut rd)?);
    let h = u32::from(read_u16(&mut rd)?);
    skip(&mut rd, 16)?; // pixel format du serveur (remplacé juste après)
    let name_len = read_u32(&mut rd)?;
    let mut name = vec![0u8; name_len.min(4096) as usize];
    rd.read_exact(&mut name)?;
    skip(&mut rd, u64::from(name_len.saturating_sub(4096)))?;
    check_size(w, h)?;

    let fb = Framebuffer::new(w, h);

    let mut msg = Vec::new();
    msg.extend_from_slice(&[0, 0, 0, 0]);
    msg.extend_from_slice(&PIXEL_FORMAT);
    msg.extend_from_slice(&encodings_message(false));
    wr.write_all(&msg)?;

    let writer = Arc::new(Writer {
        stream: Mutex::new(stream),
        ext_keys: AtomicBool::new(false),
        leds: LedTracker::default(),
        ext_size: AtomicBool::new(false),
        cursor: Mutex::new(None),
        cursor_changes: AtomicU64::new(0),
        resize_refusals: AtomicU32::new(0),
    });
    writer.update_request(false, w, h)?;
    rd.set_read_timeout(None)?;
    Ok(Handshake {
        writer,
        reader: rd,
        framebuffer: fb,
        name: String::from_utf8_lossy(&name).into_owned(),
    })
}

/// Boucle de lecture : décode les mises à jour jusqu'à la fermeture de la connexion.
pub fn read_loop(
    mut rd: UnixStream,
    writer: &Writer,
    fb: &Framebuffer,
) -> Result<(), DisplayError> {
    let mut scratch: Vec<u8> = Vec::new();
    loop {
        match read_u8(&mut rd)? {
            0 => {
                skip(&mut rd, 1)?;
                let n = read_u16(&mut rd)?;
                let mut resized = false;
                for _ in 0..n {
                    resized |= read_rect(&mut rd, writer, fb, &mut scratch)?;
                }
                let (w, h) = fb.size();
                // Après un redimensionnement, le contenu est noir : demande complète.
                writer.update_request(!resized, w, h)?;
            }
            1 => {
                // SetColourMapEntries : inutile en couleurs vraies, on le saute.
                skip(&mut rd, 3)?;
                let n = read_u16(&mut rd)?;
                skip(&mut rd, u64::from(n) * 6)?;
            }
            2 => {} // Bell
            3 => {
                skip(&mut rd, 3)?;
                let len = read_u32(&mut rd)?;
                skip(&mut rd, u64::from(len))?;
            }
            t => {
                return Err(DisplayError::Protocol(format!(
                    "message serveur inconnu {t}"
                )))
            }
        }
    }
}

/// Décode un rectangle ; renvoie `true` si le framebuffer a été redimensionné.
fn read_rect(
    rd: &mut UnixStream,
    writer: &Writer,
    fb: &Framebuffer,
    scratch: &mut Vec<u8>,
) -> Result<bool, DisplayError> {
    let x = u32::from(read_u16(rd)?);
    let y = u32::from(read_u16(rd)?);
    let w = u32::from(read_u16(rd)?);
    let h = u32::from(read_u16(rd)?);
    let enc = read_u32(rd)? as i32;
    match enc {
        ENC_RAW => {
            let r = Rect { x, y, w, h };
            check_rect(&fb.lock(), r)?; // avant d'allouer
            let len = w as usize * h as usize * 4;
            scratch.resize(len, 0);
            rd.read_exact(scratch)?;
            let mut d = fb.lock();
            check_rect(&d, r)?;
            d.blit(r, scratch);
        }
        ENC_COPYRECT => {
            let sx = u32::from(read_u16(rd)?);
            let sy = u32::from(read_u16(rd)?);
            let r = Rect { x, y, w, h };
            let mut d = fb.lock();
            check_rect(&d, r)?;
            check_rect(&d, Rect { x: sx, y: sy, w, h })?;
            d.copy_within(sx, sy, r);
        }
        ENC_DESKTOP_SIZE => {
            return resize(fb, w, h);
        }
        ENC_EXT_DESKTOP_SIZE => {
            // x = raison du changement, y = statut ; seule la nouvelle taille nous intéresse.
            let screens = read_u8(rd)?;
            skip(rd, 3 + u64::from(screens) * 16)?;
            // La seule présence du rectangle annonce la prise en charge de SetDesktopSize.
            writer.ext_size.store(true, Ordering::Release);
            match y {
                0 => return resize(fb, w, h),
                // 4 : demande transmise à l'invité (QEMU) ; la nouvelle taille suivra, ou pas.
                4 => debug!(reason = x, "redimensionnement transmis à l'invité"),
                status => {
                    writer.resize_refusals.fetch_add(1, Ordering::Relaxed);
                    warn!(
                        reason = x,
                        status, "redimensionnement refusé par le serveur"
                    );
                }
            }
        }
        ENC_QEMU_EXT_KEY => {
            debug!("extension QEMU Extended Key Event active");
            writer.ext_keys.store(true, Ordering::Release);
        }
        ENC_QEMU_LED_STATE => {
            let bits = read_u8(rd)?;
            debug!(bits, "état des voyants de l'invité");
            writer.leds.report(bits);
        }
        ENC_CURSOR_ALPHA => {
            let inner = read_u32(rd)? as i32;
            if inner != ENC_RAW || w > MAX_CURSOR || h > MAX_CURSOR {
                return Err(DisplayError::Protocol(format!(
                    "curseur invalide ({w}x{h}, encodage {inner})"
                )));
            }
            let mut pixels = vec![0u8; w as usize * h as usize * 4];
            rd.read_exact(&mut pixels)?;
            *writer.cursor.lock().unwrap_or_else(|e| e.into_inner()) = Some(CursorShape {
                width: w,
                height: h,
                hot_x: x,
                hot_y: y,
                pixels,
            });
            writer.cursor_changes.fetch_add(1, Ordering::Release);
        }
        e => {
            warn!(encoding = e, "encodage inattendu");
            return Err(DisplayError::Protocol(format!("encodage non supporté {e}")));
        }
    }
    Ok(false)
}

fn check_rect(d: &FrameData, r: Rect) -> Result<(), DisplayError> {
    if r.x.saturating_add(r.w) > d.width || r.y.saturating_add(r.h) > d.height {
        return Err(DisplayError::Protocol(format!(
            "rectangle {}x{}+{}+{} hors de l'écran {}x{}",
            r.w, r.h, r.x, r.y, d.width, d.height
        )));
    }
    Ok(())
}

/// Redimensionne le framebuffer ; renvoie `false` si la taille est inchangée (QEMU renvoie
/// un pseudo-rectangle de taille à chaque mise à jour : il ne faut pas effacer l'image).
fn resize(fb: &Framebuffer, w: u32, h: u32) -> Result<bool, DisplayError> {
    check_size(w, h)?;
    let mut d = fb.lock();
    if d.width == w && d.height == h {
        return Ok(false);
    }
    d.resize(w, h);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bornes_et_arrondis() {
        assert_eq!(clamp_desktop_size(1280, 800), (1280, 800));
        assert_eq!(clamp_desktop_size(1283, 801), (1280, 801));
        assert_eq!(clamp_desktop_size(1287, 600), (1280, 600));
        assert_eq!(clamp_desktop_size(1288, 600), (1288, 600));
        assert_eq!(clamp_desktop_size(100, 100), (640, 480));
        assert_eq!(clamp_desktop_size(639, 479), (640, 480));
        assert_eq!(clamp_desktop_size(3024, 1794), (3024, 1794));
        assert_eq!(clamp_desktop_size(3840, 2400), (3840, 2400));
        let (w, h) = clamp_desktop_size(5120, 2880);
        assert!(u64::from(w) * u64::from(h) <= MAX_DESKTOP_PIXELS);
        assert_eq!((w, h), (4040, 2276));
        let (w, h) = clamp_desktop_size(9999, 9999);
        assert!(u64::from(w) * u64::from(h) <= MAX_DESKTOP_PIXELS && w % 8 == 0);
        assert_eq!(clamp_desktop_size(0, 0), (640, 480));
    }

    #[test]
    fn message_251_octets_exacts() {
        // 1280 = 0x0500, 800 = 0x0320
        let m = set_desktop_size_message(1280, 800);
        assert_eq!(
            m,
            [
                251, 0, 0x05, 0x00, 0x03, 0x20, 1, 0, // en-tête : 1 écran
                0, 0, 0, 0, 0, 0, 0, 0, // id 0, x 0, y 0
                0x05, 0x00, 0x03, 0x20, // largeur, hauteur de l'écran
                0, 0, 0, 0, // drapeaux
            ]
        );
    }
}
