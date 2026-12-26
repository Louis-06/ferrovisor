//! Présentation « blt » de Windows (étape 29) : les programmes Direct3D d'avant 2015 affichent leur image par une
//! copie que le pilote signé demande à l'hôte avec quelques commandes du protocole virgl (contextes
//! `virgl-gdi-blt` et `virgl-shadow-win32`). Sans elles, le pilote abandonne la copie et la fenêtre reste noire.
//!
//! Seules les deux commandes qu'il émet sont comprises : la description d'une image partagée
//! (`PIPE_RESOURCE_SET_TYPE`) et la copie d'un rectangle (`RESOURCE_COPY_REGION`). Elles sont exécutées ici, par
//! le processeur : pas de moteur OpenGL. Tout vient de l'invité, donc chaque valeur est bornée avant usage.

use std::collections::{HashMap, HashSet};

use super::pixels::Pixels;
use super::virtio_gpu::{VirtioGpu, MAX_SIZE};

const CCMD_RESOURCE_COPY_REGION: u32 = 17;
const COPY_REGION_WORDS: usize = 13;
const CCMD_PIPE_RESOURCE_SET_TYPE: u32 = 49;
/// Une image à un seul plan.
const SET_TYPE_WORDS: usize = 10;

/// Projection d'un segment de mémoire partagée du moteur de rendu.
pub(super) struct SharedMap {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: simple projection mémoire, utilisée par le seul fil de travail.
unsafe impl Send for SharedMap {}

impl Drop for SharedMap {
    fn drop(&mut self) {
        // SAFETY: projection obtenue par mmap avec cette longueur.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

impl SharedMap {
    /// Projette au plus `max` octets du segment `fd` (qui reste la propriété de l'appelant).
    pub(super) fn new(fd: i32, max: u64) -> Option<Self> {
        if fd < 0 {
            return None;
        }
        // SAFETY: fstat remplit une structure locale.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } < 0 || st.st_size <= 0 {
            return None;
        }
        let len = (st.st_size as u64).min(max) as usize;
        if len == 0 {
            return None;
        }
        // SAFETY: nouvelle projection partagée de `len` octets, dans la taille du segment.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        (p != libc::MAP_FAILED).then_some(Self { ptr: p.cast(), len })
    }

    fn read(&self, at: usize, row: &mut [u8]) -> bool {
        if !at.checked_add(row.len()).is_some_and(|e| e <= self.len) {
            return false;
        }
        // SAFETY: bornes vérifiées ; le segment est partagé, donc copié sans jamais en tirer de référence.
        unsafe { std::ptr::copy_nonoverlapping(self.ptr.add(at), row.as_mut_ptr(), row.len()) };
        true
    }

    fn write(&self, at: usize, row: &[u8]) -> bool {
        if !at.checked_add(row.len()).is_some_and(|e| e <= self.len) {
            return false;
        }
        // SAFETY: comme `read`, dans l'autre sens.
        unsafe { std::ptr::copy_nonoverlapping(row.as_ptr(), self.ptr.add(at), row.len()) };
        true
    }
}

/// Géométrie annoncée d'une image partagée.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Shape {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub stride: u32,
    pub offset: u32,
}

impl Shape {
    /// Octets nécessaires ; `None` si la géométrie est incohérente ou trop grande.
    fn bytes(&self, pixel: usize) -> Option<u64> {
        let row = u64::from(self.width) * pixel as u64;
        if self.width == 0
            || self.height == 0
            || self.width > MAX_SIZE.0
            || self.height > MAX_SIZE.1
            || u64::from(self.stride) < row
        {
            return None;
        }
        Some(u64::from(self.offset) + u64::from(self.stride) * u64::from(self.height - 1) + row)
    }
}

struct Surface {
    map: SharedMap,
    shape: Shape,
    pixels: Pixels,
}

impl Surface {
    fn at(&self, x: u32, y: u32) -> usize {
        self.shape.offset as usize
            + y as usize * self.shape.stride as usize
            + x as usize * self.pixels.size()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Copy {
    dst: u32,
    dx: u32,
    dy: u32,
    src: u32,
    sx: u32,
    sy: u32,
    w: u32,
    h: u32,
}

impl Copy {
    /// Octets à recopier, sans contrôle des bornes.
    pub(super) fn bytes(&self) -> u64 {
        (u64::from(self.w) * u64::from(self.h)).saturating_mul(4)
    }

    pub(super) fn resources(&self) -> [u32; 2] {
        [self.src, self.dst]
    }
}

#[derive(PartialEq, Eq, Debug)]
pub(super) enum Cmd {
    SetType(u32, Shape),
    Copy(Copy),
}

/// Découpe un tampon de commandes virgl ; tout ce qui n'est pas compris est ignoré, un tampon tronqué s'arrête là.
pub(super) fn parse(mut words: &[u32]) -> Vec<Cmd> {
    let mut out = Vec::new();
    while let Some((&head, rest)) = words.split_first() {
        let n = (head >> 16) as usize;
        let Some(b) = rest.get(..n) else { break };
        words = &rest[n..];
        match head & 0xff {
            CCMD_PIPE_RESOURCE_SET_TYPE if n == SET_TYPE_WORDS => out.push(Cmd::SetType(
                b[0],
                Shape {
                    format: b[1],
                    width: b[3],
                    height: b[4],
                    stride: b[8],
                    offset: b[9],
                },
            )),
            // Premier niveau, première couche, une seule tranche.
            CCMD_RESOURCE_COPY_REGION
                if n == COPY_REGION_WORDS && [b[1], b[4], b[6], b[9]] == [0; 4] && b[12] == 1 =>
            {
                out.push(Cmd::Copy(Copy {
                    dst: b[0],
                    dx: b[2],
                    dy: b[3],
                    src: b[5],
                    sx: b[7],
                    sy: b[8],
                    w: b[10],
                    h: b[11],
                }))
            }
            _ => {}
        }
    }
    out
}

/// Rectangle contenu dans une image de `w` × `h`.
fn inside(x: u32, y: u32, w: u32, h: u32, size: (u32, u32)) -> bool {
    w > 0
        && h > 0
        && x.checked_add(w).is_some_and(|e| e <= size.0)
        && y.checked_add(h).is_some_and(|e| e <= size.1)
}

#[derive(Default)]
pub(super) struct Blt {
    /// Contextes et ressources qui y sont attachées.
    ctxs: HashMap<u32, HashSet<u32>>,
    surfaces: HashMap<u32, Surface>,
}

impl Blt {
    pub(super) fn has(&self, ctx: u32) -> bool {
        self.ctxs.contains_key(&ctx)
    }

    pub(super) fn len(&self) -> usize {
        self.ctxs.len()
    }

    pub(super) fn create(&mut self, ctx: u32) {
        self.ctxs.insert(ctx, HashSet::new());
    }

    pub(super) fn destroy(&mut self, ctx: u32) -> bool {
        self.ctxs.remove(&ctx).is_some()
    }

    /// `res` doit exister : la taille des ensembles est ainsi bornée par le nombre de ressources.
    pub(super) fn attach(&mut self, ctx: u32, res: u32, on: bool) {
        if let Some(set) = self.ctxs.get_mut(&ctx) {
            if on {
                set.insert(res);
            } else {
                set.remove(&res);
            }
        }
    }

    pub(super) fn attached(&self, ctx: u32, res: u32) -> bool {
        self.ctxs.get(&ctx).is_some_and(|s| s.contains(&res))
    }

    /// La ressource n'existe plus : son numéro peut resservir pour une autre.
    pub(super) fn forget(&mut self, res: u32) {
        self.surfaces.remove(&res);
        for set in self.ctxs.values_mut() {
            set.remove(&res);
        }
    }

    pub(super) fn clear(&mut self) {
        self.ctxs.clear();
        self.surfaces.clear();
    }

    /// Décrit l'image contenue dans le blob `res` ; `map` n'est appelé que si la description change.
    pub(super) fn set_type(
        &mut self,
        res: u32,
        shape: Shape,
        map: impl FnOnce() -> Option<SharedMap>,
    ) -> bool {
        if self.surfaces.get(&res).is_some_and(|s| s.shape == shape) {
            return true;
        }
        self.surfaces.remove(&res);
        let Some(pixels) = Pixels::from_virgl(shape.format) else {
            return false;
        };
        let Some(need) = shape.bytes(pixels.size()) else {
            return false;
        };
        let Some(map) = map().filter(|m| need <= m.len as u64) else {
            return false;
        };
        self.surfaces.insert(res, Surface { map, shape, pixels });
        true
    }

    /// Copie un rectangle entre deux images (blob décrit, ou ressource 2D de `gpu`), couleurs converties.
    pub(super) fn copy(&self, c: &Copy, gpu: &mut VirtioGpu) -> bool {
        let size = |id: u32, gpu: &VirtioGpu| match self.surfaces.get(&id) {
            Some(s) => Some((s.shape.width, s.shape.height)),
            None => gpu.resource_size(id),
        };
        let (Some(ss), Some(ds)) = (size(c.src, gpu), size(c.dst, gpu)) else {
            return false;
        };
        if !inside(c.sx, c.sy, c.w, c.h, ss) || !inside(c.dx, c.dy, c.w, c.h, ds) {
            return false;
        }
        let (src, dst) = (self.surfaces.get(&c.src), self.surfaces.get(&c.dst));
        // Lignes intermédiaires en BGRX, le format des ressources 2D.
        let mut row = vec![0u8; c.w as usize * 4];
        // Le bureau n'est jamais dans un format large : seule la source peut l'être.
        let back = match dst.map(|d| d.pixels) {
            None => [0, 1, 2],
            Some(Pixels::Bytes(l)) => l,
            Some(_) => return false,
        };
        let mut wide = vec![0u8; src.map_or(0, |s| c.w as usize * s.pixels.size())];
        for i in 0..c.h {
            // Même image, copiée vers le bas : on commence par la fin.
            let i = if c.src == c.dst && c.dy > c.sy {
                c.h - 1 - i
            } else {
                i
            };
            let ok = match src {
                Some(s) => {
                    let ok = s.map.read(s.at(c.sx, c.sy + i), &mut wide);
                    s.pixels.to_bgrx(&wide, &mut row);
                    ok
                }
                None => gpu.read_row(c.src, c.sx, c.sy + i, &mut row),
            } && match dst {
                Some(d) => {
                    swizzle(&mut row, back, true);
                    d.map.write(d.at(c.dx, c.dy + i), &row)
                }
                None => gpu.write_row(c.dst, c.dx, c.dy + i, &row),
            };
            if !ok {
                return false;
            }
        }
        true
    }
}

/// Convertit une ligne du format `layout` vers BGRX (ou l'inverse avec `back`).
pub(super) fn swizzle(row: &mut [u8], l: [usize; 3], back: bool) {
    if l == [0, 1, 2] {
        return;
    }
    for p in row.chunks_exact_mut(4) {
        let s = [p[0], p[1], p[2], p[3]];
        *p.first_chunk_mut().unwrap() = [0xff; 4];
        for (i, &j) in l.iter().enumerate() {
            if back {
                p[j] = s[i];
            } else {
                p[i] = s[j];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_type(res: u32, format: u32, w: u32, h: u32, stride: u32, offset: u32) -> Vec<u32> {
        let head = CCMD_PIPE_RESOURCE_SET_TYPE | (SET_TYPE_WORDS as u32) << 16;
        vec![head, res, format, 0, w, h, 0, 0, 0, stride, offset]
    }

    fn region(dst: (u32, u32, u32), src: (u32, u32, u32), w: u32, h: u32) -> Vec<u32> {
        let head = CCMD_RESOURCE_COPY_REGION | (COPY_REGION_WORDS as u32) << 16;
        vec![
            head, dst.0, 0, dst.1, dst.2, 0, src.0, 0, src.1, src.2, 0, w, h, 1,
        ]
    }

    /// Segment de mémoire partagée comme ceux du moteur de rendu, rempli par `f`.
    fn segment(len: usize, f: impl Fn(usize) -> u8) -> SharedMap {
        let file = tempfile::tempfile().unwrap();
        let data: Vec<u8> = (0..len).map(f).collect();
        std::io::Write::write_all(&mut &file, &data).unwrap();
        SharedMap::new(std::os::fd::AsRawFd::as_raw_fd(&file), len as u64).unwrap()
    }

    #[test]
    fn commandes_du_pilote_et_tampons_incoherents() {
        let mut w = set_type(7, 67, 400, 300, 1600, 0);
        w.extend(region((9, 1, 2), (7, 3, 4), 50, 60));
        let shape = Shape {
            width: 400,
            height: 300,
            format: 67,
            stride: 1600,
            offset: 0,
        };
        let copie = Copy {
            dst: 9,
            dx: 1,
            dy: 2,
            src: 7,
            sx: 3,
            sy: 4,
            w: 50,
            h: 60,
        };
        assert_eq!(parse(&w), [Cmd::SetType(7, shape), Cmd::Copy(copie)]);
        // Tronqué à n'importe quel endroit : jamais de débordement.
        for n in 0..w.len() {
            assert!(parse(&w[..n]).len() < 2);
        }
        // Commande inconnue sautée, longueur mensongère arrêtée.
        let mut u = vec![3 | 2 << 16, 0, 0];
        u.extend(region((9, 1, 2), (7, 3, 4), 50, 60));
        assert_eq!(parse(&u).len(), 1);
        assert!(parse(&[17 | 0xffff << 16, 1, 2, 3]).is_empty());
        // Autre niveau de détail que le premier : ignoré.
        let mut r = region((9, 0, 0), (7, 0, 0), 1, 1);
        r[2] = 1;
        assert!(parse(&r).is_empty());
    }

    #[test]
    fn description_bornee_par_le_segment() {
        let mut b = Blt::default();
        let s = |width, height, stride, offset| Shape {
            width,
            height,
            format: 67,
            stride,
            offset,
        };
        let seg = || Some(segment(1600, |_| 0));
        assert!(b.set_type(1, s(10, 10, 160, 0), seg));
        assert!(!b.set_type(1, s(10, 11, 160, 0), seg));
        assert!(!b.surfaces.contains_key(&1), "l'ancienne description tombe");
        assert!(!b.set_type(1, s(41, 10, 160, 0), seg));
        assert!(!b.set_type(1, s(10, 10, 160, u32::MAX), seg));
        assert!(!b.set_type(1, s(u32::MAX, u32::MAX, u32::MAX, u32::MAX), seg));
        assert!(!b.set_type(1, s(0, 10, 160, 0), seg));
        let inconnu = Shape {
            format: 999,
            ..s(10, 10, 160, 0)
        };
        assert!(!b.set_type(1, inconnu, seg));
    }

    #[test]
    fn copie_convertie_et_rectangles_hors_limites() {
        let mut gpu = VirtioGpu::for_tests();
        let mut b = Blt::default();
        let f = |format| Shape {
            width: 4,
            height: 4,
            format,
            stride: 32,
            offset: 0,
        };
        // Source R8G8B8A8 : chaque pixel vaut (décalage, +1, +2, +3).
        assert!(b.set_type(1, f(67), || Some(segment(128, |i| i as u8))));
        assert!(b.set_type(2, f(1), || Some(segment(128, |_| 0))));
        let c = Copy {
            dst: 2,
            dx: 0,
            dy: 1,
            src: 1,
            sx: 1,
            sy: 2,
            w: 2,
            h: 2,
        };
        assert!(b.copy(&c, &mut gpu));
        let mut px = [0u8; 4];
        assert!(b.surfaces[&2].map.read(32, &mut px));
        assert_eq!(px, [70, 69, 68, 0xff], "rouge et bleu échangés");
        assert!(b.surfaces[&2].map.read(0, &mut px));
        assert_eq!(px, [0; 4], "hors du rectangle : intact");
        for faux in [
            Copy { sx: 3, ..c },
            Copy { dy: 3, ..c },
            Copy { sx: u32::MAX, ..c },
            Copy { w: 0, ..c },
            Copy { h: u32::MAX, ..c },
            Copy { src: 5, ..c },
        ] {
            assert!(!b.copy(&faux, &mut gpu), "{faux:?}");
        }
    }

    #[test]
    fn ressource_detruite_oubliee_partout() {
        let mut b = Blt::default();
        b.create(3);
        b.attach(3, 8, true);
        assert!(b.attached(3, 8) && !b.attached(4, 8));
        b.forget(8);
        assert!(!b.attached(3, 8));
        assert!(b.destroy(3) && !b.destroy(3));
    }

    #[test]
    fn conversion_aller_retour() {
        for l in [[0, 1, 2], [3, 2, 1], [2, 1, 0], [1, 2, 3]] {
            let mut r = [10, 20, 30, 0xff];
            swizzle(&mut r, l, true);
            swizzle(&mut r, l, false);
            assert_eq!(r, [10, 20, 30, 0xff], "{l:?}");
        }
    }
}
