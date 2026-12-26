//! Session d'affichage exposée à Swift : API UniFFI (entrées, taille) et petite ABI C
//! manuelle (`fv_display.h`) pour lire les pixels sans copie intermédiaire.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use fv_config::{vms_root, VmBundle};
use fv_display::direct::{DirectImage, DirectView};
use fv_display::{DisplaySource, FrameGuard, Framebuffer, GuestLayout, VncSource};

use crate::FvError;

/// Taille de l'écran invité en pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct DisplaySize {
    pub width: u32,
    pub height: u32,
}

/// Taille du framebuffer et nombre de redimensionnements déjà vus : un changement de
/// `resize_count` signifie que l'invité a changé de résolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FrameSize {
    pub width: u32,
    pub height: u32,
    pub resize_count: u64,
}

/// Curseur de l'invité à afficher à la place de celui du Mac (0 × 0 : masqué). Pixels R, G, B, A
/// prémultipliés, serrés.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GuestCursor {
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    pub pixels: Vec<u8>,
}

/// Taille réellement demandée au serveur pour `(width, height)` : largeur arrondie à un
/// multiple de 8, réduite au-delà de 3840×2400 pixels de surface, bornée à [640×480, 5120×2880].
#[uniffi::export]
pub fn clamp_display_size(width: u32, height: u32) -> DisplaySize {
    let (width, height) = fv_display::clamp_desktop_size(width, height);
    DisplaySize { width, height }
}

fn layout_from(l: fv_config::GuestLayout) -> GuestLayout {
    match l {
        fv_config::GuestLayout::WindowsFrench => GuestLayout::WindowsFrench,
    }
}

/// Registre poignée -> framebuffer (la poignée est un entier opaque, jamais un pointeur).
fn registry() -> &'static Mutex<HashMap<u64, Framebuffer>> {
    static R: OnceLock<Mutex<HashMap<u64, Framebuffer>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// Verrous pris par `fv_display_acquire` sur ce thread. Un `MutexGuard` doit être libéré
    /// par le thread qui l'a pris : d'où un stockage local au thread.
    static HELD: RefCell<HashMap<u64, FrameGuard>> = RefCell::new(HashMap::new());
}

/// Écran d'une VM (connexion VNC locale).
#[derive(uniffi::Object)]
pub struct DisplaySession {
    source: VncSource,
    handle: u64,
    iso_keyboard: AtomicBool,
    layout: Mutex<GuestLayout>,
    /// Accès direct aux images de la carte 3D, si le moteur l'offre.
    direct: Option<Arc<DirectView>>,
}

/// Image de la carte 3D, dans la mémoire où elle est dessinée. La mémoire reste valide tant que l'objet vit.
#[derive(uniffi::Object)]
pub struct DirectFrame(Arc<DirectImage>);

/// Description d'une image de la carte 3D.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct DirectLayout {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// Numérotation virgl.
    pub format: u32,
    pub offset: u64,
    /// Adresse et longueur de la mémoire, multiples de la taille d'une page.
    pub address: u64,
    pub length: u64,
}

/// Ce que montre l'invité en ce moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct DirectState {
    /// Image affichée, 0 si l'écran passe par le chemin ordinaire.
    pub image: u64,
    /// Change dès que l'image a pu changer.
    pub ticks: u64,
}

#[uniffi::export]
impl DirectFrame {
    pub fn layout(&self) -> DirectLayout {
        let i = &self.0;
        let (address, length) = i.memory();
        DirectLayout {
            id: i.id,
            width: i.width,
            height: i.height,
            stride: i.stride,
            format: i.format,
            offset: i.offset,
            address,
            length,
        }
    }

    /// La carte 3D a-t-elle fini de dessiner cette image ?
    pub fn settled(&self) -> bool {
        self.0.settled()
    }
}

