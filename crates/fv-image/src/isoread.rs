//! Lecteur d'ISO 9660 en lecture seule, prudent face à un fichier hostile (étape 16f).
//!
//! Sert à **reconnaître** l'ISO d'une distribution (étiquette, `.disk/info`, `.treeinfo`,
//! présence du noyau et de l'initrd de l'installateur) et à en **extraire** de petits fichiers
//! (shim et GRUB signés de l'ISO) sans jamais la modifier ni la monter.
//!
//! Garde-fous : chaque lecture est bornée par la taille réelle du fichier ; un répertoire dépasse
//! rarement quelques Kio, on en refuse plus de [`MAX_DIR_BYTES`] ; une recherche de chemin ne
//! descend jamais plus de [`MAX_DEPTH`] niveaux et ne suit aucun lien (le Rock Ridge `SL` est
//! ignoré) ; aucune boucle n'est possible puisque l'on ne suit que les composants demandés ; tout
//! décalage lu dans le fichier est vérifié avant d'être utilisé (pas de panique, pas d'allocation
//! démesurée). Les noms viennent, par ordre de préférence, du Rock Ridge (`NM`), de Joliet puis
//! de l'ISO 9660 de base (casse ignorée, `;1` retiré).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::ImageError;

const SECTOR: u64 = 2048;
/// Taille maximale d'un répertoire lu (les plus gros d'une ISO de distribution font ~100 Kio).
pub const MAX_DIR_BYTES: u64 = 4 << 20;
/// Profondeur maximale d'un chemin.
pub const MAX_DEPTH: usize = 16;
/// Nombre maximal d'entrées lues dans un répertoire.
pub const MAX_ENTRIES: usize = 50_000;

/// Une entrée de répertoire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub extent: u32,
    pub size: u32,
    pub is_dir: bool,
}

/// Une image de démarrage El Torito.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootImage {
    /// Identifiant de plateforme (`0xEF` : EFI, `0` : x86 BIOS).
    pub platform: u8,
    pub extent: u32,
    /// Taille déclarée (en secteurs de 512 octets ; 0 ou 1 : jusqu'à la fin).
    pub sectors: u16,
}

#[derive(Clone, Copy)]
struct Root {
    extent: u32,
    size: u32,
    joliet: bool,
}

pub struct IsoReader<R: Read + Seek> {
    r: R,
    len: u64,
    label: String,
    primary: Root,
    joliet: Option<Root>,
    catalog: Option<u32>,
}

fn bad(msg: impl Into<String>) -> ImageError {
    ImageError::Invalid(msg.into())
}

fn u32le(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}

fn trim_label(b: &[u8], joliet: bool) -> String {
    let s = if joliet {
        let u: Vec<u16> = b
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u)
    } else {
        String::from_utf8_lossy(b).into_owned()
    };
    s.trim_matches(|c: char| c == ' ' || c == '\0').to_string()
}

impl IsoReader<File> {
    pub fn open(path: &Path) -> Result<Self, ImageError> {
        let f = File::open(path)
            .map_err(|e| ImageError::io(format!("ouverture de {}", path.display()), e))?;
        Self::new(f)
    }
}

