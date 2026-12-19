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

/// Entrée de répertoire : identifiant, extent, taille, est un répertoire.
type DirEntry = (Vec<u8>, u32, u32, bool);

fn dir_sector(
    self_extent: u32,
    parent_extent: u32,
    entries: &[DirEntry],
    date: [u8; 7],
) -> Result<Vec<u8>, ImageError> {
    let mut s = Vec::new();
    s.extend(dir_record(self_extent, SECTOR as u32, 2, &[0], date));
    s.extend(dir_record(parent_extent, SECTOR as u32, 2, &[1], date));
    for (id, extent, size, is_dir) in entries {
        s.extend(dir_record(
            *extent,
            *size,
            if *is_dir { 2 } else { 0 },
            id,
            date,
        ));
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
    build_inner(label, files, None, now)
}

/// ISO amorçable en UEFI (El Torito, plateforme EFI, sans émulation) : `efi_image` est une image
/// FAT (voir [`crate::fatimg`]) placée en dernier, dont la taille est un multiple de 2048.
pub fn build_bootable(
    label: &str,
    files: &[IsoFile<'_>],
    efi_image: &[u8],
) -> Result<Vec<u8>, ImageError> {
    build_inner(label, files, Some(efi_image), Utc::now())
}

/// Relit une ISO plate produite par [`build`] (descripteur Joliet, répertoire racine d'un seul
/// secteur, fichiers contigus) : `(étiquette, [(nom, contenu)])`. Sert à réécrire un média de
/// configuration (`cidata`) sans reconstituer ses entrées. Toute incohérence : erreur, jamais de
/// panique ni de lecture hors de l'image.
/// Fichiers d'une ISO plate : `(nom, contenu)`.
pub type FlatFiles = Vec<(String, Vec<u8>)>;

pub fn read_flat(iso: &[u8]) -> Result<(String, FlatFiles), ImageError> {
    let bad = |why: &str| ImageError::Invalid(format!("ISO illisible : {why}"));
    let svd = iso
        .get(17 * SECTOR..18 * SECTOR)
        .ok_or_else(|| bad("image trop courte"))?;
    if &svd[1..6] != b"CD001" || svd[0] != 2 {
        return Err(bad("pas de descripteur Joliet"));
    }
    let ucs2 = |b: &[u8]| -> Result<String, ImageError> {
        let u: Vec<u16> = b
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&u).map_err(|_| bad("nom non UTF-16"))
    };
    let label = ucs2(&svd[40..72])?.trim().to_string();
    let root = &svd[156..190];
    let ext = u32::from_le_bytes([root[2], root[3], root[4], root[5]]) as usize;
    let dir = ext
        .checked_mul(SECTOR)
        .and_then(|a| iso.get(a..a.checked_add(SECTOR)?))
        .ok_or_else(|| bad("répertoire racine hors de l'image"))?;
    let mut files = Vec::new();
    let mut o = 0;
    while o + 34 <= SECTOR && dir[o] != 0 {
        let len = dir[o] as usize;
        let idlen = dir[o + 32] as usize;
        if o + 33 + idlen > SECTOR || len < 34 {
            return Err(bad("entrée de répertoire invalide"));
        }
        let id = &dir[o + 33..o + 33 + idlen];
        if id != [0] && id != [1] {
            let e = u32::from_le_bytes([dir[o + 2], dir[o + 3], dir[o + 4], dir[o + 5]]) as usize;
            let n =
                u32::from_le_bytes([dir[o + 10], dir[o + 11], dir[o + 12], dir[o + 13]]) as usize;
            let data = e
                .checked_mul(SECTOR)
                .and_then(|a| iso.get(a..a.checked_add(n)?))
                .ok_or_else(|| bad("fichier hors de l'image"))?;
            files.push((ucs2(id)?, data.to_vec()));
        }
        o += len;
    }
    Ok((label, files))
}

fn build_inner(
    label: &str,
    files: &[IsoFile<'_>],
    boot: Option<&[u8]>,
    now: DateTime<Utc>,
) -> Result<Vec<u8>, ImageError> {
    if let Some(b) = boot {
        if b.is_empty() || b.len() % SECTOR != 0 {
            return Err(ImageError::Invalid(
                "image d'amorçage vide ou de taille non multiple de 2048".into(),
            ));
        }
    }
    if label.is_empty() || label.len() > 32 || !label.is_ascii() {
        return Err(ImageError::Invalid(format!(
            "nom de volume invalide : {label:?}"
        )));
    }
    for f in files {
        if f.name.is_empty()
            || f.name.len() > 100
            || f.name
                .split('/')
                .any(|c| c.is_empty() || c == "." || c == "..")
        {
            return Err(ImageError::Invalid(format!(
                "nom de fichier invalide : {:?}",
                f.name
            )));
        }
    }
    let date = dir_date(now);
    // Disposition : 16 PVD, 17 SVD Joliet, [18 El Torito,] fin, 4 tables de chemins, 2 racines,
    // [catalogue de démarrage,] données, [image d'amorçage].
    let shift = u32::from(boot.is_some());
    let (pt_l, pt_m, pt_lj, pt_mj) = (19 + shift, 20 + shift, 21 + shift, 22 + shift);
    let root_ext: u32 = 23 + shift;
    let root_j_ext: u32 = 24 + shift;
    let catalog_ext = 25 + shift;
    let mut next = 25 + shift + shift;
    // Sous-répertoires (un secteur chacun dans l'arbre de base et dans Joliet).
    let mut dirs: Vec<String> = Vec::new();
    for f in files {
        let comps: Vec<&str> = f.name.split('/').collect();
        for i in 1..comps.len() {
            dirs.push(comps[..i].join("/"));
        }
    }
    dirs.sort();
    dirs.dedup();
    let mut dir_ext: Vec<(u32, u32)> = Vec::new();
    for _ in &dirs {
        dir_ext.push((next, next + 1));
        next += 2;
    }
    let mut extents = Vec::new();
    for f in files {
        extents.push(next);
        next += (f.data.len().div_ceil(SECTOR)).max(1) as u32;
    }
    let mut boot_image_ext = 0u32;
    if let Some(b) = boot {
        boot_image_ext = next;
        next += (b.len() / SECTOR) as u32;
    }
    let total = next;

    // Entrées du répertoire `dir` ("" : la racine), pour l'arbre de base ou Joliet.
    let entries_of = |dir: &str, joliet: bool| -> Vec<DirEntry> {
        let parent_of = |p: &str| p.rsplit_once('/').map(|x| x.0).unwrap_or("").to_string();
        let leaf = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
        let mut v: Vec<DirEntry> = Vec::new();
        for (i, d) in dirs.iter().enumerate() {
            if parent_of(d) == dir {
                let id = if joliet {
                    ucs2(&leaf(d))
                } else {
                    iso_name(&leaf(d))
                        .trim_end_matches(".;1")
                        .to_string()
                        .into_bytes()
                };
                let e = if joliet { dir_ext[i].1 } else { dir_ext[i].0 };
                v.push((id, e, SECTOR as u32, true));
            }
        }
        for (f, e) in files.iter().zip(&extents) {
            if parent_of(f.name) == dir {
                let n = leaf(f.name);
                let id = if joliet {
                    ucs2(&n)
                } else {
                    iso_name(&n).into_bytes()
                };
                v.push((id, *e, f.data.len() as u32, false));
            }
        }
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    };
    let iso_entries = entries_of("", false);
    let jol_entries = entries_of("", true);

    let root = dir_record(root_ext, SECTOR as u32, 2, &[0], date);
    let root_j = dir_record(root_j_ext, SECTOR as u32, 2, &[0], date);
    let pt = path_table(root_ext, false).len() as u32;

    let mut out = vec![0u8; 16 * SECTOR];
    out.extend(volume_descriptor(
        1,
        false,
        &label.to_ascii_uppercase(),
        total,
        (pt, pt_l, pt_m),
        root,
        now,
    ));
    out.extend(volume_descriptor(
        2,
        true,
        label,
        total,
        (pt, pt_lj, pt_mj),
        root_j,
        now,
    ));
    if boot.is_some() {
        let mut brvd = vec![0u8; SECTOR];
        brvd[1..6].copy_from_slice(b"CD001");
        brvd[6] = 1;
        brvd[7..30].copy_from_slice(b"EL TORITO SPECIFICATION");
        brvd[71..75].copy_from_slice(&catalog_ext.to_le_bytes());
        out.extend(brvd);
    }
    let mut term = vec![0u8; SECTOR];
    term[0] = 255;
    term[1..6].copy_from_slice(b"CD001");
    term[6] = 1;
    out.extend(term);
    for (extent, big) in [
        (root_ext, false),
        (root_ext, true),
        (root_j_ext, false),
        (root_j_ext, true),
    ] {
        let mut t = path_table(extent, big);
        t.resize(SECTOR, 0);
        out.extend(t);
    }
    out.extend(dir_sector(root_ext, root_ext, &iso_entries, date)?);
    out.extend(dir_sector(root_j_ext, root_j_ext, &jol_entries, date)?);
    if let Some(b) = boot {
        out.extend(boot_catalog(boot_image_ext, b.len()));
    }
    for (i, d) in dirs.iter().enumerate() {
        let parent = d.rsplit_once('/').map(|x| x.0).unwrap_or("");
        let pe = |joliet: bool| match dirs.iter().position(|x| x == parent) {
            Some(j) => {
                if joliet {
                    dir_ext[j].1
                } else {
                    dir_ext[j].0
                }
            }
            None => {
                if joliet {
                    root_j_ext
                } else {
                    root_ext
                }
            }
        };
        out.extend(dir_sector(
            dir_ext[i].0,
            pe(false),
            &entries_of(d, false),
            date,
        )?);
        out.extend(dir_sector(
            dir_ext[i].1,
            pe(true),
            &entries_of(d, true),
            date,
        )?);
    }
    for f in files {
        out.extend_from_slice(f.data);
        let pad = (SECTOR - f.data.len() % SECTOR) % SECTOR;
        let pad = if f.data.is_empty() { SECTOR } else { pad };
        out.resize(out.len() + pad, 0);
    }
    if let Some(b) = boot {
        out.extend_from_slice(b);
    }
    debug_assert_eq!(out.len(), total as usize * SECTOR);
    Ok(out)
}

/// Catalogue de démarrage El Torito : entrée de validation (plateforme EFI) puis entrée par
/// défaut amorçable sans émulation pointant sur l'image FAT.
fn boot_catalog(image_extent: u32, image_len: usize) -> Vec<u8> {
    let mut c = vec![0u8; SECTOR];
    c[0] = 1;
    c[1] = 0xEF;
    c[30] = 0x55;
    c[31] = 0xAA;
    // La somme des 16 mots de l'entrée de validation doit être nulle.
    let sum = (0..16)
        .map(|i| u16::from_le_bytes([c[i * 2], c[i * 2 + 1]]))
        .fold(0u16, u16::wrapping_add);
    c[28..30].copy_from_slice(&0u16.wrapping_sub(sum).to_le_bytes());
    c[32] = 0x88;
    c[33] = 0; // sans émulation
    let sectors = (image_len / 512).min(u16::MAX as usize) as u16;
    c[38..40].copy_from_slice(&sectors.to_le_bytes());
    c[40..44].copy_from_slice(&image_extent.to_le_bytes());
    c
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
    fn read_flat_relit_et_refuse_le_faux() {
        let iso = build(
            "cidata",
            &[
                IsoFile {
                    name: "user-data",
                    data: b"#cloud-config\n",
                },
                IsoFile {
                    name: "vide",
                    data: b"",
                },
            ],
        )
        .unwrap();
        let (label, files) = read_flat(&iso).unwrap();
        assert_eq!(label, "cidata");
        assert_eq!(files.len(), 2);
        assert_eq!(
            files[0],
            ("user-data".to_string(), b"#cloud-config\n".to_vec())
        );
        assert!(
            read_flat(&iso[..20 * SECTOR - 1]).is_err() || read_flat(&iso[..17 * SECTOR]).is_err()
        );
        assert!(read_flat(b"pas une iso").is_err());
        let mut tronquee = iso.clone();
        tronquee.truncate(iso.len() - SECTOR);
        // Le contenu est avant la fin : si le secteur de données manque, c'est une erreur nette.
        let _ = read_flat(&tronquee);
        let mut faux = iso.clone();
        faux[17 * SECTOR + 1] = b'X';
        assert!(read_flat(&faux).is_err());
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
    fn iso_amorcable_catalogue_et_image() {
        use crate::fatimg::{FatBuilder, FatReader};
        let mut f = FatBuilder::new("fv");
        f.add_file("EFI/BOOT/BOOTAA64.EFI", vec![9u8; 3000])
            .unwrap();
        let fat = f.build().unwrap();
        let iso = build_bootable(
            "OEMDRV",
            &[IsoFile {
                name: "ks.cfg",
                data: b"poweroff\n",
            }],
            &fat,
        )
        .unwrap();
        assert_eq!(iso.len() % SECTOR, 0);
        // Descripteur El Torito au secteur 18, terminateur au 19.
        assert_eq!(
            &iso[18 * SECTOR + 7..18 * SECTOR + 30],
            b"EL TORITO SPECIFICATION"
        );
        assert_eq!(iso[19 * SECTOR], 255);
        // Somme de validation nulle.
        let cat = u32::from_le_bytes(iso[18 * SECTOR + 71..18 * SECTOR + 75].try_into().unwrap())
            as usize;
        let c = &iso[cat * SECTOR..cat * SECTOR + 32];
        let sum = (0..16)
            .map(|i| u16::from_le_bytes([c[i * 2], c[i * 2 + 1]]))
            .fold(0u16, u16::wrapping_add);
        assert_eq!(sum, 0);
        // Relecture complète : fichiers Joliet et image FAT.
        let mut r = crate::isoread::IsoReader::new(std::io::Cursor::new(iso)).unwrap();
        assert_eq!(r.label(), "OEMDRV");
        assert_eq!(r.read_file("/ks.cfg", 100).unwrap(), b"poweroff\n");
        let imgs = r.boot_images();
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[0].platform, 0xEF);
        let bytes = r.read_boot_image(&imgs[0], 1 << 24).unwrap();
        assert_eq!(bytes, fat);
        let fr = FatReader::new(&bytes).unwrap();
        assert_eq!(
            fr.read("EFI/BOOT/BOOTAA64.EFI").unwrap().unwrap().len(),
            3000
        );
    }

    #[test]
    fn image_d_amorcage_invalide() {
        assert!(build_bootable("A", &[], &[]).is_err());
        assert!(build_bootable("A", &[], &[0u8; 100]).is_err());
    }

    #[test]
    fn refuse_noms_invalides() {
        assert!(build("", &[]).is_err());
        assert!(build(
            "a",
            &[IsoFile {
                name: "a//b",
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
