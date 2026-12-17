//! Extraction d'une image disque brute depuis une archive `tar.xz` (Kali), en Rust pur :
//! décompression xz (`lzma-rust2`) et lecture tar maison, qui gère les fichiers creux au format
//! GNU (`typeflag 'S'`, utilisé par l'image Kali : 25 Gio logiques, 1,1 Gio stockés). Le fichier
//! écrit reste creux : les blocs de zéros ne sont jamais écrits.

use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::CatalogError;

const BLOCK: usize = 512;
/// Granularité de détection des zéros (un bloc APFS fait 4 Kio).
const ZERO_GRAIN: usize = 64 * 1024;

fn arch(msg: impl Into<String>) -> CatalogError {
    CatalogError::Archive(msg.into())
}

/// Compte les octets compressés lus (pour la progression).
struct Counting<R> {
    inner: R,
    count: Rc<Cell<u64>>,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count.set(self.count.get() + n as u64);
        Ok(n)
    }
}

/// Entier d'un en-tête tar : octal ASCII, ou base 256 (bit 7 du premier octet) pour les grandes
/// valeurs.
fn parse_num(field: &[u8]) -> Result<u64, CatalogError> {
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        let mut v: u64 = (field[0] & 0x7f) as u64;
        for b in &field[1..] {
            v = v
                .checked_mul(256)
                .and_then(|x| x.checked_add(*b as u64))
                .ok_or_else(|| arch("nombre trop grand dans l'en-tête tar"))?;
        }
        return Ok(v);
    }
    let s: String = field
        .iter()
        .take_while(|b| **b != 0)
        .map(|b| *b as char)
        .collect();
    let s = s.trim();
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8).map_err(|_| {
        arch(format!(
            "nombre octal invalide dans l'en-tête tar : « {s} »"
        ))
    })
}