impl<R: Read + Seek> IsoReader<R> {
    pub fn new(mut r: R) -> Result<Self, ImageError> {
        let len = r
            .seek(SeekFrom::End(0))
            .map_err(|e| ImageError::io("taille de l'ISO", e))?;
        let mut primary = None;
        let mut joliet = None;
        let mut catalog = None;
        let mut label = String::new();
        // Les descripteurs de volume commencent au secteur 16 ; on s'arrête au terminateur, ou
        // après 32 descripteurs.
        for i in 0..32u64 {
            let off = (16 + i) * SECTOR;
            if off + SECTOR > len {
                break;
            }
            let mut d = vec![0u8; SECTOR as usize];
            r.seek(SeekFrom::Start(off))
                .map_err(|e| ImageError::io("lecture de l'ISO", e))?;
            r.read_exact(&mut d)
                .map_err(|e| ImageError::io("lecture de l'ISO", e))?;
            if &d[1..6] != b"CD001" {
                if i == 0 {
                    return Err(bad("ce fichier n'est pas une image ISO 9660"));
                }
                break;
            }
            match d[0] {
                0 => {
                    if d[7..30] == *b"EL TORITO SPECIFICATION" {
                        catalog = u32le(&d, 71);
                    }
                }
                1 if primary.is_none() => {
                    label = trim_label(&d[40..72], false);
                    if u16::from_le_bytes([d[128], d[129]]) as u64 != SECTOR {
                        return Err(bad("taille de bloc ISO 9660 non prise en charge"));
                    }
                    primary = Some(Root {
                        extent: u32le(&d, 156 + 2).unwrap_or(0),
                        size: u32le(&d, 156 + 10).unwrap_or(0),
                        joliet: false,
                    });
                }
                2 if joliet.is_none() && matches!(&d[88..91], b"%/@" | b"%/C" | b"%/E") => {
                    joliet = Some(Root {
                        extent: u32le(&d, 156 + 2).unwrap_or(0),
                        size: u32le(&d, 156 + 10).unwrap_or(0),
                        joliet: true,
                    });
                }
                255 => break,
                _ => {}
            }
        }
        let primary = primary.ok_or_else(|| bad("descripteur de volume principal absent"))?;
        Ok(Self {
            r,
            len,
            label,
            primary,
            joliet,
            catalog,
        })
    }

    /// Étiquette du volume (descripteur principal).
    pub fn label(&self) -> &str {
        &self.label
    }

    fn read_range(&mut self, extent: u32, size: u64, max: u64) -> Result<Vec<u8>, ImageError> {
        let off = extent as u64 * SECTOR;
        if size > max {
            return Err(bad(format!(
                "lecture refusée : {size} octets (maximum {max})"
            )));
        }
        if off.checked_add(size).map_or(true, |end| end > self.len) {
            return Err(bad(
                "l'ISO est tronquée ou corrompue (zone hors du fichier)",
            ));
        }
        let mut v = vec![0u8; size as usize];
        self.r
            .seek(SeekFrom::Start(off))
            .map_err(|e| ImageError::io("lecture de l'ISO", e))?;
        self.r
            .read_exact(&mut v)
            .map_err(|e| ImageError::io("lecture de l'ISO", e))?;
        Ok(v)
    }

    fn parse_dir(&mut self, dir: Root) -> Result<Vec<Entry>, ImageError> {
        let data = self.read_range(dir.extent, dir.size as u64, MAX_DIR_BYTES)?;
        let mut out = Vec::new();
        let mut o = 0usize;
        while o < data.len() {
            let len = data[o] as usize;
            if len == 0 {
                // Remplissage jusqu'à la fin du secteur.
                o = (o / SECTOR as usize + 1) * SECTOR as usize;
                continue;
            }
            if len < 34 || o + len > data.len() {
                break;
            }
            let rec = &data[o..o + len];
            o += len;
            let idlen = rec[32] as usize;
            if 33 + idlen > len {
                continue;
            }
            let id = &rec[33..33 + idlen];
            if id == [0] || id == [1] {
                continue;
            }
            let extent = u32le(rec, 2).unwrap_or(0);
            let size = u32le(rec, 10).unwrap_or(0);
            let is_dir = rec[25] & 2 != 0;
            let mut name = if dir.joliet {
                trim_label(id, true)
            } else {
                String::from_utf8_lossy(id).into_owned()
            };
            if !dir.joliet {
                // Zone d'utilisation du système (après l'identifiant, alignée sur 2 octets).
                let su_start = 33 + idlen + if idlen % 2 == 0 { 1 } else { 0 };
                if let Some(su) = rec.get(su_start..) {
                    if let Some(rr) = rock_ridge_name(su) {
                        name = rr;
                    } else if let Some(i) = name.rfind(';') {
                        name.truncate(i);
                    }
                }
                if name.ends_with('.') {
                    name.pop();
                }
            } else if let Some(i) = name.rfind(';') {
                name.truncate(i);
            }
            out.push(Entry {
                name,
                extent,
                size,
                is_dir,
            });
            if out.len() >= MAX_ENTRIES {
                break;
            }
        }
        Ok(out)
    }

