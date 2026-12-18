//! Images FAT en Rust pur (étape 16f) : un écrivain FAT16 (la partition système EFI du média
//! d'amorçage généré) et un lecteur FAT12/16/32 (l'image EFI d'une ISO de distribution, d'où l'on
//! extrait shim et GRUB signés).
//!
//! L'écrivain ne produit que des noms courts 8.3 (`EFI/BOOT/BOOTAA64.EFI`) : c'est tout ce que
//! demande l'UEFI. Le lecteur comprend aussi les noms longs (VFAT) et borne tout : taille de
//! fichier, longueur des chaînes de clusters (pas de boucle), nombre d'entrées.

use crate::ImageError;

const SS: usize = 512;

fn bad(msg: impl Into<String>) -> ImageError {
    ImageError::Invalid(msg.into())
}

// ---------------------------------------------------------------------------------------------
// Écrivain
// ---------------------------------------------------------------------------------------------

enum Node {
    Dir(Vec<(String, Node)>),
    File(Vec<u8>),
}

/// Arbre de fichiers à écrire dans une image FAT16.
pub struct FatBuilder {
    root: Node,
    label: String,
}

/// `BOOTAA64.EFI` -> `BOOTAA64EFI ` (11 octets, majuscules). Refuse tout nom hors 8.3.
fn short_name(name: &str) -> Result<[u8; 11], ImageError> {
    let up = name.to_ascii_uppercase();
    let (stem, ext) = up.rsplit_once('.').unwrap_or((up.as_str(), ""));
    let ok = |s: &str, max: usize| {
        s.len() <= max
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '$' | '~'))
    };
    if stem.is_empty() || !ok(stem, 8) || !ok(ext, 3) {
        return Err(bad(format!("nom FAT 8.3 invalide : « {name} »")));
    }
    let mut out = [b' '; 11];
    out[..stem.len()].copy_from_slice(stem.as_bytes());
    out[8..8 + ext.len()].copy_from_slice(ext.as_bytes());
    Ok(out)
}

impl FatBuilder {
    pub fn new(label: &str) -> Self {
        Self {
            root: Node::Dir(Vec::new()),
            label: label.to_ascii_uppercase(),
        }
    }