fn cstr(field: &[u8]) -> String {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn read_block<R: Read>(r: &mut R) -> Result<Option<[u8; BLOCK]>, CatalogError> {
    let mut b = [0u8; BLOCK];
    let mut got = 0;
    while got < BLOCK {
        let n = r
            .read(&mut b[got..])
            .map_err(|e| arch(format!("décompression xz : {e}")))?;
        if n == 0 {
            return if got == 0 {
                Ok(None)
            } else {
                Err(arch("archive tronquée (bloc incomplet)"))
            };
        }
        got += n;
    }
    Ok(Some(b))
}

fn skip<R: Read>(r: &mut R, mut n: u64) -> Result<(), CatalogError> {
    let mut buf = vec![0u8; 64 * 1024];
    while n > 0 {
        let want = n.min(buf.len() as u64) as usize;
        let got = r
            .read(&mut buf[..want])
            .map_err(|e| arch(format!("décompression xz : {e}")))?;
        if got == 0 {
            return Err(arch("archive tronquée"));
        }
        n -= got as u64;
    }
    Ok(())
}

fn padded(n: u64) -> u64 {
    n.div_ceil(BLOCK as u64) * BLOCK as u64
}

/// Segments de données d'un fichier creux GNU : (position logique, longueur).
fn sparse_map<R: Read>(hdr: &[u8; BLOCK], r: &mut R) -> Result<Vec<(u64, u64)>, CatalogError> {
    let mut map = Vec::new();
    let mut add = |chunk: &[u8]| -> Result<(), CatalogError> {
        for d in chunk.chunks_exact(24) {
            if d[0] == 0 {
                break;
            }
            map.push((parse_num(&d[..12])?, parse_num(&d[12..24])?));
        }
        Ok(())
    };
    add(&hdr[386..482])?;
    let mut extended = hdr[482] != 0;
    while extended {
        let ext = read_block(r)?.ok_or_else(|| arch("archive tronquée (en-tête creux)"))?;
        add(&ext[..504])?;
        extended = ext[504] != 0;
    }
    Ok(map)
}

/// Copie `len` octets du flux vers `dst` à partir de `pos`, sans écrire les blocs de zéros.
fn copy_sparse<R: Read>(
    r: &mut R,
    dst: &File,
    mut pos: u64,
    mut len: u64,
    cancel: &AtomicBool,
    tick: &mut dyn FnMut(),
) -> Result<(), CatalogError> {
    let mut buf = vec![0u8; 1 << 20];
    while len > 0 {
        if cancel.load(Ordering::Relaxed) {
            return Err(CatalogError::Cancelled);
        }
        let want = len.min(buf.len() as u64) as usize;
        r.read_exact(&mut buf[..want])
            .map_err(|e| arch(format!("décompression xz : {e}")))?;
        for (i, grain) in buf[..want].chunks(ZERO_GRAIN).enumerate() {
            if grain.iter().any(|b| *b != 0) {
                dst.write_all_at(grain, pos + (i * ZERO_GRAIN) as u64)
                    .map_err(|e| CatalogError::io("écriture de l'image", e))?;
            }
        }
        pos += want as u64;
        len -= want as u64;
        tick();
    }
    Ok(())
}

/// Extrait `member` de l'archive `tar.xz` vers `dst` (créé, jamais écrasé) et renvoie la taille
/// logique de l'image. `on_progress(octets compressés lus, taille de l'archive)`.
pub fn extract_member(
    archive: &Path,
    member: &str,
    dst: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64, u64),
) -> Result<u64, CatalogError> {
    let f = File::open(archive).map_err(|e| CatalogError::path_io("ouverture de", archive, e))?;
    let total = f
        .metadata()
        .map_err(|e| CatalogError::path_io("lecture de", archive, e))?
        .len();
    let count = Rc::new(Cell::new(0u64));
    let counted = Counting {
        inner: BufReader::with_capacity(1 << 20, f),
        count: count.clone(),
    };
    let mut xz = lzma_rust2::XzReader::new(counted, true);
    let out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|e| CatalogError::path_io("création de", dst, e))?;
    let result = (|| -> Result<u64, CatalogError> {
        let mut long_name: Option<String> = None;
        loop {
            let Some(hdr) = read_block(&mut xz)? else {
                return Err(arch(format!("« {member} » absent de l'archive")));
            };
            if hdr.iter().all(|b| *b == 0) {
                return Err(arch(format!("« {member} » absent de l'archive")));
            }
            let mut name = cstr(&hdr[..100]);
            let is_ustar = &hdr[257..262] == b"ustar" && hdr[262] == 0;
            if is_ustar {
                let prefix = cstr(&hdr[345..500]);
                if !prefix.is_empty() {
                    name = format!("{prefix}/{name}");
                }
            }
            if let Some(n) = long_name.take() {
                name = n;
            }
            let size = parse_num(&hdr[124..136])?;
            match hdr[156] {
                b'L' => {
                    // Nom long GNU : le corps du bloc est le nom du membre suivant.
                    if size > 64 * 1024 {
                        return Err(arch("nom de membre démesuré"));
                    }
                    let mut v = vec![0u8; padded(size) as usize];
                    xz.read_exact(&mut v)
                        .map_err(|e| arch(format!("décompression xz : {e}")))?;
                    long_name = Some(cstr(&v[..size as usize]));
                }
                b'S' if name.trim_start_matches("./") == member => {
                    let real = parse_num(&hdr[483..495])?;
                    let map = sparse_map(&hdr, &mut xz)?;
                    out.set_len(real)
                        .map_err(|e| CatalogError::io("dimensionnement de l'image", e))?;
                    let mut stored = 0u64;
                    for (off, len) in &map {
                        if off.checked_add(*len).is_none_or(|end| end > real) {
                            return Err(arch("segment creux hors de l'image"));
                        }
                        stored += len;
                    }
                    if stored != size {
                        return Err(arch("table creuse incohérente avec la taille stockée"));
                    }
                    for (off, len) in map {
                        copy_sparse(&mut xz, &out, off, len, cancel, &mut || {
                            on_progress(count.get(), total)
                        })?;
                    }
                    skip(&mut xz, padded(size) - size)?;
                    return Ok(real);
                }
                b'0' | 0 if name.trim_start_matches("./") == member => {
                    out.set_len(size)
                        .map_err(|e| CatalogError::io("dimensionnement de l'image", e))?;
                    copy_sparse(&mut xz, &out, 0, size, cancel, &mut || {
                        on_progress(count.get(), total)
                    })?;
                    skip(&mut xz, padded(size) - size)?;
                    return Ok(size);
                }
                b'x' | b'g' => {
                    // En-têtes étendus POSIX : on ne sait pas lire les creux « 1.0 ».
                    let mut v = vec![0u8; padded(size) as usize];
                    xz.read_exact(&mut v)
                        .map_err(|e| arch(format!("décompression xz : {e}")))?;
                    if String::from_utf8_lossy(&v).contains("GNU.sparse.") {
                        return Err(arch(
                            "fichier creux au format POSIX (GNU.sparse) non pris en charge",
                        ));
                    }
                }
                flag => {
                    if flag == b'S' {
                        // Les blocs d'extension de la table creuse précèdent les données.
                        sparse_map(&hdr, &mut xz)?;
                    }
                    skip(&mut xz, padded(size))?
                }
            }
            on_progress(count.get(), total);
        }
    })();
    drop(out);
    if result.is_err() {
        let _ = std::fs::remove_file(dst);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn octal(v: u64, w: usize) -> Vec<u8> {
        let mut s = format!("{v:0width$o}", width = w - 1).into_bytes();
        s.push(0);
        s
    }

    fn header(name: &str, size: u64, flag: u8) -> [u8; BLOCK] {
        let mut h = [0u8; BLOCK];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..108].copy_from_slice(b"0000644\0");
        h[124..136].copy_from_slice(&octal(size, 12));
        h[148..156].copy_from_slice(b"        ");
        h[156] = flag;
        h[257..265].copy_from_slice(b"ustar  \0");
        let sum: u32 = h.iter().map(|b| *b as u32).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        h
    }

    fn pad(v: &mut Vec<u8>) {
        while v.len() % BLOCK != 0 {
            v.push(0);
        }
    }

    fn xz(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut w =
                lzma_rust2::XzWriter::new(&mut out, lzma_rust2::XzOptions::with_preset(1)).unwrap();
            w.write_all(data).unwrap();
            w.finish().unwrap();
        }
        out
    }

    /// Archive : un fichier ordinaire, puis `disk.raw` creux (2 segments de données, dont le
    /// second défini dans un bloc d'extension) de 64 Mio logiques (APFS n'alloue en creux que les fichiers assez grands).
    fn sample_tar(name: &str) -> (Vec<u8>, Vec<u8>) {
        let mut tar = Vec::new();
        tar.extend_from_slice(&header("notes.txt", 5, b'0'));
        tar.extend_from_slice(b"salut");
        pad(&mut tar);
        let real = 64 * 1024 * 1024u64;
        let a: Vec<u8> = (0..70_000u32).map(|i| (i % 251 + 1) as u8).collect();
        let b: Vec<u8> = vec![7u8; 5000];
        let (off_a, off_b) = (4096u64, 60 * 1024 * 1024u64);
        let mut h = header(name, (a.len() + b.len()) as u64, b'S');
        // 4 descripteurs possibles en ligne : un seul utilisé ici, le second en extension.
        h[386..398].copy_from_slice(&octal(off_a, 12));
        h[398..410].copy_from_slice(&octal(a.len() as u64, 12));
        h[482] = 1;
        h[483..495].copy_from_slice(&octal(real, 12));
        let sum: u32 = h
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    *b as u32
                }
            })
            .sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        tar.extend_from_slice(&h);
        let mut ext = [0u8; BLOCK];
        ext[..12].copy_from_slice(&octal(off_b, 12));
        ext[12..24].copy_from_slice(&octal(b.len() as u64, 12));
        tar.extend_from_slice(&ext);
        tar.extend_from_slice(&a);
        tar.extend_from_slice(&b);
        pad(&mut tar);
        tar.extend_from_slice(&[0u8; BLOCK * 2]);
        let mut expect = vec![0u8; real as usize];
        expect[off_a as usize..off_a as usize + a.len()].copy_from_slice(&a);
        expect[off_b as usize..off_b as usize + b.len()].copy_from_slice(&b);
        (tar, expect)
    }

    #[test]
    fn extrait_un_fichier_creux_gnu() {
        let d = tempfile::tempdir().unwrap();
        let (tar, expect) = sample_tar("disk.raw");
        let arc = d.path().join("a.tar.xz");
        std::fs::write(&arc, xz(&tar)).unwrap();
        let dst = d.path().join("disk.raw");
        let mut ticks = 0;
        let n = extract_member(
            &arc,
            "disk.raw",
            &dst,
            &AtomicBool::new(false),
            &mut |_, _| ticks += 1,
        )
        .unwrap();
        assert_eq!(n, expect.len() as u64);
        assert_eq!(std::fs::read(&dst).unwrap(), expect);
        assert!(ticks > 0);
        // Jamais d'écrasement.
        assert!(extract_member(
            &arc,
            "disk.raw",
            &dst,
            &AtomicBool::new(false),
            &mut |_, _| {}
        )
        .is_err());
        // Le fichier reste creux : entre les deux segments de données, SEEK_DATA saute le trou.
        // (Certains dossiers temporaires du Mac n'ont pas de fichiers creux : sonde d'abord.)
        use std::os::fd::AsRawFd;
        let seek_data = |p: &Path| {
            let f = File::open(p).unwrap();
            // SAFETY: descripteur valide, aucun pointeur.
            unsafe { libc::lseek(f.as_raw_fd(), 2 * 1024 * 1024, libc::SEEK_DATA) }
        };
        let probe = d.path().join("probe");
        let pf = File::create(&probe).unwrap();
        pf.set_len(64 * 1024 * 1024).unwrap();
        pf.write_all_at(b"x", 4096).unwrap();
        pf.write_all_at(b"x", 60 * 1024 * 1024 + 7).unwrap();
        if seek_data(&probe) == 60 * 1024 * 1024 {
            assert_eq!(
                seek_data(&dst),
                60 * 1024 * 1024,
                "le trou doit rester creux"
            );
        }
    }

    #[test]
    fn membre_ordinaire_absent_et_annulation() {
        let d = tempfile::tempdir().unwrap();
        let (tar, _) = sample_tar("disk.raw");
        let arc = d.path().join("a.tar.xz");
        std::fs::write(&arc, xz(&tar)).unwrap();
        let dst = d.path().join("x.raw");
        let n = extract_member(
            &arc,
            "notes.txt",
            &dst,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!((n, std::fs::read(&dst).unwrap()), (5, b"salut".to_vec()));
        let dst2 = d.path().join("y.raw");
        let e = extract_member(
            &arc,
            "absent",
            &dst2,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(e.to_string().contains("absent"), "{e}");
        assert!(!dst2.exists(), "pas de sortie partielle");
        let e = extract_member(
            &arc,
            "disk.raw",
            &dst2,
            &AtomicBool::new(true),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(matches!(e, CatalogError::Cancelled));
        assert!(!dst2.exists());
    }

    #[test]
    fn archive_corrompue() {
        let d = tempfile::tempdir().unwrap();
        let (tar, _) = sample_tar("disk.raw");
        let mut z = xz(&tar);
        let n = z.len();
        z.truncate(n / 2);
        let arc = d.path().join("a.tar.xz");
        std::fs::write(&arc, &z).unwrap();
        let dst = d.path().join("disk.raw");
        assert!(extract_member(
            &arc,
            "disk.raw",
            &dst,
            &AtomicBool::new(false),
            &mut |_, _| {}
        )
        .is_err());
        assert!(!dst.exists());
        std::fs::write(&arc, b"pas du xz du tout").unwrap();
        assert!(extract_member(
            &arc,
            "disk.raw",
            &dst,
            &AtomicBool::new(false),
            &mut |_, _| {}
        )
        .is_err());
    }

    /// Archive Kali réelle des essais (facultative : sans elle, le test ne vérifie rien).
    #[test]
    fn archive_kali_reelle_si_presente() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let arc = Path::new(&home).join(
            "Library/Application Support/Ferrovisor-tests/images/\
             kali-linux-2026.3-cloud-genericcloud-arm64.tar.xz",
        );
        if !arc.is_file() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let dst = d.path().join("disk.raw");
        let n = extract_member(
            &arc,
            "disk.raw",
            &dst,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(n, 26_843_545_600);
        assert_eq!(std::fs::metadata(&dst).unwrap().len(), n);
        // Table de partitions GPT en LBA 1.
        let mut sig = [0u8; 8];
        File::open(&dst)
            .unwrap()
            .read_exact_at(&mut sig, 512)
            .unwrap();
        assert_eq!(&sig, b"EFI PART");
    }

    #[test]
    fn nombres_tar() {
        assert_eq!(parse_num(b"0000644\0").unwrap(), 0o644);
        let mut b = [0u8; 12];
        b[0] = 0x80;
        b[7] = 0x06;
        b[8] = 0x40;
        assert_eq!(parse_num(&b).unwrap(), 26_843_545_600);
    }
}