    fn root_dirs(&self) -> Vec<Root> {
        let mut v = vec![self.primary];
        v.extend(self.joliet);
        v
    }

    /// Entrées d'un répertoire (`""` ou `"/"` : la racine), fusion de l'arbre de base (noms Rock
    /// Ridge) et de Joliet.
    pub fn list_dir(&mut self, path: &str) -> Result<Vec<Entry>, ImageError> {
        let roots = self.root_dirs();
        self.list_dir_in(path, roots)
    }

    /// Comme [`Self::list_dir`] mais **seulement** par l'arbre Joliet : les noms que voient
    /// Windows et Linux (casse et longueur d'origine). Erreur si l'ISO n'a pas de Joliet.
    pub fn list_dir_joliet(&mut self, path: &str) -> Result<Vec<Entry>, ImageError> {
        let root = self
            .joliet
            .ok_or_else(|| bad("l'ISO n'a pas de descripteur Joliet"))?;
        self.list_dir_in(path, vec![root])
    }

    /// Vrai si l'ISO a un arbre Joliet.
    pub fn has_joliet(&self) -> bool {
        self.joliet.is_some()
    }

    fn list_dir_in(&mut self, path: &str, roots: Vec<Root>) -> Result<Vec<Entry>, ImageError> {
        let comps = components(path)?;
        let mut out: Vec<Entry> = Vec::new();
        let mut names = std::collections::HashSet::new();
        let mut found = false;
        for root in roots {
            let Some(dir) = self.walk(root, &comps)? else {
                continue;
            };
            if !dir.is_dir {
                return Err(bad(format!("« {path} » n'est pas un répertoire")));
            }
            found = true;
            let list = self.parse_dir(Root {
                extent: dir.extent,
                size: dir.size,
                joliet: root.joliet,
            })?;
            for e in list {
                if names.insert(e.name.to_ascii_lowercase()) {
                    out.push(e);
                }
            }
        }
        if found {
            Ok(out)
        } else {
            Err(bad(format!("« {path} » est introuvable dans l'ISO")))
        }
    }

    fn walk(&mut self, root: Root, comps: &[String]) -> Result<Option<Entry>, ImageError> {
        let mut cur = Entry {
            name: String::new(),
            extent: root.extent,
            size: root.size,
            is_dir: true,
        };
        for c in comps {
            if !cur.is_dir {
                return Ok(None);
            }
            let entries = self.parse_dir(Root {
                extent: cur.extent,
                size: cur.size,
                joliet: root.joliet,
            })?;
            match entries.into_iter().find(|e| e.name.eq_ignore_ascii_case(c)) {
                Some(e) => cur = e,
                None => return Ok(None),
            }
        }
        Ok(Some(cur))
    }

    /// Cherche un chemin (`/EFI/BOOT/grubaa64.efi`, casse ignorée).
    pub fn lookup(&mut self, path: &str) -> Result<Option<Entry>, ImageError> {
        let comps = components(path)?;
        for root in self.root_dirs() {
            if let Some(e) = self.walk(root, &comps)? {
                return Ok(Some(e));
            }
        }
        Ok(None)
    }

    pub fn exists(&mut self, path: &str) -> bool {
        matches!(self.lookup(path), Ok(Some(_)))
    }