#[uniffi::export]
impl DisplaySession {
    /// Se connecte à l'écran `screen` de la VM `vm_name` (VM en cours) : 0 pour le principal.
    #[uniffi::constructor]
    pub fn open(vm_name: String, screen: u32) -> Result<Arc<Self>, FvError> {
        let bundle =
            VmBundle::named(&vms_root(), &vm_name).map_err(|e| FvError::InvalidConfig {
                message: fv_i18n::tr(e.to_string()),
            })?;
        let sock = bundle.screen_socket(screen);
        if !sock.exists() {
            return Err(FvError::Backend {
                message: fv_i18n::tr("l'écran de la VM n'est pas disponible (VM arrêtée)"),
            });
        }
        let source = VncSource::connect(&sock).map_err(|e| FvError::Backend {
            message: fv_i18n::tr(e.to_string()),
        })?;
        let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
        registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(handle, source.framebuffer());
        Ok(Arc::new(Self {
            source,
            handle,
            direct: (screen == 0)
                .then(|| DirectView::connect(&sock.with_file_name("image.sock")).ok())
                .flatten(),
            iso_keyboard: AtomicBool::new(false),
            layout: Mutex::new(
                bundle
                    .load()
                    .map(|c| layout_from(c.keyboard.guest_layout))
                    .unwrap_or_default(),
            ),
        }))
    }

    /// Poignée à passer à `fv_display_acquire` / `fv_display_release` (ABI C).
    pub fn display_handle(&self) -> u64 {
        self.handle
    }

    /// Le clavier physique est de type ISO (touches `<>` et `@#`/`²` permutées par macOS).
    pub fn set_iso_keyboard(&self, iso: bool) {
        self.iso_keyboard.store(iso, Ordering::Relaxed);
    }

    /// Touche identifiée par son code macOS (`NSEvent.keyCode`).
    pub fn send_key(&self, keycode: u16, down: bool) {
        let iso = self.iso_keyboard.load(Ordering::Relaxed);
        let _ = self.source.send_key(keycode, down, iso);
    }

    /// Tape un caractère en envoyant la combinaison de touches qui le produit sous la
    /// disposition de l'invité. `false` : caractère inconnu, rien n'a été envoyé (l'appelant
    /// replie sur la touche physique).
    pub fn send_char(&self, ch: String) -> bool {
        let layout = *self.layout.lock().unwrap_or_else(|e| e.into_inner());
        let mut chars = ch.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            return false;
        };
        if std::env::var_os("FV_DEBUG_KEYS").is_some_and(|v| v == "1") {
            eprintln!("[touches] send_char {c:?} U+{:04X}", c as u32);
        }
        self.source.send_char(layout, c).unwrap_or(false)
    }

    /// Pointeur absolu en coordonnées framebuffer ; `buttons` : bit 0 gauche, 1 milieu, 2 droit.
    pub fn send_pointer(&self, x: u32, y: u32, buttons: u8) {
        let _ = self.source.send_pointer(x, y, buttons);
    }

    /// Molette en crans : `dy > 0` vers le haut, `dx > 0` vers la droite.
    pub fn send_scroll(&self, dx: i32, dy: i32) {
        let _ = self.source.send_scroll(dx, dy);
    }

    pub fn size(&self) -> DisplaySize {
        let (width, height) = self.source.size();
        DisplaySize { width, height }
    }

    /// Taille courante du framebuffer et compteur de redimensionnements.
    pub fn frame_size(&self) -> FrameSize {
        let (width, height, resize_count) = self.source.size_state();
        FrameSize {
            width,
            height,
            resize_count,
        }
    }

    /// Compteur de changements du curseur de l'invité (0 : aucun reçu).
    pub fn cursor_changes(&self) -> u64 {
        self.source.cursor_changes()
    }

    /// Curseur de l'invité ; `None` s'il le dessine lui-même dans l'image (Windows).
    pub fn cursor(&self) -> Option<GuestCursor> {
        self.source.cursor().map(|c| GuestCursor {
            width: c.width,
            height: c.height,
            hot_x: c.hot_x,
            hot_y: c.hot_y,
            pixels: c.pixels,
        })
    }

    /// Demande au moteur (VNC `SetDesktopSize`) de passer à cette taille ; renvoie la taille
    /// réellement demandée (arrondie et bornée). Erreur si le serveur n'accepte pas le
    /// redimensionnement.
    pub fn request_size(&self, width: u32, height: u32) -> Result<DisplaySize, FvError> {
        self.source
            .request_desktop_size(width, height)
            .map_err(|e| FvError::Backend {
                message: fv_i18n::tr(e.to_string()),
            })?;
        Ok(clamp_display_size(width, height))
    }

    /// Image affichée par la carte 3D ; `None` sans accès direct.
    pub fn direct_state(&self) -> Option<DirectState> {
        let d = self.direct.as_ref().filter(|d| d.alive())?;
        Some(DirectState {
            image: d.shown(),
            ticks: d.ticks(),
        })
    }

    /// Image affichée, à lire directement ; `None` si elle n'est pas (encore) connue.
    pub fn direct_frame(&self) -> Option<Arc<DirectFrame>> {
        let i = self.direct.as_ref()?.current()?;
        Some(Arc::new(DirectFrame(i)))
    }

    /// Attente, en secondes, avant de lire l'image à un rafraîchissement de l'écran de période `period` : évite de la
    /// lire juste au moment où l'invité en change.
    pub fn direct_wait(&self, period: f64) -> f64 {
        let Some(d) = self.direct.as_ref().filter(|d| d.alive()) else {
            return 0.0;
        };
        // Conversion bornée : une période absurde donne 0 ou le maximum, tous deux sans attente.
        d.attente((period * 1e9) as u64) as f64 / 1e9
    }

    /// Suspend (`true`) ou reprend l'envoi des images de la carte 3D par le chemin ordinaire.
    pub fn set_direct(&self, on: bool) {
        let _ = self.source.set_direct(on);
    }

    /// La connexion est terminée (VM arrêtée ou `close`).
    pub fn is_closed(&self) -> bool {
        self.source.is_closed()
    }

    pub fn close(&self) {
        registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.handle);
        if let Some(d) = &self.direct {
            d.close();
        }
        self.source.close();
    }
}

