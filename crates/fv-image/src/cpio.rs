//! Archive `cpio` au format « newc » (070701), compressée en gzip : un second initrd que le
//! noyau concatène au premier. Sert à glisser `preseed.cfg` et un script dans l'initrd de
//! l'installateur Debian sans modifier l'ISO de l'utilisateur (étape 16f).

use std::io::Write;

use crate::ImageError;

/// Un fichier de l'archive (chemin relatif à la racine, sans `..`).
pub struct CpioFile<'a> {
    pub path: &'a str,
    pub mode: u32,
    pub data: &'a [u8],
}

fn pad4(v: &mut Vec<u8>) {
    while v.len() % 4 != 0 {
        v.push(0);
    }
}

fn header(v: &mut Vec<u8>, ino: u32, mode: u32, size: u32, namesize: u32) {
    let fields = [ino, mode, 0, 0, 1, 0, size, 0, 0, 0, 0, namesize, 0];
    v.extend_from_slice(b"070701");
    for f in fields {
        v.extend_from_slice(format!("{f:08X}").as_bytes());
    }
}

/// Archive newc non compressée.
pub fn build_raw(files: &[CpioFile<'_>]) -> Result<Vec<u8>, ImageError> {
    let mut v = Vec::new();
    for (ino, f) in (1u32..).zip(files.iter()) {
        if f.path.is_empty()
            || f.path.starts_with('/')
            || f.path
                .split('/')
                .any(|c| c == ".." || c == "." || c.is_empty())
            || f.path.contains('\0')
        {
            return Err(ImageError::Invalid(format!(
                "chemin cpio invalide : {:?}",
                f.path
            )));
        }
        let name = f.path.as_bytes();
        header(
            &mut v,
            ino,
            0o100000 | (f.mode & 0o7777),
            f.data.len() as u32,
            name.len() as u32 + 1,
        );
        v.extend_from_slice(name);
        v.push(0);
        pad4(&mut v);
        v.extend_from_slice(f.data);
        pad4(&mut v);
    }
    header(&mut v, 0, 0, 0, 11);
    v.extend_from_slice(b"TRAILER!!!\0");
    pad4(&mut v);
    Ok(v)
}

/// Archive newc compressée en gzip (initrd supplémentaire).
pub fn build_gz(files: &[CpioFile<'_>]) -> Result<Vec<u8>, ImageError> {
    let raw = build_raw(files)?;
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(&raw)
        .map_err(|e| ImageError::io("compression de l'initrd", e))?;
    e.finish()
        .map_err(|e| ImageError::io("compression de l'initrd", e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    /// Relit une archive newc (lecteur minimal de test).
    fn parse(raw: &[u8]) -> Vec<(String, u32, Vec<u8>)> {
        let mut out = Vec::new();
        let mut o = 0;
        loop {
            assert_eq!(&raw[o..o + 6], b"070701");
            let f = |i: usize| {
                u32::from_str_radix(
                    std::str::from_utf8(&raw[o + 6 + i * 8..o + 14 + i * 8]).unwrap(),
                    16,
                )
                .unwrap()
            };
            let (mode, size, ns) = (f(1), f(6) as usize, f(11) as usize);
            let name = String::from_utf8(raw[o + 110..o + 110 + ns - 1].to_vec()).unwrap();
            let mut d = o + 110 + ns;
            d = d.div_ceil(4) * 4;
            if name == "TRAILER!!!" {
                break;
            }
            out.push((name, mode, raw[d..d + size].to_vec()));
            o = (d + size).div_ceil(4) * 4;
        }
        out
    }

    #[test]
    fn aller_retour_et_alignement() {
        let raw = build_raw(&[
            CpioFile {
                path: "preseed.cfg",
                mode: 0o644,
                data: b"d-i x string y\n",
            },
            CpioFile {
                path: "fv/late.sh",
                mode: 0o755,
                data: b"echo 1\n",
            },
        ])
        .unwrap();
        assert_eq!(raw.len() % 4, 0);
        let v = parse(&raw);
        assert_eq!(v[0].0, "preseed.cfg");
        assert_eq!(v[0].2, b"d-i x string y\n");
        assert_eq!(v[1].1 & 0o7777, 0o755);
        assert_eq!(v[1].1 & 0o170000, 0o100000);
    }

    #[test]
    fn gzip_relisible() {
        let gz = build_gz(&[CpioFile {
            path: "a",
            mode: 0o600,
            data: b"zz",
        }])
        .unwrap();
        assert_eq!(&gz[..2], &[0x1f, 0x8b]);
        let mut raw = Vec::new();
        flate2::read::GzDecoder::new(&gz[..])
            .read_to_end(&mut raw)
            .unwrap();
        assert_eq!(parse(&raw)[0].2, b"zz");
    }

    #[test]
    fn chemins_invalides() {
        for p in ["", "/etc/passwd", "../x", "a/../b", "a//b", "a/."] {
            assert!(
                build_raw(&[CpioFile {
                    path: p,
                    mode: 0o644,
                    data: b""
                }])
                .is_err(),
                "{p}"
            );
        }
    }
}
