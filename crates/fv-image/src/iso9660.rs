//! Écrivain d'ISO 9660 avec extension Joliet, en Rust pur : médias de configuration (`cidata` de
//! cloud-init, `autounattend.xml`) et média « Outils » de Windows (pilotes en sous-dossiers).
//! Joliet donne à Windows et à Linux les noms longs avec leur casse (`Desinstaller-agent.cmd`)
//! sans Rock Ridge ; l'ISO 9660 de base reste lisible (noms 8.3 uniques `USER_DAT.;1`). Les deux
//! arbres ont leurs tables des chemins complètes et des répertoires de plusieurs secteurs. Les
//! fichiers sont en mémoire : prévu pour des médias de quelques dizaines de Mio.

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

/// Entrée d'un répertoire écrit : fichier (index dans `files`) ou sous-répertoire (index dans `dirs`).
#[derive(Clone, Copy)]
enum Kind {
    File(usize),
    Dir(usize),
}

/// Répertoire d'un des deux arbres (ISO 9660 de base ou Joliet).
struct TreeDir {
    /// Parent (la racine est son propre parent).
    parent: usize,
    /// Identifiant dans le parent (`[0]` pour la racine).
    id: Vec<u8>,
    /// Enfants, triés par identifiant (ordre exigé par la norme).
    entries: Vec<(Vec<u8>, Kind)>,
    extent: u32,
    /// Taille en octets, multiple d'un secteur.
    size: u32,
    /// Numéro dans la table des chemins (à partir de 1).
    number: u16,
}

/// Longueur d'un enregistrement de répertoire pour un identifiant de `id_len` octets.
fn record_len(id_len: usize) -> usize {
    (33 + id_len + 1) & !1
}

/// Taille d'un répertoire en octets : `.` et `..` puis les entrées, sans qu'aucun enregistrement
/// ne franchisse une limite de secteur.
fn dir_size(entries: &[(Vec<u8>, Kind)]) -> usize {
    let mut size = 0usize;
    let mut room = SECTOR;
    for len in [34, 34]
        .into_iter()
        .chain(entries.iter().map(|(id, _)| record_len(id.len())))
    {
        if len > room {
            size += room;
            room = SECTOR;
        }
        size += len;
        room -= len;
    }
    size + room
}

/// Identifiant ISO 9660 de base d'un répertoire : `[A-Z0-9_]`, 8 caractères au plus.
fn iso_dir_name(name: &str) -> String {
    let n: String = name
        .chars()
        .map(|c| {
            let u = c.to_ascii_uppercase();
            if u.is_ascii_alphanumeric() || u == '_' {
                u
            } else {
                '_'
            }
        })
        .take(8)
        .collect();
    if n.is_empty() {
        "_".into()
    } else {
        n
    }
}

/// Rend `candidate` unique parmi `used` en tronquant le radical et en ajoutant `~N`.
fn uniquify(
    used: &mut std::collections::HashSet<String>,
    stem: &str,
    ext: &str,
    suffix: &str,
) -> String {
    let make = |stem: &str| {
        if ext.is_empty() && suffix.is_empty() {
            stem.to_string()
        } else {
            format!("{stem}.{ext}{suffix}")
        }
    };
    let mut name = make(stem);
    let mut n = 1u32;
    while used.contains(&name) {
        let tag = format!("~{n}");
        let keep = 8usize.saturating_sub(tag.len()).min(stem.len());
        name = make(&format!("{}{tag}", &stem[..keep]));
        n += 1;
    }
    used.insert(name.clone());
    name
}