impl Drop for DisplaySession {
    fn drop(&mut self) {
        registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.handle);
    }
}

/// Image courante, voir `fv_display.h`.
#[repr(C)]
pub struct FvFrame {
    pub pixels: *const u8,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub generation: u64,
    pub dirty_x: u32,
    pub dirty_y: u32,
    pub dirty_w: u32,
    pub dirty_h: u32,
    pub closed: bool,
}

/// Prend le verrou du framebuffer de la session `handle` et remplit `out`.
///
/// # Safety
/// `out` doit être nul ou pointer vers un `FvFrame` valide en écriture. Les pixels pointés ne
/// sont valides que jusqu'à `fv_display_release` appelé depuis le même thread.
#[no_mangle]
pub unsafe extern "C" fn fv_display_acquire(handle: u64, out: *mut FvFrame) -> bool {
    if out.is_null() {
        return false;
    }
    let Some(fb) = registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&handle)
        .cloned()
    else {
        return false;
    };
    HELD.with(|held| {
        let mut held = held.borrow_mut();
        if held.contains_key(&handle) {
            return false;
        }
        let closed = fb.is_closed();
        let mut guard = fb.lock_owned();
        let dirty = guard.take_dirty();
        let frame = FvFrame {
            pixels: guard.pixels.as_ptr(),
            width: guard.width,
            height: guard.height,
            stride: guard.stride,
            generation: guard.generation,
            dirty_x: dirty.x,
            dirty_y: dirty.y,
            dirty_w: dirty.w,
            dirty_h: dirty.h,
            closed,
        };
        // SAFETY: `out` est valide en écriture (contrat de la fonction).
        unsafe { out.write(frame) };
        held.insert(handle, guard);
        true
    })
}

