//! GPU virtio 2D (type 16), comme `virtio-gpu-pci` de QEMU sans 3D : ressources 2D, support
//! mémoire de l'invité, un écran, EDID. C'est ce que le pilote Windows `viogpudo` et le pilote
//! `VirtioGpuDxe` d'EDK2 attendent.
//!
//! L'image affichée est une copie de la zone d'écran de la ressource « scanout », mise à jour à
//! chaque `RESOURCE_FLUSH` (donc ce que l'invité a effectivement présenté). Le serveur VNC la lit
//! par [`GpuHandle::with_frame`] ; un redimensionnement demandé par le client passe par
//! [`GpuHandle::request_resize`] : nouvelle taille dans `GET_DISPLAY_INFO` (et un EDID neuf à la
//! prochaine lecture), bit « display » de `events_read` et interruption de configuration, comme
//! `virtio_gpu_ui_info` de QEMU.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::virtio::{Chain, Io, VirtioBackend, VirtioCore, VirtioHandle, VirtioPci};
use crate::bus::IrqLine;
use crate::console::{CursorShape, FrameRef};
use crate::mem::GuestMemory;
use crate::msi::MsiSink;
use crate::snap::{SnapReader, SnapResult, SnapWriter};

pub const DEVICE_TYPE_GPU: u16 = 16;
const F_EDID: u64 = 1 << 1;

// Commandes.
const CMD_GET_DISPLAY_INFO: u32 = 0x100;
const CMD_RESOURCE_CREATE_2D: u32 = 0x101;
const CMD_RESOURCE_UNREF: u32 = 0x102;
const CMD_SET_SCANOUT: u32 = 0x103;
const CMD_RESOURCE_FLUSH: u32 = 0x104;
const CMD_TRANSFER_TO_HOST_2D: u32 = 0x105;
const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x106;
const CMD_RESOURCE_DETACH_BACKING: u32 = 0x107;
const CMD_GET_EDID: u32 = 0x10a;
const CMD_UPDATE_CURSOR: u32 = 0x300;
const CMD_MOVE_CURSOR: u32 = 0x301;
// Réponses.
pub(super) const RESP_OK_NODATA: u32 = 0x1100;
const RESP_OK_DISPLAY_INFO: u32 = 0x1101;
const RESP_OK_EDID: u32 = 0x1104;
pub(super) const RESP_ERR_UNSPEC: u32 = 0x1200;
pub(super) const RESP_ERR_OUT_OF_MEMORY: u32 = 0x1201;
pub(super) const RESP_ERR_INVALID_SCANOUT_ID: u32 = 0x1202;
pub(super) const RESP_ERR_INVALID_RESOURCE_ID: u32 = 0x1203;
pub(super) const RESP_ERR_INVALID_PARAMETER: u32 = 0x1205;
pub(super) const RESP_ERR_INVALID_CONTEXT_ID: u32 = 0x1204;

pub(super) const FLAG_FENCE: u32 = 1;
/// Les clôtures de la commande portent un indice d'anneau (contexte 3D à plusieurs chronologies).
pub(super) const FLAG_INFO_RING_IDX: u32 = 2;
pub(super) const HDR_LEN: usize = 24;
const EVENT_DISPLAY: u32 = 1;
const MAX_SCANOUTS: usize = 16;

/// Dimension maximale d'une ressource ou de l'écran (garde-fou).
/// Taille du BAR0 annoncé (segment mémoire de l'écran de viogpudo).
pub const FB_SEGMENT_BYTES: u64 = 64 << 20;
const MAX_DIM: u32 = 16384;
/// Mémoire hôte maximale pour l'ensemble des ressources (comme `max_hostmem` de QEMU, relevé).
const MAX_HOST_BYTES: u64 = 1 << 30;
/// Ressources 2D simultanées (comme pour `vrend`).
const MAX_2D_RESOURCES: usize = 16384;
/// Morceaux de support par ressource : 4 Gio en pages de 4 Kio, bien plus que la plus grande
/// ressource (1 Gio).
const MAX_RES_ENTRIES: usize = 1 << 20;
/// Morceaux de support cumulés (environ 100 Mio de mémoire hôte ; 16 Gio en pages de 4 Kio).
const MAX_TOTAL_ENTRIES: usize = 1 << 22;
/// Côté maximal d'un curseur (64 en pratique : seule taille annoncée par les pilotes virtio).
const MAX_CURSOR: u32 = 256;
/// Bornes d'une demande de redimensionnement.
pub const MIN_SIZE: (u32, u32) = (64, 64);
pub const MAX_SIZE: (u32, u32) = (8192, 8192);

/// Image courante de l'écran, partagée avec les clients.
pub(super) struct Frame {
    pub(super) width: u32,
    pub(super) height: u32,
    /// BGRX serrés (`width * height * 4`).
    pub(super) pixels: Vec<u8>,
}

pub(super) struct Shared {
    pub(super) frame: Mutex<Frame>,
    pub(super) generation: AtomicU64,
    /// Taille annoncée par `GET_DISPLAY_INFO` (changée par les demandes de l'hôte).
    pub(super) requested: Mutex<(u32, u32)>,
    /// Commun aux écrans d'une même carte.
    pub(super) events_read: Arc<AtomicU32>,
    /// Fréquence annoncée dans l'EDID (Hz) : 60, ou celle de l'écran du Mac avec la carte 3D.
    pub(super) refresh: u32,
    /// Numéro de l'écran (0 : principal), que l'invité lit dans l'EDID.
    pub(super) screen: u16,
    /// Curseur matériel : compteur de changements et forme.
    pub(super) cursor: Mutex<(u64, Option<Arc<CursorShape>>)>,
}

impl Shared {
    pub(super) fn set_cursor(&self, shape: Option<CursorShape>) {
        let mut c = self.cursor.lock().unwrap();
        if c.1.as_deref() != shape.as_ref() {
            c.0 += 1;
            c.1 = shape.map(Arc::new);
        }
    }

    /// Traite une commande de la file du curseur. `read` donne la ressource : largeur, hauteur et
    /// pixels B, G, R, A. `MOVE_CURSOR` porte aussi la ressource : elle ne sert que si aucune
    /// forme n'est connue (machine restaurée), la position étant celle du pointeur du client.
    pub(super) fn cursor_command(
        &self,
        index: u32,
        cmd: &[u8],
        read: impl FnOnce(u32) -> Option<(u32, u32, Vec<u8>)>,
    ) {
        let Some(kind) = Hdr::parse(cmd).map(|h| h.kind) else {
            return;
        };
        let body = &cmd[HDR_LEN..];
        let (Some(scanout), Some(id), Some(hot_x), Some(hot_y)) = (
            le32(body, 0),
            le32(body, 16),
            le32(body, 20),
            le32(body, 24),
        ) else {
            return;
        };
        let wanted = match kind {
            CMD_UPDATE_CURSOR => true,
            CMD_MOVE_CURSOR => id != 0 && self.cursor.lock().unwrap().1.is_none(),
            _ => false,
        };
        if !wanted || scanout != index {
            return;
        }
        if id == 0 {
            return self.set_cursor(Some(CursorShape::default()));
        }
        let Some((width, height, pixels)) = read(id) else {
            return;
        };
        if width == 0 || height == 0 || width > MAX_CURSOR || height > MAX_CURSOR {
            return;
        }
        self.set_cursor(Some(CursorShape {
            width,
            height,
            hot_x: hot_x.min(width - 1),
            hot_y: hot_y.min(height - 1),
            pixels,
        }));
    }

    #[cfg(test)]
    pub(super) fn new(xres: u32, yres: u32) -> Arc<Self> {
        Self::with_refresh(xres, yres, 60, 0)
    }

    /// Une autre sortie de la même carte.
    fn output(&self, screen: u16) -> Arc<Self> {
        let (w, h) = *self.requested.lock().unwrap();
        let mut out = Self::with_refresh(w, h, self.refresh, screen);
        Arc::get_mut(&mut out).unwrap().events_read = self.events_read.clone();
        out
    }

    pub(super) fn with_refresh(xres: u32, yres: u32, refresh: u32, screen: u16) -> Arc<Self> {
        Arc::new(Self {
            screen,
            refresh,
            frame: Mutex::new(Frame {
                width: 0,
                height: 0,
                pixels: Vec::new(),
            }),
            generation: AtomicU64::new(0),
            requested: Mutex::new((xres, yres)),
            events_read: Arc::default(),
            cursor: Mutex::new((0, None)),
        })
    }
}

/// Poignée côté hôte : image et redimensionnement.
#[derive(Clone)]
pub struct GpuHandle {
    shared: Arc<Shared>,
    core: VirtioHandle,
}

impl GpuHandle {
    pub(super) fn new(shared: Arc<Shared>, core: VirtioHandle) -> Self {
        Self { shared, core }
    }

    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Acquire)
    }

    /// Curseur matériel : compteur de changements et forme.
    pub fn cursor(&self) -> (u64, Option<Arc<CursorShape>>) {
        self.shared.cursor.lock().unwrap().clone()
    }

    /// Vrai quand l'invité a activé un écran.
    pub fn has_frame(&self) -> bool {
        let fr = self.shared.frame.lock().unwrap();
        fr.width != 0 && fr.height != 0
    }

    /// Donne l'image présentée par l'invité ; `false` tant qu'aucun écran n'est activé.
    pub fn with_frame(&self, f: &mut dyn FnMut(FrameRef<'_>)) -> bool {
        let fr = self.shared.frame.lock().unwrap();
        if fr.width == 0 || fr.height == 0 {
            return false;
        }
        f(FrameRef {
            width: fr.width,
            height: fr.height,
            pixels: &fr.pixels,
        });
        true
    }

    /// Demande à l'invité de passer à `width` × `height` ; `false` si la taille est hors bornes.
    /// Une demande identique à la précédente est acceptée sans rien signaler.
    pub fn request_resize(&self, width: u32, height: u32) -> bool {
        if width < MIN_SIZE.0 || height < MIN_SIZE.1 || width > MAX_SIZE.0 || height > MAX_SIZE.1 {
            return false;
        }
        {
            let mut r = self.shared.requested.lock().unwrap();
            if *r == (width, height) {
                return true;
            }
            *r = (width, height);
        }
        self.shared
            .events_read
            .fetch_or(EVENT_DISPLAY, Ordering::AcqRel);
        self.core.config_changed();
        true
    }

    /// Taille de l'écran actif, sinon celle demandée à l'invité.
    pub fn size(&self) -> (u32, u32) {
        let fr = self.shared.frame.lock().unwrap();
        if fr.width != 0 && fr.height != 0 {
            return (fr.width, fr.height);
        }
        drop(fr);
        self.requested_size()
    }

    /// Taille actuellement demandée à l'invité.
    pub fn requested_size(&self) -> (u32, u32) {
        *self.shared.requested.lock().unwrap()
    }
}