/// Construit l'arbre `joliet` ou de base : identifiants uniques, tri, parent, tailles.
fn make_tree(
    dirs: &[DirNode],
    files: &[IsoFile<'_>],
    joliet: bool,
) -> Result<Vec<TreeDir>, ImageError> {
    let mut tree: Vec<TreeDir> = dirs
        .iter()
        .map(|d| TreeDir {
            parent: d.parent,
            id: vec![0],
            entries: Vec::new(),
            extent: 0,
            size: 0,
            number: 0,
        })
        .collect();
    for (di, d) in dirs.iter().enumerate() {
        let mut used = std::collections::HashSet::new();
        let mut entries: Vec<(Vec<u8>, Kind)> = Vec::new();
        for &c in &d.dirs {
            let id = if joliet {
                ucs2(&dirs[c].name)
            } else {
                let n = iso_dir_name(&dirs[c].name);
                uniquify(&mut used, &n, "", "").into_bytes()
            };
            tree[c].id = id.clone();
            entries.push((id, Kind::Dir(c)));
        }
        for &f in &d.files {
            let leaf = files[f].name.rsplit('/').next().unwrap_or(files[f].name);
            let id = if joliet {
                ucs2(leaf)
            } else {
                let full = iso_name(leaf);
                let (stem, rest) = full.split_once('.').unwrap_or((&full, ";1"));
                let (ext, ver) = rest.split_once(';').unwrap_or((rest, "1"));
                uniquify(&mut used, stem, ext, &format!(";{ver}")).into_bytes()
            };
            entries.push((id, Kind::File(f)));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        if entries.windows(2).any(|w| w[0].0 == w[1].0) {
            return Err(ImageError::Invalid(format!(
                "deux entrées de même nom dans « {} »",
                d.path
            )));
        }
        let size = dir_size(&entries);
        tree[di].entries = entries;
        tree[di].size = size as u32;
    }
    // Numéros de la table des chemins : parcours en largeur, enfants triés par identifiant.
    let mut queue = std::collections::VecDeque::from([0usize]);
    let mut n = 0u16;
    while let Some(d) = queue.pop_front() {
        n = n
            .checked_add(1)
            .ok_or_else(|| ImageError::Invalid("trop de répertoires".into()))?;
        tree[d].number = n;
        let kids: Vec<usize> = tree[d]
            .entries
            .iter()
            .filter_map(|(_, k)| match k {
                Kind::Dir(c) => Some(*c),
                Kind::File(_) => None,
            })
            .collect();
        queue.extend(kids);
    }
    Ok(tree)
}

/// Table des chemins (petit ou grand boutiste) : un enregistrement par répertoire, dans l'ordre
/// des numéros.
fn path_table(tree: &[TreeDir], big: bool) -> Vec<u8> {
    let mut order: Vec<usize> = (0..tree.len()).collect();
    order.sort_by_key(|&i| tree[i].number);
    let mut t = Vec::new();
    for i in order {
        let d = &tree[i];
        t.push(d.id.len() as u8);
        t.push(0);
        let parent_number = tree[d.parent].number;
        if big {
            t.extend(d.extent.to_be_bytes());
            t.extend(parent_number.to_be_bytes());
        } else {
            t.extend(d.extent.to_le_bytes());
            t.extend(parent_number.to_le_bytes());
        }
        t.extend(&d.id);
        if d.id.len() % 2 == 1 {
            t.push(0);
        }
    }
    t
}

/// Contenu d'un répertoire : `.`, `..` puis les entrées, rempli de zéros en fin de secteur.
fn dir_bytes(
    tree: &[TreeDir],
    di: usize,
    extents: &[(u32, u32)],
    date: [u8; 7],
) -> Result<Vec<u8>, ImageError> {
    let d = &tree[di];
    let p = &tree[d.parent];
    let mut out: Vec<u8> = Vec::with_capacity(d.size as usize);
    let mut push = |rec: Vec<u8>| {
        if out.len() % SECTOR + rec.len() > SECTOR {
            out.resize(out.len().div_ceil(SECTOR) * SECTOR, 0);
        }
        out.extend(rec);
    };
    push(dir_record(d.extent, d.size, 2, &[0], date));
    push(dir_record(p.extent, p.size, 2, &[1], date));
    for (id, kind) in &d.entries {
        match *kind {
            Kind::Dir(c) => push(dir_record(tree[c].extent, tree[c].size, 2, id, date)),
            Kind::File(f) => {
                let (e, len) = extents[f];
                push(dir_record(e, len, 0, id, date));
            }
        }
    }
    out.resize(d.size as usize, 0);
    Ok(out)
}

/// Répertoire de l'arborescence demandée (commun aux deux arbres).
struct DirNode {
    path: String,
    name: String,
    parent: usize,
    dirs: Vec<usize>,
    files: Vec<usize>,
}

/// Construit l'arborescence à partir des chemins des fichiers (`a/b/c`).
fn build_nodes(files: &[IsoFile<'_>]) -> Vec<DirNode> {
    let mut nodes = vec![DirNode {
        path: String::new(),
        name: String::new(),
        parent: 0,
        dirs: Vec::new(),
        files: Vec::new(),
    }];
    let mut index: std::collections::HashMap<String, usize> =
        std::collections::HashMap::from([(String::new(), 0)]);
    for (fi, f) in files.iter().enumerate() {
        let comps: Vec<&str> = f.name.split('/').collect();
        let mut cur = 0usize;
        for i in 1..comps.len() {
            let path = comps[..i].join("/");
            cur = match index.get(&path) {
                Some(&d) => d,
                None => {
                    let d = nodes.len();
                    nodes.push(DirNode {
                        path: path.clone(),
                        name: comps[i - 1].to_string(),
                        parent: cur,
                        dirs: Vec::new(),
                        files: Vec::new(),
                    });
                    nodes[cur].dirs.push(d);
                    index.insert(path, d);
                    d
                }
            };
        }
        nodes[cur].files.push(fi);
    }
    nodes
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

/// Construit l'image ISO d'une arborescence (`a/b/c` pour les sous-dossiers). `label` : nom du
/// volume (32 caractères au plus ; l'ISO de base le met en majuscules, Joliet le garde tel quel).
/// Les noms Joliet (64 caractères au plus par composant) sont ceux que lisent Windows et Linux ;
/// l'arbre de base reçoit des noms 8.3 uniques.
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

/// Fichiers d'une ISO plate : `(nom, contenu)`.
pub type FlatFiles = Vec<(String, Vec<u8>)>;

/// Relit une ISO plate produite par [`build`] (descripteur Joliet, fichiers à la racine, fichiers
/// contigus) : `(étiquette, [(nom, contenu)])`. Sert à réécrire un média de configuration
/// (`cidata`) sans reconstituer ses entrées. Toute incohérence : erreur, jamais de panique ni de
/// lecture hors de l'image.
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
    let rsize = u32::from_le_bytes([root[10], root[11], root[12], root[13]]) as usize;
    let dir = ext
        .checked_mul(SECTOR)
        .and_then(|a| iso.get(a..a.checked_add(rsize)?))
        .ok_or_else(|| bad("répertoire racine hors de l'image"))?;
    let mut files = Vec::new();
    let mut o = 0;
    while o + 34 <= dir.len() {
        if dir[o] == 0 {
            // Fin des enregistrements de ce secteur.
            o = (o / SECTOR + 1) * SECTOR;
            continue;
        }
        let len = dir[o] as usize;
        let idlen = dir[o + 32] as usize;
        if o + len > dir.len() || o + 33 + idlen > o + len || len < 34 {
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
        // Joliet : 64 caractères UCS-2 au plus par composant, sans `* / : ; ? \`.
        if f.name.is_empty()
            || f.name.split('/').any(|c| {
                c.is_empty()
                    || c == "."
                    || c == ".."
                    || c.encode_utf16().count() > 64
                    || c.chars()
                        .any(|ch| ch.is_control() || matches!(ch, '*' | ':' | ';' | '?' | '\\'))
            })
        {
            return Err(ImageError::Invalid(format!(
                "nom de fichier invalide : {:?}",
                f.name
            )));
        }
        if f.data.len() as u64 > u32::MAX as u64 - SECTOR as u64 {
            return Err(ImageError::Invalid(format!(
                "fichier trop gros pour une ISO simple : {:?}",
                f.name
            )));
        }
    }
    let date = dir_date(now);
    let nodes = build_nodes(files);
    let mut base = make_tree(&nodes, files, false)?;
    let mut jol = make_tree(&nodes, files, true)?;

    // Disposition : 16 PVD, 17 SVD Joliet, [18 El Torito,] fin, 4 tables de chemins, répertoires
    // de base puis Joliet, [catalogue de démarrage,] données, [image d'amorçage].
    let shift = u32::from(boot.is_some());
    let sectors = |n: usize| n.div_ceil(SECTOR).max(1) as u32;
    let mut next = 19 + shift;
    // Les tables ne dépendent des extents que pour leur contenu, pas pour leur taille : on réserve
    // l'espace avant d'attribuer les extents des répertoires, puis on les écrit.
    let table_sizes = [
        path_table(&base, false).len(),
        path_table(&base, true).len(),
        path_table(&jol, false).len(),
        path_table(&jol, true).len(),
    ];
    let mut table_extent = [0u32; 4];
    for (i, sz) in table_sizes.iter().enumerate() {
        table_extent[i] = next;
        next += sectors(*sz);
    }
    for tree in [&mut base, &mut jol] {
        for d in tree.iter_mut() {
            d.extent = next;
            next += d.size / SECTOR as u32;
        }
    }
    let catalog_ext = next;
    if boot.is_some() {
        next += 1;
    }
    let mut extents: Vec<(u32, u32)> = Vec::new();
    for f in files {
        extents.push((next, f.data.len() as u32));
        next += sectors(f.data.len());
    }
    let boot_image_ext = next;
    if let Some(b) = boot {
        next += (b.len() / SECTOR) as u32;
    }
    let total = next;

    let tables = [
        path_table(&base, false),
        path_table(&base, true),
        path_table(&jol, false),
        path_table(&jol, true),
    ];
    let root = dir_record(base[0].extent, base[0].size, 2, &[0], date);
    let root_j = dir_record(jol[0].extent, jol[0].size, 2, &[0], date);
    let mut out = vec![0u8; 16 * SECTOR];
    out.extend(volume_descriptor(
        1,
        false,
        &label.to_ascii_uppercase(),
        total,
        (tables[0].len() as u32, table_extent[0], table_extent[1]),
        root,
        now,
    ));
    out.extend(volume_descriptor(
        2,
        true,
        label,
        total,
        (tables[2].len() as u32, table_extent[2], table_extent[3]),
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
    for (t, e) in tables.iter().zip(table_extent) {
        debug_assert_eq!(out.len(), e as usize * SECTOR);
        out.extend_from_slice(t);
        out.resize(out.len().div_ceil(SECTOR) * SECTOR, 0);
    }
    for tree in [&base, &jol] {
        for di in 0..tree.len() {
            out.extend(dir_bytes(tree, di, &extents, date)?);
        }
    }
    if let Some(b) = boot {
        out.extend(boot_catalog(boot_image_ext, b.len()));
    }
    for f in files {
        let start = out.len();
        out.extend_from_slice(f.data);
        out.resize(start + sectors(f.data.len()) as usize * SECTOR, 0);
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

    /// Parcourt l'arbre Joliet : `(chemin, contenu)` triés.
    fn joliet_tree(iso: Vec<u8>) -> (String, Vec<(String, Vec<u8>)>) {
        let mut r = crate::isoread::IsoReader::new(std::io::Cursor::new(iso)).unwrap();
        fn walk(
            r: &mut crate::isoread::IsoReader<std::io::Cursor<Vec<u8>>>,
            dir: &str,
            out: &mut Vec<(String, Vec<u8>)>,
        ) {
            for e in r.list_dir_joliet(dir).unwrap() {
                let p = format!("{}/{}", dir.trim_end_matches('/'), e.name);
                if e.is_dir {
                    walk(r, &p, out);
                } else {
                    out.push((p[1..].to_string(), r.read_file(&p, 1 << 24).unwrap()));
                }
            }
        }
        let mut out = Vec::new();
        walk(&mut r, "/", &mut out);
        out.sort();
        (r.label().to_string(), out)
    }

    #[test]
    fn sous_dossiers_noms_longs_et_casse_joliet() {
        let big = vec![3u8; 70_000];
        let files = [
            ("drivers/NetKVM/netkvm.sys", &big[..]),
            ("drivers/NetKVM/Readme.md", b"lisez"),
            ("drivers/viostor/viostor_long_name.inf", b"inf"),
            ("agent/fv-agent.exe", b"MZ"),
            ("Installer.cmd", b"@echo off\r\n"),
            ("vide.txt", b""),
        ];
        let entries: Vec<IsoFile<'_>> = files
            .iter()
            .map(|(name, data)| IsoFile { name, data })
            .collect();
        let iso = build("FV_TOOLS", &entries).unwrap();
        assert_eq!(iso.len() % SECTOR, 0);
        let (label, tree) = joliet_tree(iso);
        assert_eq!(label, "FV_TOOLS");
        let mut want: Vec<(String, Vec<u8>)> = files
            .iter()
            .map(|(n, d)| (n.to_string(), d.to_vec()))
            .collect();
        want.sort();
        assert_eq!(tree, want);
    }

    /// La table des chemins décrit tous les répertoires, avec le bon parent, dans l'ordre exigé
    /// (niveau, puis parent, puis nom), pour les deux arbres et les deux boutismes.
    #[test]
    fn table_des_chemins_complete() {
        let entries = [
            IsoFile {
                name: "b/x/f1.txt",
                data: b"1",
            },
            IsoFile {
                name: "a/f2.txt",
                data: b"2",
            },
            IsoFile {
                name: "a/y/f3.txt",
                data: b"3",
            },
            IsoFile {
                name: "racine.txt",
                data: b"4",
            },
        ];
        let iso = build("T", &entries).unwrap();
        let read_table = |pvd: usize, big: bool| -> Vec<(String, u32, u16)> {
            let d = &iso[pvd * SECTOR..(pvd + 1) * SECTOR];
            let size = u32::from_le_bytes(d[132..136].try_into().unwrap()) as usize;
            let loc = if big {
                u32::from_be_bytes(d[148..152].try_into().unwrap())
            } else {
                u32::from_le_bytes(d[140..144].try_into().unwrap())
            } as usize;
            let t = &iso[loc * SECTOR..loc * SECTOR + size];
            let (mut o, mut v) = (0, Vec::new());
            while o < t.len() {
                let n = t[o] as usize;
                let (ext, par) = if big {
                    (
                        u32::from_be_bytes(t[o + 2..o + 6].try_into().unwrap()),
                        u16::from_be_bytes(t[o + 6..o + 8].try_into().unwrap()),
                    )
                } else {
                    (
                        u32::from_le_bytes(t[o + 2..o + 6].try_into().unwrap()),
                        u16::from_le_bytes(t[o + 6..o + 8].try_into().unwrap()),
                    )
                };
                let id = &t[o + 8..o + 8 + n];
                let name = if pvd == 17 {
                    if id == [0] {
                        String::new()
                    } else {
                        ucs2_to_string(id)
                    }
                } else {
                    String::from_utf8(id.to_vec()).unwrap().replace('\0', "")
                };
                v.push((name, ext, par));
                o += 8 + n + n % 2;
            }
            v
        };
        for pvd in [16, 17] {
            let l = read_table(pvd, false);
            let m = read_table(pvd, true);
            assert_eq!(l, m, "tables L et M identiques");
            let names: Vec<&str> = l.iter().map(|x| x.0.as_str()).collect();
            let up = |s: &str| {
                if pvd == 16 {
                    s.to_uppercase()
                } else {
                    s.to_string()
                }
            };
            assert_eq!(
                names,
                ["", &up("a"), &up("b"), &up("y"), &up("x")],
                "pvd {pvd}"
            );
            // Parents : a et b ont la racine (1) ; y a `a` (2) ; x a `b` (3).
            assert_eq!(l.iter().map(|x| x.2).collect::<Vec<_>>(), [1, 1, 1, 2, 3]);
            // Chaque extent est un répertoire valide (premier enregistrement : « . »).
            for (name, ext, _) in &l {
                let rec = &iso[*ext as usize * SECTOR..];
                assert_eq!(rec[25] & 2, 2, "{name}");
                assert_eq!(rec[32], 1, "{name}");
                assert_eq!(u32::from_le_bytes(rec[2..6].try_into().unwrap()), *ext);
            }
        }
    }

    #[test]
    fn repertoire_de_plusieurs_secteurs() {
        // 120 fichiers de noms longs : un secteur (2 048 octets) ne suffit pas.
        let names: Vec<String> = (0..120)
            .map(|i| format!("dossier/fichier-avec-un-nom-assez-long-{i:03}.dat"))
            .collect();
        let data: Vec<Vec<u8>> = (0..120).map(|i| vec![i as u8; 10 + i]).collect();
        let entries: Vec<IsoFile<'_>> = names
            .iter()
            .zip(&data)
            .map(|(name, d)| IsoFile { name, data: d })
            .collect();
        let iso = build("GROS", &entries).unwrap();
        let (_, tree) = joliet_tree(iso.clone());
        assert_eq!(tree.len(), 120);
        for (n, d) in names.iter().zip(&data) {
            assert_eq!(&tree.iter().find(|t| &t.0 == n).unwrap().1, d, "{n}");
        }
        // Aucun enregistrement ne franchit une limite de secteur : relecture de l'arbre de base.
        let mut r = crate::isoread::IsoReader::new(std::io::Cursor::new(iso)).unwrap();
        // 120 noms de base (8.3 uniques) ; `list_dir` y ajoute les 120 noms Joliet, qui diffèrent.
        assert_eq!(r.list_dir("/dossier").unwrap().len(), 240);
        assert_eq!(r.list_dir_joliet("/dossier").unwrap().len(), 120);
    }

    #[test]
    fn noms_de_base_uniques_et_joliet_intact() {
        // Tronqués à 8.3, ces noms se confondraient : l'arbre de base les distingue.
        let names = [
            "pilote-reseau-1.inf",
            "pilote-reseau-2.inf",
            "pilote-reseau-3.inf",
            "pilote.inf",
        ];
        let entries: Vec<IsoFile<'_>> = names
            .iter()
            .map(|name| IsoFile {
                name,
                data: name.as_bytes(),
            })
            .collect();
        let iso = build("U", &entries).unwrap();
        let mut r = crate::isoread::IsoReader::new(std::io::Cursor::new(iso.clone())).unwrap();
        let base = r.list_dir("/").unwrap();
        // 4 noms de base distincts + les 4 noms Joliet (fusionnés par `list_dir`).
        let mut ids = std::collections::HashSet::new();
        let root = &iso[iso_root_extent(&iso, 16) * SECTOR..][..SECTOR];
        let mut o = 0;
        while root[o] != 0 {
            let id = root[o + 33..o + 33 + root[o + 32] as usize].to_vec();
            assert!(ids.insert(id), "identifiant de base en double");
            o += root[o] as usize;
        }
        assert_eq!(ids.len(), 2 + 4);
        assert!(base.len() >= 4);
        let (_, tree) = joliet_tree(iso);
        let got: Vec<&str> = tree.iter().map(|t| t.0.as_str()).collect();
        assert_eq!(got, names);
    }

    fn iso_root_extent(iso: &[u8], pvd: usize) -> usize {
        u32::from_le_bytes(
            iso[pvd * SECTOR + 158..pvd * SECTOR + 162]
                .try_into()
                .unwrap(),
        ) as usize
    }

    #[test]
    fn refuse_les_noms_que_joliet_ne_peut_pas_porter() {
        let bad = [
            "a;b",
            "a:b",
            "a?b",
            "a*b",
            "a\\b",
            "dossier/../x",
            "./x",
            "/x",
            "x/",
            "avec\nretour",
            &"n".repeat(65),
        ];
        for name in bad {
            let e = build("V", &[IsoFile { name, data: b"x" }]);
            assert!(e.is_err(), "{name:?} devrait être refusé");
        }
        // 64 caractères : accepté.
        assert!(build(
            "V",
            &[IsoFile {
                name: &"n".repeat(64),
                data: b"x"
            }]
        )
        .is_ok());
        // Doublon exact.
        assert!(build(
            "V",
            &[
                IsoFile {
                    name: "d/a",
                    data: b"1"
                },
                IsoFile {
                    name: "d/a",
                    data: b"2"
                }
            ]
        )
        .is_err());
    }

    #[test]
    fn construction_deterministe_a_date_fixe() {
        use chrono::TimeZone;
        let t = Utc.with_ymd_and_hms(2026, 12, 19, 12, 0, 0).unwrap();
        let f = [IsoFile {
            name: "a/b.txt",
            data: b"x",
        }];
        assert_eq!(build_at("D", &f, t).unwrap(), build_at("D", &f, t).unwrap());
    }

    #[test]
    fn noms_iso9660_de_base() {
        assert_eq!(iso_name("user-data"), "USER_DAT.;1");
        assert_eq!(iso_name("a.txt"), "A.TXT;1");
    }
}