/// Relâche le verrou pris par `fv_display_acquire` (sans effet si aucun n'est tenu sur ce thread).
#[no_mangle]
pub extern "C" fn fv_display_release(handle: u64) {
    HELD.with(|held| {
        held.borrow_mut().remove(&handle);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;

    /// Faux serveur RFB minimal : un écran 2x2 puis une image Raw, puis attend.
    fn fake_server(path: &std::path::Path) -> std::thread::JoinHandle<()> {
        let l = UnixListener::bind(path).unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut b = [0u8; 64];
            s.write_all(b"RFB 003.008\n").unwrap();
            s.read_exact(&mut b[..12]).unwrap();
            s.write_all(&[1, 1]).unwrap();
            s.read_exact(&mut b[..1]).unwrap();
            s.write_all(&0u32.to_be_bytes()).unwrap();
            s.read_exact(&mut b[..1]).unwrap();
            let mut init = vec![0, 2, 0, 2];
            init.extend_from_slice(&[0u8; 16]);
            init.extend_from_slice(&0u32.to_be_bytes());
            s.write_all(&init).unwrap();
            s.read_exact(&mut b[..54]).unwrap();
            let mut u = vec![0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 2, 0, 0, 0, 0];
            for i in 0..4u8 {
                u.extend_from_slice(&[i, 9, 8, 0]);
            }
            s.write_all(&u).unwrap();
            let mut rest = Vec::new();
            let _ = s.read_to_end(&mut rest);
        })
    }

    #[test]
    fn acquire_release_et_poignee() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FV_HOME", dir.path());
        let bundle = VmBundle::named(&vms_root(), "t").unwrap();
        std::fs::create_dir_all(bundle.run_dir()).unwrap();
        let server = fake_server(&bundle.vnc_socket());

        let session = DisplaySession::open("t".into(), 0).unwrap();
        assert_eq!(
            session.size(),
            DisplaySize {
                width: 2,
                height: 2
            }
        );
        let h = session.display_handle();
        assert_eq!(
            session.frame_size(),
            FrameSize {
                width: 2,
                height: 2,
                resize_count: 0
            }
        );
        // Ce faux serveur n'annonce pas ExtendedDesktopSize : la demande est refusée.
        assert!(matches!(
            session.request_size(1024, 768),
            Err(FvError::Backend { .. })
        ));
        assert_eq!(
            clamp_display_size(1283, 100),
            DisplaySize {
                width: 1280,
                height: 480
            }
        );

        let mut f = std::mem::MaybeUninit::<FvFrame>::uninit();
        let t = std::time::Instant::now();
        loop {
            let ok = unsafe { fv_display_acquire(h, f.as_mut_ptr()) };
            assert!(ok);
            let fr = unsafe { f.assume_init_ref() };
            if fr.generation >= 1 {
                assert_eq!((fr.width, fr.height, fr.stride), (2, 2, 8));
                let px = unsafe { std::slice::from_raw_parts(fr.pixels, 16) };
                assert_eq!(&px[4..8], &[1, 9, 8, 0]);
                assert_eq!(
                    (fr.dirty_x, fr.dirty_y, fr.dirty_w, fr.dirty_h),
                    (0, 0, 2, 2)
                );
                assert!(!fr.closed);
                // Un second acquire sans release est refusé.
                let mut g = std::mem::MaybeUninit::<FvFrame>::uninit();
                assert!(!unsafe { fv_display_acquire(h, g.as_mut_ptr()) });
                fv_display_release(h);
                break;
            }
            fv_display_release(h);
            assert!(t.elapsed().as_secs() < 5);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Zone modifiée remise à zéro après lecture.
        let mut f2 = std::mem::MaybeUninit::<FvFrame>::uninit();
        assert!(unsafe { fv_display_acquire(h, f2.as_mut_ptr()) });
        assert_eq!(unsafe { f2.assume_init_ref() }.dirty_w, 0);
        fv_display_release(h);

        // send_char : connu / inconnu / plusieurs caractères.
        assert!(session.send_char("é".into()));
        assert!(session.send_char("@".into()));
        assert!(!session.send_char("≠".into()));
        assert!(!session.send_char("ab".into()));
        assert!(!session.send_char(String::new()));

        session.close();
        assert!(session.is_closed());
        assert!(!unsafe { fv_display_acquire(h, f2.as_mut_ptr()) });
        assert!(!unsafe { fv_display_acquire(999_999, f2.as_mut_ptr()) });
        assert!(!unsafe { fv_display_acquire(h, std::ptr::null_mut()) });
        // Le descripteur doit être fermé avant l'attente : vu une fois, le faux serveur n'a pas été
        // réveillé par le seul `shutdown` et le test (avec ceux qui partagent son verrou) restait bloqué.
        drop(session);
        server.join().unwrap();
    }

    #[test]
    fn ouverture_sans_socket() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FV_HOME", dir.path());
        assert!(matches!(
            DisplaySession::open("zz".into(), 0),
            Err(FvError::Backend { .. })
        ));
        assert!(matches!(
            DisplaySession::open("../x".into(), 0),
            Err(FvError::InvalidConfig { .. })
        ));
    }
}
