//! Framebuffer partagé entre le thread de lecture RFB et le rendu.

use std::mem::ManuallyDrop;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// Rectangle en pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub fn union(self, o: Rect) -> Rect {
        if self.w == 0 || self.h == 0 {
            return o;
        }
        if o.w == 0 || o.h == 0 {
            return self;
        }
        let x0 = self.x.min(o.x);
        let y0 = self.y.min(o.y);
        let x1 = (self.x + self.w).max(o.x + o.w);
        let y1 = (self.y + self.h).max(o.y + o.h);
        Rect {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
        }
    }
}

/// Contenu du framebuffer : pixels BGRA (octets B, G, R, X), `stride` octets par ligne.
#[derive(Debug)]
pub struct FrameData {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub pixels: Vec<u8>,
    /// Incrémenté à chaque modification (rectangle ou redimensionnement).
    pub generation: u64,
    /// Incrémenté à chaque changement de taille du framebuffer (et seulement alors).
    pub size_generation: u64,
    /// Union des zones modifiées depuis le dernier `take_dirty`.
    pub dirty: Rect,
}

impl FrameData {
    fn new(width: u32, height: u32) -> Self {
        let stride = width * 4;
        Self {
            width,
            height,
            stride,
            pixels: vec![0; stride as usize * height as usize],
            generation: 0,
            size_generation: 0,
            dirty: Rect::default(),
        }
    }

    /// Renvoie et remet à zéro la zone modifiée.
    pub fn take_dirty(&mut self) -> Rect {
        std::mem::take(&mut self.dirty)
    }

    pub(crate) fn resize(&mut self, width: u32, height: u32) {
        let g = self.generation + 1;
        let sg = self.size_generation + 1;
        *self = Self::new(width, height);
        self.generation = g;
        self.size_generation = sg;
        self.dirty = Rect {
            x: 0,
            y: 0,
            w: width,
            h: height,
        };
    }

    /// Copie des lignes de pixels BGRA (`src` : `r.w * 4` octets par ligne, sans marge).
    pub(crate) fn blit(&mut self, r: Rect, src: &[u8]) {
        let row = r.w as usize * 4;
        for j in 0..r.h as usize {
            let d = (r.y as usize + j) * self.stride as usize + r.x as usize * 4;
            self.pixels[d..d + row].copy_from_slice(&src[j * row..(j + 1) * row]);
        }
        self.touch(r);
    }

    /// CopyRect : copie une zone du framebuffer vers une autre (chevauchement géré).
    pub(crate) fn copy_within(&mut self, sx: u32, sy: u32, r: Rect) {
        let row = r.w as usize * 4;
        let mut tmp = Vec::with_capacity(row * r.h as usize);
        for j in 0..r.h as usize {
            let s = (sy as usize + j) * self.stride as usize + sx as usize * 4;
            tmp.extend_from_slice(&self.pixels[s..s + row]);
        }
        self.blit(r, &tmp);
    }

    fn touch(&mut self, r: Rect) {
        self.generation += 1;
        self.dirty = self.dirty.union(r);
    }

    /// Copie complète (tests, exemples).
    pub fn to_frame(&self) -> Frame {
        Frame {
            width: self.width,
            height: self.height,
            stride: self.stride,
            pixels: self.pixels.clone(),
            generation: self.generation,
        }
    }
}

/// Copie autonome d'une image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub pixels: Vec<u8>,
    pub generation: u64,
}

#[derive(Debug)]
struct Shared {
    data: Mutex<FrameData>,
    closed: AtomicBool,
}

/// Framebuffer partagé (clonable, `Send + Sync`).
#[derive(Debug, Clone)]
pub struct Framebuffer {
    shared: Arc<Shared>,
}