/// Octets par pixel et position des composantes B, G, R dans un pixel source, selon le format
/// virtio-gpu (noms dans l'ordre des octets en mémoire).
pub(super) fn format_layout(format: u32) -> Option<[usize; 3]> {
    match format {
        1 | 2 => Some([0, 1, 2]),    // B8G8R8A8, B8G8R8X8
        3 | 4 => Some([3, 2, 1]),    // A8R8G8B8, X8R8G8B8
        67 | 134 => Some([2, 1, 0]), // R8G8B8A8, R8G8B8X8
        68 | 121 => Some([1, 2, 3]), // X8B8G8R8, A8B8G8R8
        _ => None,
    }
}

struct Resource {
    width: u32,
    height: u32,
    layout: [usize; 3],
    /// BGRX, serrés.
    pixels: Vec<u8>,
    /// Pages de l'invité : (adresse, longueur) et décalages cumulés.
    backing: Vec<(u64, u32)>,
    starts: Vec<u64>,
}

impl Resource {
    /// Octets de `len` octets de la ligne `y` à partir de `x` ; `None` s'ils débordent de la ligne.
    fn span(&self, x: u32, y: u32, len: usize) -> Option<std::ops::Range<usize>> {
        let (line, at) = (self.width as usize * 4, x as usize * 4);
        (y < self.height && at + len <= line).then(|| {
            let o = y as usize * line + at;
            o..o + len
        })
    }

    fn set_backing(&mut self, entries: Vec<(u64, u32)>) {
        let mut at = 0u64;
        self.starts = entries
            .iter()
            .map(|e| {
                let s = at;
                at += u64::from(e.1);
                s
            })
            .collect();
        self.backing = entries;
    }

    fn backing_len(&self) -> u64 {
        match (self.starts.last(), self.backing.last()) {
            (Some(s), Some(e)) => s + u64::from(e.1),
            _ => 0,
        }
    }

    /// Appelle `f(adresse, début, fin)` pour chaque morceau contigu des `len` octets du support à partir de `off`.
    fn each_chunk(
        &self,
        mut off: u64,
        len: usize,
        mut f: impl FnMut(u64, usize, usize) -> bool,
    ) -> bool {
        let mut done = 0;
        while done < len {
            let i = match self.starts.binary_search(&off) {
                Ok(i) => i,
                Err(0) => return false,
                Err(i) => i - 1,
            };
            let (addr, size) = self.backing[i];
            let inner = off - self.starts[i];
            if inner >= u64::from(size) {
                return false;
            }
            let n = ((u64::from(size) - inner) as usize).min(len - done);
            if !addr
                .checked_add(inner)
                .is_some_and(|a| f(a, done, done + n))
            {
                return false;
            }
            done += n;
            off += n as u64;
        }
        true
    }

    /// Lit `buf.len()` octets du support de l'invité à partir du décalage `off`.
    fn read_backing(&self, mem: &GuestMemory, off: u64, buf: &mut [u8]) -> bool {
        self.each_chunk(off, buf.len(), |a, s, e| mem.read(a, &mut buf[s..e]))
    }

    fn write_backing(&self, mem: &GuestMemory, off: u64, buf: &[u8]) -> bool {
        self.each_chunk(off, buf.len(), |a, s, e| mem.write(a, &buf[s..e]))
    }
}

#[derive(Clone, Copy)]
struct Rect {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

impl Rect {
    fn parse(b: &[u8]) -> Option<Self> {
        let g = |i: usize| {
            b.get(i..i + 4)
                .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
        };
        Some(Self {
            x: g(0)?,
            y: g(4)?,
            w: g(8)?,
            h: g(12)?,
        })
    }

    fn within(&self, w: u32, h: u32) -> bool {
        u64::from(self.x) + u64::from(self.w) <= u64::from(w)
            && u64::from(self.y) + u64::from(self.h) <= u64::from(h)
    }
}

struct Scanout {
    resource: u32,
    rect: Rect,
}

pub(super) struct Hdr {
    pub(super) kind: u32,
    pub(super) flags: u32,
    pub(super) fence: u64,
    pub(super) ctx: u32,
    pub(super) ring: u8,
}

impl Hdr {
    pub(super) fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < HDR_LEN {
            return None;
        }
        Some(Self {
            kind: u32::from_le_bytes(b[0..4].try_into().unwrap()),
            flags: u32::from_le_bytes(b[4..8].try_into().unwrap()),
            fence: u64::from_le_bytes(b[8..16].try_into().unwrap()),
            ctx: u32::from_le_bytes(b[16..20].try_into().unwrap()),
            ring: b[20],
        })
    }

    pub(super) fn response(&self, kind: u32, extra: &[u8]) -> Vec<u8> {
        let mut r = Vec::with_capacity(HDR_LEN + extra.len());
        r.extend_from_slice(&kind.to_le_bytes());
        let fenced = self.flags & FLAG_FENCE;
        r.extend_from_slice(&fenced.to_le_bytes());
        r.extend_from_slice(&(if fenced != 0 { self.fence } else { 0 }).to_le_bytes());
        r.extend_from_slice(&(if fenced != 0 { self.ctx } else { 0 }).to_le_bytes());
        // Comme `virtio_gpu_ctrl_response` de QEMU : drapeau, identifiant de clôture et de
        // contexte ; l'indice d'anneau n'est pas repris.
        r.push(0);
        r.extend_from_slice(&[0, 0, 0]);
        r.extend_from_slice(extra);
        r
    }
}

pub struct VirtioGpu {
    trace: bool,
    pub(super) shared: Arc<Shared>,
    mem: Arc<GuestMemory>,
    resources: HashMap<u32, Resource>,
    /// Sorties de la carte ; la première est l'écran de `shared`.
    outputs: Vec<Output>,
}

/// Sortie de la carte : son image et ce qu'elle montre.
struct Output {
    shared: Arc<Shared>,
    scanout: Option<Scanout>,
}

impl Output {
    fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            scanout: None,
        }
    }
}

fn le32(b: &[u8], i: usize) -> Option<u32> {
    b.get(i..i + 4)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}

impl VirtioGpu {
    /// État 2D seul (sans transport) : utilisé par le fil de travail du GPU 3D.
    pub(super) fn state(shared: Arc<Shared>, mem: Arc<GuestMemory>) -> Self {
        Self {
            trace: std::env::var_os("FV_VMM_TRACE_VIRTIO").is_some(),
            outputs: vec![Output::new(shared.clone())],
            shared,
            mem,
            resources: HashMap::new(),
        }
    }

    /// Une ressource 2D de cet identifiant existe-t-elle ?
    pub(super) fn has_resource(&self, id: u32) -> bool {
        self.resources.contains_key(&id)
    }

    #[cfg(test)]
    pub(super) fn for_tests() -> Self {
        Self::state(
            Shared::new(64, 64),
            Arc::new(GuestMemory::new(0, 0x4000).unwrap()),
        )
    }

    pub(super) fn resource_size(&self, id: u32) -> Option<(u32, u32)> {
        self.resources.get(&id).map(|r| (r.width, r.height))
    }

    /// Lit une portion de ligne (BGRX) ; `false` hors de l'image.
    pub(super) fn read_row(&self, id: u32, x: u32, y: u32, row: &mut [u8]) -> bool {
        let src = self
            .resources
            .get(&id)
            .and_then(|r| r.pixels.get(r.span(x, y, row.len())?));
        src.map(|s| row.copy_from_slice(s)).is_some()
    }

    /// Écrit une portion de ligne (BGRX) ; `false` hors de l'image.
    pub(super) fn write_row(&mut self, id: u32, x: u32, y: u32, row: &[u8]) -> bool {
        let dst = self.resources.get_mut(&id).and_then(|r| {
            let span = r.span(x, y, row.len())?;
            r.pixels.get_mut(span)
        });
        dst.map(|d| d.copy_from_slice(row)).is_some()
    }

