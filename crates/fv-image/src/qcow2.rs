//! Conversion qcow2 -> disque brut creux, en Rust pur (étape 16a).
//!
//! Le moteur natif lit des disques bruts. Les images cloud (Ubuntu, Debian, Fedora) sont des
//! qcow2 compressés (zlib) : on les décompresse cluster par cluster dans un fichier creux (APFS
//! n'alloue pas les blocs nuls). Pris en charge : versions 2 et 3, clusters compressés zlib,
//! clusters « tout zéro ». Refusés avec un message clair : fichier de base (backing file),
//! chiffrement, disque externe, compression zstd, L2 étendus.

use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::Path;

use flate2::read::DeflateDecoder;

use crate::ImageError;

pub const MAGIC: [u8; 4] = *b"QFI\xfb";
const OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;
const COMPRESSED: u64 = 1 << 62;
const ZERO_FLAG: u64 = 1;

/// Le fichier est-il un qcow2 (signature) ?
pub fn is_qcow2(path: &Path) -> bool {
    let mut magic = [0u8; 4];
    File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && magic == MAGIC
}

fn invalid(m: impl Into<String>) -> ImageError {
    ImageError::Invalid(m.into())
}

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}
fn be64(b: &[u8], o: usize) -> u64 {
    u64::from_be_bytes(b[o..o + 8].try_into().unwrap())
}

struct Header {
    cluster_bits: u32,
    size: u64,
    l1_size: u32,
    l1_offset: u64,
}

fn parse_header(h: &[u8]) -> Result<Header, ImageError> {
    if h.len() < 72 || h[0..4] != MAGIC {
        return Err(invalid("ce fichier n'est pas une image qcow2"));
    }
    let version = be32(h, 4);
    if version != 2 && version != 3 {
        return Err(invalid(format!(
            "qcow2 version {version} non prise en charge"
        )));
    }
    if be64(h, 8) != 0 || be32(h, 16) != 0 {
        return Err(invalid(
            "image qcow2 avec fichier de base (backing file) : non prise en charge, aplatissez-la",
        ));
    }
    let cluster_bits = be32(h, 20);
    if !(9..=21).contains(&cluster_bits) {
        return Err(invalid(format!(
            "taille de cluster invalide (2^{cluster_bits})"
        )));
    }
    if be32(h, 32) != 0 {
        return Err(invalid("image qcow2 chiffrée : non prise en charge"));
    }
    if version == 3 {
        if h.len() < 104 {
            return Err(invalid("en-tête qcow2 v3 tronqué"));
        }
        let incompat = be64(h, 72);
        if incompat & (1 << 2) != 0 {
            return Err(invalid("qcow2 à données externes : non pris en charge"));
        }
        if incompat & (1 << 4) != 0 {
            return Err(invalid("qcow2 à tables L2 étendues : non pris en charge"));
        }
        if incompat & (1 << 3) != 0 && h[104] != 0 {
            return Err(invalid(
                "qcow2 compressé en zstd : non pris en charge (zlib seulement)",
            ));
        }
    }
    Ok(Header {
        cluster_bits,
        size: be64(h, 24),
        l1_size: be32(h, 36),
        l1_offset: be64(h, 40),
    })
}

fn all_zero(b: &[u8]) -> bool {
    let (p, m, s) = unsafe { b.align_to::<u64>() };
    p.iter().all(|x| *x == 0) && m.iter().all(|x| *x == 0) && s.iter().all(|x| *x == 0)
}

/// Taille virtuelle (octets) d'une image qcow2.
pub fn virtual_size(src: &Path) -> Result<u64, ImageError> {
    let f = File::open(src)
        .map_err(|e| ImageError::io(format!("ouverture de {}", src.display()), e))?;
    let mut h = [0u8; 112];
    let n = f
        .read_at(&mut h, 0)
        .map_err(|e| ImageError::io("lecture de l'en-tête qcow2", e))?;
    Ok(parse_header(&h[..n])?.size)
}

/// Convertit `src` (qcow2) en disque brut creux `dst` (créé, jamais écrasé). Le disque final fait
/// `max(taille virtuelle, min_size)` octets : l'agrandissement est un simple `set_len` (le système
/// invité étend lui-même sa partition, cloud-init `growpart`). Renvoie la taille finale.
pub fn convert_to_raw(src: &Path, dst: &Path, min_size: u64) -> Result<u64, ImageError> {
    let out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|e| ImageError::io(format!("création de {}", dst.display()), e))?;
    let result = convert_inner(src, &out, min_size);
    if result.is_err() {
        // Un fichier partiel ne doit rien laisser (création exclusive : c'est le nôtre).
        let _ = std::fs::remove_file(dst);
    }
    result
}

