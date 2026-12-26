//! Écran 3D sous Windows : recopie du blob affiché vers l'image présentée, dans son propre fil.
//!
//! La recopie d'un écran 4K prend plusieurs millisecondes. Faite par le fil des commandes, elle retardait d'autant
//! chaque réponse à l'invité (étape 28o) : 71 % du temps de ce fil dans Blender.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::pixels::Pixels;
use super::virtio_gpu::Shared;
use crate::direct::{self, Announced};

/// Période de relecture : l'invité peut dessiner dans le blob affiché sans prévenir.
const REFRESH: Duration = Duration::from_millis(16);
/// Période de relecture d'un écran immobile, sans commande de l'invité.
const REST: Duration = Duration::from_millis(100);
/// Durée pendant laquelle une commande ou un changement garde la relecture rapide.
const ACTIVE: Duration = Duration::from_millis(300);
/// Écart minimal entre deux recopies, même si l'invité change de blob plus souvent.
const MIN_GAP: Duration = Duration::from_millis(7);

/// Attente maximale de la fin du rendu d'une image avant de l'afficher telle quelle.
const SETTLE: Duration = Duration::from_millis(50);

/// Projection (lecture seule) du segment de mémoire partagée du blob.
pub(super) struct ScanMap {
    pub ptr: *mut libc::c_void,
    pub len: usize,
}

// SAFETY: projection en lecture seule, valide jusqu'à `drop`.
unsafe impl Send for ScanMap {}
// SAFETY: idem ; aucune écriture par ce pointeur.
unsafe impl Sync for ScanMap {}

impl Drop for ScanMap {
    fn drop(&mut self) {
        // SAFETY: projection obtenue par mmap.
        unsafe { libc::munmap(self.ptr, self.len) };
    }
}

/// Page que notre moteur 3D (DXMT, `dxmt_shared_sync.hpp`) place après les pixels d'une image partagée : nombre de
/// rendus commencés et finis. Le pilote de Windows peut présenter une image un peu avant la fin de son rendu, et
/// un jeu en fenêtre plein écran est affiché sans passer par le bureau : c'est alors à nous d'attendre.
/// L'invité peut écrire dans cette page : elle ne sert qu'à une attente bornée.
#[derive(Clone, Copy)]
pub(super) struct SyncPage {
    at: usize,
}

impl SyncPage {
    const LEN: usize = 16384;
    const MAGIC: u32 = 0x5359_4e31;

    /// Page de fin du segment `map`, dont les `pixels` premiers octets sont l'image.
    pub(super) fn find(map: &ScanMap, pixels: usize) -> Option<Self> {
        let at = map.len.checked_sub(Self::LEN)?;
        if at < pixels || at % Self::LEN != 0 {
            return None;
        }
        // SAFETY: `at` est aligné et la page entière est dans la projection.
        let magic = unsafe { &*(map.ptr as *const u8).add(at).cast::<AtomicU32>() };
        (magic.load(Ordering::Acquire) == Self::MAGIC).then_some(Self { at })
    }

    pub(super) fn at(self) -> usize {
        self.at
    }

    /// Attend la fin des rendus déjà commencés, au plus `limit`.
    fn settle(self, map: &ScanMap, limit: Duration) {
        // SAFETY: comme `find` ; la projection n'a pas changé depuis.
        let word = |o| unsafe { &*(map.ptr as *const u8).add(self.at + o).cast::<AtomicU64>() };
        let (begun, done) = (word(16), word(24));
        let target = begun.load(Ordering::Acquire);
        let t0 = Instant::now();
        while done.load(Ordering::Acquire) < target && t0.elapsed() < limit {
            std::thread::sleep(Duration::from_micros(200));
        }
    }
}

pub(super) struct BlobScanout {
    pub res: u32,
    pub map: ScanMap,
    /// Rectangle affiché (x, y, largeur, hauteur).
    pub rect: (u32, u32, u32, u32),
    pub stride: usize,
    pub offset: usize,
    pub pixels: Pixels,
    /// Page d'ordre de rendu du moteur 3D, si l'image en a une.
    pub sync: Option<SyncPage>,
    /// Annonce faite aux apps qui lisent l'image directement.
    pub direct: Option<Announced>,
}

impl BlobScanout {
    /// La même image, présentée de la même façon ?
    pub(super) fn is(&self, rect: (u32, u32, u32, u32), layout: (usize, usize, Pixels)) -> bool {
        self.rect == rect && (self.stride, self.offset, self.pixels) == layout
    }
}

#[derive(Default)]
struct Slot {
    scan: Option<Arc<BlobScanout>>,
    /// Nouveau blob, pas encore recopié.
    fresh: bool,
    /// L'invité a envoyé une commande depuis la dernière recopie.
    poked: bool,
    /// Le fil attend au rythme lent.
    resting: bool,
    quit: bool,
}

type Shelf = Arc<(Mutex<Slot>, Condvar)>;

