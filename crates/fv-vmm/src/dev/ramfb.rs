//! Framebuffer simple « ramfb » (interface de QEMU), configuré par le fichier fw_cfg `etc/ramfb`.
//!
//! Le firmware (EDK2 `QemuRamfbDxe`) alloue un tampon en RAM invité et écrit par DMA sa
//! description (adresse, format, dimensions, pas) dans `etc/ramfb` ; l'invité dessine ensuite
//! directement dans ce tampon. Il n'y a ni registre ni interruption : le VMM n'a qu'à relire la
//! RAM pour afficher ou capturer l'écran. Ici, l'unique sortie est l'export PNG (`--screenshot`).

use std::io::BufWriter;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::dev::fwcfg::FileWriter;
use crate::mem::GuestMemory;

/// Taille de la structure `RAMFBCfg` (tout en grand-boutiste).
pub const RAMFB_CFG_SIZE: usize = 28;
/// `DRM_FORMAT_XRGB8888` : octets B, G, R, X en mémoire.
pub const FOURCC_XR24: u32 = u32::from_le_bytes(*b"XR24");
pub const FOURCC_AR24: u32 = u32::from_le_bytes(*b"AR24");
pub const FOURCC_XB24: u32 = u32::from_le_bytes(*b"XB24");
pub const FOURCC_AB24: u32 = u32::from_le_bytes(*b"AB24");
pub const FOURCC_RG24: u32 = u32::from_le_bytes(*b"RG24");
pub const FOURCC_BG24: u32 = u32::from_le_bytes(*b"BG24");

/// Dimension maximale acceptée (garde-fou contre une configuration folle).
const MAX_DIM: u32 = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RamfbConfig {
    pub addr: u64,
    pub fourcc: u32,
    pub flags: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
}

impl RamfbConfig {
    /// Décode la structure écrite par le firmware.
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < RAMFB_CFG_SIZE {
            return None;
        }
        let u32_at = |o: usize| u32::from_be_bytes(b[o..o + 4].try_into().unwrap());
        Some(Self {
            addr: u64::from_be_bytes(b[0..8].try_into().unwrap()),
            fourcc: u32_at(8),
            flags: u32_at(12),
            width: u32_at(16),
            height: u32_at(20),
            stride: u32_at(24),
        })
    }

    /// Octets par pixel et ordre des composantes `(r, g, b)` dans un pixel, selon le format.
    fn layout(&self) -> Option<(usize, [usize; 3])> {
        match self.fourcc {
            FOURCC_XR24 | FOURCC_AR24 => Some((4, [2, 1, 0])),
            FOURCC_XB24 | FOURCC_AB24 => Some((4, [0, 1, 2])),
            FOURCC_RG24 => Some((3, [2, 1, 0])),
            FOURCC_BG24 => Some((3, [0, 1, 2])),
            _ => None,
        }
    }
}

/// Image RGB 8 bits capturée.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

pub struct Ramfb {
    mem: Arc<GuestMemory>,
    cfg: Mutex<Option<RamfbConfig>>,
}

impl Ramfb {
    pub fn new(mem: Arc<GuestMemory>) -> Arc<Self> {
        Arc::new(Self {
            mem,
            cfg: Mutex::new(None),
        })
    }

    /// Fonction à brancher sur le fichier `etc/ramfb` de fw_cfg.
    pub fn writer(self: &Arc<Self>) -> FileWriter {
        let me = self.clone();
        Box::new(move |data| {
            *me.cfg.lock().unwrap() = RamfbConfig::parse(data);
        })
    }

    pub fn config(&self) -> Option<RamfbConfig> {
        *self.cfg.lock().unwrap()
    }

    /// Copie l'écran courant en RGB ; `None` si le firmware n'a rien configuré ou si la
    /// configuration est invalide.
    pub fn snapshot(&self) -> Option<Frame> {
        let c = self.config()?;
        let (bpp, [ro, go, bo]) = c.layout()?;
        if c.width == 0 || c.height == 0 || c.width > MAX_DIM || c.height > MAX_DIM {
            return None;
        }
        if (c.stride as usize) < c.width as usize * bpp {
            return None;
        }
        let mut rgb = Vec::with_capacity(c.width as usize * c.height as usize * 3);
        let mut row = vec![0u8; c.width as usize * bpp];
        for y in 0..u64::from(c.height) {
            if !self.mem.read(c.addr + y * u64::from(c.stride), &mut row) {
                return None;
            }
            for px in row.chunks_exact(bpp) {
                rgb.extend_from_slice(&[px[ro], px[go], px[bo]]);
            }
        }
        Some(Frame {
            width: c.width,
            height: c.height,
            rgb,
        })
    }

    /// Copie l'écran courant en BGRX serré dans `out` (réutilisé d'un appel à l'autre) ; renvoie
    /// la taille, ou `None` comme [`Ramfb::snapshot`].
    pub fn snapshot_bgrx(&self, out: &mut Vec<u8>) -> Option<(u32, u32)> {
        let c = self.config()?;
        let (bpp, [ro, go, bo]) = c.layout()?;
        if c.width == 0 || c.height == 0 || c.width > MAX_DIM || c.height > MAX_DIM {
            return None;
        }
        if (c.stride as usize) < c.width as usize * bpp {
            return None;
        }
        out.clear();
        out.reserve(c.width as usize * c.height as usize * 4);
        let mut row = vec![0u8; c.width as usize * bpp];
        for y in 0..u64::from(c.height) {
            if !self.mem.read(c.addr + y * u64::from(c.stride), &mut row) {
                return None;
            }
            if bpp == 4 && [ro, go, bo] == [2, 1, 0] {
                out.extend_from_slice(&row);
            } else {
                for px in row.chunks_exact(bpp) {
                    out.extend_from_slice(&[px[bo], px[go], px[ro], 0]);
                }
            }
        }
        Some((c.width, c.height))
    }