    /// Lit un fichier (au plus `max` octets : au-delà, erreur).
    pub fn read_file(&mut self, path: &str, max: u64) -> Result<Vec<u8>, ImageError> {
        let e = self
            .lookup(path)?
            .ok_or_else(|| bad(format!("« {path} » est introuvable dans l'ISO")))?;
        if e.is_dir {
            return Err(bad(format!("« {path} » est un répertoire")));
        }
        self.read_range(e.extent, e.size as u64, max)
    }

    /// Lit un fichier texte si présent et raisonnable (64 Kio au plus) ; `None` sinon.
    pub fn read_text(&mut self, path: &str) -> Option<String> {
        self.read_file(path, 64 << 10)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    /// Images de démarrage El Torito (catalogue lu avec les mêmes bornes que le reste).
    pub fn boot_images(&mut self) -> Vec<BootImage> {
        let Some(cat) = self.catalog else {
            return Vec::new();
        };
        let Ok(c) = self.read_range(cat, SECTOR, SECTOR) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if c.len() < 64 || c[0] != 1 {
            return out;
        }
        let mut platform = c[1];
        // Entrée par défaut.
        if c[32] == 0x88 {
            out.push(BootImage {
                platform,
                sectors: u16::from_le_bytes([c[38], c[39]]),
                extent: u32le(&c, 40).unwrap_or(0),
            });
        }
        let mut o = 64;
        while o + 32 <= c.len() {
            match c[o] {
                0x90 | 0x91 => {
                    platform = c[o + 1];
                    o += 32;
                }
                0x88 => {
                    out.push(BootImage {
                        platform,
                        sectors: u16::from_le_bytes([c[o + 6], c[o + 7]]),
                        extent: u32le(&c, o + 8).unwrap_or(0),
                    });
                    o += 32;
                }
                0x00 => {
                    // Entrée non amorçable : on la saute.
                    o += 32;
                }
                _ => break,
            }
        }
        out
    }

    /// Octets d'une image El Torito (jusqu'à `max`) : taille déclarée si elle est utile, sinon
    /// lue d'après l'en-tête FAT (voir [`crate::fatimg::image_len`]).
    pub fn read_boot_image(&mut self, img: &BootImage, max: u64) -> Result<Vec<u8>, ImageError> {
        let off = img.extent as u64 * SECTOR;
        let avail = self.len.saturating_sub(off);
        // Début de l'image pour en connaître la taille.
        let head = self.read_range(img.extent, avail.min(SECTOR), SECTOR)?;
        let size = crate::fatimg::image_len(&head)
            .or_else(|| (img.sectors > 1).then(|| img.sectors as u64 * 512))
            .unwrap_or(avail)
            .min(avail);
        self.read_range(img.extent, size, max)
    }
}

fn components(path: &str) -> Result<Vec<String>, ImageError> {
    let comps: Vec<String> = path
        .split('/')
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .collect();
    if comps.len() > MAX_DEPTH || comps.iter().any(|c| c == ".." || c == ".") {
        return Err(bad(format!("chemin refusé : « {path} »")));
    }
    Ok(comps)
}

/// Nom Rock Ridge (`NM`) de la zone d'utilisation du système, si présent. Les continuations
/// (`CE`) ne sont pas suivies : un nom qui en dépend retombe sur le nom ISO.
fn rock_ridge_name(su: &[u8]) -> Option<String> {
    let mut name = Vec::new();
    let mut found = false;
    let mut o = 0usize;
    while o + 4 <= su.len() {
        let l = su[o + 2] as usize; // octet 2 : longueur de l'entrée
        if l < 4 || o + l > su.len() {
            break;
        }
        if &su[o..o + 2] == b"NM" && l >= 5 {
            let flags = su[o + 4];
            // Bits 1 et 2 : « . » et « .. » (jamais utilisés pour des fichiers normaux).
            if flags & 0b110 == 0 {
                name.extend_from_slice(&su[o + 5..o + l]);
                found = true;
            }
        }
        o += l;
    }
    found.then(|| String::from_utf8_lossy(&name).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iso9660::{self, IsoFile};
    use std::io::Cursor;

    fn sample() -> Vec<u8> {
        iso9660::build(
            "TESTISO",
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
        .unwrap()
    }

    #[test]
    fn lit_etiquette_et_fichiers_par_joliet() {
        let mut r = IsoReader::new(Cursor::new(sample())).unwrap();
        assert_eq!(r.label(), "TESTISO");
        assert_eq!(r.read_file("/user-data", 100).unwrap(), b"#cloud-config\n");
        // Casse ignorée.
        assert_eq!(r.read_file("USER-DATA", 100).unwrap(), b"#cloud-config\n");
        assert!(r.exists("/vide"));
        assert!(!r.exists("/absent"));
        let names: Vec<_> = r
            .list_dir("/")
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert!(names.contains(&"user-data".to_string()), "{names:?}");
    }

    #[test]
    fn refuse_un_fichier_qui_n_est_pas_une_iso() {
        assert!(IsoReader::new(Cursor::new(vec![0u8; 100_000])).is_err());
        assert!(IsoReader::new(Cursor::new(vec![1u8; 10])).is_err());
    }

    #[test]
    fn iso_tronquee_ou_hostile_sans_panique() {
        let iso = sample();
        // Tronquée juste après les descripteurs : jamais de panique, erreur propre.
        for cut in [
            16 * 2048 + 100,
            18 * 2048,
            22 * 2048,
            24 * 2048,
            iso.len() - 1,
        ] {
            if let Ok(mut r) = IsoReader::new(Cursor::new(iso[..cut].to_vec())) {
                let _ = r.list_dir("/");
                let _ = r.read_file("/user-data", 1000);
                let _ = r.boot_images();
            }
        }
        // Tailles et extents mensongers dans les enregistrements.
        let mut evil = iso.clone();
        for o in (24 * 2048..26 * 2048).step_by(1) {
            evil[o] = 0xFF;
        }
        if let Ok(mut r) = IsoReader::new(Cursor::new(evil)) {
            let _ = r.list_dir("/");
            let _ = r.read_file("/user-data", 1 << 20);
        }
        // Racine énorme : refusée par la borne.
        let mut huge = iso.clone();
        // Joliet racine = extent 24 ; PVD racine à 16*2048+156 : taille à +10..14.
        huge[16 * 2048 + 156 + 10..16 * 2048 + 156 + 14].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut r = IsoReader::new(Cursor::new(huge)).unwrap();
        assert!(r.parse_dir(r.primary).is_err());
    }

    #[test]
    fn fichier_trop_gros_refuse() {
        let mut data = vec![0u8; 100_000];
        data[0] = 1;
        let iso = iso9660::build(
            "BIG",
            &[IsoFile {
                name: "gros",
                data: &data,
            }],
        )
        .unwrap();
        let mut r = IsoReader::new(Cursor::new(iso)).unwrap();
        assert!(r.read_file("/gros", 1000).is_err());
        assert_eq!(r.read_file("/gros", 200_000).unwrap().len(), 100_000);
    }

    #[test]
    fn chemins_dangereux_refuses() {
        let mut r = IsoReader::new(Cursor::new(sample())).unwrap();
        assert!(r.lookup("/../etc").is_err());
        assert!(r.lookup(&"a/".repeat(40)).is_err());
    }

    #[test]
    fn nom_rock_ridge() {
        // NM, longueur 9, version 1, drapeaux 0, « abcd ».
        let su = [b'N', b'M', 9, 1, 0, b'a', b'b', b'c', b'd'];
        assert_eq!(rock_ridge_name(&su).as_deref(), Some("abcd"));
        assert_eq!(rock_ridge_name(&[0u8; 3]), None);
        // Longueur nulle : pas de boucle infinie.
        assert_eq!(rock_ridge_name(&[b'N', b'M', 0, 1, 0, 0]), None);
    }
}