/// Blob affiché et fil qui le recopie.
pub(super) struct Presenter {
    slot: Shelf,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Presenter {
    pub fn new(shared: Arc<Shared>) -> std::io::Result<Self> {
        let slot = Shelf::default();
        let s = slot.clone();
        let thread = std::thread::Builder::new()
            .name("gpu3d-ecran".into())
            .spawn(move || run(&s, &shared))?;
        Ok(Self {
            slot,
            thread: Some(thread),
        })
    }

    /// Affiche `scan`.
    pub fn set(&self, scan: Arc<BlobScanout>) {
        if let Some(d) = direct::direct() {
            d.show(scan.direct.as_ref());
        }
        let mut s = self.slot.0.lock().unwrap();
        s.scan = Some(scan);
        s.fresh = true;
        drop(s);
        self.slot.1.notify_one();
    }

    /// L'invité est actif : reprend la relecture rapide.
    pub fn poke(&self) {
        direct::poke();
        let mut s = self.slot.0.lock().unwrap();
        s.poked = true;
        let wake = s.resting;
        drop(s);
        if wake {
            self.slot.1.notify_one();
        }
    }

    /// Plus de blob affiché. Une recopie en cours finit sous le verrou de l'image ; aucune ne commence après.
    pub fn clear(&self) {
        if let Some(d) = direct::direct() {
            d.show(None);
        }
        self.slot.0.lock().unwrap().scan = None;
    }

    /// Taille du blob affiché.
    pub fn size(&self) -> Option<(u32, u32)> {
        let s = self.slot.0.lock().unwrap();
        s.scan.as_ref().map(|s| (s.rect.2, s.rect.3))
    }

    pub fn shows(&self, res: u32) -> bool {
        let s = self.slot.0.lock().unwrap();
        s.scan.as_ref().is_some_and(|s| s.res == res)
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        self.slot.0.lock().unwrap().quit = true;
        self.slot.1.notify_one();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(slot: &Shelf, shared: &Shared) {
    let mut active_until = Instant::now();
    loop {
        {
            let mut s = slot.0.lock().unwrap();
            let t0 = Instant::now();
            loop {
                if s.quit {
                    return;
                }
                if s.scan.is_none() {
                    s = slot.1.wait(s).unwrap();
                    continue;
                }
                if s.poked || s.fresh {
                    s.poked = false;
                    active_until = Instant::now() + ACTIVE;
                }
                s.resting = !s.fresh && Instant::now() >= active_until;
                // Personne ne lit cette image en continu (fenêtre fermée, ou app qui lit le blob lui-même) :
                // elle ne sert plus qu'aux captures.
                if direct::direct().is_some_and(|d| !d.watched()) {
                    s.fresh = false;
                    s.resting = true;
                }
                let due = match (s.fresh, s.resting) {
                    (true, _) => MIN_GAP,
                    (_, false) => REFRESH,
                    _ => REST,
                };
                let Some(left) = due.checked_sub(t0.elapsed()).filter(|d| !d.is_zero()) else {
                    break;
                };
                s = slot.1.wait_timeout(s, left).unwrap().0;
            }
            s.resting = false;
        }
        // Avant de prendre l'image : l'attente ne doit bloquer personne d'autre.
        let next = slot.0.lock().unwrap().scan.clone();
        if let Some((sc, p)) = next.as_ref().and_then(|s| Some((s, s.sync?))) {
            p.settle(&sc.map, SETTLE);
        }
        // L'image d'abord, le blob ensuite : après `clear`, plus rien n'est écrit par-dessus l'écran 2D.
        let mut f = shared.frame.lock().unwrap();
        let scan = {
            let mut s = slot.0.lock().unwrap();
            s.fresh = false;
            s.scan.clone()
        };
        let Some(sc) = scan else { continue };
        if (f.width, f.height) != (sc.rect.2, sc.rect.3) {
            continue;
        }
        let changed = copy(&sc, &mut f.pixels);
        drop(f);
        if changed {
            active_until = Instant::now() + ACTIVE;
            shared.generation.fetch_add(1, Ordering::AcqRel);
            direct::poke();
        }
    }
}

/// Recopie le blob dans `dst` (BGRX serré) ; `true` si un pixel a changé.
fn copy(sc: &BlobScanout, dst: &mut [u8]) -> bool {
    let (x, y, w, _) = sc.rect;
    let row_len = w as usize * 4;
    let px = sc.pixels.size();
    let same = sc.pixels == Pixels::Bytes([0, 1, 2]);
    // SAFETY: projection valide de `len` octets, gardée par `sc`.
    let src = unsafe { std::slice::from_raw_parts(sc.map.ptr as *const u8, sc.map.len) };
    let mut changed = false;
    let mut row = vec![0u8; row_len];
    for (line, drow) in dst.chunks_exact_mut(row_len).enumerate() {
        let s = sc.offset + (y as usize + line) * sc.stride + x as usize * px;
        let Some(srow) = src.get(s..s + w as usize * px) else {
            break;
        };
        let srow: &[u8] = if same {
            srow
        } else {
            sc.pixels.to_bgrx(srow, &mut row);
            &row
        };
        if drow != srow {
            drow.copy_from_slice(srow);
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Blob de 2 × 2 pixels, rempli de `v`.
    fn blob(res: u32, v: u8) -> BlobScanout {
        // SAFETY: projection anonyme d'une page, libérée par `ScanMap`.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                16384,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        assert_ne!(ptr, libc::MAP_FAILED);
        // SAFETY: la page vient d'être projetée.
        unsafe { std::ptr::write_bytes(ptr as *mut u8, v, 64) };
        BlobScanout {
            res,
            map: ScanMap { ptr, len: 16384 },
            rect: (0, 0, 2, 2),
            stride: 16,
            offset: 0,
            pixels: Pixels::Bytes([0, 1, 2]),
            sync: None,
            direct: None,
        }
    }

    fn wait(sh: &Shared, v: u8) -> bool {
        (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(5));
            sh.frame.lock().unwrap().pixels.iter().all(|p| *p == v)
        })
    }

    #[test]
    fn affiche_change_puis_se_tait() {
        direct::direct().unwrap().watch(true);
        let sh = Shared::new(2, 2);
        {
            let mut f = sh.frame.lock().unwrap();
            (f.width, f.height) = (2, 2);
            f.pixels = vec![0; 16];
        }
        let p = Presenter::new(sh.clone()).unwrap();
        p.set(Arc::new(blob(1, 7)));
        assert!(wait(&sh, 7));
        assert!(p.shows(1) && p.size() == Some((2, 2)));
        p.set(Arc::new(blob(2, 9)));
        assert!(wait(&sh, 9) && !p.shows(1));
        // Une fois retiré, le blob n'écrase plus l'écran 2D.
        p.clear();
        sh.frame.lock().unwrap().pixels.fill(3);
        std::thread::sleep(REFRESH * 3);
        assert!(wait(&sh, 3));
        // Taille différente de l'image : rien n'est écrit.
        sh.frame.lock().unwrap().pixels = vec![5; 4];
        sh.frame.lock().unwrap().width = 1;
        p.set(Arc::new(blob(3, 1)));
        std::thread::sleep(REFRESH * 3);
        assert!(wait(&sh, 5));
    }

    #[test]
    fn une_commande_reveille_l_ecran_au_repos() {
        direct::direct().unwrap().watch(true);
        let sh = Shared::new(2, 2);
        {
            let mut f = sh.frame.lock().unwrap();
            (f.width, f.height) = (2, 2);
            f.pixels = vec![0; 16];
        }
        let p = Presenter::new(sh.clone()).unwrap();
        p.set(Arc::new(blob(1, 7)));
        assert!(wait(&sh, 7));
        let resting = |p: &Presenter| p.slot.0.lock().unwrap().resting;
        assert!((0..300).any(|_| {
            std::thread::sleep(Duration::from_millis(5));
            resting(&p)
        }));
        p.poke();
        assert!((0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(1));
            !resting(&p)
        }));
        // Sans commande, un dessin est quand même vu.
        std::thread::sleep(ACTIVE * 2);
        let ptr = p.slot.0.lock().unwrap().scan.as_ref().unwrap().map.ptr;
        // SAFETY: page inscriptible du blob, gardée par `slot`.
        unsafe { std::ptr::write_bytes(ptr as *mut u8, 8, 64) };
        assert!(wait(&sh, 8));
    }

    #[test]
    fn page_d_ordre_de_rendu() {
        // Deux pages : l'image, puis la page d'ordre.
        // SAFETY: projection anonyme, libérée par `ScanMap` ; mots alignés dans la seconde page.
        let (map, w) = unsafe {
            let p = libc::mmap(
                std::ptr::null_mut(),
                32768,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            );
            assert_ne!(p, libc::MAP_FAILED);
            (ScanMap { ptr: p, len: 32768 }, (p as *mut u8).add(16384))
        };
        assert!(SyncPage::find(&map, 64).is_none());
        // SAFETY: idem.
        unsafe { w.cast::<u32>().write(SyncPage::MAGIC) };
        assert!(SyncPage::find(&map, 16385).is_none());
        let p = SyncPage::find(&map, 16384).unwrap();
        let wait = |ms| {
            let t = Instant::now();
            p.settle(&map, Duration::from_millis(ms));
            t.elapsed()
        };
        assert!(wait(5000) < Duration::from_secs(2));
        // Un rendu jamais fini n'arrête pas l'écran.
        // SAFETY: idem.
        unsafe { w.add(16).cast::<u64>().write(1) };
        assert!(wait(20) >= Duration::from_millis(20));
        // SAFETY: idem.
        unsafe { w.add(24).cast::<u64>().write(1) };
        assert!(wait(5000) < Duration::from_secs(2));
    }

    #[test]
    fn composantes_reordonnees() {
        let b = blob(1, 0);
        // SAFETY: la page du blob, inscriptible dans ce test.
        unsafe { std::ptr::copy_nonoverlapping([1u8, 2, 3, 4].as_ptr(), b.map.ptr as *mut u8, 4) };
        let b = BlobScanout {
            pixels: Pixels::Bytes([2, 1, 0]),
            ..b
        };
        let mut d = [0u8; 16];
        assert!(copy(&b, &mut d));
        assert_eq!(d[..4], [3, 2, 1, 0xff]);
        assert!(!copy(&b, &mut d));
    }
}