    /// Écrit la capture en PNG (fichier temporaire puis renommage : jamais de fichier partiel).
    pub fn save_png(&self, path: &Path) -> Result<(), String> {
        let f = self
            .snapshot()
            .ok_or_else(|| "aucun écran configuré par le firmware".to_string())?;
        write_png(path, &f)
    }
}

pub fn write_png(path: &Path, f: &Frame) -> Result<(), String> {
    let tmp = path.with_extension("png.tmp");
    let file = std::fs::File::create(&tmp).map_err(|e| format!("{} : {e}", tmp.display()))?;
    let mut enc = png::Encoder::new(BufWriter::new(file), f.width, f.height);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut w = enc.write_header().map_err(|e| e.to_string())?;
    w.write_image_data(&f.rgb).map_err(|e| e.to_string())?;
    w.finish().map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{} : {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAM: u64 = 0x4000_0000;

    fn cfg_bytes(addr: u64, fourcc: u32, w: u32, h: u32, stride: u32) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&addr.to_be_bytes());
        v.extend_from_slice(&fourcc.to_be_bytes());
        v.extend_from_slice(&0u32.to_be_bytes());
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&stride.to_be_bytes());
        v
    }

    #[test]
    fn decodage_de_la_configuration() {
        let c = RamfbConfig::parse(&cfg_bytes(0x1234, FOURCC_XR24, 800, 600, 3200)).unwrap();
        assert_eq!(
            (c.addr, c.width, c.height, c.stride),
            (0x1234, 800, 600, 3200)
        );
        assert_eq!(FOURCC_XR24, 0x3432_5258, "'XR24' lu en petit-boutiste");
        assert!(RamfbConfig::parse(&[0; 10]).is_none());
    }

    #[test]
    fn capture_xrgb_et_png() {
        let mem = Arc::new(GuestMemory::new(RAM, 1 << 20).unwrap());
        let fb = Ramfb::new(mem.clone());
        assert!(fb.snapshot().is_none(), "rien de configuré");
        // 2x2, pas de 16 octets (8 utiles) : B,G,R,X
        let px = [
            [0x10, 0x20, 0x30, 0xff],
            [0x11, 0x21, 0x31, 0],
            [0x12, 0x22, 0x32, 0],
            [0x13, 0x23, 0x33, 0],
        ];
        mem.write(
            RAM + 0x1000,
            &px[0].iter().chain(&px[1]).copied().collect::<Vec<u8>>(),
        );
        mem.write(
            RAM + 0x1010,
            &px[2].iter().chain(&px[3]).copied().collect::<Vec<u8>>(),
        );
        let mut w = fb.writer();
        w(&cfg_bytes(RAM + 0x1000, FOURCC_XR24, 2, 2, 16));
        let f = fb.snapshot().unwrap();
        assert_eq!((f.width, f.height), (2, 2));
        assert_eq!(&f.rgb[0..3], &[0x30, 0x20, 0x10], "R,G,B depuis B,G,R,X");
        assert_eq!(&f.rgb[9..12], &[0x33, 0x23, 0x13]);
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s.png");
        fb.save_png(&p).unwrap();
        let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&p).unwrap()));
        let mut r = dec.read_info().unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        let info = r.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (2, 2));
        assert_eq!(&buf[..12], &f.rgb[..]);
    }

    #[test]
    fn capture_bgrx() {
        let mem = Arc::new(GuestMemory::new(RAM, 1 << 20).unwrap());
        let fb = Ramfb::new(mem.clone());
        let mut out = Vec::new();
        assert!(fb.snapshot_bgrx(&mut out).is_none());
        mem.write(RAM + 0x1000, &[1, 2, 3, 9, 4, 5, 6, 9]);
        fb.writer()(&cfg_bytes(RAM + 0x1000, FOURCC_XR24, 2, 1, 8));
        assert_eq!(fb.snapshot_bgrx(&mut out), Some((2, 1)));
        assert_eq!(out, vec![1, 2, 3, 9, 4, 5, 6, 9], "XR24 : copie directe");
        // RG24 : octets B, G, R en mémoire (convention DRM, comme le décodage RVB de `snapshot`).
        mem.write(RAM + 0x2000, &[10, 20, 30, 40, 50, 60]);
        fb.writer()(&cfg_bytes(RAM + 0x2000, FOURCC_RG24, 2, 1, 6));
        assert_eq!(fb.snapshot_bgrx(&mut out), Some((2, 1)));
        assert_eq!(out, vec![10, 20, 30, 0, 40, 50, 60, 0]);
    }

    #[test]
    fn configurations_invalides() {
        let mem = Arc::new(GuestMemory::new(RAM, 1 << 16).unwrap());
        let fb = Ramfb::new(mem);
        let mut w = fb.writer();
        w(&cfg_bytes(RAM, FOURCC_XR24, 0, 10, 40));
        assert!(fb.snapshot().is_none());
        w(&cfg_bytes(RAM, FOURCC_XR24, 100, 10, 100));
        assert!(fb.snapshot().is_none(), "pas trop petit");
        w(&cfg_bytes(RAM, 0x1234_5678, 10, 10, 40));
        assert!(fb.snapshot().is_none(), "format inconnu");
        w(&cfg_bytes(0x9000_0000, FOURCC_XR24, 10, 10, 40));
        assert!(fb.snapshot().is_none(), "hors RAM");
        w(&cfg_bytes(RAM, FOURCC_XR24, 10_000, 10, 40_000));
        assert!(fb.snapshot().is_none(), "dimension excessive");
    }
}
