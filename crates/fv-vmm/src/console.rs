//! Interface entre la machine et ses clients (serveur VNC, socket de contrôle) : image de
//! l'écran, entrées clavier/souris et état de la machine. La machine (`vm.rs`) fournit une
//! implémentation ; [`Hub`] la rend permanente d'un redémarrage de la VM à l'autre (la VM est
//! recréée à chaque `SYSTEM_RESET`, pas les sockets).

use std::sync::{Arc, Mutex};

/// Image de l'écran : pixels 32 bits serrés, octets B, G, R, X en mémoire.
pub struct FrameRef<'a> {
    pub width: u32,
    pub height: u32,
    pub pixels: &'a [u8],
}

/// Forme du curseur que l'invité confie à la carte graphique (plan matériel) : il ne figure donc
/// pas dans l'image de l'écran, le client doit l'afficher lui-même.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CursorShape {
    /// 0 × 0 : curseur masqué par l'invité.
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    /// Octets B, G, R, A, composantes prémultipliées, lignes serrées.
    pub pixels: Vec<u8>,
}

/// Ce que les clients voient et pilotent d'une machine.
pub trait Console: Send + Sync {
    /// Compteur qui change à chaque modification de l'image ou de sa taille ; `None` si la
    /// source ne sait pas le dire (il faut alors comparer les pixels).
    fn generation(&self) -> Option<u64>;
    /// Donne l'image courante à `f` ; `false` s'il n'y a pas (encore) d'écran.
    fn with_frame(&self, f: &mut dyn FnMut(FrameRef<'_>)) -> bool;
    /// Demande une nouvelle taille d'écran à l'invité ; `false` si la source ne sait pas.
    fn request_resize(&self, width: u32, height: u32) -> bool;
    /// Touche (code `KEY_*` de Linux).
    fn key(&self, evdev: u16, down: bool);
    /// Pointeur absolu en pixels de l'écran courant (`width`/`height` : taille vue du client) ;
    /// `buttons` : masque RFB (1 gauche, 2 milieu, 4 droit, 8/16 molette haut/bas, 32/64 gauche/droite).
    fn pointer(&self, x: u32, y: u32, buttons: u8, width: u32, height: u32);
    /// Voyants du clavier de l'invité (bit 0 Arrêt défil., bit 1 Verr. num., bit 2 Verr. maj.).
    fn leds(&self) -> Option<u8>;
    /// Curseur matériel : compteur de changements et forme (`None` : l'invité n'en a pas défini,
    /// il dessine son curseur lui-même).
    fn cursor(&self) -> (u64, Option<Arc<CursorShape>>) {
        (0, None)
    }
}

/// Appuie puis relâche une combinaison de touches (toutes enfoncées ensemble).
pub fn tap_keys(console: &dyn Console, keys: &[u16]) {
    for k in keys {
        console.key(*k, true);
    }
    for k in keys.iter().rev() {
        console.key(*k, false);
    }
}

/// Console courante, remplaçable : les clients s'y connectent une fois pour toutes.
#[derive(Default)]
pub struct Hub {
    current: Mutex<Option<Arc<dyn Console>>>,
}

impl Hub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn attach(&self, c: Arc<dyn Console>) {
        *self.current.lock().unwrap() = Some(c);
    }

    pub fn detach(&self) {
        *self.current.lock().unwrap() = None;
    }

    fn get(&self) -> Option<Arc<dyn Console>> {
        self.current.lock().unwrap().clone()
    }
}

impl Console for Hub {
    fn generation(&self) -> Option<u64> {
        self.get().and_then(|c| c.generation())
    }
    fn with_frame(&self, f: &mut dyn FnMut(FrameRef<'_>)) -> bool {
        self.get().is_some_and(|c| c.with_frame(f))
    }
    fn request_resize(&self, width: u32, height: u32) -> bool {
        self.get().is_some_and(|c| c.request_resize(width, height))
    }
    fn key(&self, evdev: u16, down: bool) {
        if let Some(c) = self.get() {
            c.key(evdev, down);
        }
    }
    fn pointer(&self, x: u32, y: u32, buttons: u8, width: u32, height: u32) {
        if let Some(c) = self.get() {
            c.pointer(x, y, buttons, width, height);
        }
    }
    fn leds(&self) -> Option<u8> {
        self.get().and_then(|c| c.leds())
    }
    fn cursor(&self) -> (u64, Option<Arc<CursorShape>>) {
        self.get().map_or((0, None), |c| c.cursor())
    }
}

/// Convertit une image BGRX en RGB (pour les captures PNG).
pub fn bgrx_to_rgb(f: &FrameRef<'_>) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(f.width as usize * f.height as usize * 3);
    for px in f
        .pixels
        .chunks_exact(4)
        .take(f.width as usize * f.height as usize)
    {
        rgb.extend_from_slice(&[px[2], px[1], px[0]]);
    }
    rgb
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Fake(AtomicU32);
    impl Console for Fake {
        fn generation(&self) -> Option<u64> {
            Some(7)
        }
        fn with_frame(&self, f: &mut dyn FnMut(FrameRef<'_>)) -> bool {
            f(FrameRef {
                width: 1,
                height: 1,
                pixels: &[1, 2, 3, 0],
            });
            true
        }
        fn request_resize(&self, _: u32, _: u32) -> bool {
            true
        }
        fn key(&self, evdev: u16, down: bool) {
            self.0.fetch_add(
                u32::from(evdev) * if down { 1 } else { 1000 },
                Ordering::SeqCst,
            );
        }
        fn pointer(&self, _: u32, _: u32, _: u8, _: u32, _: u32) {}
        fn leds(&self) -> Option<u8> {
            Some(2)
        }
    }

    #[test]
    fn le_concentrateur_suit_la_console_courante() {
        let hub = Hub::new();
        assert_eq!(hub.generation(), None);
        assert!(!hub.with_frame(&mut |_| {}));
        assert!(!hub.request_resize(1, 1));
        let f = Arc::new(Fake(AtomicU32::new(0)));
        hub.attach(f.clone());
        assert_eq!(hub.generation(), Some(7));
        let mut seen = None;
        assert!(hub.with_frame(&mut |fr| seen = Some(bgrx_to_rgb(&fr))));
        assert_eq!(seen.unwrap(), vec![3, 2, 1]);
        tap_keys(hub.as_ref(), &[29, 30]);
        assert_eq!(f.0.load(Ordering::SeqCst), 29 + 30 + 1000 * (29 + 30));
        assert_eq!(hub.leds(), Some(2));
        hub.detach();
        assert_eq!(hub.leds(), None);
    }
}