    fn dir_at<'a>(
        node: &'a mut Node,
        comps: &[&str],
    ) -> Result<&'a mut Vec<(String, Node)>, ImageError> {
        let Node::Dir(entries) = node else {
            return Err(bad("un fichier se trouve sur le chemin d'un dossier"));
        };
        let Some((first, rest)) = comps.split_first() else {
            return Ok(entries);
        };
        short_name(first)?;
        let key = first.to_ascii_uppercase();
        let i = match entries.iter().position(|(n, _)| *n == key) {
            Some(i) => i,
            None => {
                entries.push((key, Node::Dir(Vec::new())));
                entries.len() - 1
            }
        };
        Self::dir_at(&mut entries[i].1, rest)
    }

    /// Ajoute un fichier (`EFI/BOOT/BOOTAA64.EFI`) ; les dossiers sont créés au besoin.
    pub fn add_file(&mut self, path: &str, data: Vec<u8>) -> Result<(), ImageError> {
        let comps: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
        let (name, dirs) = comps.split_last().ok_or_else(|| bad("chemin vide"))?;
        short_name(name)?;
        let entries = Self::dir_at(&mut self.root, dirs)?;
        let key = name.to_ascii_uppercase();
        if entries.iter().any(|(n, _)| *n == key) {
            return Err(bad(format!("« {path} » existe déjà")));
        }
        entries.push((key, Node::File(data)));
        Ok(())
    }

    /// Construit l'image : FAT16, taille multiple de 2048 octets (secteur d'ISO).
    pub fn build(&self) -> Result<Vec<u8>, ImageError> {
        // Choix de la taille de cluster : 4085 <= clusters < 65525 (FAT16).
        for spc in [1usize, 2, 4, 8, 16, 32, 64] {
            let cb = SS * spc;
            let need = clusters_needed(&self.root, cb, true);
            let n = ((need * 5 / 4) + 64).max(4200);
            if n < 65_000 {
                return self.layout(spc, n);
            }
        }
        Err(bad("contenu trop gros pour une image FAT16"))
    }

    fn layout(&self, spc: usize, clusters: usize) -> Result<Vec<u8>, ImageError> {
        let cb = SS * spc;
        let fat_sectors = ((clusters + 2) * 2).div_ceil(SS);
        let root_entries = 512usize;
        let root_sectors = root_entries * 32 / SS;
        // Zone de données alignée sur 2048 octets (4 secteurs) : le décalage passe par les
        // secteurs réservés, le lecteur déduisant la zone de données de l'en-tête.
        let reserved = 4 + (2 * fat_sectors) % 4;
        let data_start = reserved + 2 * fat_sectors + root_sectors;
        debug_assert_eq!(data_start % 4, 0);
        let mut total = data_start + clusters * spc;
        while total % 4 != 0 {
            total += 1;
        }
        let mut img = vec![0u8; total * SS];
        let mut fat = vec![0u16; clusters + 2];
        fat[0] = 0xFFF8;
        fat[1] = 0xFFFF;
        let mut next = 2usize;

        // Écriture récursive ; renvoie (premier cluster, taille).
        struct Ctx<'a> {
            img: &'a mut Vec<u8>,
            fat: &'a mut Vec<u16>,
            next: &'a mut usize,
            data_start: usize,
            spc: usize,
            clusters: usize,
        }
        fn alloc(ctx: &mut Ctx<'_>, data: &[u8]) -> Result<u16, ImageError> {
            let cb = SS * ctx.spc;
            let n = data.len().div_ceil(cb).max(1);
            if *ctx.next + n > ctx.clusters + 2 {
                return Err(bad("image FAT pleine"));
            }
            let first = *ctx.next;
            for i in 0..n {
                let c = first + i;
                let off = (ctx.data_start + (c - 2) * ctx.spc) * SS;
                let chunk = &data[(i * cb).min(data.len())..((i + 1) * cb).min(data.len())];
                ctx.img[off..off + chunk.len()].copy_from_slice(chunk);
                ctx.fat[c] = if i + 1 == n { 0xFFFF } else { (c + 1) as u16 };
            }
            *ctx.next += n;
            Ok(first as u16)
        }
        fn entry(name: &[u8; 11], attr: u8, cluster: u16, size: u32) -> [u8; 32] {
            let mut e = [0u8; 32];
            e[..11].copy_from_slice(name);
            e[11] = attr;
            // Date fixe 2026-01-01 (reproductible).
            let date: u16 = ((2026 - 1980) << 9) | (1 << 5) | 1;
            for o in [14usize, 22] {
                e[o..o + 2].copy_from_slice(&0u16.to_le_bytes());
            }
            for o in [16usize, 18, 24] {
                e[o..o + 2].copy_from_slice(&date.to_le_bytes());
            }
            e[26..28].copy_from_slice(&cluster.to_le_bytes());
            e[28..32].copy_from_slice(&size.to_le_bytes());
            e
        }
        fn write_dir(
            ctx: &mut Ctx<'_>,
            entries: &[(String, Node)],
            parent: u16,
            self_cluster_hint: Option<u16>,
        ) -> Result<u16, ImageError> {
            // On réserve d'abord les clusters du dossier (pour connaître son numéro), puis on
            // écrit les sous-éléments.
            let cb = SS * ctx.spc;
            let size = (entries.len() + 2) * 32;
            let n = size.div_ceil(cb).max(1);
            let _ = self_cluster_hint;
            let first = *ctx.next;
            if first + n > ctx.clusters + 2 {
                return Err(bad("image FAT pleine"));
            }
            for i in 0..n {
                ctx.fat[first + i] = if i + 1 == n {
                    0xFFFF
                } else {
                    (first + i + 1) as u16
                };
            }
            *ctx.next += n;
            let mut buf = Vec::with_capacity(n * cb);
            buf.extend(entry(b".          ", 0x10, first as u16, 0));
            buf.extend(entry(b"..         ", 0x10, parent, 0));
            for (name, node) in entries {
                let sn = short_name(name)?;
                match node {
                    Node::File(d) => {
                        let c = alloc(ctx, d)?;
                        buf.extend(entry(&sn, 0x20, c, d.len() as u32));
                    }
                    Node::Dir(sub) => {
                        let c = write_dir(ctx, sub, first as u16, None)?;
                        buf.extend(entry(&sn, 0x10, c, 0));
                    }
                }
            }
            buf.resize(n * cb, 0);
            for i in 0..n {
                let c = first + i;
                let off = (ctx.data_start + (c - 2) * ctx.spc) * SS;
                ctx.img[off..off + cb].copy_from_slice(&buf[i * cb..(i + 1) * cb]);
            }
            Ok(first as u16)
        }

        // Racine (zone fixe) : étiquette de volume puis éléments.
        let Node::Dir(top) = &self.root else {
            unreachable!()
        };
        let mut root_buf: Vec<[u8; 32]> = Vec::new();
        let mut lab = [b' '; 11];
        let l = self.label.as_bytes();
        lab[..l.len().min(11)].copy_from_slice(&l[..l.len().min(11)]);
        root_buf.push(entry(&lab, 0x08, 0, 0));
        {
            let mut ctx = Ctx {
                img: &mut img,
                fat: &mut fat,
                next: &mut next,
                data_start,
                spc,
                clusters,
            };
            for (name, node) in top {
                let sn = short_name(name)?;
                match node {
                    Node::File(d) => {
                        let c = alloc(&mut ctx, d)?;
                        root_buf.push(entry(&sn, 0x20, c, d.len() as u32));
                    }
                    Node::Dir(sub) => {
                        let c = write_dir(&mut ctx, sub, 0, None)?;
                        root_buf.push(entry(&sn, 0x10, c, 0));
                    }
                }
            }
        }
        if root_buf.len() > root_entries {
            return Err(bad("trop d'éléments à la racine de l'image FAT"));
        }
        let root_off = (reserved + 2 * fat_sectors) * SS;
        for (i, e) in root_buf.iter().enumerate() {
            img[root_off + i * 32..root_off + (i + 1) * 32].copy_from_slice(e);
        }
        // Tables FAT (deux copies).
        for k in 0..2 {
            let off = (reserved + k * fat_sectors) * SS;
            for (i, v) in fat.iter().enumerate() {
                img[off + i * 2..off + i * 2 + 2].copy_from_slice(&v.to_le_bytes());
            }
        }
        // Secteur d'amorçage (BPB).
        let b = &mut img[..SS];
        b[0..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
        b[3..11].copy_from_slice(b"FERROVIS");
        b[11..13].copy_from_slice(&(SS as u16).to_le_bytes());
        b[13] = spc as u8;
        b[14..16].copy_from_slice(&(reserved as u16).to_le_bytes());
        b[16] = 2;
        b[17..19].copy_from_slice(&(root_entries as u16).to_le_bytes());
        if total < 65_536 {
            b[19..21].copy_from_slice(&(total as u16).to_le_bytes());
        } else {
            b[32..36].copy_from_slice(&(total as u32).to_le_bytes());
        }
        b[21] = 0xF8;
        b[22..24].copy_from_slice(&(fat_sectors as u16).to_le_bytes());
        b[24..26].copy_from_slice(&32u16.to_le_bytes());
        b[26..28].copy_from_slice(&64u16.to_le_bytes());
        b[36] = 0x80;
        b[38] = 0x29;
        b[39..43].copy_from_slice(&0x4656_0001u32.to_le_bytes());
        b[43..54].copy_from_slice(&lab);
        b[54..62].copy_from_slice(b"FAT16   ");
        b[510] = 0x55;
        b[511] = 0xAA;
        let _ = cb;
        Ok(img)
    }
}

