//! Écrivain d'ISO 9660 avec extension Joliet, en Rust pur : un répertoire racine plat de petits
//! fichiers (médias de configuration comme le `cidata` de cloud-init). Joliet donne à Linux les
//! noms longs en minuscules (`user-data`) sans Rock Ridge ; l'ISO 9660 de base reste lisible
//! (noms `USER_DATA.;1`).

use chrono::{DateTime, Datelike, Timelike, Utc};

use crate::ImageError;

const SECTOR: usize = 2048;

/// Un fichier du répertoire racine.
pub struct IsoFile<'a> {
    pub name: &'a str,
    pub data: &'a [u8],
}

fn both32(v: u32) -> [u8; 8] {
    let mut b = [0u8; 8];
    b[..4].copy_from_slice(&v.to_le_bytes());
    b[4..].copy_from_slice(&v.to_be_bytes());
    b
}
fn both16(v: u16) -> [u8; 4] {
    let mut b = [0u8; 4];
    b[..2].copy_from_slice(&v.to_le_bytes());
    b[2..].copy_from_slice(&v.to_be_bytes());
    b
}

fn padded(s: &str, n: usize) -> Vec<u8> {
    let mut v = s.as_bytes().to_vec();
    v.resize(n, b' ');
    v
}

fn ucs2(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect()
}

fn ucs2_padded(s: &str, n: usize) -> Vec<u8> {
    let mut v = ucs2(s);
    v.truncate(n);
    while v.len() < n {
        v.extend_from_slice(&[0, 0x20]);
    }
    v
}

fn dir_date(t: DateTime<Utc>) -> [u8; 7] {
    [
        (t.year() - 1900) as u8,
        t.month() as u8,
        t.day() as u8,
        t.hour() as u8,
        t.minute() as u8,
        t.second() as u8,
        0,
    ]
}