fn convert_inner(src: &Path, out: &File, min_size: u64) -> Result<u64, ImageError> {
    let f = File::open(src)
        .map_err(|e| ImageError::io(format!("ouverture de {}", src.display()), e))?;
    let mut head = [0u8; 112];
    let n = f
        .read_at(&mut head, 0)
        .map_err(|e| ImageError::io("lecture de l'en-tête qcow2", e))?;
    let hd = parse_header(&head[..n])?;
    let cluster = 1usize << hd.cluster_bits;
    let l2_entries = cluster / 8;
    let total = hd.size.max(min_size);
    out.set_len(total)
        .map_err(|e| ImageError::io("dimensionnement du disque brut", e))?;

    let io = |what: &str, e| ImageError::io(what.to_string(), e);
    let mut l1 = vec![0u8; hd.l1_size as usize * 8];
    f.read_exact_at(&mut l1, hd.l1_offset)
        .map_err(|e| io("lecture de la table L1", e))?;
    let mut l2 = vec![0u8; cluster];
    let mut data = vec![0u8; cluster];
    let mut comp = vec![0u8; cluster * 2 + 1024];
    for (i, e) in l1.chunks_exact(8).enumerate() {
        let l2_off = u64::from_be_bytes(e.try_into().unwrap()) & OFFSET_MASK;
        if l2_off == 0 {
            continue;
        }
        f.read_exact_at(&mut l2, l2_off)
            .map_err(|e| io("lecture d'une table L2", e))?;
        for (j, ent) in l2.chunks_exact(8).enumerate() {
            let ent = u64::from_be_bytes(ent.try_into().unwrap());
            let guest = ((i * l2_entries + j) as u64) << hd.cluster_bits;
            if guest >= hd.size {
                break;
            }
            let len = cluster.min((hd.size - guest) as usize);
            if ent & COMPRESSED != 0 {
                let x = 62 - (hd.cluster_bits - 8);
                let host = ent & ((1u64 << x) - 1);
                let sectors = ((ent >> x) & ((1u64 << (hd.cluster_bits - 8)) - 1)) + 1;
                let csize = (sectors * 512 - (host & 511)) as usize;
                if csize > comp.len() {
                    comp.resize(csize, 0);
                }
                // Un cluster compressé en fin de fichier peut être plus court que sa borne.
                let got = f
                    .read_at(&mut comp[..csize], host)
                    .map_err(|e| io("lecture d'un cluster compressé", e))?;
                data.fill(0);
                let mut dec = DeflateDecoder::new(&comp[..got]);
                let mut filled = 0;
                while filled < cluster {
                    match dec.read(&mut data[filled..]) {
                        Ok(0) => break,
                        Ok(n) => filled += n,
                        Err(e) => {
                            return Err(invalid(format!(
                                "cluster compressé corrompu à l'offset invité {guest} : {e}"
                            )))
                        }
                    }
                }
            } else {
                let host = ent & OFFSET_MASK;
                if host == 0 || ent & ZERO_FLAG != 0 {
                    continue; // non alloué ou tout zéro : le fichier creux est déjà à zéro
                }
                f.read_exact_at(&mut data, host)
                    .map_err(|e| io("lecture d'un cluster", e))?;
            }
            if !all_zero(&data[..len]) {
                out.write_all_at(&data[..len], guest)
                    .map_err(|e| io("écriture du disque brut", e))?;
            }
        }
    }
    out.sync_all()
        .map_err(|e| io("synchronisation du disque brut", e))?;
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::DeflateEncoder;
    use flate2::Compression;
    use std::io::Write;

    /// Construit un petit qcow2 v3 (clusters de 512 octets) : cluster 0 brut, cluster 1 compressé,
    /// cluster 2 tout zéro, cluster 3 absent, cluster 4 brut (donc 5 clusters = 2560 octets).
    fn sample() -> (Vec<u8>, Vec<u8>) {
        let cb = 9u32;
        let cs = 512usize;
        let mut img = vec![0u8; cs * 8];
        // Contenu attendu.
        let mut expect = vec![0u8; cs * 5];
        for (i, b) in expect[..cs].iter_mut().enumerate() {
            *b = (i % 251) as u8 + 1;
        }
        for b in expect[cs..2 * cs].iter_mut() {
            *b = b'A';
        }
        for (i, b) in expect[4 * cs..].iter_mut().enumerate() {
            *b = (i % 7) as u8 + 9;
        }
        // En-tête.
        img[0..4].copy_from_slice(&MAGIC);
        img[4..8].copy_from_slice(&3u32.to_be_bytes());
        img[20..24].copy_from_slice(&cb.to_be_bytes());
        img[24..32].copy_from_slice(&(expect.len() as u64).to_be_bytes());
        img[36..40].copy_from_slice(&1u32.to_be_bytes()); // l1_size
        img[40..48].copy_from_slice(&(cs as u64).to_be_bytes()); // L1 au cluster 1
        img[100..104].copy_from_slice(&104u32.to_be_bytes());
        // L1 -> L2 au cluster 2 (offset 1024).
        img[cs..cs + 8].copy_from_slice(&((2 * cs as u64) | (1 << 63)).to_be_bytes());
        // Données : brut en 3 (1536), brut en 4 (2048), compressé en 5 (2560).
        img[3 * cs..4 * cs].copy_from_slice(&expect[..cs]);
        img[4 * cs..5 * cs].copy_from_slice(&expect[4 * cs..]);
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&expect[cs..2 * cs]).unwrap();
        let z = enc.finish().unwrap();
        let host = img.len() as u64;
        img.extend_from_slice(&z);
        img.resize(img.len().div_ceil(512) * 512 + 512, 0);
        let nsect = (z.len() as u64 + (host & 511)).div_ceil(512) - 1;
        let x = 62 - (cb - 8);
        let l2_compressed = COMPRESSED | (nsect << x) | host;
        let mut l2 = vec![0u8; cs];
        l2[0..8].copy_from_slice(&((3 * cs as u64) | (1 << 63)).to_be_bytes());
        l2[8..16].copy_from_slice(&l2_compressed.to_be_bytes());
        l2[16..24].copy_from_slice(&(ZERO_FLAG | (1 << 63)).to_be_bytes());
        l2[32..40].copy_from_slice(&((4 * cs as u64) | (1 << 63)).to_be_bytes());
        img[2 * cs..3 * cs].copy_from_slice(&l2);
        (img, expect)
    }

    #[test]
    fn convertit_brut_compresse_zero_et_absent() {
        let d = tempfile::tempdir().unwrap();
        let (img, expect) = sample();
        let src = d.path().join("a.qcow2");
        std::fs::write(&src, &img).unwrap();
        assert!(is_qcow2(&src));
        assert_eq!(virtual_size(&src).unwrap(), expect.len() as u64);
        let dst = d.path().join("a.raw");
        let n = convert_to_raw(&src, &dst, 0).unwrap();
        assert_eq!(n, expect.len() as u64);
        assert_eq!(std::fs::read(&dst).unwrap(), expect);
        // Agrandissement et refus d'écraser.
        let dst2 = d.path().join("b.raw");
        assert_eq!(convert_to_raw(&src, &dst2, 1 << 20).unwrap(), 1 << 20);
        assert!(convert_to_raw(&src, &dst2, 0).is_err());
        assert_eq!(
            std::fs::metadata(&dst2).unwrap().len(),
            1 << 20,
            "non écrasé"
        );
    }

    #[test]
    fn refuse_fichier_de_base_et_non_qcow2() {
        let d = tempfile::tempdir().unwrap();
        let (mut img, _) = sample();
        img[8..16].copy_from_slice(&1000u64.to_be_bytes());
        img[16..20].copy_from_slice(&4u32.to_be_bytes());
        let src = d.path().join("b.qcow2");
        std::fs::write(&src, &img).unwrap();
        let dst = d.path().join("b.raw");
        let e = convert_to_raw(&src, &dst, 0).unwrap_err().to_string();
        assert!(e.contains("fichier de base"), "{e}");
        assert!(!dst.exists(), "pas de sortie partielle");
        let raw = d.path().join("c.img");
        std::fs::write(&raw, b"pas un qcow2 du tout, vraiment pas, non non").unwrap();
        assert!(!is_qcow2(&raw));
        assert!(convert_to_raw(&raw, &d.path().join("c.raw"), 0).is_err());
    }
}