fn clusters_needed(node: &Node, cb: usize, root: bool) -> usize {
    match node {
        Node::File(d) => d.len().div_ceil(cb).max(1),
        Node::Dir(es) => {
            let own = if root {
                0
            } else {
                ((es.len() + 2) * 32).div_ceil(cb).max(1)
            };
            own + es
                .iter()
                .map(|(_, n)| clusters_needed(n, cb, false))
                .sum::<usize>()
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Lecteur
// ---------------------------------------------------------------------------------------------

/// Taille totale d'une image FAT d'après son secteur d'amorçage (`None` : pas du FAT).
pub fn image_len(head: &[u8]) -> Option<u64> {
    let bpb = Bpb::parse(head)?;
    Some(bpb.total_sectors as u64 * bpb.bps as u64)
}

struct Bpb {
    bps: usize,
    spc: usize,
    reserved: usize,
    nfats: usize,
    root_entries: usize,
    total_sectors: usize,
    fat_sectors: usize,
    root_cluster: usize,
}

impl Bpb {
    fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < 512 || b[510] != 0x55 || b[511] != 0xAA {
            return None;
        }
        let u16at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as usize;
        let u32at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize;
        let bps = u16at(11);
        let spc = b[13] as usize;
        let reserved = u16at(14);
        let nfats = b[16] as usize;
        let root_entries = u16at(17);
        let total = if u16at(19) != 0 { u16at(19) } else { u32at(32) };
        let fat_sectors = if u16at(22) != 0 { u16at(22) } else { u32at(36) };
        if !(512..=4096).contains(&bps)
            || !bps.is_power_of_two()
            || spc == 0
            || !spc.is_power_of_two()
            || reserved == 0
            || !(1..=2).contains(&nfats)
            || total == 0
            || fat_sectors == 0
        {
            return None;
        }
        Some(Self {
            bps,
            spc,
            reserved,
            nfats,
            root_entries,
            total_sectors: total,
            fat_sectors,
            root_cluster: u32at(44),
        })
    }
}

/// Lecteur d'une image FAT12/16/32 en mémoire.
pub struct FatReader<'a> {
    img: &'a [u8],
    bpb: Bpb,
    kind: u8,
    clusters: usize,
    data_start: usize,
    root_start: usize,
    root_sectors: usize,
}

#[derive(Debug, Clone)]
pub struct FatEntry {
    pub name: String,
    pub is_dir: bool,
    pub cluster: u32,
    pub size: u32,
}

/// Plafond de lecture d'un fichier ou d'un dossier de l'image.
pub const MAX_FILE: usize = 32 << 20;

impl<'a> FatReader<'a> {
    pub fn new(img: &'a [u8]) -> Result<Self, ImageError> {
        let bpb = Bpb::parse(img).ok_or_else(|| bad("image FAT illisible"))?;
        let bytes = bpb.total_sectors.saturating_mul(bpb.bps);
        if bytes > img.len() {
            return Err(bad("image FAT tronquée"));
        }
        let root_sectors = (bpb.root_entries * 32).div_ceil(bpb.bps);
        let root_start = bpb.reserved + bpb.nfats * bpb.fat_sectors;
        let data_start = root_start + root_sectors;
        if data_start >= bpb.total_sectors {
            return Err(bad("image FAT incohérente"));
        }
        let clusters = (bpb.total_sectors - data_start) / bpb.spc;
        let kind = if clusters < 4085 {
            12
        } else if clusters < 65_525 {
            16
        } else {
            32
        };
        Ok(Self {
            img,
            bpb,
            kind,
            clusters,
            data_start,
            root_start,
            root_sectors,
        })
    }

    fn fat_entry(&self, c: usize) -> Option<usize> {
        let base = self.bpb.reserved * self.bpb.bps;
        let v = match self.kind {
            12 => {
                let o = base + c + c / 2;
                let w = u16::from_le_bytes([*self.img.get(o)?, *self.img.get(o + 1)?]) as usize;
                if c % 2 == 0 {
                    w & 0xFFF
                } else {
                    w >> 4
                }
            }
            16 => {
                let o = base + c * 2;
                u16::from_le_bytes([*self.img.get(o)?, *self.img.get(o + 1)?]) as usize
            }
            _ => {
                let o = base + c * 4;
                u32::from_le_bytes(self.img.get(o..o + 4)?.try_into().ok()?) as usize & 0x0FFF_FFFF
            }
        };
        Some(v)
    }

    fn is_end(&self, v: usize) -> bool {
        match self.kind {
            12 => v >= 0xFF8,
            16 => v >= 0xFFF8,
            _ => v >= 0x0FFF_FFF8,
        }
    }

    /// Octets d'une chaîne de clusters, au plus `limit`.
    fn chain(&self, first: usize, limit: usize) -> Result<Vec<u8>, ImageError> {
        let cb = self.bpb.spc * self.bpb.bps;
        let mut out = Vec::new();
        let mut c = first;
        let mut steps = 0usize;
        while c >= 2 && c < self.clusters + 2 {
            steps += 1;
            if steps > self.clusters + 1 {
                return Err(bad("boucle dans la chaîne de clusters FAT"));
            }
            let off = (self.data_start + (c - 2) * self.bpb.spc) * self.bpb.bps;
            let part = self
                .img
                .get(off..off + cb)
                .ok_or_else(|| bad("cluster hors de l'image FAT"))?;
            out.extend_from_slice(part);
            if out.len() >= limit {
                out.truncate(limit);
                return Ok(out);
            }
            let next = self.fat_entry(c).ok_or_else(|| bad("table FAT tronquée"))?;
            if self.is_end(next) {
                break;
            }
            c = next;
        }
        Ok(out)
    }

    fn parse_entries(&self, raw: &[u8]) -> Vec<FatEntry> {
        let mut out = Vec::new();
        let mut lfn: Vec<(u8, [u16; 13])> = Vec::new();
        for e in raw.chunks_exact(32) {
            if e[0] == 0 {
                break;
            }
            if e[0] == 0xE5 {
                lfn.clear();
                continue;
            }
            let attr = e[11];
            if attr == 0x0F {
                let mut chars = [0u16; 13];
                let offs = [1usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
                for (i, o) in offs.iter().enumerate() {
                    chars[i] = u16::from_le_bytes([e[*o], e[*o + 1]]);
                }
                lfn.push((e[0] & 0x1F, chars));
                continue;
            }
            if attr & 0x08 != 0 {
                lfn.clear();
                continue;
            }
            let long = if lfn.is_empty() {
                None
            } else {
                lfn.sort_by_key(|(s, _)| *s);
                let u: Vec<u16> = lfn
                    .iter()
                    .flat_map(|(_, c)| c.iter().copied())
                    .take_while(|&c| c != 0 && c != 0xFFFF)
                    .collect();
                Some(String::from_utf16_lossy(&u))
            };
            lfn.clear();
            let base = String::from_utf8_lossy(&e[..8]).trim_end().to_string();
            let ext = String::from_utf8_lossy(&e[8..11]).trim_end().to_string();
            let lower = e[12];
            let base = if lower & 0x08 != 0 {
                base.to_lowercase()
            } else {
                base
            };
            let ext = if lower & 0x10 != 0 {
                ext.to_lowercase()
            } else {
                ext
            };
            let short = if ext.is_empty() {
                base
            } else {
                format!("{base}.{ext}")
            };
            let hi = u16::from_le_bytes([e[20], e[21]]) as u32;
            let lo = u16::from_le_bytes([e[26], e[27]]) as u32;
            out.push(FatEntry {
                name: long.unwrap_or(short),
                is_dir: attr & 0x10 != 0,
                cluster: if self.kind == 32 { (hi << 16) | lo } else { lo },
                size: u32::from_le_bytes(e[28..32].try_into().unwrap()),
            });
            if out.len() > 20_000 {
                break;
            }
        }
        out
    }

    fn read_dir(&self, dir: Option<&FatEntry>) -> Result<Vec<FatEntry>, ImageError> {
        let raw = match dir {
            Some(d) => self.chain(d.cluster as usize, MAX_FILE)?,
            None if self.kind == 32 => self.chain(self.bpb.root_cluster, MAX_FILE)?,
            None => {
                let off = self.root_start * self.bpb.bps;
                let len = self.root_sectors * self.bpb.bps;
                self.img
                    .get(off..off + len)
                    .ok_or_else(|| bad("racine FAT hors de l'image"))?
                    .to_vec()
            }
        };
        Ok(self.parse_entries(&raw))
    }

    /// Entrées d'un dossier (`""` : la racine).
    pub fn list(&self, path: &str) -> Result<Vec<FatEntry>, ImageError> {
        let mut cur: Option<FatEntry> = None;
        for c in path.split('/').filter(|c| !c.is_empty()) {
            let entries = self.read_dir(cur.as_ref())?;
            let e = entries
                .into_iter()
                .find(|e| e.name.eq_ignore_ascii_case(c) && e.is_dir)
                .ok_or_else(|| bad(format!("dossier FAT « {c} » introuvable")))?;
            cur = Some(e);
        }
        self.read_dir(cur.as_ref())
    }

    /// Contenu d'un fichier (`EFI/BOOT/grubaa64.efi`), `None` s'il n'existe pas.
    pub fn read(&self, path: &str) -> Result<Option<Vec<u8>>, ImageError> {
        let comps: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
        let Some((name, dirs)) = comps.split_last() else {
            return Ok(None);
        };
        let Ok(entries) = self.list(&dirs.join("/")) else {
            return Ok(None);
        };
        let Some(e) = entries
            .into_iter()
            .find(|e| e.name.eq_ignore_ascii_case(name) && !e.is_dir)
        else {
            return Ok(None);
        };
        if e.size as usize > MAX_FILE {
            return Err(bad("fichier de l'image FAT trop gros"));
        }
        let mut data = self.chain(e.cluster as usize, e.size as usize)?;
        if data.len() < e.size as usize {
            return Err(bad("fichier de l'image FAT tronqué"));
        }
        data.truncate(e.size as usize);
        Ok(Some(data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut b = FatBuilder::new("fvboot");
        b.add_file("EFI/BOOT/BOOTAA64.EFI", vec![0x4D; 1_500_000])
            .unwrap();
        b.add_file(
            "EFI/BOOT/grubaa64.efi",
            (0..5_000_000u32).map(|i| i as u8).collect(),
        )
        .unwrap();
        b.add_file("EFI/BOOT/GRUB.CFG", b"set timeout=0\n".to_vec())
            .unwrap();
        b.add_file("EFI/UBUNTU/GRUB.CFG", b"set timeout=0\n".to_vec())
            .unwrap();
        b.add_file("FV-ANSW", b"x".to_vec()).unwrap();
        b.add_file("VIDE.TXT", Vec::new()).unwrap();
        b.build().unwrap()
    }

    #[test]
    fn aller_retour() {
        let img = sample();
        assert_eq!(img.len() % 2048, 0);
        assert_eq!(image_len(&img), Some(img.len() as u64));
        let r = FatReader::new(&img).unwrap();
        let g = r.read("/efi/boot/GRUBAA64.EFI").unwrap().unwrap();
        assert_eq!(g.len(), 5_000_000);
        assert_eq!(g[4_999_999], (4_999_999u32) as u8);
        assert_eq!(
            r.read("EFI/BOOT/BOOTAA64.EFI").unwrap().unwrap().len(),
            1_500_000
        );
        assert_eq!(
            r.read("EFI/ubuntu/grub.cfg").unwrap().unwrap(),
            b"set timeout=0\n"
        );
        assert_eq!(r.read("FV-ANSW").unwrap().unwrap(), b"x");
        assert_eq!(r.read("vide.txt").unwrap().unwrap(), b"");
        assert!(r.read("EFI/ABSENT").unwrap().is_none());
        let names: Vec<_> = r.list("EFI").unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.contains(&"BOOT".to_string()) && names.contains(&"UBUNTU".to_string()));
        // Le type FAT est FAT16.
        assert_eq!(r.kind, 16);
    }

    #[test]
    fn petite_image() {
        let mut b = FatBuilder::new("x");
        b.add_file("A.TXT", b"a".to_vec()).unwrap();
        let img = b.build().unwrap();
        let r = FatReader::new(&img).unwrap();
        assert_eq!(r.read("a.txt").unwrap().unwrap(), b"a");
        assert_eq!(r.kind, 16, "jamais FAT12 : certains firmwares le refusent");
    }

    #[test]
    fn noms_invalides_refuses() {
        let mut b = FatBuilder::new("x");
        assert!(b.add_file("trop-long-nom.efi", vec![]).is_err());
        assert!(b.add_file("a b.txt", vec![]).is_err());
        assert!(b.add_file("a.long", vec![]).is_err());
        assert!(b.add_file("A.TXT", vec![]).is_ok());
        assert!(b.add_file("a.txt", vec![]).is_err(), "doublon");
    }

    #[test]
    fn image_hostile_sans_panique() {
        let img = sample();
        // Troncatures.
        for cut in [10, 100, 511, 512, 4096, 100_000] {
            let _ = FatReader::new(&img[..cut.min(img.len())]).map(|r| r.read("EFI/BOOT/GRUB.CFG"));
        }
        // Chaîne de clusters bouclant sur elle-même : FAT[2] = 2.
        let mut evil = img.clone();
        let r = FatReader::new(&evil).unwrap();
        let fat_off = r.bpb.reserved * r.bpb.bps;
        for c in 2..40 {
            evil[fat_off + c * 2..fat_off + c * 2 + 2].copy_from_slice(&(c as u16).to_le_bytes());
        }
        if let Ok(r) = FatReader::new(&evil) {
            let _ = r.read("EFI/BOOT/GRUB.CFG");
            let _ = r.read("EFI/BOOT/BOOTAA64.EFI");
            let _ = r.list("EFI");
        }
        // Octets quelconques.
        let junk: Vec<u8> = (0..70_000u32).map(|i| (i * 31 % 251) as u8).collect();
        assert!(FatReader::new(&junk).is_err());
    }
}
