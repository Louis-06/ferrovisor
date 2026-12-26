//! Formats de pixels des images partagées par le moteur 3D, convertis vers BGRX (étape 29) : quatre octets dans un
//! ordre quelconque, dix bits par couleur (jeux récents, OpenGL par ANGLE) et seize bits flottants (images HDR).

use std::sync::OnceLock;

use super::virtio_gpu::format_layout;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Pixels {
    /// Un octet par couleur : place du bleu, du vert et du rouge.
    Bytes([usize; 3]),
    /// Dix bits par couleur, rouge en bas.
    Rgb10,
    /// Dix bits par couleur, bleu en bas.
    Bgr10,
    /// Flottants de seize bits, lumière linéaire.
    Half,
}

impl Pixels {
    /// Format annoncé par l'invité (numérotation virgl).
    pub(super) fn from_virgl(format: u32) -> Option<Self> {
        match format {
            8 | 308 => Some(Self::Rgb10),
            131 | 233 => Some(Self::Bgr10),
            94 | 236 => Some(Self::Half),
            f => format_layout(f).map(Self::Bytes),
        }
    }

    /// Octets par pixel.
    pub(super) fn size(self) -> usize {
        match self {
            Self::Half => 8,
            _ => 4,
        }
    }

    /// Convertit `src` vers BGRX, `out` faisant quatre octets par pixel.
    pub(super) fn to_bgrx(self, src: &[u8], out: &mut [u8]) {
        let px = out.chunks_exact_mut(4).zip(src.chunks_exact(self.size()));
        match self {
            Self::Bytes([0, 1, 2]) => {
                let n = out.len().min(src.len());
                out[..n].copy_from_slice(&src[..n]);
            }
            Self::Bytes(l) => {
                for (o, p) in px {
                    o.copy_from_slice(&[p[l[0]], p[l[1]], p[l[2]], 0xff]);
                }
            }
            Self::Rgb10 | Self::Bgr10 => {
                let (red, blue) = if self == Self::Rgb10 {
                    (2, 22)
                } else {
                    (22, 2)
                };
                for (o, p) in px {
                    let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                    o.copy_from_slice(&[
                        (v >> blue) as u8,
                        (v >> 12) as u8,
                        (v >> red) as u8,
                        0xff,
                    ]);
                }
            }
            Self::Half => {
                let t = half_table();
                let c = |p: &[u8], i: usize| t[usize::from(u16::from_le_bytes([p[i], p[i + 1]]))];
                for (o, p) in px {
                    o.copy_from_slice(&[c(p, 4), c(p, 2), c(p, 0), 0xff]);
                }
            }
        }
    }
}

/// Valeur affichée (sRGB, huit bits) de chacun des flottants de seize bits.
fn half_table() -> &'static [u8] {
    static TABLE: OnceLock<Vec<u8>> = OnceLock::new();
    TABLE.get_or_init(|| {
        (0..=u16::MAX)
            .map(|h| {
                let (exp, man) = (i32::from(h >> 10 & 0x1f), f32::from(h & 0x3ff));
                let v = match exp {
                    _ if h >> 15 == 1 => 0.0,
                    0 => man / 1024.0 * 2f32.powi(-14),
                    31 if man != 0.0 => 0.0,
                    31 => 1.0,
                    e => (1.0 + man / 1024.0) * 2f32.powi(e - 15),
                }
                .min(1.0);
                let s = if v <= 0.003_130_8 {
                    v * 12.92
                } else {
                    1.055 * v.powf(1.0 / 2.4) - 0.055
                };
                (s * 255.0 + 0.5) as u8
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(f: u32, src: &[u8]) -> [u8; 4] {
        let mut o = [0; 4];
        Pixels::from_virgl(f).unwrap().to_bgrx(src, &mut o);
        o
    }

    #[test]
    fn chaque_format_donne_du_bgrx() {
        assert_eq!(one(1, &[1, 2, 3, 4]), [1, 2, 3, 4]);
        assert_eq!(one(67, &[1, 2, 3, 4]), [3, 2, 1, 0xff]);
        // Rouge plein, vert à moitié, bleu nul.
        let v = 1023u32 | 512 << 10;
        assert_eq!(one(8, &v.to_le_bytes()), [0, 128, 255, 0xff]);
        assert_eq!(one(131, &v.to_le_bytes()), [255, 128, 0, 0xff]);
        // 1.0, 0.5 (188 en sRGB), -1.0 ; au-delà de 1, blanc.
        let half = |a: [u16; 4]| a.map(u16::to_le_bytes).concat();
        assert_eq!(
            one(94, &half([0x3c00, 0x3800, 0xbc00, 0])),
            [0, 188, 255, 0xff]
        );
        assert_eq!(
            one(94, &half([0x7c00, 0x4900, 0x7e00, 0])),
            [0, 255, 255, 0xff]
        );
        assert!(Pixels::from_virgl(9999).is_none());
    }
}