impl Framebuffer {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            shared: Arc::new(Shared {
                data: Mutex::new(FrameData::new(width, height)),
                closed: AtomicBool::new(false),
            }),
        }
    }

    /// Verrou en lecture/écriture à durée limitée (périmètre d'une fonction).
    pub fn lock(&self) -> MutexGuard<'_, FrameData> {
        self.shared.data.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Verrou possédé (`'static`) : utilisable à travers une frontière FFI
    /// (acquire / release). Le framebuffer reste vivant tant que le garde existe.
    pub fn lock_owned(&self) -> FrameGuard {
        let shared = Arc::clone(&self.shared);
        let guard = shared.data.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: le garde emprunte `shared.data`, et `FrameGuard` conserve l'`Arc<Shared>`
        // qui le contient : la donnée vit au moins aussi longtemps que le garde (le `Drop` de
        // `FrameGuard` libère le garde AVANT l'Arc). L'emprunt étendu à 'static ne sort jamais
        // de `FrameGuard`.
        let guard: MutexGuard<'static, FrameData> = unsafe { std::mem::transmute(guard) };
        FrameGuard {
            guard: ManuallyDrop::new(guard),
            shared,
        }
    }

    pub fn snapshot(&self) -> Frame {
        self.lock().to_frame()
    }

    pub fn size(&self) -> (u32, u32) {
        let d = self.lock();
        (d.width, d.height)
    }

    /// Taille et compteur de redimensionnements, lus ensemble.
    pub fn size_state(&self) -> (u32, u32, u64) {
        let d = self.lock();
        (d.width, d.height, d.size_generation)
    }

    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::Acquire)
    }

    pub(crate) fn mark_closed(&self) {
        self.shared.closed.store(true, Ordering::Release);
    }
}

/// Garde de verrou possédé (voir [`Framebuffer::lock_owned`]).
pub struct FrameGuard {
    guard: ManuallyDrop<MutexGuard<'static, FrameData>>,
    shared: Arc<Shared>,
}

impl Deref for FrameGuard {
    type Target = FrameData;
    fn deref(&self) -> &FrameData {
        &self.guard
    }
}

impl std::ops::DerefMut for FrameGuard {
    fn deref_mut(&mut self) -> &mut FrameData {
        &mut self.guard
    }
}

impl Drop for FrameGuard {
    fn drop(&mut self) {
        // SAFETY: appelé une seule fois ; le garde est libéré avant l'Arc (`shared`).
        unsafe { ManuallyDrop::drop(&mut self.guard) };
        let _ = &self.shared;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn union_de_rectangles() {
        let a = Rect {
            x: 1,
            y: 1,
            w: 2,
            h: 2,
        };
        let b = Rect {
            x: 5,
            y: 0,
            w: 1,
            h: 1,
        };
        assert_eq!(
            a.union(b),
            Rect {
                x: 1,
                y: 0,
                w: 5,
                h: 3
            }
        );
        assert_eq!(Rect::default().union(a), a);
        assert_eq!(a.union(Rect::default()), a);
    }

    #[test]
    fn blit_copyrect_et_dirty() {
        let fb = Framebuffer::new(4, 4);
        let mut d = fb.lock();
        d.blit(
            Rect {
                x: 0,
                y: 0,
                w: 2,
                h: 1,
            },
            &[1, 2, 3, 0, 4, 5, 6, 0],
        );
        assert_eq!(&d.pixels[0..8], &[1, 2, 3, 0, 4, 5, 6, 0]);
        d.copy_within(
            0,
            0,
            Rect {
                x: 1,
                y: 1,
                w: 2,
                h: 1,
            },
        );
        assert_eq!(&d.pixels[20..28], &[1, 2, 3, 0, 4, 5, 6, 0]);
        let dirty = d.take_dirty();
        assert_eq!(
            dirty,
            Rect {
                x: 0,
                y: 0,
                w: 3,
                h: 2
            }
        );
        assert_eq!(d.take_dirty(), Rect::default());
        assert_eq!(d.generation, 2);
    }

    #[test]
    fn compteur_de_redimensionnements() {
        let fb = Framebuffer::new(4, 4);
        assert_eq!(fb.size_state(), (4, 4, 0));
        fb.lock().blit(
            Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            },
            &[1, 2, 3, 0],
        );
        assert_eq!(fb.size_state(), (4, 4, 0), "un rectangle ne compte pas");
        fb.lock().resize(8, 2);
        assert_eq!(fb.size_state(), (8, 2, 1));
    }

    #[test]
    fn verrou_possede_survit_a_lacquisition() {
        let fb = Framebuffer::new(2, 2);
        let g = fb.lock_owned();
        assert_eq!(g.width, 2);
        drop(g);
        assert_eq!(fb.size(), (2, 2));
    }
}