    /// `TRANSFER_FROM_HOST_3D` d'une texture 2D simple : recopie un rectangle dans les pages de l'invité.
    pub(super) fn transfer_from_host(&self, b: &[u8]) -> u32 {
        // Boîte (x, y, z, l, h, p), décalage u64, ressource, niveau, pas, pas de couche.
        let v = |i| le32(b, i);
        let (Some(x), Some(y), Some(0), Some(w), Some(h), Some(1)) =
            (v(0), v(4), v(8), v(12), v(16), v(20))
        else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let (Some(rid), Some(0), Some(stride), Some(off)) = (v(32), v(36), v(40), b.get(24..32))
        else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let offset = u64::from_le_bytes(off.try_into().unwrap());
        let Some(res) = self.resources.get(&rid) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        if res.backing.is_empty() {
            return RESP_ERR_UNSPEC;
        }
        let stride = match stride {
            0 => u64::from(res.width) * 4,
            s => u64::from(s),
        };
        let row_bytes = u64::from(w) * 4;
        if !(Rect { x, y, w, h }).within(res.width, res.height) || stride < row_bytes {
            return RESP_ERR_INVALID_PARAMETER;
        }
        if w == 0 || h == 0 {
            return RESP_OK_NODATA;
        }
        if !offset
            .checked_add(stride * u64::from(h - 1) + row_bytes)
            .is_some_and(|end| end <= res.backing_len())
        {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let mut row = vec![0u8; row_bytes as usize];
        for i in 0..h {
            if !self.read_row(rid, x, y + i, &mut row) {
                return RESP_ERR_UNSPEC;
            }
            super::gpu_blt::swizzle(&mut row, res.layout, true);
            if !res.write_backing(&self.mem, offset + stride * u64::from(i), &row) {
                return RESP_ERR_UNSPEC;
            }
        }
        RESP_OK_NODATA
    }

    /// Largeur, hauteur et pixels d'une ressource 2D (forme du curseur).
    pub(super) fn resource_pixels(&self, id: u32) -> Option<(u32, u32, Vec<u8>)> {
        let r = self.resources.get(&id)?;
        if r.width > MAX_CURSOR || r.height > MAX_CURSOR {
            return None;
        }
        Some((r.width, r.height, r.pixels.clone()))
    }

    /// Éteint l'écran 2D (un scanout blob prend le relais).
    pub(super) fn clear_scanout(&mut self, out: usize) {
        self.outputs[out].scanout = None;
    }

    pub(super) fn resize_frame_pub(&self, out: usize, w: u32, h: u32) {
        self.resize_frame(out, w, h);
    }

    /// Ajoute `extra` sorties à la carte.
    pub(super) fn add_outputs(&mut self, extra: u16) {
        for n in 1..=extra {
            self.outputs.push(Output::new(self.shared.output(n)));
        }
    }

    pub(super) fn output(&self, i: usize) -> &Arc<Shared> {
        &self.outputs[i].shared
    }

    /// Ressources 2D (pixels et support de l'invité), écran, image présentée et taille demandée.
    pub(super) fn save_2d(&self, w: &mut SnapWriter) {
        let mut ids: Vec<_> = self.resources.keys().copied().collect();
        ids.sort_unstable();
        w.u32(ids.len() as u32);
        for id in ids {
            let r = &self.resources[&id];
            w.u32(id);
            w.u32(r.width);
            w.u32(r.height);
            for l in r.layout {
                w.u8(l as u8);
            }
            w.sparse(&r.pixels);
            w.u32(r.backing.len() as u32);
            for (addr, len) in &r.backing {
                w.u64(*addr);
                w.u32(*len);
            }
        }
        for out in &self.outputs {
            w.bool(out.scanout.is_some());
            if let Some(s) = &out.scanout {
                w.u32(s.resource);
                for v in [s.rect.x, s.rect.y, s.rect.w, s.rect.h] {
                    w.u32(v);
                }
            }
            let (rw, rh) = *out.shared.requested.lock().unwrap();
            w.u32(rw);
            w.u32(rh);
            w.u32(out.shared.events_read.load(Ordering::Acquire));
            let f = out.shared.frame.lock().unwrap();
            w.u32(f.width);
            w.u32(f.height);
            w.sparse(&f.pixels);
        }
    }

    pub(super) fn load_2d(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        let n = r.u32()? as usize;
        let mut total = 0u64;
        let mut entries = 0usize;
        self.resources.clear();
        if n > MAX_2D_RESOURCES {
            return crate::snap::err("virtio-gpu : trop de ressources");
        }
        for _ in 0..n {
            let id = r.u32()?;
            let (width, height) = (r.u32()?, r.u32()?);
            if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
                return crate::snap::err("virtio-gpu : dimensions de ressource invalides");
            }
            let layout = [
                usize::from(r.u8()?),
                usize::from(r.u8()?),
                usize::from(r.u8()?),
            ];
            if layout.iter().any(|&l| l > 3) {
                return crate::snap::err("virtio-gpu : format de pixels invalide");
            }
            let pixels = r.sparse(MAX_HOST_BYTES as usize)?;
            if pixels.len() as u64 != u64::from(width) * u64::from(height) * 4 {
                return crate::snap::err("virtio-gpu : taille de pixels incohérente");
            }
            total += pixels.len() as u64;
            if total > MAX_HOST_BYTES {
                return crate::snap::err("virtio-gpu : ressources trop grandes");
            }
            let nb = r.u32()? as usize;
            entries = entries.saturating_add(nb);
            if nb > MAX_RES_ENTRIES || entries > MAX_TOTAL_ENTRIES {
                return crate::snap::err("virtio-gpu : support trop fragmenté");
            }
            let mut backing = Vec::with_capacity(nb);
            for _ in 0..nb {
                backing.push((r.u64()?, r.u32()?));
            }
            let mut res = Resource {
                width,
                height,
                layout,
                pixels,
                backing: Vec::new(),
                starts: Vec::new(),
            };
            res.set_backing(backing);
            self.resources.insert(id, res);
        }
        let resources = &self.resources;
        for out in &mut self.outputs {
            out.scanout = if r.bool()? {
                let resource = r.u32()?;
                let rect = Rect {
                    x: r.u32()?,
                    y: r.u32()?,
                    w: r.u32()?,
                    h: r.u32()?,
                };
                // Mêmes bornes que `set_scanout` ; la ressource peut avoir été détruite depuis.
                let fits = resources
                    .get(&resource)
                    .map_or(true, |res| rect.within(res.width, res.height));
                if rect.w > MAX_SIZE.0 || rect.h > MAX_SIZE.1 || !fits {
                    return crate::snap::err("virtio-gpu : écran hors de sa ressource");
                }
                Some(Scanout { resource, rect })
            } else {
                None
            };
            let (rw, rh) = (r.u32()?, r.u32()?);
            *out.shared.requested.lock().unwrap() = (rw, rh);
            out.shared.events_read.store(r.u32()?, Ordering::Release);
            let (fw, fh) = (r.u32()?, r.u32()?);
            let pixels = r.sparse(MAX_HOST_BYTES as usize)?;
            if fw > MAX_DIM
                || fh > MAX_DIM
                || pixels.len() as u64 != u64::from(fw) * u64::from(fh) * 4
            {
                return crate::snap::err("virtio-gpu : image présentée incohérente");
            }
            let mut f = out.shared.frame.lock().unwrap();
            f.width = fw;
            f.height = fh;
            f.pixels = pixels;
            drop(f);
            out.shared.generation.fetch_add(1, Ordering::AcqRel);
        }
        Ok(())
    }

    pub(super) fn reset_state(&mut self) {
        self.resources.clear();
        for out in &mut self.outputs {
            out.scanout = None;
            out.shared.set_cursor(None);
        }
    }

    fn host_bytes(&self) -> u64 {
        self.resources.values().map(|r| r.pixels.len() as u64).sum()
    }

    /// Morceaux de support de toutes les ressources, sauf `except` (recompté : reste juste après
    /// destruction, détachement, remise à zéro et chargement).
    fn entries_except(&self, except: u32) -> usize {
        self.resources
            .iter()
            .filter(|(id, _)| **id != except)
            .map(|(_, r)| r.backing.len())
            .sum()
    }

    fn resize_frame(&self, out: usize, w: u32, h: u32) {
        let mut f = self.outputs[out].shared.frame.lock().unwrap();
        if (f.width, f.height) != (w, h) {
            f.width = w;
            f.height = h;
            f.pixels = vec![0; w as usize * h as usize * 4];
        }
    }

    /// Copie `r` (coordonnées de la ressource) de la ressource vers l'image de l'écran.
    fn copy_to_frame(&self, out: usize, res: &Resource, scan: &Scanout, r: Rect) {
        let shared = &self.outputs[out].shared;
        // Intersection avec la zone d'écran.
        let s = scan.rect;
        let x0 = r.x.max(s.x);
        let y0 = r.y.max(s.y);
        let x1 = (r.x + r.w).min(s.x + s.w);
        let y1 = (r.y + r.h).min(s.y + s.h);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let mut f = shared.frame.lock().unwrap();
        if f.width != s.w || f.height != s.h {
            return;
        }
        let row_bytes = (x1 - x0) as usize * 4;
        for y in y0..y1 {
            let src = (y as usize * res.width as usize + x0 as usize) * 4;
            let dst = ((y - s.y) as usize * f.width as usize + (x0 - s.x) as usize) * 4;
            f.pixels[dst..dst + row_bytes].copy_from_slice(&res.pixels[src..src + row_bytes]);
        }
        drop(f);
        shared.generation.fetch_add(1, Ordering::AcqRel);
    }

    fn display_info(&self) -> Vec<u8> {
        let mut d = vec![0u8; MAX_SCANOUTS * 24];
        for (d, out) in d.chunks_exact_mut(24).zip(&self.outputs) {
            let (w, h) = *out.shared.requested.lock().unwrap();
            d[8..12].copy_from_slice(&w.to_le_bytes());
            d[12..16].copy_from_slice(&h.to_le_bytes());
            d[16..20].copy_from_slice(&1u32.to_le_bytes()); // enabled
        }
        d
    }

    pub(super) fn handle_ctrl(&mut self, cmd: &[u8]) -> Vec<u8> {
        let Some(h) = Hdr::parse(cmd) else {
            return Hdr {
                kind: 0,
                flags: 0,
                fence: 0,
                ctx: 0,
                ring: 0,
            }
            .response(RESP_ERR_UNSPEC, &[]);
        };
        let body = &cmd[HDR_LEN..];
        let kind = match h.kind {
            CMD_GET_DISPLAY_INFO => {
                return h.response(RESP_OK_DISPLAY_INFO, &self.display_info());
            }
            CMD_GET_EDID => {
                let Some(out) = le32(body, 0).and_then(|i| self.outputs.get(i as usize)) else {
                    return h.response(RESP_ERR_INVALID_SCANOUT_ID, &[]);
                };
                let (w, hh) = *out.shared.requested.lock().unwrap();
                let mut e = vec![0u8; 8 + 1024];
                let mut blocks = edid(w, hh, out.shared.refresh);
                edid_screen(&mut blocks, out.shared.screen);
                e[0..4].copy_from_slice(&(blocks.len() as u32).to_le_bytes());
                e[8..8 + blocks.len()].copy_from_slice(&blocks);
                return h.response(RESP_OK_EDID, &e);
            }
            CMD_RESOURCE_CREATE_2D => self.create_2d(body),
            CMD_RESOURCE_UNREF => self.unref(body),
            CMD_SET_SCANOUT => self.set_scanout(body),
            CMD_RESOURCE_FLUSH => self.flush(body),
            CMD_TRANSFER_TO_HOST_2D => self.transfer(body),
            CMD_RESOURCE_ATTACH_BACKING => self.attach_backing(body),
            CMD_RESOURCE_DETACH_BACKING => self.detach_backing(body),
            _ => RESP_ERR_UNSPEC,
        };
        h.response(kind, &[])
    }

    fn create_2d(&mut self, b: &[u8]) -> u32 {
        let (Some(id), Some(format), Some(w), Some(h)) =
            (le32(b, 0), le32(b, 4), le32(b, 8), le32(b, 12))
        else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Some(layout) = format_layout(format) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if id == 0 || self.resources.contains_key(&id) {
            return RESP_ERR_INVALID_RESOURCE_ID;
        }
        if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let bytes = u64::from(w) * u64::from(h) * 4;
        if self.resources.len() >= MAX_2D_RESOURCES || self.host_bytes() + bytes > MAX_HOST_BYTES {
            return RESP_ERR_OUT_OF_MEMORY;
        }
        self.resources.insert(
            id,
            Resource {
                width: w,
                height: h,
                layout,
                pixels: vec![0; bytes as usize],
                backing: Vec::new(),
                starts: Vec::new(),
            },
        );
        RESP_OK_NODATA
    }

