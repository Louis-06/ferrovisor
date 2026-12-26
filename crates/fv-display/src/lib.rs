//! Affichage d'une VM : client RFB (VNC) écrit en Rust, framebuffer partagé et clavier.
//!
//! Le trait [`DisplaySource`] isole l'app de la provenance de l'image : [`VncSource`] lit le
//! VNC de `fv-vmm` sur un socket Unix.

pub mod cadence;
pub mod charmap;
pub mod direct;
mod framebuffer;
pub mod keymap;
pub mod leds;
pub mod rfb;

pub use rfb::{clamp_desktop_size, CursorShape, MAX_DESKTOP, MIN_DESKTOP};

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::thread::JoinHandle;

pub use charmap::{char_sequence, GuestLayout, Stroke};
use leds::{LED_CAPS, LED_NUM};
const SC_CAPS_LOCK: u32 = 0x3A;
const SC_NUM_LOCK: u32 = 0x45;
pub use framebuffer::{Frame, FrameData, FrameGuard, Framebuffer, Rect};
pub use keymap::{mac_keycode_to_keysym, mac_keycode_to_xt, mac_keycode_to_xt_for};

/// Erreurs d'affichage.
#[derive(Debug, thiserror::Error)]
pub enum DisplayError {
    #[error("connexion à l'écran : {0}")]
    Io(#[from] std::io::Error),
    #[error("protocole RFB : {0}")]
    Protocol(String),
}

/// Boutons de souris RFB (masque).
pub mod button {
    pub const LEFT: u8 = 1;
    pub const MIDDLE: u8 = 2;
    pub const RIGHT: u8 = 4;
    pub const WHEEL_UP: u8 = 8;
    pub const WHEEL_DOWN: u8 = 16;
    pub const WHEEL_LEFT: u8 = 32;
    pub const WHEEL_RIGHT: u8 = 64;
}

/// Source d'affichage d'une VM : image + entrées.
pub trait DisplaySource: Send + Sync {
    /// Framebuffer partagé (BGRA).
    fn framebuffer(&self) -> Framebuffer;
    /// Touche physique identifiée par son code macOS (`kVK_*`) ; `iso` : clavier ISO.
    fn send_key(&self, mac_keycode: u16, down: bool, iso: bool) -> Result<(), DisplayError>;
    /// Pointeur absolu en coordonnées framebuffer ; `buttons` : masque RFB.
    fn send_pointer(&self, x: u32, y: u32, buttons: u8) -> Result<(), DisplayError>;
    /// Molette : `dy > 0` vers le haut, `dx > 0` vers la droite (crans entiers).
    fn send_scroll(&self, dx: i32, dy: i32) -> Result<(), DisplayError>;
    /// Tape `ch` en envoyant la combinaison qui le produit sous la disposition `layout` de
    /// l'invité. Renvoie `false` (sans rien envoyer) si le caractère est inconnu.
    fn send_char(&self, layout: GuestLayout, ch: char) -> Result<bool, DisplayError>;
    fn size(&self) -> (u32, u32) {
        self.framebuffer().size()
    }
    /// Copie de l'image courante.
    fn snapshot(&self) -> Frame {
        self.framebuffer().snapshot()
    }
    /// La connexion est terminée (VM arrêtée ou `close`).
    fn is_closed(&self) -> bool {
        self.framebuffer().is_closed()
    }
    fn close(&self);
}

/// Client VNC sur socket Unix.
pub struct VncSource {
    writer: Arc<rfb::Writer>,
    fb: Framebuffer,
    name: String,
    last_buttons: std::sync::atomic::AtomicU8,
    /// Dernière position du pointeur (x << 16 | y), pour la molette.
    last_pos: std::sync::atomic::AtomicU32,
    thread: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl VncSource {
    /// Se connecte au socket VNC, fait la poignée de main et lance le thread de lecture.
    pub fn connect(path: impl AsRef<Path>) -> Result<Self, DisplayError> {
        let stream = UnixStream::connect(path.as_ref())?;
        let h = rfb::handshake(stream)?;
        let fb = h.framebuffer.clone();
        let writer = Arc::clone(&h.writer);
        let (rd, fb2, w2) = (h.reader, fb.clone(), Arc::clone(&writer));
        let thread = std::thread::Builder::new()
            .name("fv-display-rfb".into())
            .spawn(move || {
                if let Err(e) = rfb::read_loop(rd, &w2, &fb2) {
                    tracing::debug!(%e, "fin de la lecture RFB");
                }
                fb2.mark_closed();
            })?;
        Ok(Self {
            writer,
            fb,
            name: h.name,
            last_buttons: std::sync::atomic::AtomicU8::new(0),
            last_pos: std::sync::atomic::AtomicU32::new(0),
            thread: std::sync::Mutex::new(Some(thread)),
        })
    }

    /// Nom du serveur (ex. « fv-vmm (nom de la VM) »).
    /// Suspend (`true`) ou reprend l'envoi par RFB des images de la carte 3D.
    pub fn set_direct(&self, on: bool) -> Result<(), DisplayError> {
        Ok(self.writer.set_direct(on)?)
    }

    pub fn server_name(&self) -> &str {
        &self.name
    }

    /// Appui bref sur une touche de verrouillage, avec mise à jour de l'état local des voyants.
    fn tap_lock(&self, xt: u32, led: u8) -> Result<(), DisplayError> {
        self.writer.key(true, 0, Some(xt))?;
        self.writer.key(false, 0, Some(xt))?;
        self.writer.leds.toggled(led);
        Ok(())
    }

    /// État des voyants de l'invité (bit 0 Scroll, bit 1 Num, bit 2 Caps) ; `None` si le
    /// serveur n'envoie pas l'encodage LED State.
    pub fn guest_leds(&self) -> Option<u8> {
        self.writer.leds.bits()
    }

    /// Le serveur accepte `SetDesktopSize` (ExtendedDesktopSize annoncé).
    pub fn supports_resize(&self) -> bool {
        self.writer
            .ext_size
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Demande au serveur de passer à `(width, height)` (un seul écran) : taille arrondie et
    /// bornée par [`clamp_desktop_size`]. N'envoie rien (erreur) tant que le serveur n'a pas
    /// annoncé ExtendedDesktopSize. La nouvelle taille, si elle est appliquée, arrive ensuite
    /// comme tout redimensionnement ([`VncSource::size_state`]).
    pub fn request_desktop_size(&self, width: u32, height: u32) -> Result<(), DisplayError> {
        if !self.supports_resize() {
            return Err(DisplayError::Protocol(
                "le serveur n'a pas annoncé ExtendedDesktopSize".into(),
            ));
        }
        let (w, h) = clamp_desktop_size(width, height);
        Ok(self.writer.set_desktop_size(w, h)?)
    }

    /// Largeur, hauteur et compteur de redimensionnements du framebuffer.
    pub fn size_state(&self) -> (u32, u32, u64) {
        self.fb.size_state()
    }

    /// Nombre de demandes de redimensionnement refusées par le serveur.
    pub fn resize_refusals(&self) -> u32 {
        self.writer
            .resize_refusals
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Compteur de changements du curseur de l'invité (0 : aucun reçu).
    pub fn cursor_changes(&self) -> u64 {
        self.writer
            .cursor_changes
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Curseur confié par l'invité à la carte graphique ; `None` s'il le dessine lui-même.
    pub fn cursor(&self) -> Option<CursorShape> {
        self.writer
            .cursor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Vrai si l'extension de clavier par scancode est active.
    pub fn ext_keys_active(&self) -> bool {
        self.writer
            .ext_keys
            .load(std::sync::atomic::Ordering::Acquire)
    }
}

impl DisplaySource for VncSource {
    fn framebuffer(&self) -> Framebuffer {
        self.fb.clone()
    }

    fn send_key(&self, mac_keycode: u16, down: bool, iso: bool) -> Result<(), DisplayError> {
        let xt = mac_keycode_to_xt_for(mac_keycode, iso);
        let keysym = mac_keycode_to_keysym(mac_keycode);
        Ok(self.writer.key(down, keysym, xt)?)
    }

    fn send_char(&self, layout: GuestLayout, ch: char) -> Result<bool, DisplayError> {
        let Some(seq) = char_sequence(layout, ch) else {
            return Ok(false);
        };
        let leds = &self.writer.leds;
        // Verr. maj. actif dans l'invité : les séquences avec Maj explicite donneraient des
        // minuscules. On l'éteint (et on ne le rétablit pas).
        if leds.is_on(LED_CAPS) {
            self.tap_lock(SC_CAPS_LOCK, LED_CAPS)?;
        }
        // Repli Alt + pavé numérique : sans Verr. num., le pavé produit des flèches/Inser.
        // L'état inconnu compte comme éteint. On rétablit l'état d'origine après.
        let needs_num = seq.iter().any(|s| matches!(s, Stroke::Hold { .. }));
        let toggle_num = needs_num && !leds.is_on(LED_NUM);
        if toggle_num {
            self.tap_lock(SC_NUM_LOCK, LED_NUM)?;
        }
        for stroke in seq {
            for (xt, down) in stroke.events() {
                self.writer.key(down, 0, Some(xt))?;
            }
        }
        if toggle_num {
            self.tap_lock(SC_NUM_LOCK, LED_NUM)?;
        }
        Ok(true)
    }

    fn send_pointer(&self, x: u32, y: u32, buttons: u8) -> Result<(), DisplayError> {
        use std::sync::atomic::Ordering::Relaxed;
        let (w, h) = self.fb.size();
        let x = x.min(w.saturating_sub(1)) as u16;
        let y = y.min(h.saturating_sub(1)) as u16;
        let b = buttons & 7;
        self.last_buttons.store(b, Relaxed);
        self.last_pos
            .store(u32::from(x) << 16 | u32::from(y), Relaxed);
        Ok(self.writer.pointer(x, y, b)?)
    }

    fn send_scroll(&self, dx: i32, dy: i32) -> Result<(), DisplayError> {
        use std::sync::atomic::Ordering::Relaxed;
        // Molette : PointerEvent avec le bouton 4-7 pressé puis relâché, à la dernière position.
        let steps = |n: i32, pos: u8, neg: u8| -> Vec<u8> {
            let m = if n > 0 { pos } else { neg };
            vec![m; n.unsigned_abs().min(20) as usize]
        };
        let held = self.last_buttons.load(Relaxed);
        let pos = self.last_pos.load(Relaxed);
        let (px, py) = ((pos >> 16) as u16, (pos & 0xFFFF) as u16);
        for m in steps(dy, button::WHEEL_UP, button::WHEEL_DOWN)
            .into_iter()
            .chain(steps(dx, button::WHEEL_RIGHT, button::WHEEL_LEFT))
        {
            self.writer.pointer(px, py, held | m)?;
            self.writer.pointer(px, py, held)?;
        }
        Ok(())
    }

    fn close(&self) {
        self.writer.shutdown();
        if let Some(t) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = t.join();
        }
        self.fb.mark_closed();
    }
}

impl Drop for VncSource {
    fn drop(&mut self) {
        self.close();
    }
}