fn long_date(t: DateTime<Utc>) -> Vec<u8> {
    let mut s = format!(
        "{:04}{:02}{:02}{:02}{:02}{:02}00",
        t.year(),
        t.month(),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
    .into_bytes();
    s.push(0);
    s
}

/// Nom de base ISO 9660 niveau 1 : majuscules, `[A-Z0-9_]`, point, `;1`.
fn iso_name(name: &str) -> String {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let clean = |s: &str, n: usize| -> String {
        s.chars()
            .map(|c| {
                let u = c.to_ascii_uppercase();
                if u.is_ascii_alphanumeric() || u == '_' {
                    u
                } else {
                    '_'
                }
            })
            .take(n)
            .collect()
    };
    format!("{}.{};1", clean(stem, 8), clean(ext, 3))
}

fn dir_record(extent: u32, size: u32, flags: u8, id: &[u8], date: [u8; 7]) -> Vec<u8> {
    let mut len = 33 + id.len();
    if len % 2 == 1 {
        len += 1;
    }
    let mut r = vec![0u8; len];
    r[0] = len as u8;
    r[2..10].copy_from_slice(&both32(extent));
    r[10..18].copy_from_slice(&both32(size));
    r[18..25].copy_from_slice(&date);
    r[25] = flags;
    r[28..32].copy_from_slice(&both16(1));
    r[32] = id.len() as u8;
    r[33..33 + id.len()].copy_from_slice(id);
    r
}

fn dir_sector(
    self_extent: u32,
    entries: &[(Vec<u8>, u32, u32)],
    date: [u8; 7],
) -> Result<Vec<u8>, ImageError> {
    let mut s = Vec::new();
    s.extend(dir_record(self_extent, SECTOR as u32, 2, &[0], date));
    s.extend(dir_record(self_extent, SECTOR as u32, 2, &[1], date));
    for (id, extent, size) in entries {
        s.extend(dir_record(*extent, *size, 0, id, date));
    }
    if s.len() > SECTOR {
        return Err(ImageError::Invalid(
            "trop de fichiers pour un répertoire d'un secteur".into(),
        ));
    }
    s.resize(SECTOR, 0);
    Ok(s)
}

fn path_table(extent: u32, big: bool) -> Vec<u8> {
    let mut t = vec![1u8, 0];
    if big {
        t.extend(extent.to_be_bytes());
        t.extend(1u16.to_be_bytes());
    } else {
        t.extend(extent.to_le_bytes());
        t.extend(1u16.to_le_bytes());
    }
    t.extend([0, 0]); // identifiant de la racine + remplissage
    t
}

#[allow(clippy::too_many_arguments)]
fn volume_descriptor(
    kind: u8,
    joliet: bool,
    label: &str,
    total_sectors: u32,
    (path_size, lpath, mpath): (u32, u32, u32),
    root: Vec<u8>,
    now: DateTime<Utc>,
) -> Vec<u8> {
    let mut d = vec![0u8; SECTOR];
    d[0] = kind;
    d[1..6].copy_from_slice(b"CD001");
    d[6] = 1;
    let text = |s: &str, n: usize| {
        if joliet {
            ucs2_padded(s, n)
        } else {
            padded(s, n)
        }
    };
    d[8..40].copy_from_slice(&text("", 32));
    d[40..72].copy_from_slice(&text(label, 32));
    d[80..88].copy_from_slice(&both32(total_sectors));
    if joliet {
        d[88..91].copy_from_slice(b"%/E");
    }
    d[120..124].copy_from_slice(&both16(1));
    d[124..128].copy_from_slice(&both16(1));
    d[128..132].copy_from_slice(&both16(SECTOR as u16));
    d[132..140].copy_from_slice(&both32(path_size));
    d[140..144].copy_from_slice(&lpath.to_le_bytes());
    d[148..152].copy_from_slice(&mpath.to_be_bytes());
    d[156..156 + 34].copy_from_slice(&root[..34]);
    for (o, n) in [(190, 128), (318, 128), (446, 128), (574, 128)] {
        d[o..o + n].copy_from_slice(&text("", n));
    }
    for o in [702, 739, 776] {
        d[o..o + 37].copy_from_slice(&padded("", 37));
    }
    d[813..830].copy_from_slice(&long_date(now));
    d[830..847].copy_from_slice(&long_date(now));
    d[847..864].copy_from_slice(b"0000000000000000\0");
    d[864..881].copy_from_slice(&long_date(now));
    d[881] = 1;
    d
}

/// Construit l'image ISO d'un répertoire plat. `label` : nom du volume (32 caractères au plus ;
/// l'ISO de base le met en majuscules, Joliet le garde tel quel).
pub fn build(label: &str, files: &[IsoFile<'_>]) -> Result<Vec<u8>, ImageError> {
    build_at(label, files, Utc::now())
}

pub fn build_at(
    label: &str,
    files: &[IsoFile<'_>],
    now: DateTime<Utc>,
) -> Result<Vec<u8>, ImageError> {
    if label.is_empty() || label.len() > 16 || !label.is_ascii() {
        return Err(ImageError::Invalid(format!(
            "nom de volume invalide : {label:?}"
        )));
    }
    for f in files {
        if f.name.is_empty() || f.name.contains('/') || f.name.len() > 100 {
            return Err(ImageError::Invalid(format!(
                "nom de fichier invalide : {:?}",
                f.name
            )));
        }
    }
    let date = dir_date(now);
    // Disposition : 16 PVD, 17 SVD Joliet, 18 fin, 19-22 tables de chemins, 23-24 racines, 25+ données.
    const ROOT: u32 = 23;
    const ROOT_J: u32 = 24;
    let mut next = 25u32;
    let mut extents = Vec::new();
    for f in files {
        extents.push(next);
        next += (f.data.len().div_ceil(SECTOR)).max(1) as u32;
    }
    let total = next;

    let mut iso_entries: Vec<(Vec<u8>, u32, u32)> = files
        .iter()
        .zip(&extents)
        .map(|(f, e)| (iso_name(f.name).into_bytes(), *e, f.data.len() as u32))
        .collect();
    iso_entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut jol_entries: Vec<(Vec<u8>, u32, u32)> = files
        .iter()
        .zip(&extents)
        .map(|(f, e)| (ucs2(f.name), *e, f.data.len() as u32))
        .collect();
    jol_entries.sort_by(|a, b| a.0.cmp(&b.0));

    let root = dir_record(ROOT, SECTOR as u32, 2, &[0], date);
    let root_j = dir_record(ROOT_J, SECTOR as u32, 2, &[0], date);
    let pt = path_table(ROOT, false).len() as u32;

    let mut out = vec![0u8; 16 * SECTOR];
    out.extend(volume_descriptor(
        1,
        false,
        &label.to_ascii_uppercase(),
        total,
        (pt, 19, 20),
        root,
        now,
    ));
    out.extend(volume_descriptor(
        2,
        true,
        label,
        total,
        (pt, 21, 22),
        root_j,
        now,
    ));
    let mut term = vec![0u8; SECTOR];
    term[0] = 255;
    term[1..6].copy_from_slice(b"CD001");
    term[6] = 1;
    out.extend(term);
    for (extent, big) in [(ROOT, false), (ROOT, true), (ROOT_J, false), (ROOT_J, true)] {
        let mut t = path_table(extent, big);
        t.resize(SECTOR, 0);
        out.extend(t);
    }
    out.extend(dir_sector(ROOT, &iso_entries, date)?);
    out.extend(dir_sector(ROOT_J, &jol_entries, date)?);
    for f in files {
        out.extend_from_slice(f.data);
        let pad = (SECTOR - f.data.len() % SECTOR) % SECTOR;
        let pad = if f.data.is_empty() { SECTOR } else { pad };
        out.resize(out.len() + pad, 0);
    }
    debug_assert_eq!(out.len(), total as usize * SECTOR);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Relit l'ISO par Joliet (comme le fait Linux) : (nom, contenu).
    fn read_joliet(iso: &[u8]) -> (String, Vec<(String, Vec<u8>)>) {
        let svd = &iso[17 * SECTOR..18 * SECTOR];
        assert_eq!(&svd[1..6], b"CD001");
        assert_eq!(svd[0], 2);
        let label = ucs2_to_string(&svd[40..72]).trim().to_string();
        let root = &svd[156..190];
        let ext = u32::from_le_bytes(root[2..6].try_into().unwrap()) as usize;
        let dir = &iso[ext * SECTOR..(ext + 1) * SECTOR];
        let mut files = Vec::new();
        let mut o = 0;
        while o < SECTOR && dir[o] != 0 {
            let len = dir[o] as usize;
            let id = &dir[o + 33..o + 33 + dir[o + 32] as usize];
            if id != [0] && id != [1] {
                let e = u32::from_le_bytes(dir[o + 2..o + 6].try_into().unwrap()) as usize;
                let n = u32::from_le_bytes(dir[o + 10..o + 14].try_into().unwrap()) as usize;
                files.push((ucs2_to_string(id), iso[e * SECTOR..e * SECTOR + n].to_vec()));
            }
            o += len;
        }
        (label, files)
    }

    fn ucs2_to_string(b: &[u8]) -> String {
        let u: Vec<u16> = b
            .chunks(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&u).unwrap()
    }

    #[test]
    fn aller_retour_joliet() {
        let big = vec![7u8; 5000];
        let iso = build(
            "cidata",
            &[
                IsoFile {
                    name: "user-data",
                    data: b"#cloud-config\n",
                },
                IsoFile {
                    name: "meta-data",
                    data: b"instance-id: x\n",
                },
                IsoFile {
                    name: "network-config",
                    data: &big,
                },
                IsoFile {
                    name: "vide",
                    data: b"",
                },
            ],
        )
        .unwrap();
        assert_eq!(iso.len() % SECTOR, 0);
        assert_eq!(&iso[16 * SECTOR + 1..16 * SECTOR + 6], b"CD001");
        // Étiquette ISO de base en majuscules.
        assert_eq!(&iso[16 * SECTOR + 40..16 * SECTOR + 46], b"CIDATA");
        let (label, files) = read_joliet(&iso);
        assert_eq!(label, "cidata");
        let get = |n: &str| files.iter().find(|f| f.0 == n).unwrap().1.clone();
        assert_eq!(get("user-data"), b"#cloud-config\n");
        assert_eq!(get("meta-data"), b"instance-id: x\n");
        assert_eq!(get("network-config"), big);
        assert_eq!(get("vide"), b"");
    }

    #[test]
    fn refuse_noms_invalides() {
        assert!(build("", &[]).is_err());
        assert!(build(
            "a",
            &[IsoFile {
                name: "a/b",
                data: b""
            }]
        )
        .is_err());
    }

    #[test]
    fn noms_iso9660_de_base() {
        assert_eq!(iso_name("user-data"), "USER_DAT.;1");
        assert_eq!(iso_name("a.txt"), "A.TXT;1");
    }
}