    fn unref(&mut self, b: &[u8]) -> u32 {
        let Some(id) = le32(b, 0) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if self.resources.remove(&id).is_none() {
            return RESP_ERR_INVALID_RESOURCE_ID;
        }
        for out in &mut self.outputs {
            if out.scanout.as_ref().is_some_and(|s| s.resource == id) {
                out.scanout = None;
            }
        }
        RESP_OK_NODATA
    }

    fn set_scanout(&mut self, b: &[u8]) -> u32 {
        let (Some(r), Some(sid), Some(rid)) = (Rect::parse(b), le32(b, 16), le32(b, 20)) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let out = sid as usize;
        if out >= self.outputs.len() {
            return RESP_ERR_INVALID_SCANOUT_ID;
        }
        if rid == 0 || r.w == 0 || r.h == 0 {
            // Écran éteint : l'image reste celle de la dernière présentation.
            self.outputs[out].scanout = None;
            return RESP_OK_NODATA;
        }
        let Some(res) = self.resources.get(&rid) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        if !r.within(res.width, res.height) || r.w > MAX_SIZE.0 || r.h > MAX_SIZE.1 {
            return RESP_ERR_INVALID_PARAMETER;
        }
        self.resize_frame(out, r.w, r.h);
        let scan = Scanout {
            resource: rid,
            rect: r,
        };
        self.copy_to_frame(out, res, &scan, r);
        let out = &mut self.outputs[out];
        out.scanout = Some(scan);
        // La taille a pu changer sans qu'aucune copie n'ait eu lieu (zone vide hors ressource).
        out.shared.generation.fetch_add(1, Ordering::AcqRel);
        RESP_OK_NODATA
    }

    fn flush(&mut self, b: &[u8]) -> u32 {
        let (Some(r), Some(rid)) = (Rect::parse(b), le32(b, 16)) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Some(res) = self.resources.get(&rid) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        if !r.within(res.width, res.height) {
            return RESP_ERR_INVALID_PARAMETER;
        }
        for (i, out) in self.outputs.iter().enumerate() {
            if let Some(scan) = out.scanout.as_ref().filter(|s| s.resource == rid) {
                self.copy_to_frame(i, res, scan, r);
            }
        }
        RESP_OK_NODATA
    }

    fn transfer(&mut self, b: &[u8]) -> u32 {
        let (Some(r), Some(rid)) = (Rect::parse(b), le32(b, 24)) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let offset = b
            .get(16..24)
            .map_or(0, |s| u64::from_le_bytes(s.try_into().unwrap()));
        let mem = self.mem.clone();
        let Some(res) = self.resources.get_mut(&rid) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        if res.backing.is_empty() {
            return RESP_ERR_UNSPEC;
        }
        if !r.within(res.width, res.height) {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let stride = u64::from(res.width) * 4;
        let row_bytes = r.w as usize * 4;
        // Dernier octet lu : borné par le support.
        let last = offset.checked_add(stride * u64::from(r.h.saturating_sub(1)) + row_bytes as u64);
        if r.w > 0 && r.h > 0 && !last.is_some_and(|l| l <= res.backing_len()) {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let mut row = vec![0u8; row_bytes];
        for y in 0..r.h {
            if !res.read_backing(&mem, offset + stride * u64::from(y), &mut row) {
                return RESP_ERR_UNSPEC;
            }
            if res.layout != [0, 1, 2] {
                let l = res.layout;
                for px in row.chunks_exact_mut(4) {
                    let (b0, g0, r0) = (px[l[0]], px[l[1]], px[l[2]]);
                    px[0] = b0;
                    px[1] = g0;
                    px[2] = r0;
                    px[3] = 0xff;
                }
            }
            let dst = ((r.y + y) as usize * res.width as usize + r.x as usize) * 4;
            res.pixels[dst..dst + row_bytes].copy_from_slice(&row);
        }
        RESP_OK_NODATA
    }

    fn attach_backing(&mut self, b: &[u8]) -> u32 {
        let (Some(rid), Some(n)) = (le32(b, 0), le32(b, 4)) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let others = self.entries_except(rid);
        let Some(res) = self.resources.get_mut(&rid) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        let n = n as usize;
        if n == 0 || n > MAX_RES_ENTRIES || b.len() < 8 + n * 16 {
            return RESP_ERR_INVALID_PARAMETER;
        }
        if others + n > MAX_TOTAL_ENTRIES {
            return RESP_ERR_OUT_OF_MEMORY;
        }
        let mut entries = Vec::with_capacity(n);
        for i in 0..n {
            let o = 8 + i * 16;
            let addr = u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
            let len = u32::from_le_bytes(b[o + 8..o + 12].try_into().unwrap());
            entries.push((addr, len));
        }
        res.set_backing(entries);
        RESP_OK_NODATA
    }

    fn detach_backing(&mut self, b: &[u8]) -> u32 {
        let Some(rid) = le32(b, 0) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        match self.resources.get_mut(&rid) {
            Some(res) => {
                res.set_backing(Vec::new());
                RESP_OK_NODATA
            }
            None => RESP_ERR_INVALID_RESOURCE_ID,
        }
    }

    fn drain_ctrl(&mut self, io: &mut Io) {
        while let Some(chain) = io.pop(0) {
            self.one_ctrl(io, &chain);
        }
    }

    fn one_ctrl(&mut self, io: &mut Io, chain: &Chain) {
        let cmd = io.read_chain(chain);
        let resp = self.handle_ctrl(&cmd);
        if self.trace
            && !(matches!(
                u32::from_le_bytes(cmd[0..4].try_into().unwrap_or([0; 4])),
                0x104 | 0x105
            ) && resp.len() >= 4
                && resp[0..4] == 0x1100u32.to_le_bytes())
        {
            let kind = |b: &[u8]| u32::from_le_bytes(b[0..4].try_into().unwrap_or([0; 4]));
            eprintln!(
                "[fv-vmm] gpu {:#x} ({} octets) -> {:#x}",
                kind(&cmd),
                cmd.len(),
                kind(&resp)
            );
        }
        let n = io.write_chain(chain, &resp);
        io.complete(0, chain, n as u32);
    }
}

impl VirtioBackend for VirtioGpu {
    fn features(&self) -> u64 {
        F_EDID
    }
    fn num_queues(&self) -> usize {
        2
    }

    fn config_read(&self, off: u64, size: usize) -> u64 {
        let mut c = [0u8; 16];
        c[0..4].copy_from_slice(
            &self
                .shared
                .events_read
                .load(Ordering::Acquire)
                .to_le_bytes(),
        );
        c[8..12].copy_from_slice(&(self.outputs.len() as u32).to_le_bytes()); // num_scanouts
        let mut out = [0u8; 8];
        for (k, b) in out.iter_mut().enumerate().take(size.min(8)) {
            *b = c.get(off as usize + k).copied().unwrap_or(0);
        }
        u64::from_le_bytes(out)
    }

    fn config_write(&mut self, off: u64, size: usize, value: u64) {
        // events_clear (décalage 4) : efface les bits d'événement acquittés.
        if off == 4 && size >= 4 {
            self.shared
                .events_read
                .fetch_and(!(value as u32), Ordering::AcqRel);
        }
    }

    fn notify(&mut self, io: &mut Io, q: usize) {
        match q {
            0 => self.drain_ctrl(io),
            1 => {
                // File du curseur : UPDATE_CURSOR / MOVE_CURSOR n'ont pas de réponse. La forme est
                // remise au client, qui l'affiche à la place du curseur du Mac.
                while let Some(chain) = io.pop(1) {
                    let cmd = io.read_chain(&chain);
                    for (i, out) in (0..).zip(&self.outputs) {
                        out.shared
                            .cursor_command(i, &cmd, |id| self.resource_pixels(id));
                    }
                    io.complete(1, &chain, 0);
                }
            }
            _ => {}
        }
    }

    fn reset(&mut self) {
        self.reset_state();
        self.shared.events_read.store(0, Ordering::Release);
    }

    fn save_state(&self, w: &mut SnapWriter) {
        self.save_2d(w);
    }

    fn load_state(&mut self, r: &mut SnapReader) -> SnapResult<()> {
        self.load_2d(r)
    }
}

/// Crée le périphérique PCI (écran initial annoncé : `xres` × `yres`) et sa poignée.
///
/// `boot_screen` (Linux) : sans le BAR0 de Windows, le pilote virtio-gpu du firmware prend la carte
/// et affiche le menu de démarrage et l'installateur (étape 24d).
pub fn new_gpu(
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    msi: Arc<dyn MsiSink>,
    xres: u32,
    yres: u32,
    boot_screen: bool,
) -> (VirtioPci, GpuHandle) {
    new_screen(mem, irq, msi, (xres, yres), boot_screen, 0)
}

/// Comme [`new_gpu`], pour l'écran numéro `screen`.
pub fn new_screen(
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    msi: Arc<dyn MsiSink>,
    (xres, yres): (u32, u32),
    boot_screen: bool,
    screen: u16,
) -> (VirtioPci, GpuHandle) {
    let shared = Shared::with_refresh(xres, yres, 60, screen);
    let backend = VirtioGpu::state(shared.clone(), mem.clone());
    let (pci, core) = pci_device(mem, irq, msi, backend, boot_screen);
    (pci, GpuHandle { shared, core })
}

/// Carte à plusieurs sorties (Linux) : l'écran principal, puis `extra` autres.
pub fn new_multi_gpu(
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    msi: Arc<dyn MsiSink>,
    (xres, yres): (u32, u32),
    extra: u16,
) -> (VirtioPci, Vec<GpuHandle>) {
    let shared = Shared::with_refresh(xres, yres, 60, 0);
    let mut backend = VirtioGpu::state(shared.clone(), mem.clone());
    backend.add_outputs(extra);
    let screens: Vec<_> = backend.outputs.iter().map(|o| o.shared.clone()).collect();
    let (pci, core) = pci_device(mem, irq, msi, backend, true);
    let handle = |shared| GpuHandle {
        shared,
        core: core.clone(),
    };
    (pci, screens.into_iter().map(handle).collect())
}

fn pci_device(
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqLine>,
    msi: Arc<dyn MsiSink>,
    backend: VirtioGpu,
    boot_screen: bool,
) -> (VirtioPci, VirtioHandle) {
    // Classe PCI « contrôleur d'affichage, autre » : 0x0380, comme `virtio-gpu-pci` de QEMU. Pas
    // 0x0300 (VGA) : le firmware en ferait la console et Windows resterait sans écran de démarrage.
    let (mut pci, core) = VirtioPci::new(
        DEVICE_TYPE_GPU,
        0x03_8000,
        VirtioCore::new(mem, irq, Box::new(backend)).with_msix(msi),
    );
    // BAR0 de FB_SEGMENT_BYTES : viogpudo dimensionne le segment mémoire de l'écran à
    // `max(16 Mio, mode de démarrage, 4 × plus grand mode, taille du BAR0)` (StartDevice). Le
    // « plus grand mode » inclut la taille personnalisée mémorisée dans le registre de l'invité
    // (PersistentDispMode0*), qui prime sur celle annoncée par l'hôte : une image installée à
    // 1280×800 plafonnait donc à 4 194 304 pixels. Le BAR0 ne sert que de taille (le pilote
    // alloue de la mémoire ordinaire, UsePhysicalMemory = 0) ; 64 Mio couvrent 5120×3200.
    // Avec ce BAR avant celui des registres, le firmware ne trouve pas la carte (voir `new_at`) : voulu pour Windows, pas pour Linux.
    if !boot_screen {
        pci.add_unused_bar(0, FB_SEGMENT_BYTES);
    }
    (pci, core)
}

/// EDID 1.4 d'un écran de `w` × `h` pixels à 100 ppp (comme `qemu_edid_generate`), en blocs de 128 octets : le mode
/// préféré est la taille demandée, avec les tailles que proposent les jeux. Au-delà de 60 Hz, l'horloge ne tient
/// pas toujours dans le bloc de base : la fréquence `hz` est alors dans un bloc DisplayID, que lit le pilote 3D.
pub fn edid(w: u32, h: u32, hz: u32) -> Vec<u8> {
    let mut all = edid_base(w, h, hz).to_vec();
    all.extend(edid_cta());
    if hz > 60 {
        all.extend(edid_display_id(w.min(4095), h.min(4095), hz));
    }
    let n = (all.len() / 128 - 1) as u8;
    all[126] = n;
    all[127] = all[127].wrapping_sub(n);
    all
}

/// Distingue les écrans supplémentaires : code produit et nom (« Ferrovisor 2 »…).
pub fn edid_screen(edid: &mut [u8], screen: u16) {
    if screen == 0 {
        return;
    }
    edid[10..12].copy_from_slice(&(screen + 1).to_le_bytes());
    edid[77..90].copy_from_slice(format!("Ferrovisor {}\n", screen + 1).as_bytes());
    edid[127] = checksum(&edid[..127]);
}

/// Lignes et colonnes hors image d'un mode (blanking réduit).
const BLANK: (u32, u32) = (160, 40);

/// Bloc CTA-861 : 1920×1080, 1280×720 et 640×480 (codes vidéo 16, 4 et 1). Le pilote viogpu3d lit la liste avec un
/// octet de décalage et perd le dernier code : le moins utile est donc à la fin.
fn edid_cta() -> [u8; 128] {
    let mut e = [0u8; 128];
    e[..8].copy_from_slice(&[2, 3, 8, 0, 0x43, 16, 4, 1]);
    e[127] = checksum(&e[..127]);
    e
}

/// Bloc DisplayID 1.2 : le mode préféré, avec une horloge sur 24 bits.
fn edid_display_id(w: u32, h: u32, hz: u32) -> [u8; 128] {
    let mut e = [0u8; 128];
    e[..5].copy_from_slice(&[0x70, 0x12, 23, 0, 0]);
    // Un descripteur de mode détaillé (type I), marqué préféré.
    e[5..8].copy_from_slice(&[0x03, 0, 20]);
    let clock = (u64::from(w + BLANK.0) * u64::from(h + BLANK.1) * u64::from(hz)).div_ceil(10_000);
    e[8..11].copy_from_slice(&(clock as u32 - 1).to_le_bytes()[..3]);
    e[11] = 0x80;
    let fields = [w, BLANK.0, 48, 32, h, BLANK.1, 3, 5];
    for (i, v) in fields.iter().enumerate() {
        e[12 + 2 * i..14 + 2 * i].copy_from_slice(&(*v as u16 - 1).to_le_bytes());
    }
    e[28] = checksum(&e[1..28]);
    e[127] = checksum(&e[..127]);
    e
}

/// Octet qui rend la somme du bloc nulle.
fn checksum(bytes: &[u8]) -> u8 {
    0u8.wrapping_sub(bytes.iter().fold(0u8, |a, b| a.wrapping_add(*b)))
}

fn edid_base(w: u32, h: u32, hz: u32) -> [u8; 128] {
    // Les champs d'un descripteur de mode tiennent sur 12 bits.
    let (w, h) = (w.min(4095), h.min(4095));
    let mut e = [0u8; 128];
    e[0..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
    // Fabricant « FVM » (3 lettres sur 5 bits), produit 1.
    let m = (6u16 << 10) | (22 << 5) | 13;
    e[8..10].copy_from_slice(&m.to_be_bytes());
    e[10..12].copy_from_slice(&1u16.to_le_bytes());
    e[16] = 1; // semaine
    e[17] = 36; // année 2026
    e[18] = 1; // EDID 1.4
    e[19] = 4;
    e[20] = 0xb5; // entrée numérique, 8 bits par couleur, DisplayPort
    let w_mm = (w * 254 / 1000).clamp(1, 4095);
    let h_mm = (h * 254 / 1000).clamp(1, 4095);
    e[21] = (w_mm / 10).clamp(1, 255) as u8;
    e[22] = (h_mm / 10).clamp(1, 255) as u8;
    e[23] = 0x78; // gamma 2,2
    e[24] = 0x22; // RGB 4:4:4, mode préféré = premier descripteur
    e[25..35].copy_from_slice(&[0xee, 0x91, 0xa3, 0x54, 0x4c, 0x99, 0x26, 0x0f, 0x50, 0x54]);
    e[35] = 0x21; // 640x480@60, 800x600@60
    e[36] = 0x08; // 1024x768@60
                  // Timings standard : (largeur, rapport 0 = 16:10, 1 = 4:3, 2 = 5:4, 3 = 16:9).
    let std: [(u32, u8); 8] = [
        (1280, 0),
        (1440, 0),
        (1680, 0),
        (1920, 0),
        (1600, 3),
        (2048, 3),
        (2240, 3),
        (2240, 0),
    ];
    for (i, (sw, ar)) in std.iter().enumerate() {
        e[38 + 2 * i] = (sw / 8 - 31) as u8;
        e[39 + 2 * i] = ar << 6; // 60 Hz
    }
    // Descripteur 1 : mode préféré (blanking réduit, 60 Hz tant que l'horloge tient en 16 bits).
    let (hb, vb) = BLANK;
    let clock = (u64::from(w + hb) * u64::from(h + vb) * u64::from(hz)).div_ceil(10_000);
    let fits = hz <= 60 || clock <= 65_535;
    let clock = clock.min(65_535) as u16;
    let d = &mut e[54..72];
    d[0..2].copy_from_slice(&clock.to_le_bytes());
    d[2] = w as u8;
    d[3] = hb as u8;
    d[4] = (((w >> 8) & 0xf) as u8) << 4 | ((hb >> 8) & 0xf) as u8;
    d[5] = h as u8;
    d[6] = vb as u8;
    d[7] = (((h >> 8) & 0xf) as u8) << 4 | ((vb >> 8) & 0xf) as u8;
    let (ho, hw, vo, vw) = (48u32, 32u32, 3u32, 5u32);
    d[8] = ho as u8;
    d[9] = hw as u8;
    d[10] = ((vo & 0xf) << 4 | (vw & 0xf)) as u8;
    d[11] = (((ho >> 8) & 3) << 6 | ((hw >> 8) & 3) << 4 | ((vo >> 4) & 3) << 2 | ((vw >> 4) & 3))
        as u8;
    d[12] = w_mm as u8;
    d[13] = h_mm as u8;
    d[14] = (((w_mm >> 8) & 0xf) as u8) << 4 | ((h_mm >> 8) & 0xf) as u8;
    if !fits {
        // Le pilote 3D ne lit le bloc DisplayID que si aucun mode n'est décrit ici.
        d.fill(0);
        d[3] = 0x10;
    }
    d[17] = if fits { 0x1e } else { 0 }; // synchro numérique séparée, polarité positive
                                         // Descripteur 2 : nom du moniteur.
    e[72..77].copy_from_slice(&[0, 0, 0, 0xfc, 0]);
    e[77..90].copy_from_slice(b"Ferrovisor\n  ");
    // Descripteur 3 : limites de fréquences.
    e[90..95].copy_from_slice(&[0, 0, 0, 0xfd, 0]);
    if hz > 60 {
        // Fréquence de lignes au-delà de 255 kHz : décalage de 255 sur le maximum.
        let khz = ((h + vb) * hz).div_ceil(1000);
        let mhz10 = ((w + hb) * (h + vb) / 1000 * hz).div_ceil(10_000);
        if khz > 255 {
            e[94] = 0x08;
        }
        let khz = if khz > 255 { khz - 255 } else { 255 };
        e[95..100].copy_from_slice(&[24, 144, 30, khz.min(255) as u8, mhz10.clamp(66, 255) as u8]);
    } else {
        e[95..100].copy_from_slice(&[24, 144, 30, 255, 66]);
    }
    e[100] = 0; // formule GTF par défaut
    e[101] = 0x0a;
    e[102..108].copy_from_slice(&[0x20; 6]);
    // Descripteur 4 : tailles courantes de plus (1280×1024, 1360×768 et 1600×1200 à 60 Hz).
    e[108..114].copy_from_slice(&[0, 0, 0, 0xf7, 0, 0x0a]);
    e[115] = 1 << 1;
    e[116] = 1 << 7;
    e[117] = 1 << 2;
    e[127] = checksum(&e[..127]);
    e
}

#[cfg(test)]
mod tests {
    use super::super::virtio::testutil::*;
    use super::*;

    const FMT_BGRX: u32 = 2;
    /// Mémoire invité utilisée pour les ressources des tests (au-delà des files).
    const GUEST_FB: u64 = RAM + 0x20_0000;

    struct Gpu {
        rig: Rig,
        handle: GpuHandle,
        next_desc: u16,
    }

    fn gpu(xres: u32, yres: u32) -> Gpu {
        let shared = Shared::new(xres, yres);
        let mem = Arc::new(GuestMemory::new(RAM, 8 * 1024 * 1024).unwrap());
        let backend = VirtioGpu::state(shared.clone(), mem.clone());
        let irq = Arc::new(crate::bus::TestIrq::default());
        let rig = Rig::with_memory(mem, irq, Box::new(backend));
        let handle = GpuHandle {
            shared,
            core: VirtioHandle(rig.core.clone()),
        };
        Gpu {
            rig,
            handle,
            next_desc: 0,
        }
    }

    fn hdr(kind: u32, fence: Option<u64>) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&kind.to_le_bytes());
        v.extend_from_slice(&u32::from(fence.is_some()).to_le_bytes());
        v.extend_from_slice(&fence.unwrap_or(0).to_le_bytes());
        v.extend_from_slice(&[0u8; 8]);
        v
    }

    fn u32s(v: &[u32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    impl Gpu {
        /// Envoie une commande et renvoie la réponse (`resp_len` octets).
        fn cmd(&mut self, mut bytes: Vec<u8>, body: &[u8], resp_len: usize) -> Vec<u8> {
            bytes.extend_from_slice(body);
            let cmd_at = q_data(0);
            let resp_at = q_data(0) + 0x1_0000;
            self.rig.mem.write(cmd_at, &bytes);
            self.rig.mem.write(resp_at, &vec![0xee; resp_len]);
            let d = self.next_desc;
            self.next_desc += 2;
            if self.next_desc >= 60 {
                self.next_desc = 0;
            }
            self.rig.post(
                0,
                &[
                    (cmd_at, bytes.len() as u32, false),
                    (resp_at, resp_len as u32, true),
                ],
                d,
            );
            self.rig.kick(0);
            assert_eq!(self.rig.take_used(0).len(), 1);
            let mut out = vec![0u8; resp_len];
            self.rig.mem.read(resp_at, &mut out);
            out
        }

        fn status(&mut self, kind: u32, body: &[u8]) -> u32 {
            let r = self.cmd(hdr(kind, None), body, HDR_LEN);
            u32::from_le_bytes(r[0..4].try_into().unwrap())
        }

        fn create(&mut self, id: u32, w: u32, h: u32) -> u32 {
            self.status(CMD_RESOURCE_CREATE_2D, &u32s(&[id, FMT_BGRX, w, h]))
        }

        fn attach(&mut self, id: u32, addr: u64, len: u32) -> u32 {
            let mut b = u32s(&[id, 1]);
            b.extend_from_slice(&addr.to_le_bytes());
            b.extend_from_slice(&u32s(&[len, 0]));
            self.status(CMD_RESOURCE_ATTACH_BACKING, &b)
        }

        fn scanout(&mut self, id: u32, w: u32, h: u32) -> u32 {
            self.status(CMD_SET_SCANOUT, &u32s(&[0, 0, w, h, 0, id]))
        }

        fn transfer(&mut self, id: u32, r: [u32; 4], offset: u64) -> u32 {
            let mut b = u32s(&r);
            b.extend_from_slice(&offset.to_le_bytes());
            b.extend_from_slice(&u32s(&[id, 0]));
            self.status(CMD_TRANSFER_TO_HOST_2D, &b)
        }

        fn flush(&mut self, id: u32, r: [u32; 4]) -> u32 {
            let mut b = u32s(&r);
            b.extend_from_slice(&u32s(&[id, 0]));
            self.status(CMD_RESOURCE_FLUSH, &b)
        }

        fn frame(&self) -> Option<(u32, u32, Vec<u8>)> {
            let mut out = None;
            self.handle
                .with_frame(&mut |f| out = Some((f.width, f.height, f.pixels.to_vec())));
            out
        }
    }

    #[test]
    fn etat_2d_aller_retour_ressources_scanout_et_image() {
        use crate::snap::{SnapReader, SnapWriter};
        let mut a = gpu(1280, 800);
        assert_eq!(a.create(1, 4, 3), RESP_OK_NODATA);
        let mut img = Vec::new();
        for y in 0..3u8 {
            for x in 0..4u8 {
                img.extend_from_slice(&[x, y, 0x55, 0]);
            }
        }
        a.rig.mem.write(GUEST_FB, &img);
        assert_eq!(a.attach(1, GUEST_FB, img.len() as u32), RESP_OK_NODATA);
        assert_eq!(a.scanout(1, 4, 3), RESP_OK_NODATA);
        assert_eq!(a.transfer(1, [0, 0, 4, 3], 0), RESP_OK_NODATA);
        assert_eq!(a.flush(1, [0, 0, 4, 3]), RESP_OK_NODATA);
        let (w, h, pixels) = a.frame().unwrap();
        let mut sw = SnapWriter::new();
        a.rig.core.lock().unwrap().save_state(&mut sw);
        let bytes = sw.into_bytes();
        let mut b = gpu(1280, 800);
        // Même mémoire invité (files et ressources) et mêmes indices côté « pilote ».
        let mut raw = vec![0u8; 8 << 20];
        a.rig.mem.read(RAM, &mut raw);
        b.rig.mem.write(RAM, &raw);
        b.rig.avail_idx = a.rig.avail_idx.clone();
        b.rig.used_seen = a.rig.used_seen.clone();
        b.next_desc = a.next_desc;
        b.rig
            .core
            .lock()
            .unwrap()
            .load_state(&mut SnapReader::new(&bytes))
            .unwrap();
        assert_eq!(b.frame().unwrap(), (w, h, pixels), "image présentée");
        // Les ressources et leur support sont revenus : un transfert fonctionne.
        b.rig.mem.write(GUEST_FB, &img);
        assert_eq!(b.transfer(1, [0, 0, 4, 3], 0), RESP_OK_NODATA);
        assert_eq!(b.flush(1, [0, 0, 4, 3]), RESP_OK_NODATA);
    }

    #[test]
    fn plafonds_de_ressources_et_de_support() {
        let shared = Shared::new(640, 480);
        let mem = Arc::new(GuestMemory::new(RAM, 1 << 20).unwrap());
        let mut g = VirtioGpu::state(shared, mem);
        let run = |g: &mut VirtioGpu, kind: u32, body: &[u8]| {
            let mut c = hdr(kind, None);
            c.extend_from_slice(body);
            u32::from_le_bytes(g.handle_ctrl(&c)[0..4].try_into().unwrap())
        };
        let create = |g: &mut VirtioGpu, id: u32| {
            run(g, CMD_RESOURCE_CREATE_2D, &u32s(&[id, FMT_BGRX, 1, 1]))
        };
        // `n` entrées (adresse et longueur nulles).
        let attach = |g: &mut VirtioGpu, id: u32, n: usize| {
            let mut body = u32s(&[id, n as u32]);
            body.resize(8 + 16 * n, 0);
            run(g, CMD_RESOURCE_ATTACH_BACKING, &body)
        };
        for id in 1..=MAX_2D_RESOURCES as u32 {
            assert_eq!(create(&mut g, id), RESP_OK_NODATA);
        }
        let extra = MAX_2D_RESOURCES as u32 + 1;
        assert_eq!(create(&mut g, extra), RESP_ERR_OUT_OF_MEMORY);
        assert_eq!(
            attach(&mut g, 1, MAX_RES_ENTRIES + 1),
            RESP_ERR_INVALID_PARAMETER
        );
        let full = (MAX_TOTAL_ENTRIES / MAX_RES_ENTRIES) as u32;
        for id in 1..=full {
            assert_eq!(attach(&mut g, id, MAX_RES_ENTRIES), RESP_OK_NODATA);
        }
        assert_eq!(attach(&mut g, full + 1, 1), RESP_ERR_OUT_OF_MEMORY);
        // Remplacer un support, le détacher ou détruire la ressource rend le compte.
        assert_eq!(attach(&mut g, 1, MAX_RES_ENTRIES), RESP_OK_NODATA);
        assert_eq!(
            run(&mut g, CMD_RESOURCE_DETACH_BACKING, &u32s(&[1, 0])),
            RESP_OK_NODATA
        );
        assert_eq!(attach(&mut g, full + 1, 1), RESP_OK_NODATA);
        assert_eq!(
            run(&mut g, CMD_RESOURCE_UNREF, &u32s(&[2, 0])),
            RESP_OK_NODATA
        );
        assert_eq!(create(&mut g, extra), RESP_OK_NODATA);
        g.reset_state();
        assert_eq!(create(&mut g, 1), RESP_OK_NODATA);
        assert_eq!(attach(&mut g, 1, MAX_RES_ENTRIES), RESP_OK_NODATA);
    }

    #[test]
    fn caracteristiques_et_configuration() {
        let mut g = gpu(1280, 800);
        assert_eq!(
            g.rig.device_features(),
            super::super::virtio::F_VERSION_1 | F_EDID
        );
        assert_eq!(g.rig.dev_read(0, 4), 0, "events_read");
        assert_eq!(g.rig.dev_read(8, 4), 1, "num_scanouts");
        assert_eq!(g.rig.dev_read(12, 4), 0, "num_capsets");
    }

    #[test]
    fn display_info_et_fence() {
        let mut g = gpu(1280, 800);
        let r = g.cmd(
            hdr(CMD_GET_DISPLAY_INFO, Some(0x1234_5678_9abc)),
            &[],
            HDR_LEN + 16 * 24,
        );
        assert_eq!(
            u32::from_le_bytes(r[0..4].try_into().unwrap()),
            RESP_OK_DISPLAY_INFO
        );
        assert_eq!(u32::from_le_bytes(r[4..8].try_into().unwrap()), FLAG_FENCE);
        assert_eq!(
            u64::from_le_bytes(r[8..16].try_into().unwrap()),
            0x1234_5678_9abc
        );
        let m = &r[HDR_LEN..];
        assert_eq!(u32::from_le_bytes(m[8..12].try_into().unwrap()), 1280);
        assert_eq!(u32::from_le_bytes(m[12..16].try_into().unwrap()), 800);
        assert_eq!(
            u32::from_le_bytes(m[16..20].try_into().unwrap()),
            1,
            "activé"
        );
        assert!(m[24..].iter().all(|b| *b == 0), "autres écrans éteints");
        // Sans fence, la réponse ne recopie rien.
        let r = g.cmd(hdr(CMD_GET_DISPLAY_INFO, None), &[], HDR_LEN);
        assert_eq!(&r[4..16], &[0u8; 12]);
    }

    #[test]
    fn creation_support_transfert_flush_et_image() {
        let mut g = gpu(1280, 800);
        assert_eq!(g.create(1, 4, 3), RESP_OK_NODATA);
        assert_eq!(
            g.create(1, 4, 3),
            RESP_ERR_INVALID_RESOURCE_ID,
            "déjà créée"
        );
        assert_eq!(g.create(0, 4, 3), RESP_ERR_INVALID_RESOURCE_ID);
        assert_eq!(g.create(2, 0, 3), RESP_ERR_INVALID_PARAMETER);
        // Image invité : pixel (x, y) = [x, y, 0x55, 0].
        let mut img = Vec::new();
        for y in 0..3u8 {
            for x in 0..4u8 {
                img.extend_from_slice(&[x, y, 0x55, 0]);
            }
        }
        g.rig.mem.write(GUEST_FB, &img);
        assert_eq!(
            g.transfer(1, [0, 0, 4, 3], 0),
            RESP_ERR_UNSPEC,
            "pas de support"
        );
        assert_eq!(g.attach(1, GUEST_FB, 48), RESP_OK_NODATA);
        assert_eq!(g.scanout(1, 4, 3), RESP_OK_NODATA);
        let (w, h, px) = g.frame().unwrap();
        assert_eq!((w, h), (4, 3));
        assert!(px.iter().all(|b| *b == 0), "avant transfert : noir");
        assert_eq!(g.transfer(1, [0, 0, 4, 3], 0), RESP_OK_NODATA);
        let gen0 = g.handle.generation();
        assert!(
            g.frame().unwrap().2.iter().all(|b| *b == 0),
            "pas de flush : pas d'affichage"
        );
        assert_eq!(g.flush(1, [0, 0, 4, 3]), RESP_OK_NODATA);
        assert!(g.handle.generation() > gen0);
        let (_, _, px) = g.frame().unwrap();
        assert_eq!(&px[..], &img[..]);
        // Hors bornes.
        assert_eq!(g.flush(1, [2, 0, 4, 3]), RESP_ERR_INVALID_PARAMETER);
        assert_eq!(g.flush(9, [0, 0, 1, 1]), RESP_ERR_INVALID_RESOURCE_ID);
        assert_eq!(g.transfer(1, [0, 0, 5, 3], 0), RESP_ERR_INVALID_PARAMETER);
        assert_eq!(
            g.transfer(1, [0, 0, 4, 3], 4),
            RESP_ERR_INVALID_PARAMETER,
            "dépasse le support"
        );
    }

    #[test]
    fn transfert_partiel_avec_decalage_et_pas() {
        let mut g = gpu(1280, 800);
        g.create(1, 8, 4);
        // Support : 8x4 pixels, chacun [x*10+y, 1, 2, 3].
        let mut img = Vec::new();
        for y in 0..4u8 {
            for x in 0..8u8 {
                img.extend_from_slice(&[x * 10 + y, 1, 2, 3]);
            }
        }
        g.rig.mem.write(GUEST_FB, &img);
        g.attach(1, GUEST_FB, 128);
        g.scanout(1, 8, 4);
        // Rectangle (2,1) 3x2 : décalage du premier pixel dans le support = (1*8 + 2) * 4.
        assert_eq!(g.transfer(1, [2, 1, 3, 2], (8 + 2) * 4), RESP_OK_NODATA);
        g.flush(1, [0, 0, 8, 4]);
        let (_, _, px) = g.frame().unwrap();
        let at = |x: usize, y: usize| px[(y * 8 + x) * 4];
        assert_eq!(at(2, 1), 2 * 10 + 1);
        assert_eq!(at(4, 2), 4 * 10 + 2);
        assert_eq!(at(0, 0), 0, "hors rectangle : intact");
        assert_eq!(at(5, 1), 0);
        assert_eq!(at(2, 3), 0);
    }

    #[test]
    fn relecture_vers_les_pages_de_l_invite() {
        let mem = Arc::new(GuestMemory::new(0, 0x4000).unwrap());
        let mut g = VirtioGpu::state(Shared::new(64, 64), mem.clone());
        // Texture R8G8B8A8 de 4 × 4, support en deux morceaux.
        let cmd = |kind, body: &[u32]| [hdr(kind, None), u32s(body)].concat();
        g.handle_ctrl(&cmd(CMD_RESOURCE_CREATE_2D, &[5, 67, 4, 4]));
        let support = [5, 2, 0x100, 0, 40, 0, 0x200, 0, 24, 0];
        g.handle_ctrl(&cmd(CMD_RESOURCE_ATTACH_BACKING, &support));
        for y in 0..4 {
            assert!(g.write_row(5, 0, y, &[1, 2, 3, 0xff].repeat(4)));
        }
        assert!(!g.write_row(5, 1, 0, &[0; 16]), "ligne débordée");
        assert!(!g.write_row(5, 0, 4, &[0; 4]), "sous l'image");
        let t = |v: [u32; 12]| u32s(&v);
        // Rectangle 2 × 2 en (1, 1) : décalage 20, pas 16.
        let ok = [1, 1, 0, 2, 2, 1, 20, 0, 5, 0, 16, 0];
        assert_eq!(g.transfer_from_host(&t(ok)), RESP_OK_NODATA);
        let mut b = [0u8; 8];
        assert!(mem.read(0x100 + 20, &mut b));
        assert_eq!(b, [3, 2, 1, 0xff, 3, 2, 1, 0xff]);
        // Deuxième ligne : à cheval sur les deux morceaux (36 → 44).
        assert!(mem.read(0x100 + 36, &mut b[..4]) && mem.read(0x200, &mut b[4..]));
        assert_eq!(b, [3, 2, 1, 0xff, 3, 2, 1, 0xff]);
        for (i, v) in [
            (3, 4),
            (4, 9),
            (6, 60),
            (7, u32::MAX),
            (9, 1),
            (10, 4),
            (2, 1),
        ] {
            let mut faux = ok;
            faux[i] = v;
            assert_ne!(g.transfer_from_host(&t(faux)), RESP_OK_NODATA, "{i} = {v}");
        }
        assert_ne!(g.transfer_from_host(&[0; 20]), RESP_OK_NODATA);
    }

    #[test]
    fn support_en_plusieurs_pages_et_conversion_de_format() {
        let mut g = gpu(1280, 800);
        // R8G8B8A8 (67) : octets R, G, B, A -> affichage B, G, R.
        assert_eq!(
            g.status(CMD_RESOURCE_CREATE_2D, &u32s(&[1, 67, 4, 1])),
            RESP_OK_NODATA
        );
        // Deux entrées de 8 octets (non contiguës).
        g.rig
            .mem
            .write(GUEST_FB, &[10, 20, 30, 255, 11, 21, 31, 255]);
        g.rig
            .mem
            .write(GUEST_FB + 0x1000, &[12, 22, 32, 255, 13, 23, 33, 255]);
        let mut b = u32s(&[1, 2]);
        b.extend_from_slice(&GUEST_FB.to_le_bytes());
        b.extend_from_slice(&u32s(&[8, 0]));
        b.extend_from_slice(&(GUEST_FB + 0x1000).to_le_bytes());
        b.extend_from_slice(&u32s(&[8, 0]));
        assert_eq!(g.status(CMD_RESOURCE_ATTACH_BACKING, &b), RESP_OK_NODATA);
        g.scanout(1, 4, 1);
        assert_eq!(g.transfer(1, [0, 0, 4, 1], 0), RESP_OK_NODATA);
        g.flush(1, [0, 0, 4, 1]);
        let (_, _, px) = g.frame().unwrap();
        assert_eq!(&px[0..4], &[30, 20, 10, 255], "B, G, R");
        assert_eq!(
            &px[8..12],
            &[32, 22, 12, 255],
            "traverse la frontière de page"
        );
        assert_eq!(&px[12..16], &[33, 23, 13, 255]);
        assert_eq!(
            g.status(CMD_RESOURCE_CREATE_2D, &u32s(&[2, 9999, 4, 1])),
            RESP_ERR_INVALID_PARAMETER
        );
    }

    #[test]
    fn plusieurs_sorties_sur_une_carte() {
        let shared = Shared::new(64, 64);
        let mem = Arc::new(GuestMemory::new(0, 0x4000).unwrap());
        let mut g = VirtioGpu::state(shared.clone(), mem.clone());
        g.outputs.push(Output::new(shared.output(1)));
        let second = g.outputs[1].shared.clone();
        let words = |w: &[u32]| -> Vec<u8> { w.iter().flat_map(|v| v.to_le_bytes()).collect() };
        // Une image de 6 × 2, coupée entre les deux écrans.
        assert_eq!(g.create_2d(&words(&[1, 1, 6, 2])), RESP_OK_NODATA);
        for (i, b) in g
            .resources
            .get_mut(&1)
            .unwrap()
            .pixels
            .iter_mut()
            .enumerate()
        {
            *b = (i / 4 % 6) as u8;
        }
        assert_eq!(g.set_scanout(&words(&[0, 0, 4, 2, 0, 1])), RESP_OK_NODATA);
        assert_eq!(g.set_scanout(&words(&[4, 0, 2, 2, 1, 1])), RESP_OK_NODATA);
        assert_eq!(
            g.set_scanout(&words(&[0, 0, 4, 2, 2, 1])),
            RESP_ERR_INVALID_SCANOUT_ID
        );
        let first = |s: &Shared| {
            let f = s.frame.lock().unwrap();
            (f.width, f.height, f.pixels[0])
        };
        assert_eq!((first(&shared), first(&second)), ((4, 2, 0), (2, 2, 4)));
        *second.requested.lock().unwrap() = (800, 600);
        let info = g.display_info();
        assert_eq!((le32(&info, 8), le32(&info, 32)), (Some(64), Some(800)));
        assert_eq!((le32(&info, 40), le32(&info, 64)), (Some(1), Some(0)));
        second.events_read.store(1, Ordering::Release);
        assert_eq!(g.config_read(0, 4), 1, "événement commun à la carte");

        let mut w = SnapWriter::new();
        g.save_2d(&mut w);
        let bytes = w.into_bytes();
        let mut h = VirtioGpu::state(Shared::new(64, 64), mem);
        h.outputs.push(Output::new(h.shared.output(1)));
        h.load_2d(&mut SnapReader::new(&bytes)).unwrap();
        assert_eq!(first(&h.outputs[1].shared), (2, 2, 4));
        assert_eq!(h.outputs[1].scanout.as_ref().unwrap().rect.x, 4);
        // La ressource détruite éteint les deux écrans.
        assert_eq!(h.unref(&words(&[1])), RESP_OK_NODATA);
        assert!(h.outputs.iter().all(|o| o.scanout.is_none()));
    }

    #[test]
    fn scanout_sous_zone_et_extinction() {
        let mut g = gpu(1280, 800);
        g.create(1, 8, 8);
        let mut img = vec![0u8; 8 * 8 * 4];
        for (i, px) in img.chunks_exact_mut(4).enumerate() {
            px.copy_from_slice(&[i as u8, 0, 0, 0]);
        }
        g.rig.mem.write(GUEST_FB, &img);
        g.attach(1, GUEST_FB, 256);
        g.transfer(1, [0, 0, 8, 8], 0);
        // Écran = sous-zone (2,2) 4x4 de la ressource.
        assert_eq!(
            g.status(CMD_SET_SCANOUT, &u32s(&[2, 2, 4, 4, 0, 1])),
            RESP_OK_NODATA
        );
        let (w, h, px) = g.frame().unwrap();
        assert_eq!((w, h), (4, 4));
        assert_eq!(px[0], (2 * 8 + 2) as u8);
        assert_eq!(px[(3 * 4 + 3) * 4], (5 * 8 + 5) as u8);
        assert_eq!(
            g.status(CMD_SET_SCANOUT, &u32s(&[6, 6, 4, 4, 0, 1])),
            RESP_ERR_INVALID_PARAMETER
        );
        assert_eq!(
            g.status(CMD_SET_SCANOUT, &u32s(&[0, 0, 4, 4, 1, 1])),
            RESP_ERR_INVALID_SCANOUT_ID
        );
        assert_eq!(
            g.status(CMD_SET_SCANOUT, &u32s(&[0, 0, 4, 4, 0, 7])),
            RESP_ERR_INVALID_RESOURCE_ID
        );
        // Extinction : l'image reste, la ressource n'est plus affichée.
        assert_eq!(g.scanout(0, 0, 0), RESP_OK_NODATA);
        assert!(g.frame().is_some());
        assert_eq!(g.status(CMD_RESOURCE_UNREF, &u32s(&[1, 0])), RESP_OK_NODATA);
        assert_eq!(
            g.status(CMD_RESOURCE_UNREF, &u32s(&[1, 0])),
            RESP_ERR_INVALID_RESOURCE_ID
        );
    }

    #[test]
    fn redimensionnement_demande_par_l_hote() {
        let mut g = gpu(1280, 800);
        assert!(!g.handle.request_resize(10, 10), "trop petit");
        assert!(!g.handle.request_resize(9000, 600), "trop grand");
        assert!(
            g.handle.request_resize(1280, 800),
            "identique : accepté sans bruit"
        );
        assert!(!g.rig.irq.level());
        assert!(g.handle.request_resize(1920, 1080));
        assert!(g.rig.irq.level(), "interruption de configuration");
        assert_eq!(g.rig.dev_read(0, 4), 1, "events_read : écran");
        assert_eq!(g.rig.isr(), 2);
        let r = g.cmd(hdr(CMD_GET_DISPLAY_INFO, None), &[], HDR_LEN + 24);
        assert_eq!(
            u32::from_le_bytes(r[HDR_LEN + 8..HDR_LEN + 12].try_into().unwrap()),
            1920
        );
        assert_eq!(
            u32::from_le_bytes(r[HDR_LEN + 12..HDR_LEN + 16].try_into().unwrap()),
            1080
        );
        assert_eq!(g.handle.requested_size(), (1920, 1080));
        // Acquittement par events_clear.
        g.rig.dev_write(4, 4, 1);
        assert_eq!(g.rig.dev_read(0, 4), 0);
        // L'EDID suit la taille demandée.
        let r = g.cmd(hdr(CMD_GET_EDID, None), &u32s(&[0, 0]), HDR_LEN + 8 + 1024);
        assert_eq!(
            u32::from_le_bytes(r[0..4].try_into().unwrap()),
            RESP_OK_EDID
        );
        assert_eq!(
            u32::from_le_bytes(r[HDR_LEN..HDR_LEN + 4].try_into().unwrap()),
            256
        );
        let e = &r[HDR_LEN + 8..HDR_LEN + 8 + 256];
        assert_eq!(e, &edid(1920, 1080, 60)[..]);
        let r = g.cmd(hdr(CMD_GET_EDID, None), &u32s(&[1, 0]), HDR_LEN);
        assert_eq!(
            u32::from_le_bytes(r[0..4].try_into().unwrap()),
            RESP_ERR_INVALID_SCANOUT_ID
        );
    }

    #[test]
    fn edid_valide() {
        for (w, h, hz) in [
            (3840, 2400, 60),
            (3840, 2400, 120),
            (1280, 800, 120),
            (1024, 768, 60),
            (4095, 2880, 120),
        ] {
            let mut two = edid(w, h, hz);
            edid_screen(&mut two, 1);
            assert_eq!(two[..128].iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0);
            assert_eq!((two[10], &two[77..90]), (2, &b"Ferrovisor 2\n"[..]));
            let e = edid(w, h, hz);
            assert_eq!(e.len(), if hz > 60 { 384 } else { 256 });
            assert_eq!(usize::from(e[126]), e.len() / 128 - 1, "extensions");
            for bloc in e.chunks(128) {
                assert_eq!(checksum(bloc), 0, "somme {w}x{h}@{hz}");
            }
            if let Some(d) = e.get(256..).filter(|d| !d.is_empty()) {
                // Comme le pilote : horloge / (total horizontal × total vertical).
                let v = |i: usize| u64::from(d[i]) + 256 * u64::from(d[i + 1]) + 1;
                let clock = (v(8) + 65_536 * u64::from(d[10])) * 10_000;
                assert_eq!((v(12), v(20)), (w.into(), h.into()));
                let mhz = clock * 1000 / ((v(12) + v(14)) * (v(20) + v(22)));
                assert!(mhz.abs_diff(u64::from(hz) * 1000) < 50, "{mhz}");
                assert_eq!(checksum(&d[1..29]), 0, "section DisplayID");
            }
            assert_eq!(&e[0..8], &[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
            let d = &e[54..72];
            let clock = u16::from_le_bytes([d[0], d[1]]);
            if w * h > 5_000_000 && hz > 60 {
                assert_eq!((clock, d[3]), (0, 0x10), "décrit par DisplayID seulement");
                continue;
            }
            let hact = u32::from(d[2]) | u32::from(d[4] >> 4) << 8;
            let vact = u32::from(d[5]) | u32::from(d[7] >> 4) << 8;
            assert_eq!((hact, vact), (w, h));
            let total = u64::from(w + 160) * u64::from(h + 40);
            let mhz = u64::from(clock) * 10_000_000 / total;
            assert!(
                clock == u16::MAX || mhz.abs_diff(u64::from(hz) * 1000) < 50,
                "{mhz}"
            );
            // Taille physique pour 100 ppp.
            let wmm = u32::from(d[12]) | u32::from(d[14] >> 4) << 8;
            assert_eq!(wmm, w * 254 / 1000);
            assert_eq!(&e[75..77 + 5], &[0xfc, 0, b'F', b'e', b'r', b'r', b'o']);
        }
    }

    #[test]
    fn file_du_curseur_acquitte_sans_reponse() {
        let mut g = gpu(1280, 800);
        let mut cmd = hdr(CMD_MOVE_CURSOR, None);
        cmd.extend_from_slice(&[0u8; 32]);
        g.rig.mem.write(q_data(1), &cmd);
        g.rig.post(1, &[(q_data(1), cmd.len() as u32, false)], 0);
        g.rig.kick(1);
        assert_eq!(g.rig.take_used(1), vec![(0, 0)]);
    }

    #[test]
    fn forme_du_curseur_transmise_masquee_puis_oubliee() {
        let mut g = gpu(1280, 800);
        g.create(7, 2, 2);
        let px: Vec<u8> = (1..=16).collect();
        g.rig.mem.write(RAM + 0x20_0000, &px);
        let mut b = u32s(&[7, 1]);
        b.extend_from_slice(&(RAM + 0x20_0000).to_le_bytes());
        b.extend_from_slice(&u32s(&[16, 0]));
        assert_eq!(g.status(CMD_RESOURCE_ATTACH_BACKING, &b), RESP_OK_NODATA);
        let t = u32s(&[0, 0, 2, 2, 0, 0, 7, 0]);
        assert_eq!(g.status(CMD_TRANSFER_TO_HOST_2D, &t), RESP_OK_NODATA);
        let mut desc = 0;
        let mut send = |g: &mut Gpu, kind: u32, id: u32| {
            let mut cmd = hdr(kind, None);
            cmd.extend_from_slice(&u32s(&[0, 50, 60, 0, id, 1, 9, 0]));
            g.rig.mem.write(q_data(1), &cmd);
            g.rig.post(1, &[(q_data(1), cmd.len() as u32, false)], desc);
            desc += 1;
            g.rig.kick(1);
            assert_eq!(g.rig.take_used(1).len(), 1);
            g.handle.cursor()
        };
        assert_eq!(g.handle.cursor(), (0, None));
        // Machine restaurée : un simple déplacement suffit à retrouver la forme.
        let (n, c) = send(&mut g, CMD_MOVE_CURSOR, 7);
        let c = c.unwrap();
        assert_eq!((n, c.width, c.height, c.hot_x, c.hot_y), (1, 2, 2, 1, 1));
        assert_eq!(c.pixels, px, "transparence conservée");
        // Même forme : pas de changement annoncé.
        assert_eq!(send(&mut g, CMD_UPDATE_CURSOR, 7).0, 1);
        // Ressource inconnue : la forme précédente reste.
        assert_eq!(send(&mut g, CMD_UPDATE_CURSOR, 99).0, 1);
        let (n, c) = send(&mut g, CMD_UPDATE_CURSOR, 0);
        assert_eq!((n, c.unwrap().width), (2, 0), "masqué");
        g.rig.write(0x14, 1, 0); // reset
        assert_eq!(g.handle.cursor(), (3, None));
    }

    #[test]
    fn commande_inconnue_et_reinitialisation() {
        let mut g = gpu(1280, 800);
        assert_eq!(g.status(0x9999, &[]), RESP_ERR_UNSPEC);
        g.create(1, 2, 2);
        g.rig.write(0x14, 1, 0); // reset
        assert_eq!(g.rig.dev_read(0, 4), 0);
        let _ = g.rig.take_used(0);
    }
}
