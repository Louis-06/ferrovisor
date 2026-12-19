//! qcow2 en Rust pur : lecture, instantanés internes, conversion en disque brut creux, vérification
//! (étapes 16a puis 17d du plan de retrait : remplace les outils externes d'information, d'instantanés,
//! de conversion en brut et de comparaison).
//!
//! # Ce qui est pris en charge
//!
//! Versions 2 et 3, clusters de 512 octets à 2 Mio, clusters compressés **zlib** (deflate brut),
//! clusters « tout zéro », clusters non alloués (lus comme des zéros), instantanés internes (lecture
//! de leur table L1), bit « sale » (l'image n'a pas été fermée proprement : les tables L1/L2 restent
//! lisibles, le bit est seulement signalé par [`Info::dirty`]).
//!
//! # Ce qui est refusé, avec un message clair
//!
//! Fichier de base (backing file), chiffrement, compression zstd (ou inconnue), données externes
//! (`data file`), tables L2 étendues, bit « corrompu », bits incompatibles inconnus. [`inspect`]
//! décrit quand même ces fichiers (champ [`Info::unsupported`]) ; [`info`] et toutes les conversions
//! les refusent.
//!
//! # Robustesse (un qcow2 peut venir d'ailleurs)
//!
//! Aucune panique ni allocation démesurée sur un en-tête malveillant : chaque taille, chaque offset
//! et chaque somme est vérifié (arithmétique contrôlée, offsets dans le fichier, alignement sur le
//! cluster). Il n'y a pas de boucle possible : le parcours est un simple balayage de la table L1 et
//! de ses tables L2 (jamais de chaînage), et la décompression est bornée à un cluster. Limites :
//!
//! | Limite | Valeur |
//! |---|---|
//! | taille de cluster | 2^9 à 2^21 octets ([`MIN_CLUSTER_BITS`], [`MAX_CLUSTER_BITS`]) |
//! | taille virtuelle | 64 Tio ([`MAX_VIRTUAL_SIZE`]) |
//! | table L1 | 32 Mio, soit 4 194 304 entrées ([`MAX_L1_BYTES`]) |
//! | instantanés internes | 65 536 ([`MAX_SNAPSHOTS`]) |
//! | table d'instantanés lue | 16 Mio ([`MAX_SNAPSHOT_TABLE_BYTES`]) |
//! | données supplémentaires par instantané | 1 024 octets |
//! | mémoire par fil de conversion | environ 8 Mio de tampons + 2 clusters |
//!
//! # Performances
//!
//! Le disque est lu par gros blocs de 4 Mio ; les clusters alloués contigus dans le fichier sont lus
//! d'un seul `pread`, et plusieurs fils se partagent les blocs (décompression et écriture en
//! parallèle). L'écriture est creuse : les blocs de 4 Kio entièrement nuls ne sont jamais écrits.

use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use flate2::{Decompress, FlushDecompress};

use crate::ImageError;

pub const MAGIC: [u8; 4] = *b"QFI\xfb";
const OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;
const COMPRESSED: u64 = 1 << 62;
const ZERO_FLAG: u64 = 1;

/// Plus petit cluster accepté (2^9 = 512 octets).
pub const MIN_CLUSTER_BITS: u32 = 9;
/// Plus grand cluster accepté (2^21 = 2 Mio, la limite de la spécification).
pub const MAX_CLUSTER_BITS: u32 = 21;
/// Taille virtuelle maximale acceptée : 64 Tio.
pub const MAX_VIRTUAL_SIZE: u64 = 1 << 46;
/// Taille maximale d'une table L1 (active ou d'instantané) : 32 Mio.
pub const MAX_L1_BYTES: u64 = 32 << 20;
/// Nombre maximal d'instantanés internes.
pub const MAX_SNAPSHOTS: u32 = 65_536;
/// Taille maximale de la table d'instantanés lue en mémoire : 16 Mio.
pub const MAX_SNAPSHOT_TABLE_BYTES: u64 = 16 << 20;
const MAX_EXTRA_DATA: u32 = 1024;
/// Taille d'un bloc de travail (lecture, écriture, comparaison).
const CHUNK: usize = 4 << 20;
/// Granularité de la détection des zéros à l'écriture.
const ZERO_BLOCK: usize = 4096;
/// Nombre maximal de fils choisis automatiquement (mesuré : 54 s à 1 fil, 31 s à 8 fils sur 64 Gio).
const AUTO_THREADS_MAX: usize = 8;

fn auto_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(1, AUTO_THREADS_MAX)
}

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

fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}
fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn be64(b: &[u8], o: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_be_bytes(a)
}

fn open_ro(path: &Path) -> Result<(File, u64), ImageError> {
    let f = File::open(path)
        .map_err(|e| ImageError::io(format!("ouverture de {}", path.display()), e))?;
    let len = f
        .metadata()
        .map_err(|e| ImageError::io(format!("lecture de {}", path.display()), e))?
        .len();
    Ok((f, len))
}

/// Lit jusqu'à `buf.len()` octets à `off` (court si le fichier se termine avant).
fn read_up_to(f: &File, buf: &mut [u8], off: u64) -> std::io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match f.read_at(&mut buf[got..], off + got as u64) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(got)
}

fn all_zero(b: &[u8]) -> bool {
    let mut c = b.chunks_exact(32);
    for q in c.by_ref() {
        let s = u64::from_ne_bytes([q[0], q[1], q[2], q[3], q[4], q[5], q[6], q[7]])
            | u64::from_ne_bytes([q[8], q[9], q[10], q[11], q[12], q[13], q[14], q[15]])
            | u64::from_ne_bytes([q[16], q[17], q[18], q[19], q[20], q[21], q[22], q[23]])
            | u64::from_ne_bytes([q[24], q[25], q[26], q[27], q[28], q[29], q[30], q[31]]);
        if s != 0 {
            return false;
        }
    }
    c.remainder().iter().all(|x| *x == 0)
}

// ---------------------------------------------------------------------------------------------
// En-tête
// ---------------------------------------------------------------------------------------------

struct Header {
    version: u32,
    backing_offset: u64,
    backing_size: u32,
    cluster_bits: u32,
    size: u64,
    crypt_method: u32,
    l1_size: u32,
    l1_offset: u64,
    nb_snapshots: u32,
    snapshots_offset: u64,
    incompat: u64,
    compat: u64,
    autoclear: u64,
    refcount_order: u32,
    compression_type: u8,
}

/// Validation structurelle : rien ici n'autorise une lecture hors borne ni une grosse allocation.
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
    let cluster_bits = be32(h, 20);
    if !(MIN_CLUSTER_BITS..=MAX_CLUSTER_BITS).contains(&cluster_bits) {
        return Err(invalid(format!(
            "taille de cluster invalide (2^{cluster_bits})"
        )));
    }
    let size = be64(h, 24);
    if size > MAX_VIRTUAL_SIZE {
        return Err(invalid(format!(
            "taille virtuelle {size} octets au-delà de la limite de {MAX_VIRTUAL_SIZE} (64 Tio)"
        )));
    }
    let nb_snapshots = be32(h, 60);
    if nb_snapshots > MAX_SNAPSHOTS {
        return Err(invalid(format!(
            "{nb_snapshots} instantanés déclarés : au-delà de la limite de {MAX_SNAPSHOTS}"
        )));
    }
    let (mut incompat, mut compat, mut autoclear, mut refcount_order, mut compression_type) =
        (0, 0, 0, 4, 0);
    if version == 3 {
        if h.len() < 104 {
            return Err(invalid("en-tête qcow2 v3 tronqué"));
        }
        incompat = be64(h, 72);
        compat = be64(h, 80);
        autoclear = be64(h, 88);
        refcount_order = be32(h, 96);
        let header_length = be32(h, 100);
        if header_length < 104 {
            return Err(invalid("longueur d'en-tête qcow2 v3 invalide"));
        }
        if header_length > 104 && h.len() > 104 {
            compression_type = h[104];
        } else if incompat & INCOMPAT_COMPRESSION != 0 {
            return Err(invalid(
                "qcow2 avec type de compression déclaré mais en-tête trop court",
            ));
        }
    }
    Ok(Header {
        version,
        backing_offset: be64(h, 8),
        backing_size: be32(h, 16),
        cluster_bits,
        size,
        crypt_method: be32(h, 32),
        l1_size: be32(h, 36),
        l1_offset: be64(h, 40),
        nb_snapshots,
        snapshots_offset: be64(h, 64),
        incompat,
        compat,
        autoclear,
        refcount_order,
        compression_type,
    })
}

const INCOMPAT_DIRTY: u64 = 1 << 0;
const INCOMPAT_CORRUPT: u64 = 1 << 1;
const INCOMPAT_EXTERNAL_DATA: u64 = 1 << 2;
const INCOMPAT_COMPRESSION: u64 = 1 << 3;
const INCOMPAT_EXTENDED_L2: u64 = 1 << 4;
const INCOMPAT_KNOWN: u64 = 0x1f;

fn unsupported_reasons(h: &Header) -> Vec<String> {
    let mut v = Vec::new();
    if h.backing_offset != 0 || h.backing_size != 0 {
        v.push(
            "image qcow2 avec fichier de base (backing file) : non prise en charge, aplatissez-la"
                .into(),
        );
    }
    if h.crypt_method != 0 {
        v.push("image qcow2 chiffrée : non prise en charge".into());
    }
    if h.incompat & INCOMPAT_CORRUPT != 0 {
        v.push("image qcow2 marquée corrompue : à réparer avant avec l'outil de référence des qcow2 (`check -r all`)".into());
    }
    if h.incompat & INCOMPAT_EXTERNAL_DATA != 0 {
        v.push("qcow2 à données externes : non pris en charge".into());
    }
    if h.incompat & INCOMPAT_EXTENDED_L2 != 0 {
        v.push("qcow2 à tables L2 étendues : non pris en charge".into());
    }
    if h.incompat & INCOMPAT_COMPRESSION != 0 && h.compression_type != 0 {
        v.push(if h.compression_type == 1 {
            "qcow2 compressé en zstd : non pris en charge (zlib seulement)".into()
        } else {
            format!(
                "qcow2 avec type de compression inconnu ({}) : non pris en charge",
                h.compression_type
            )
        });
    }
    if h.incompat & !INCOMPAT_KNOWN != 0 {
        v.push(format!(
            "qcow2 avec bits incompatibles inconnus ({:#x}) : non pris en charge",
            h.incompat & !INCOMPAT_KNOWN
        ));
    }
    v
}

fn read_header(f: &File) -> Result<Header, ImageError> {
    let mut head = [0u8; 112];
    let n =
        read_up_to(f, &mut head, 0).map_err(|e| ImageError::io("lecture de l'en-tête qcow2", e))?;
    parse_header(&head[..n])
}

/// Compression des clusters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    Zlib,
    Zstd,
    Unknown(u8),
}

/// Description d'une image qcow2 (équivalent de l'outil externe « info »).
#[derive(Debug, Clone)]
pub struct Info {
    pub version: u32,
    pub virtual_size: u64,
    pub cluster_bits: u32,
    pub cluster_size: u64,
    /// Nombre d'instantanés internes déclarés par l'en-tête.
    pub snapshot_count: u32,
    pub incompatible_features: u64,
    pub compatible_features: u64,
    pub autoclear_features: u64,
    pub refcount_order: u32,
    pub l1_size: u32,
    /// L'image a un fichier de base (refusée).
    pub has_backing_file: bool,
    /// Méthode de chiffrement (0 = aucun ; refusée sinon).
    pub encryption_method: u32,
    /// Marqueur « sale » : l'image n'a pas été fermée proprement (signalé, non bloquant).
    pub dirty: bool,
    pub corrupt: bool,
    pub external_data_file: bool,
    pub extended_l2: bool,
    pub compression: Compression,
    /// Raisons pour lesquelles cette image n'est pas prise en charge (vide : prise en charge).
    pub unsupported: Vec<String>,
}

/// Décrit une image qcow2 **sans** refuser ce qui n'est pas pris en charge (voir `Info::unsupported`).
pub fn inspect(path: &Path) -> Result<Info, ImageError> {
    let (f, _) = open_ro(path)?;
    let h = read_header(&f)?;
    Ok(Info {
        version: h.version,
        virtual_size: h.size,
        cluster_bits: h.cluster_bits,
        cluster_size: 1u64 << h.cluster_bits,
        snapshot_count: h.nb_snapshots,
        incompatible_features: h.incompat,
        compatible_features: h.compat,
        autoclear_features: h.autoclear,
        refcount_order: h.refcount_order,
        l1_size: h.l1_size,
        has_backing_file: h.backing_offset != 0 || h.backing_size != 0,
        encryption_method: h.crypt_method,
        dirty: h.incompat & INCOMPAT_DIRTY != 0,
        corrupt: h.incompat & INCOMPAT_CORRUPT != 0,
        external_data_file: h.incompat & INCOMPAT_EXTERNAL_DATA != 0,
        extended_l2: h.incompat & INCOMPAT_EXTENDED_L2 != 0,
        compression: match (h.incompat & INCOMPAT_COMPRESSION != 0, h.compression_type) {
            (false, _) | (true, 0) => Compression::Zlib,
            (true, 1) => Compression::Zstd,
            (true, t) => Compression::Unknown(t),
        },
        unsupported: unsupported_reasons(&h),
    })
}

/// Comme [`inspect`], mais refuse (message clair) une image que ce module ne sait pas lire.
pub fn info(path: &Path) -> Result<Info, ImageError> {
    let i = inspect(path)?;
    if let Some(r) = i.unsupported.first() {
        return Err(invalid(r.clone()));
    }
    Ok(i)
}

/// Taille virtuelle (octets) d'une image qcow2 prise en charge.
pub fn virtual_size(src: &Path) -> Result<u64, ImageError> {
    Ok(info(src)?.virtual_size)
}

// ---------------------------------------------------------------------------------------------
// Instantanés internes
// ---------------------------------------------------------------------------------------------

/// Un instantané interne (une ligne de la liste des instantanés d'un outil externe).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotInfo {
    pub id: String,
    pub name: String,
    /// Taille de l'état mémoire/appareils sauvegardé (0 pour un instantané disque seul).
    pub vm_state_size: u64,
    /// Date de création : secondes depuis l'époque Unix.
    pub date_sec: u32,
    pub date_nsec: u32,
    /// Horloge de la VM (ns) au moment de l'instantané.
    pub vm_clock_nsec: u64,
    /// Taille du disque au moment de l'instantané (absente des très vieilles images).
    pub disk_size: Option<u64>,
    /// Offset de la table L1 de l'instantané.
    pub l1_offset: u64,
    pub l1_size: u32,
}

fn read_snapshots(f: &File, file_len: u64, h: &Header) -> Result<Vec<SnapshotInfo>, ImageError> {
    let n = h.nb_snapshots as usize;
    if n == 0 {
        return Ok(Vec::new());
    }
    let off = h.snapshots_offset;
    if off % 8 != 0 || off >= file_len {
        return Err(invalid(
            "table d'instantanés qcow2 hors du fichier ou mal alignée",
        ));
    }
    let want = (file_len - off).min(MAX_SNAPSHOT_TABLE_BYTES) as usize;
    let mut buf = vec![0u8; want];
    let got = read_up_to(f, &mut buf, off)
        .map_err(|e| ImageError::io("lecture de la table d'instantanés", e))?;
    buf.truncate(got);
    let trunc = || invalid("table d'instantanés qcow2 tronquée ou trop grande");
    let mut out = Vec::with_capacity(n.min(1024));
    let mut p = 0usize;
    for _ in 0..n {
        let head = buf.get(p..p + 40).ok_or_else(trunc)?;
        let l1_offset = be64(head, 0);
        let l1_size = be32(head, 8);
        let id_len = be16(head, 12) as usize;
        let name_len = be16(head, 14) as usize;
        let date_sec = be32(head, 16);
        let date_nsec = be32(head, 20);
        let vm_clock_nsec = be64(head, 24);
        let vm_state_small = be32(head, 32);
        let extra_len = be32(head, 36);
        if extra_len > MAX_EXTRA_DATA {
            return Err(invalid(
                "données supplémentaires d'instantané qcow2 démesurées",
            ));
        }
        let extra_len = extra_len as usize;
        let extra = buf.get(p + 40..p + 40 + extra_len).ok_or_else(trunc)?;
        let s = p + 40 + extra_len;
        let id = buf.get(s..s + id_len).ok_or_else(trunc)?;
        let name = buf
            .get(s + id_len..s + id_len + name_len)
            .ok_or_else(trunc)?;
        let vm_state_size = if extra_len >= 8 {
            be64(extra, 0)
        } else {
            u64::from(vm_state_small)
        };
        let disk_size = (extra_len >= 16).then(|| be64(extra, 8));
        out.push(SnapshotInfo {
            id: String::from_utf8_lossy(id).into_owned(),
            name: String::from_utf8_lossy(name).into_owned(),
            vm_state_size,
            date_sec,
            date_nsec,
            vm_clock_nsec,
            disk_size,
            l1_offset,
            l1_size,
        });
        p = (s + id_len + name_len).div_ceil(8) * 8;
    }
    Ok(out)
}

/// Liste des instantanés internes (équivalent de la liste des instantanés d'un outil externe). Ne demande pas que
/// l'image soit « prise en charge » pour la conversion : seule la structure doit être saine.
pub fn snapshots(path: &Path) -> Result<Vec<SnapshotInfo>, ImageError> {
    let (f, len) = open_ro(path)?;
    let h = read_header(&f)?;
    read_snapshots(&f, len, &h)
}

fn find_snapshot<'a>(list: &'a [SnapshotInfo], key: &str) -> Result<&'a SnapshotInfo, ImageError> {
    if let Some(s) = list.iter().find(|s| s.id == key) {
        return Ok(s);
    }
    let mut by_name = list.iter().filter(|s| s.name == key);
    match (by_name.next(), by_name.next()) {
        (Some(s), None) => Ok(s),
        (Some(_), Some(_)) => Err(invalid(format!(
            "plusieurs instantanés s'appellent « {key} » : utilisez l'identifiant"
        ))),
        _ => {
            let dispo: Vec<String> = list
                .iter()
                .map(|s| format!("{} ({})", s.id, s.name))
                .collect();
            Err(invalid(format!(
                "instantané interne « {key} » introuvable (disponibles : {})",
                if dispo.is_empty() {
                    "aucun".into()
                } else {
                    dispo.join(", ")
                }
            )))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Lecteur logique (état courant ou instantané)
// ---------------------------------------------------------------------------------------------

/// Rappel de progression : `(octets faits, octets au total)`. Appelé depuis plusieurs fils, mais
/// jamais en parallèle et toujours avec un nombre d'octets croissant.
pub type ProgressFn = dyn Fn(u64, u64) + Send + Sync;

struct Source {
    file: File,
    file_len: u64,
    bits: u32,
    cluster: usize,
    l2_entries: usize,
    v3: bool,
    /// Taille logique lue (celle de l'état courant, ou celle de l'instantané).
    size: u64,
    l1: Vec<u64>,
    chunk_bytes: usize,
}

enum Chunk {
    /// Bloc entièrement non alloué : le tampon n'a pas été touché, tout est à zéro.
    Empty(usize),
    /// Bloc lu dans le tampon (octets valides).
    Data(usize),
}

struct Scratch {
    l2raw: Vec<u8>,
    comp: Vec<u8>,
    dec: Decompress,
}

impl Source {
    fn open(path: &Path, snapshot: Option<&str>) -> Result<Source, ImageError> {
        let (file, file_len) = open_ro(path)?;
        let h = read_header(&file)?;
        if let Some(r) = unsupported_reasons(&h).into_iter().next() {
            return Err(invalid(r));
        }
        let cluster = 1usize << h.cluster_bits;
        let l2_entries = cluster / 8;
        let coverage = cluster as u64 * l2_entries as u64;
        let (l1_offset, l1_size, size) = match snapshot {
            None => (h.l1_offset, h.l1_size, h.size),
            Some(key) => {
                let list = read_snapshots(&file, file_len, &h)?;
                let s = find_snapshot(&list, key)?;
                let size = match s.disk_size {
                    Some(d) if d > 0 => d,
                    _ => h.size,
                };
                if size > MAX_VIRTUAL_SIZE {
                    return Err(invalid(format!(
                        "instantané « {key} » : taille de disque {size} au-delà de la limite"
                    )));
                }
                (s.l1_offset, s.l1_size, size)
            }
        };
        let needed = size.div_ceil(coverage);
        if u64::from(l1_size) < needed {
            return Err(invalid(format!(
                "table L1 trop petite ({l1_size} entrées pour {needed} nécessaires) : image incohérente"
            )));
        }
        let l1_bytes = u64::from(l1_size) * 8;
        if l1_bytes > MAX_L1_BYTES {
            return Err(invalid(format!(
                "table L1 de {l1_bytes} octets au-delà de la limite de {MAX_L1_BYTES}"
            )));
        }
        if l1_size > 0 {
            let end = l1_offset.checked_add(l1_bytes);
            if l1_offset % cluster as u64 != 0 || !end.is_some_and(|e| e <= file_len) {
                return Err(invalid(
                    "table L1 qcow2 hors du fichier ou mal alignée : image tronquée ou corrompue",
                ));
            }
        }
        // Seules les `needed` premières entrées servent.
        let n = needed as usize;
        let mut raw = vec![0u8; n * 8];
        file.read_exact_at(&mut raw, l1_offset)
            .map_err(|e| ImageError::io("lecture de la table L1", e))?;
        let l1 = raw.chunks_exact(8).map(|c| be64(c, 0)).collect();
        Ok(Source {
            file,
            file_len,
            bits: h.cluster_bits,
            cluster,
            l2_entries,
            v3: h.version == 3,
            size,
            l1,
            chunk_bytes: CHUNK.min(coverage as usize),
        })
    }

    fn nchunks(&self) -> u64 {
        self.size.div_ceil(self.chunk_bytes as u64)
    }

    fn in_file(&self, off: u64, len: u64) -> bool {
        off.checked_add(len).is_some_and(|e| e <= self.file_len)
    }

    fn scratch(&self) -> Scratch {
        Scratch {
            l2raw: vec![0; self.chunk_bytes / self.cluster * 8],
            comp: vec![0; 2 * self.cluster + 512],
            dec: Decompress::new(false),
        }
    }

    /// Lit le bloc logique `chunk` (`chunk_bytes` octets, aligné sur un cluster) dans `buf`
    /// (`chunk_bytes` octets au moins).
    fn read_chunk(
        &self,
        sc: &mut Scratch,
        chunk: u64,
        buf: &mut [u8],
    ) -> Result<Chunk, ImageError> {
        let guest0 = chunk * self.chunk_bytes as u64;
        let valid = (self.size - guest0).min(self.chunk_bytes as u64) as usize;
        let ncl = valid.div_ceil(self.cluster);
        let first = guest0 >> self.bits;
        let l1_idx = (first / self.l2_entries as u64) as usize;
        let l2_start = (first % self.l2_entries as u64) as usize;
        let l2_off = self.l1.get(l1_idx).copied().unwrap_or(0) & OFFSET_MASK;
        if l2_off == 0 {
            return Ok(Chunk::Empty(valid));
        }
        let cl = self.cluster as u64;
        if l2_off % cl != 0 || !self.in_file(l2_off, cl) {
            return Err(invalid(format!(
                "table L2 hors du fichier ou mal alignée (offset invité {guest0}) : image corrompue"
            )));
        }
        self.file
            .read_exact_at(&mut sc.l2raw[..ncl * 8], l2_off + (l2_start * 8) as u64)
            .map_err(|e| ImageError::io("lecture d'une table L2", e))?;
        let mut i = 0;
        while i < ncl {
            let ent = be64(&sc.l2raw, i * 8);
            let at = i * self.cluster;
            let len_i = self.cluster.min(valid - at);
            if ent & COMPRESSED != 0 {
                self.read_compressed(
                    sc,
                    ent,
                    &mut buf[at..at + self.cluster],
                    len_i,
                    guest0 + at as u64,
                )?;
                i += 1;
                continue;
            }
            let host = ent & OFFSET_MASK;
            if host == 0 || (self.v3 && ent & ZERO_FLAG != 0) {
                buf[at..at + len_i].fill(0);
                i += 1;
                continue;
            }
            if host % cl != 0 {
                return Err(invalid(format!(
                    "cluster mal aligné à l'offset invité {} : image corrompue",
                    guest0 + at as u64
                )));
            }
            // Clusters contigus dans le fichier : une seule lecture.
            let mut j = i;
            let mut next = host + cl;
            while j + 1 < ncl {
                let e2 = be64(&sc.l2raw, (j + 1) * 8);
                if e2 & COMPRESSED != 0
                    || (self.v3 && e2 & ZERO_FLAG != 0)
                    || e2 & OFFSET_MASK != next
                {
                    break;
                }
                j += 1;
                next += cl;
            }
            let total = ((j - i + 1) * self.cluster).min(valid - at);
            if !self.in_file(host, total as u64) {
                return Err(invalid(format!(
                    "cluster hors du fichier à l'offset invité {} : image tronquée",
                    guest0 + at as u64
                )));
            }
            self.file
                .read_exact_at(&mut buf[at..at + total], host)
                .map_err(|e| ImageError::io("lecture d'un cluster", e))?;
            i = j + 1;
        }
        Ok(Chunk::Data(valid))
    }

    fn read_compressed(
        &self,
        sc: &mut Scratch,
        ent: u64,
        out: &mut [u8],
        need: usize,
        guest: u64,
    ) -> Result<(), ImageError> {
        let x = 62 - (self.bits - 8);
        let host = ent & ((1u64 << x) - 1);
        let sectors = ((ent >> x) & ((1u64 << (self.bits - 8)) - 1)) + 1;
        let csize = (sectors * 512 - (host & 511)) as usize; // <= 2 clusters
        if host >= self.file_len {
            return Err(invalid(format!(
                "cluster compressé hors du fichier à l'offset invité {guest}"
            )));
        }
        let want = csize.min((self.file_len - host) as usize);
        self.file
            .read_exact_at(&mut sc.comp[..want], host)
            .map_err(|e| ImageError::io("lecture d'un cluster compressé", e))?;
        sc.dec.reset(false);
        sc.dec
            .decompress(&sc.comp[..want], out, FlushDecompress::Finish)
            .map_err(|e| {
                invalid(format!(
                    "cluster compressé corrompu à l'offset invité {guest} : {e}"
                ))
            })?;
        let produced = sc.dec.total_out() as usize;
        if produced < need {
            return Err(invalid(format!(
                "cluster compressé tronqué à l'offset invité {guest}"
            )));
        }
        let p = produced.min(out.len());
        out[p..].fill(0);
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Exécution parallèle, progression, annulation
// ---------------------------------------------------------------------------------------------

struct Control {
    threads: usize,
    cancel: Option<Arc<AtomicBool>>,
    progress: Option<Arc<ProgressFn>>,
}

/// Distribue les blocs `0..nchunks` entre des fils. `work` renvoie le nombre d'octets traités.
fn run_chunks<S>(
    nchunks: u64,
    total: u64,
    ctl: &Control,
    init: impl Fn() -> S + Sync,
    work: impl Fn(&mut S, u64) -> Result<usize, ImageError> + Sync,
) -> Result<(), ImageError> {
    let threads = if ctl.threads == 0 {
        auto_threads()
    } else {
        ctl.threads
    }
    .clamp(1, 64)
    .min(nchunks.max(1) as usize);
    let next = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    let error: Mutex<Option<ImageError>> = Mutex::new(None);
    let done: Mutex<u64> = Mutex::new(0);
    let fail = |e: ImageError| {
        let mut g = error.lock().unwrap_or_else(|p| p.into_inner());
        if g.is_none() {
            *g = Some(e);
        }
        stop.store(true, Ordering::Relaxed);
    };
    let worker = || {
        let mut state = init();
        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if ctl
                .cancel
                .as_ref()
                .is_some_and(|c| c.load(Ordering::Relaxed))
            {
                fail(ImageError::Cancelled);
                break;
            }
            let c = next.fetch_add(1, Ordering::Relaxed);
            if c >= nchunks {
                break;
            }
            match work(&mut state, c) {
                Ok(n) => {
                    let mut d = done.lock().unwrap_or_else(|p| p.into_inner());
                    *d += n as u64;
                    if let Some(p) = &ctl.progress {
                        p(*d, total);
                    }
                }
                Err(e) => {
                    fail(e);
                    break;
                }
            }
        }
    };
    std::thread::scope(|s| {
        for _ in 1..threads {
            s.spawn(worker);
        }
        worker();
    });
    match error.into_inner().unwrap_or_else(|p| p.into_inner()) {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

// ---------------------------------------------------------------------------------------------
// Conversion en brut
// ---------------------------------------------------------------------------------------------

/// Options de [`convert_to_raw_with`].
#[derive(Clone, Default)]
pub struct ConvertOptions {
    /// Taille minimale du disque brut : `max(taille virtuelle, min_size)`. L'agrandissement est un
    /// simple `set_len` (creux).
    pub min_size: u64,
    /// Instantané interne à extraire (identifiant ou nom) ; `None` : l'état actuel du disque.
    pub snapshot: Option<String>,
    /// Nombre de fils (0 : automatique, jusqu'à 8).
    pub threads: usize,
    /// Annulation : passer à `true` fait échouer la conversion (`ImageError::Cancelled`) et
    /// supprime le fichier partiel.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Progression `(octets faits, octets au total)`, total = taille logique lue.
    pub progress: Option<Arc<ProgressFn>>,
}

/// Résultat d'une conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConvertStats {
    /// Taille finale du fichier brut.
    pub size: u64,
    /// Taille logique lue (état courant ou instantané).
    pub virtual_size: u64,
    /// Octets effectivement écrits (le reste est creux).
    pub written: u64,
}

fn partial_path(dst: &Path) -> PathBuf {
    let mut s = dst.as_os_str().to_owned();
    s.push(".partial");
    PathBuf::from(s)
}

/// Écrit seulement les blocs de 4 Kio non nuls ; renvoie le nombre d'octets écrits.
fn write_sparse(out: &File, buf: &[u8], guest0: u64) -> std::io::Result<u64> {
    let mut written = 0u64;
    let mut i = 0;
    while i < buf.len() {
        let end = (i + ZERO_BLOCK).min(buf.len());
        if all_zero(&buf[i..end]) {
            i = end;
            continue;
        }
        let start = i;
        i = end;
        while i < buf.len() {
            let e = (i + ZERO_BLOCK).min(buf.len());
            if all_zero(&buf[i..e]) {
                break;
            }
            i = e;
        }
        out.write_all_at(&buf[start..i], guest0 + start as u64)?;
        written += (i - start) as u64;
    }
    Ok(written)
}

/// Convertit `src` (qcow2) en disque brut creux `dst`, sans jamais écraser `dst`. Écrit dans
/// `dst.partial`, synchronise, puis publie par un lien dur atomique (échoue si `dst` existe) ; le
/// fichier partiel est supprimé en cas d'erreur ou d'annulation. `src` n'est jamais modifié.
pub fn convert_to_raw_with(
    src: &Path,
    dst: &Path,
    opts: &ConvertOptions,
) -> Result<ConvertStats, ImageError> {
    let exists = || {
        invalid(format!(
            "{} existe déjà : refus de l'écraser",
            dst.display()
        ))
    };
    if dst.symlink_metadata().is_ok() {
        return Err(exists());
    }
    // Tout est validé avant de créer le moindre fichier.
    let source = Source::open(src, opts.snapshot.as_deref())?;
    let total = source.size.max(opts.min_size);
    let partial = partial_path(dst);
    let out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)
        .map_err(|e| ImageError::io(format!("création de {}", partial.display()), e))?;
    let written = AtomicU64::new(0);
    let result = (|| {
        out.set_len(total)
            .map_err(|e| ImageError::io("dimensionnement du disque brut", e))?;
        let ctl = Control {
            threads: opts.threads,
            cancel: opts.cancel.clone(),
            progress: opts.progress.clone(),
        };
        run_chunks(
            source.nchunks(),
            source.size,
            &ctl,
            || (source.scratch(), vec![0u8; source.chunk_bytes]),
            |(sc, buf), c| match source.read_chunk(sc, c, buf)? {
                Chunk::Empty(n) => Ok(n),
                Chunk::Data(n) => {
                    let w = write_sparse(&out, &buf[..n], c * source.chunk_bytes as u64)
                        .map_err(|e| ImageError::io("écriture du disque brut", e))?;
                    written.fetch_add(w, Ordering::Relaxed);
                    Ok(n)
                }
            },
        )?;
        out.sync_all()
            .map_err(|e| ImageError::io("synchronisation du disque brut", e))
    })();
    drop(out);
    let published = result.and_then(|()| publish(&partial, dst));
    if published.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    published?;
    Ok(ConvertStats {
        size: total,
        virtual_size: source.size,
        written: written.load(Ordering::Relaxed),
    })
}

/// Publie `partial` sous le nom `dst` sans jamais écraser (lien dur, sinon renommage).
fn publish(partial: &Path, dst: &Path) -> Result<(), ImageError> {
    match std::fs::hard_link(partial, dst) {
        Ok(()) => {
            let _ = std::fs::remove_file(partial);
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(invalid(format!(
                "{} existe déjà : refus de l'écraser",
                dst.display()
            )));
        }
        Err(_) => {
            if dst.symlink_metadata().is_ok() {
                return Err(invalid(format!(
                    "{} existe déjà : refus de l'écraser",
                    dst.display()
                )));
            }
            std::fs::rename(partial, dst)
                .map_err(|e| ImageError::io(format!("publication de {}", dst.display()), e))?;
        }
    }
    if let Some(dir) = dst.parent().filter(|d| !d.as_os_str().is_empty()) {
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}

/// Convertit `src` (qcow2) en disque brut creux `dst` (créé, jamais écrasé). Le disque final fait
/// `max(taille virtuelle, min_size)` octets : l'agrandissement est un simple `set_len` (le système
/// invité étend lui-même sa partition, cloud-init `growpart`). Renvoie la taille finale.
/// Enveloppe compatible de [`convert_to_raw_with`] (état actuel, sans progression).
pub fn convert_to_raw(src: &Path, dst: &Path, min_size: u64) -> Result<u64, ImageError> {
    let opts = ConvertOptions {
        min_size,
        ..Default::default()
    };
    Ok(convert_to_raw_with(src, dst, &opts)?.size)
}

// ---------------------------------------------------------------------------------------------
// Vérification
// ---------------------------------------------------------------------------------------------

/// Options de [`verify_raw`].
#[derive(Clone, Default)]
pub struct VerifyOptions {
    /// Nombre de fils (0 : automatique, jusqu'à 8).
    pub threads: usize,
    pub cancel: Option<Arc<AtomicBool>>,
    pub progress: Option<Arc<ProgressFn>>,
}

/// Compare le contenu logique du qcow2 `src` (état courant, ou instantané `snapshot`) au fichier
/// brut `raw` : les `taille logique` premiers octets doivent être identiques (le brut peut être
/// plus grand, cf. `min_size`). Renvoie le nombre d'octets comparés ; une différence est une
/// erreur qui donne un offset de désaccord.
pub fn verify_raw(
    src: &Path,
    raw: &Path,
    snapshot: Option<&str>,
    opts: &VerifyOptions,
) -> Result<u64, ImageError> {
    let source = Source::open(src, snapshot)?;
    let (rawf, raw_len) = open_ro(raw)?;
    if raw_len < source.size {
        return Err(invalid(format!(
            "le fichier brut ({raw_len} octets) est plus court que le disque ({} octets)",
            source.size
        )));
    }
    let ctl = Control {
        threads: opts.threads,
        cancel: opts.cancel.clone(),
        progress: opts.progress.clone(),
    };
    run_chunks(
        source.nchunks(),
        source.size,
        &ctl,
        || {
            (
                source.scratch(),
                vec![0u8; source.chunk_bytes],
                vec![0u8; source.chunk_bytes],
            )
        },
        |(sc, buf, rbuf), c| {
            let guest0 = c * source.chunk_bytes as u64;
            let chunk = source.read_chunk(sc, c, buf)?;
            let (n, expected): (usize, Option<&[u8]>) = match chunk {
                Chunk::Empty(n) => (n, None),
                Chunk::Data(n) => (n, Some(&buf[..n])),
            };
            rawf.read_exact_at(&mut rbuf[..n], guest0)
                .map_err(|e| ImageError::io("lecture du disque brut", e))?;
            let diff = match expected {
                Some(e) => e.iter().zip(&rbuf[..n]).position(|(a, b)| a != b),
                None if all_zero(&rbuf[..n]) => None,
                None => rbuf[..n].iter().position(|b| *b != 0),
            };
            if let Some(p) = diff {
                return Err(invalid(format!(
                    "différence à l'offset {} (qcow2 : {:#04x}, brut : {:#04x})",
                    guest0 + p as u64,
                    expected.map_or(0, |e| e[p]),
                    rbuf[p]
                )));
            }
            Ok(n)
        },
    )?;
    Ok(source.size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::DeflateEncoder;
    use flate2::Compression as Level;
    use std::io::Write;
    use std::sync::atomic::AtomicUsize;

    /// Générateur pseudo-aléatoire déterministe (xorshift64*).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
        fn bytes(&mut self, n: usize) -> Vec<u8> {
            (0..n).map(|_| (self.next() >> 33) as u8).collect()
        }
    }

    /// Écrivain minimal de qcow2 pour les tests (aucune dépendance à un outil externe).
    struct W {
        img: Vec<u8>,
        bits: u32,
        version: u32,
        snaps: Vec<Snap>,
    }
    struct Snap {
        id: String,
        name: String,
        l1_off: u64,
        l1_size: u32,
        disk_size: u64,
        vm_state: u64,
        date: u32,
    }
    const COPIED: u64 = 1 << 63;

    impl W {
        fn new(bits: u32, version: u32) -> W {
            W {
                img: vec![0u8; 1 << bits],
                bits,
                version,
                snaps: Vec::new(),
            }
        }
        fn cs(&self) -> usize {
            1 << self.bits
        }
        fn alloc(&mut self) -> u64 {
            let off = self.img.len();
            self.img.resize(off + self.cs(), 0);
            off as u64
        }
        /// Cluster de données brutes ; renvoie l'entrée L2.
        fn plain(&mut self, d: &[u8]) -> u64 {
            let off = self.alloc();
            self.img[off as usize..off as usize + d.len()].copy_from_slice(d);
            off | COPIED
        }
        /// Cluster compressé (zlib) ; renvoie l'entrée L2.
        fn compressed(&mut self, d: &[u8]) -> u64 {
            let mut enc = DeflateEncoder::new(Vec::new(), Level::default());
            enc.write_all(d).unwrap();
            let z = enc.finish().unwrap();
            let host = self.img.len() as u64;
            self.img.extend_from_slice(&z);
            let cs = self.cs();
            self.img.resize(self.img.len().div_ceil(cs) * cs + cs, 0);
            let nsect = (z.len() as u64 + (host & 511)).div_ceil(512) - 1;
            let x = 62 - (self.bits - 8);
            COMPRESSED | (nsect << x) | host
        }
        fn zero() -> u64 {
            ZERO_FLAG | COPIED
        }
        /// Construit L2 + L1 pour `ents` (une entrée par cluster invité) ; renvoie (offset L1, taille L1).
        fn tables(&mut self, ents: &[u64]) -> (u64, u32) {
            let l2n = self.cs() / 8;
            let n_l1 = ents.len().div_ceil(l2n).max(1);
            let l1_clusters = (n_l1 * 8).div_ceil(self.cs());
            let l1_off = self.img.len() as u64;
            self.img.resize(self.img.len() + l1_clusters * self.cs(), 0);
            for (i, group) in ents.chunks(l2n).enumerate() {
                if group.iter().all(|e| *e == 0) {
                    continue;
                }
                let l2 = self.alloc();
                for (j, e) in group.iter().enumerate() {
                    let p = l2 as usize + j * 8;
                    self.img[p..p + 8].copy_from_slice(&e.to_be_bytes());
                }
                let p = l1_off as usize + i * 8;
                self.img[p..p + 8].copy_from_slice(&(l2 | COPIED).to_be_bytes());
            }
            (l1_off, n_l1 as u32)
        }
        fn snapshot(&mut self, id: &str, name: &str, ents: &[u64], disk_size: u64, vm_state: u64) {
            let (l1_off, l1_size) = self.tables(ents);
            let date = 1_700_000_000 + self.snaps.len() as u32;
            self.snaps.push(Snap {
                id: id.into(),
                name: name.into(),
                l1_off,
                l1_size,
                disk_size,
                vm_state,
                date,
            });
        }
        fn finish(mut self, size: u64, ents: &[u64]) -> Vec<u8> {
            let (l1_off, l1_size) = self.tables(ents);
            let mut table = Vec::new();
            for s in &self.snaps {
                table.extend_from_slice(&s.l1_off.to_be_bytes());
                table.extend_from_slice(&s.l1_size.to_be_bytes());
                table.extend_from_slice(&(s.id.len() as u16).to_be_bytes());
                table.extend_from_slice(&(s.name.len() as u16).to_be_bytes());
                table.extend_from_slice(&s.date.to_be_bytes());
                table.extend_from_slice(&7u32.to_be_bytes()); // date_nsec
                table.extend_from_slice(&123_456u64.to_be_bytes()); // vm_clock
                table.extend_from_slice(&(s.vm_state as u32).to_be_bytes());
                table.extend_from_slice(&16u32.to_be_bytes()); // extra
                table.extend_from_slice(&s.vm_state.to_be_bytes());
                table.extend_from_slice(&s.disk_size.to_be_bytes());
                table.extend_from_slice(s.id.as_bytes());
                table.extend_from_slice(s.name.as_bytes());
                table.resize(table.len().div_ceil(8) * 8, 0);
            }
            let snap_off = self.img.len() as u64;
            if !table.is_empty() {
                let cs = self.cs();
                self.img.extend_from_slice(&table);
                self.img.resize(self.img.len().div_ceil(cs) * cs, 0);
            }
            let h = &mut self.img;
            h[0..4].copy_from_slice(&MAGIC);
            h[4..8].copy_from_slice(&self.version.to_be_bytes());
            h[20..24].copy_from_slice(&self.bits.to_be_bytes());
            h[24..32].copy_from_slice(&size.to_be_bytes());
            h[36..40].copy_from_slice(&l1_size.to_be_bytes());
            h[40..48].copy_from_slice(&l1_off.to_be_bytes());
            h[60..64].copy_from_slice(&(self.snaps.len() as u32).to_be_bytes());
            if !table.is_empty() {
                h[64..72].copy_from_slice(&snap_off.to_be_bytes());
            }
            if self.version == 3 {
                h[96..100].copy_from_slice(&4u32.to_be_bytes());
                h[100..104].copy_from_slice(&104u32.to_be_bytes());
            }
            self.img
        }
    }

    /// Image 5 clusters de 512 octets : brut, compressé, zéro, absent, brut (comme avant 17d).
    fn sample() -> (Vec<u8>, Vec<u8>) {
        let cs = 512usize;
        let mut expect = vec![0u8; cs * 5];
        for (i, b) in expect[..cs].iter_mut().enumerate() {
            *b = (i % 251) as u8 + 1;
        }
        expect[cs..2 * cs].fill(b'A');
        for (i, b) in expect[4 * cs..].iter_mut().enumerate() {
            *b = (i % 7) as u8 + 9;
        }
        let mut w = W::new(9, 3);
        let e0 = w.plain(&expect[..cs]);
        let e1 = w.compressed(&expect[cs..2 * cs]);
        let e4 = w.plain(&expect[4 * cs..]);
        let img = w.finish(expect.len() as u64, &[e0, e1, W::zero(), 0, e4]);
        (img, expect)
    }

    /// Image avec deux instantanés. Disque : 200 clusters de 512 octets (3 tables L2).
    /// État 1 (instantané « un ») : motif 1 ; état 2 (« deux ») : cluster 10 modifié, cluster 100
    /// compressé ; état actuel : cluster 10 effacé (zéro), cluster 150 ajouté.
    fn with_snapshots() -> (Vec<u8>, Vec<Vec<u8>>) {
        let cs = 512usize;
        let n = 200usize;
        let mut rng = Rng(42);
        let mut w = W::new(9, 3);
        let mut state = vec![vec![0u8; cs]; n];
        let mut ents = vec![0u64; n];
        for i in [0usize, 1, 2, 3, 10, 11, 64, 65, 130, 199] {
            state[i] = rng.bytes(cs);
            ents[i] = w.plain(&state[i]);
        }
        let flat = |s: &[Vec<u8>]| s.concat();
        let s1 = flat(&state);
        w.snapshot("1", "un", &ents.clone(), (n * cs) as u64, 0);
        // État 2.
        state[10] = rng.bytes(cs);
        ents[10] = w.plain(&state[10]);
        state[100] = vec![b'Z'; cs];
        ents[100] = w.compressed(&state[100]);
        let s2 = flat(&state);
        w.snapshot("2", "deux", &ents.clone(), (n * cs) as u64, 4096);
        // État actuel.
        state[10] = vec![0u8; cs];
        ents[10] = W::zero();
        state[150] = rng.bytes(cs);
        ents[150] = w.plain(&state[150]);
        let cur = flat(&state);
        let img = w.finish((n * cs) as u64, &ents);
        (img, vec![cur, s1, s2])
    }

    fn write(d: &Path, name: &str, data: &[u8]) -> PathBuf {
        let p = d.join(name);
        std::fs::write(&p, data).unwrap();
        p
    }

    fn opts() -> ConvertOptions {
        ConvertOptions::default()
    }

    #[test]
    fn convertit_brut_compresse_zero_et_absent() {
        let d = tempfile::tempdir().unwrap();
        let (img, expect) = sample();
        let src = write(d.path(), "a.qcow2", &img);
        assert!(is_qcow2(&src));
        assert_eq!(virtual_size(&src).unwrap(), expect.len() as u64);
        let dst = d.path().join("a.raw");
        let n = convert_to_raw(&src, &dst, 0).unwrap();
        assert_eq!(n, expect.len() as u64);
        assert_eq!(std::fs::read(&dst).unwrap(), expect);
        assert!(!partial_path(&dst).exists(), "le .partial a disparu");
        // Agrandissement et refus d'écraser.
        let dst2 = d.path().join("b.raw");
        assert_eq!(convert_to_raw(&src, &dst2, 1 << 20).unwrap(), 1 << 20);
        assert!(convert_to_raw(&src, &dst2, 0).is_err());
        assert_eq!(
            std::fs::metadata(&dst2).unwrap().len(),
            1 << 20,
            "non écrasé"
        );
        // La source n'a pas bougé.
        assert_eq!(std::fs::read(&src).unwrap(), img);
    }

    #[test]
    fn version_2_sans_drapeau_zero() {
        let mut w = W::new(9, 2);
        let e0 = w.plain(&[7u8; 512]);
        let img = w.finish(1024, &[e0, 0]);
        let d = tempfile::tempdir().unwrap();
        let src = write(d.path(), "v2.qcow2", &img);
        assert_eq!(info(&src).unwrap().version, 2);
        let dst = d.path().join("v2.raw");
        convert_to_raw(&src, &dst, 0).unwrap();
        let mut expect = vec![7u8; 512];
        expect.resize(1024, 0);
        assert_eq!(std::fs::read(&dst).unwrap(), expect);
    }

    #[test]
    fn info_decrit_l_image() {
        let (img, _) = with_snapshots();
        let d = tempfile::tempdir().unwrap();
        let src = write(d.path(), "s.qcow2", &img);
        let i = info(&src).unwrap();
        assert_eq!(i.version, 3);
        assert_eq!(i.virtual_size, 200 * 512);
        assert_eq!(i.cluster_size, 512);
        assert_eq!(i.snapshot_count, 2);
        assert_eq!(i.incompatible_features, 0);
        assert!(!i.dirty && !i.has_backing_file && i.encryption_method == 0);
        assert_eq!(i.compression, Compression::Zlib);
        assert!(i.unsupported.is_empty());
    }

    #[test]
    fn liste_des_instantanes() {
        let (img, _) = with_snapshots();
        let d = tempfile::tempdir().unwrap();
        let src = write(d.path(), "s.qcow2", &img);
        let l = snapshots(&src).unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!((l[0].id.as_str(), l[0].name.as_str()), ("1", "un"));
        assert_eq!((l[1].id.as_str(), l[1].name.as_str()), ("2", "deux"));
        assert_eq!(l[0].vm_state_size, 0);
        assert_eq!(l[1].vm_state_size, 4096);
        assert_eq!(l[0].disk_size, Some(200 * 512));
        assert_eq!(l[0].date_sec, 1_700_000_000);
        assert_eq!(l[1].date_sec, 1_700_000_001);
        assert_eq!(l[0].date_nsec, 7);
        assert_eq!(l[0].vm_clock_nsec, 123_456);
        assert!(l[0].l1_offset % 512 == 0 && l[0].l1_offset != l[1].l1_offset);
        assert_eq!(l[0].l1_size, 4);
        let (sample_img, _) = sample();
        let s2 = write(d.path(), "p.qcow2", &sample_img);
        assert!(snapshots(&s2).unwrap().is_empty());
    }

    #[test]
    fn extrait_chaque_instantane_par_id_ou_nom() {
        let (img, states) = with_snapshots();
        let d = tempfile::tempdir().unwrap();
        let src = write(d.path(), "s.qcow2", &img);
        for (k, (key, want)) in [
            (None, &states[0]),
            (Some("1"), &states[1]),
            (Some("un"), &states[1]),
            (Some("2"), &states[2]),
            (Some("deux"), &states[2]),
        ]
        .into_iter()
        .enumerate()
        {
            for threads in [1, 3] {
                let dst = d.path().join(format!("o{k}-{threads}.raw"));
                let o = ConvertOptions {
                    snapshot: key.map(String::from),
                    threads,
                    ..opts()
                };
                let st = convert_to_raw_with(&src, &dst, &o).unwrap();
                assert_eq!(st.size, want.len() as u64);
                assert_eq!(&std::fs::read(&dst).unwrap(), want, "clé {key:?}");
                let v = VerifyOptions {
                    threads,
                    ..Default::default()
                };
                verify_raw(&src, &dst, key, &v).unwrap();
            }
        }
        let o = ConvertOptions {
            snapshot: Some("inconnu".into()),
            ..opts()
        };
        let dst = d.path().join("x.raw");
        let e = convert_to_raw_with(&src, &dst, &o).unwrap_err().to_string();
        assert!(e.contains("introuvable") && e.contains("deux"), "{e}");
        assert!(!dst.exists() && !partial_path(&dst).exists());
    }

    #[test]
    fn verification_detecte_les_differences() {
        let (img, states) = with_snapshots();
        let d = tempfile::tempdir().unwrap();
        let src = write(d.path(), "s.qcow2", &img);
        let v = VerifyOptions::default();
        // L'état actuel ne correspond pas au brut d'un instantané.
        let raw1 = write(d.path(), "1.raw", &states[1]);
        let e = verify_raw(&src, &raw1, None, &v).unwrap_err().to_string();
        assert!(e.contains("différence à l'offset"), "{e}");
        verify_raw(&src, &raw1, Some("un"), &v).unwrap();
        // Un octet changé dans une zone allouée, puis dans une zone vide.
        for pos in [150 * 512 + 3, 20 * 512] {
            let mut bad = states[0].clone();
            bad[pos] ^= 1;
            let p = write(d.path(), "bad.raw", &bad);
            let e = verify_raw(&src, &p, None, &v).unwrap_err().to_string();
            assert!(e.contains(&format!("offset {pos} ")), "{e}");
        }
        // Brut trop court, brut plus grand (accepté).
        let short = write(d.path(), "short.raw", &states[0][..1000]);
        assert!(verify_raw(&src, &short, None, &v)
            .unwrap_err()
            .to_string()
            .contains("plus court"));
        let mut big = states[0].clone();
        big.extend_from_slice(&[0u8; 4096]);
        let p = write(d.path(), "big.raw", &big);
        assert_eq!(verify_raw(&src, &p, None, &v).unwrap(), 200 * 512);
    }

    #[test]
    fn progression_croissante_et_complete() {
        let (img, _) = with_snapshots();
        let d = tempfile::tempdir().unwrap();
        let src = write(d.path(), "s.qcow2", &img);
        let seen = Arc::new(Mutex::new(Vec::<(u64, u64)>::new()));
        let s2 = seen.clone();
        let o = ConvertOptions {
            threads: 4,
            progress: Some(Arc::new(move |a, b| s2.lock().unwrap().push((a, b)))),
            ..opts()
        };
        convert_to_raw_with(&src, &d.path().join("o.raw"), &o).unwrap();
        let v = seen.lock().unwrap();
        assert!(!v.is_empty());
        assert!(v.windows(2).all(|w| w[0].0 < w[1].0), "croissante : {v:?}");
        assert!(v.iter().all(|x| x.1 == 200 * 512));
        assert_eq!(v.last().unwrap().0, 200 * 512);
    }

    #[test]
    fn annulation_supprime_le_partiel() {
        let d = tempfile::tempdir().unwrap();
        // Image de 1 Gio creuse mais de nombreux blocs : l'annulation vient du rappel.
        let mut w = W::new(12, 3);
        let size = 512u64 << 20;
        let mut ents = vec![0u64; (size / 4096) as usize];
        ents[0] = w.plain(&[5u8; 4096]);
        let img = w.finish(size, &ents);
        let src = write(d.path(), "g.qcow2", &img);
        let flag = Arc::new(AtomicBool::new(false));
        let f2 = flag.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let c2 = calls.clone();
        let o = ConvertOptions {
            threads: 2,
            cancel: Some(flag.clone()),
            progress: Some(Arc::new(move |_, _| {
                if c2.fetch_add(1, Ordering::Relaxed) == 3 {
                    f2.store(true, Ordering::Relaxed);
                }
            })),
            ..opts()
        };
        let dst = d.path().join("g.raw");
        let e = convert_to_raw_with(&src, &dst, &o).unwrap_err();
        assert!(matches!(e, ImageError::Cancelled), "{e}");
        assert!(!dst.exists(), "pas de sortie");
        assert!(!partial_path(&dst).exists(), "pas de .partial");
        // Annulée avant de commencer.
        let o = ConvertOptions {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..opts()
        };
        assert!(matches!(
            convert_to_raw_with(&src, &dst, &o),
            Err(ImageError::Cancelled)
        ));
        assert!(!dst.exists() && !partial_path(&dst).exists());
        // Vérification annulée aussi.
        let ok = d.path().join("ok.raw");
        convert_to_raw(&src, &ok, 0).unwrap();
        let v = VerifyOptions {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..Default::default()
        };
        assert!(matches!(
            verify_raw(&src, &ok, None, &v),
            Err(ImageError::Cancelled)
        ));
    }

    #[test]
    fn sortie_creuse_et_gros_disque_multi_blocs() {
        let d = tempfile::tempdir().unwrap();
        // 20 Mio, clusters de 4 Kio, données contiguës, compressées, zéros, partiellement nulles.
        let mut rng = Rng(7);
        let cs = 4096usize;
        let n = 20 * 256;
        let mut w = W::new(12, 3);
        let mut expect = vec![0u8; n * cs];
        let mut ents = vec![0u64; n];
        for i in 0..n {
            match i % 97 {
                0..=20 => {
                    let b = rng.bytes(cs);
                    expect[i * cs..(i + 1) * cs].copy_from_slice(&b);
                    ents[i] = w.plain(&b);
                }
                21..=25 => {
                    let b = vec![(i % 200) as u8 + 1; cs];
                    expect[i * cs..(i + 1) * cs].copy_from_slice(&b);
                    ents[i] = w.compressed(&b);
                }
                26..=30 => ents[i] = W::zero(),
                31 => {
                    // moitié de données, moitié de zéros
                    let mut b = rng.bytes(cs / 2);
                    b.resize(cs, 0);
                    expect[i * cs..(i + 1) * cs].copy_from_slice(&b);
                    ents[i] = w.plain(&b);
                }
                _ => {}
            }
        }
        let size = (n * cs) as u64 - 1000; // fin de disque non alignée
        expect.truncate(size as usize);
        let img = w.finish(size, &ents);
        let src = write(d.path(), "m.qcow2", &img);
        let mut last = None;
        for threads in [1, 4] {
            let dst = d.path().join(format!("m{threads}.raw"));
            let o = ConvertOptions { threads, ..opts() };
            let st = convert_to_raw_with(&src, &dst, &o).unwrap();
            assert_eq!(std::fs::read(&dst).unwrap(), expect);
            assert!(
                st.written < size / 2 + 1,
                "écriture creuse : {}",
                st.written
            );
            last = Some(dst);
        }
        verify_raw(&src, &last.unwrap(), None, &VerifyOptions::default()).unwrap();
    }

    #[test]
    fn grand_disque_creux_reste_creux() {
        use std::os::unix::fs::MetadataExt;
        let d = tempfile::tempdir().unwrap();
        let size = 256u64 << 20;
        let mut w = W::new(16, 3);
        let mut ents = vec![0u64; (size >> 16) as usize];
        ents[0] = w.plain(&[3u8; 65536]);
        ents[3000] = w.plain(&[4u8; 65536]);
        let src = write(d.path(), "g.qcow2", &w.finish(size, &ents));
        let dst = d.path().join("g.raw");
        let st = convert_to_raw_with(&src, &dst, &opts()).unwrap();
        assert_eq!(st.written, 2 * 65536);
        let md = std::fs::metadata(&dst).unwrap();
        assert_eq!(md.len(), size);
        assert!(
            md.blocks() * 512 < size / 8,
            "{} octets alloués",
            md.blocks() * 512
        );
        verify_raw(&src, &dst, None, &VerifyOptions::default()).unwrap();
    }

    #[test]
    fn cluster_compresse_corrompu_ou_tronque() {
        let mut w = W::new(9, 3);
        let e = w.compressed(&[9u8; 512]);
        let img = w.finish(512, &[e]);
        let d = tempfile::tempdir().unwrap();
        // Données de déflate détruites.
        let mut bad = img.clone();
        let host = (e & ((1u64 << (62 - 1)) - 1)) as usize;
        for b in &mut bad[host..host + 8] {
            *b = 0xff;
        }
        let src = write(d.path(), "c.qcow2", &bad);
        let dst = d.path().join("c.raw");
        let err = convert_to_raw(&src, &dst, 0).unwrap_err().to_string();
        assert!(err.contains("compressé"), "{err}");
        assert!(!dst.exists() && !partial_path(&dst).exists());
        // Fichier tronqué avant le cluster compressé.
        let src = write(d.path(), "t.qcow2", &img[..host]);
        assert!(convert_to_raw(&src, &d.path().join("t.raw"), 0).is_err());
    }

    fn patched(base: &[u8], f: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut v = base.to_vec();
        f(&mut v);
        v
    }

    #[test]
    fn refus_clairs() {
        let d = tempfile::tempdir().unwrap();
        let (base, _) = sample();
        let cases: Vec<(&str, Vec<u8>, &str)> = vec![
            (
                "fichier de base",
                patched(&base, |v| {
                    v[8..16].copy_from_slice(&1000u64.to_be_bytes());
                    v[16..20].copy_from_slice(&4u32.to_be_bytes());
                }),
                "fichier de base",
            ),
            (
                "chiffrement",
                patched(&base, |v| v[32..36].copy_from_slice(&1u32.to_be_bytes())),
                "chiffrée",
            ),
            (
                "données externes",
                patched(&base, |v| v[72..80].copy_from_slice(&4u64.to_be_bytes())),
                "données externes",
            ),
            (
                "L2 étendues",
                patched(&base, |v| v[72..80].copy_from_slice(&16u64.to_be_bytes())),
                "L2 étendues",
            ),
            (
                "zstd",
                patched(&base, |v| {
                    v[72..80].copy_from_slice(&8u64.to_be_bytes());
                    v[100..104].copy_from_slice(&112u32.to_be_bytes());
                    v[104] = 1;
                }),
                "zstd",
            ),
            (
                "bits inconnus",
                patched(&base, |v| {
                    v[72..80].copy_from_slice(&(1u64 << 40).to_be_bytes())
                }),
                "inconnus",
            ),
            (
                "corrompue",
                patched(&base, |v| v[72..80].copy_from_slice(&2u64.to_be_bytes())),
                "corrompue",
            ),
            (
                "version 4",
                patched(&base, |v| v[4..8].copy_from_slice(&4u32.to_be_bytes())),
                "version 4",
            ),
            (
                "cluster 2^30",
                patched(&base, |v| v[20..24].copy_from_slice(&30u32.to_be_bytes())),
                "cluster",
            ),
            (
                "taille 2^60",
                patched(&base, |v| {
                    v[24..32].copy_from_slice(&(1u64 << 60).to_be_bytes())
                }),
                "limite",
            ),
            (
                "L1 hors fichier",
                patched(&base, |v| {
                    v[40..48].copy_from_slice(&(1u64 << 40).to_be_bytes())
                }),
                "L1",
            ),
            (
                "L1 mal alignée",
                patched(&base, |v| v[40..48].copy_from_slice(&513u64.to_be_bytes())),
                "L1",
            ),
            (
                "L1 démesurée",
                patched(&base, |v| {
                    v[36..40].copy_from_slice(&u32::MAX.to_be_bytes())
                }),
                "L1",
            ),
            (
                "L1 trop petite",
                patched(&base, |v| v[36..40].copy_from_slice(&0u32.to_be_bytes())),
                "L1",
            ),
            (
                "trop d'instantanés",
                patched(&base, |v| {
                    v[60..64].copy_from_slice(&u32::MAX.to_be_bytes())
                }),
                "instantanés",
            ),
        ];
        for (name, data, want) in cases {
            let src = write(d.path(), "r.qcow2", &data);
            let dst = d.path().join("r.raw");
            let e = convert_to_raw(&src, &dst, 0).unwrap_err().to_string();
            assert!(e.contains(want), "{name} : {e}");
            assert!(!dst.exists() && !partial_path(&dst).exists(), "{name}");
        }
        // `inspect` décrit sans refuser.
        let enc = patched(&base, |v| v[32..36].copy_from_slice(&1u32.to_be_bytes()));
        let src = write(d.path(), "e.qcow2", &enc);
        let i = inspect(&src).unwrap();
        assert_eq!(i.encryption_method, 1);
        assert_eq!(i.unsupported.len(), 1);
        assert!(info(&src).is_err() && virtual_size(&src).is_err());
        // Le marqueur sale est signalé sans bloquer.
        let dirty = patched(&base, |v| v[72..80].copy_from_slice(&1u64.to_be_bytes()));
        let src = write(d.path(), "d.qcow2", &dirty);
        assert!(info(&src).unwrap().dirty);
        convert_to_raw(&src, &d.path().join("d.raw"), 0).unwrap();
        // Pas un qcow2.
        let raw = write(
            d.path(),
            "c.img",
            b"pas un qcow2 du tout, vraiment pas, non non",
        );
        assert!(!is_qcow2(&raw));
        assert!(convert_to_raw(&raw, &d.path().join("c.raw"), 0).is_err());
    }

    #[test]
    fn tables_et_offsets_malveillants() {
        let d = tempfile::tempdir().unwrap();
        let (base, _) = with_snapshots();
        let h = parse_header(&base[..112]).unwrap();
        let l1_off = h.l1_offset as usize;
        let snap_off = h.snapshots_offset as usize;
        let run = |data: &[u8], snap: Option<&str>| {
            let src = write(d.path(), "m.qcow2", data);
            let dst = d.path().join("m.raw");
            let _ = std::fs::remove_file(&dst);
            let o = ConvertOptions {
                snapshot: snap.map(String::from),
                ..opts()
            };
            let r = convert_to_raw_with(&src, &dst, &o).map(|_| ());
            assert!(!dst.exists() || r.is_ok());
            assert!(!partial_path(&dst).exists());
            r.map_err(|e| e.to_string())
        };
        // L2 pointant hors du fichier / mal alignée.
        let out = patched(&base, |v| {
            v[l1_off..l1_off + 8].copy_from_slice(&((1u64 << 45) | COPIED).to_be_bytes())
        });
        assert!(run(&out, None).unwrap_err().contains("L2"));
        let mis = patched(&base, |v| {
            v[l1_off..l1_off + 8].copy_from_slice(&(1025u64 | COPIED).to_be_bytes())
        });
        assert!(run(&mis, None).is_err());
        // Cluster de données hors du fichier (L2 0 -> entrée absurde).
        let l2 = (u64::from_be_bytes(base[l1_off..l1_off + 8].try_into().unwrap()) & OFFSET_MASK)
            as usize;
        let far = patched(&base, |v| {
            v[l2..l2 + 8].copy_from_slice(&((1u64 << 44) | COPIED).to_be_bytes())
        });
        assert!(run(&far, None).unwrap_err().contains("hors du fichier"));
        let misc = patched(&base, |v| {
            v[l2..l2 + 8].copy_from_slice(&(3000u64 | COPIED).to_be_bytes())
        });
        assert!(
            run(&misc, None).is_ok(),
            "3000 est masqué en 2560 (aligné sur 512)"
        );
        let mut w = W::new(12, 3);
        let e = w.plain(&[1u8; 4096]);
        let b12 = w.finish(4096, &[e]);
        let h12 = parse_header(&b12[..112]).unwrap();
        let l2_12 = (u64::from_be_bytes(
            b12[h12.l1_offset as usize..h12.l1_offset as usize + 8]
                .try_into()
                .unwrap(),
        ) & OFFSET_MASK) as usize;
        let mis = patched(&b12, |v| {
            v[l2_12..l2_12 + 8].copy_from_slice(&(0x3200u64 | COPIED).to_be_bytes())
        });
        assert!(run(&mis, None).unwrap_err().contains("aligné"));
        // Cluster compressé hors du fichier.
        let comp = patched(&base, |v| {
            v[l2..l2 + 8].copy_from_slice(&(COMPRESSED | (1u64 << 40)).to_be_bytes())
        });
        assert!(run(&comp, None).is_err());
        // Instantané : L1 hors du fichier, table coupée, extra démesuré, nom plus long que la table.
        let bad_l1 = patched(&base, |v| {
            v[snap_off..snap_off + 8].copy_from_slice(&(1u64 << 40).to_be_bytes())
        });
        assert!(run(&bad_l1, Some("un")).unwrap_err().contains("L1"));
        assert!(run(&bad_l1, None).is_ok(), "l'état actuel reste lisible");
        let extra = patched(&base, |v| {
            v[snap_off + 36..snap_off + 40].copy_from_slice(&u32::MAX.to_be_bytes())
        });
        assert!(run(&extra, Some("un")).unwrap_err().contains("démesurées"));
        let cut = base[..snap_off + 50].to_vec();
        assert!(run(&cut, Some("un")).is_err());
        let name = patched(&base, |v| {
            v[snap_off + 14..snap_off + 16].copy_from_slice(&u16::MAX.to_be_bytes())
        });
        assert!(run(&name, Some("un")).is_err());
        // Table d'instantanés hors du fichier, ou nombre énorme dans un fichier petit.
        let off = patched(&base, |v| {
            v[64..72].copy_from_slice(&(1u64 << 50).to_be_bytes())
        });
        assert!(snapshots(&write(d.path(), "o.qcow2", &off)).is_err());
        let many = patched(&base, |v| {
            v[60..64].copy_from_slice(&MAX_SNAPSHOTS.to_be_bytes())
        });
        assert!(snapshots(&write(d.path(), "n.qcow2", &many)).is_err());
        // Taille d'instantané démesurée : incohérente avec sa L1 (pas de balayage de 64 Tio).
        let big = patched(&base, |v| {
            v[snap_off + 40 + 8..snap_off + 40 + 16].copy_from_slice(&(1u64 << 45).to_be_bytes())
        });
        assert!(run(&big, Some("un")).unwrap_err().contains("L1"));
    }

    #[test]
    fn fuzz_deterministe_sans_panique() {
        let d = tempfile::tempdir().unwrap();
        let bases = [with_snapshots().0, sample().0];
        let mut rng = Rng(0x00c0_ffee);
        let mut ok = 0;
        let mut ko = 0;
        // 500 itérations par défaut (la synchronisation disque domine) ; FV_FUZZ_ITER pour plus.
        let iters: usize = std::env::var("FV_FUZZ_ITER")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(500);
        for it in 0..iters {
            let mut data = bases[it % 2].clone();
            let hot = [0usize, 72, 104, 112]; // zones sensibles : en-tête
            for _ in 0..1 + rng.below(4) {
                let pos = match rng.below(3) {
                    0 => rng.below(112.min(data.len())),
                    1 => rng.below(data.len()),
                    _ => hot[rng.below(hot.len())] + rng.below(8),
                };
                let pos = pos.min(data.len() - 1);
                match rng.below(5) {
                    0 => data[pos] = (rng.next() >> 40) as u8,
                    1 => data[pos] ^= 1 << rng.below(8),
                    2 => {
                        let e = (pos + 8).min(data.len());
                        let v =
                            [0u64, u64::MAX, 1 << 62, 1 << 63, 1, 0x1ff, rng.next()][rng.below(7)];
                        data[pos..e].copy_from_slice(&v.to_be_bytes()[..e - pos]);
                    }
                    3 => data.truncate(pos.max(1)),
                    _ => {
                        let e = (pos + 4).min(data.len());
                        let v = [0u32, u32::MAX, 1, 0x8000_0000][rng.below(4)];
                        data[pos..e].copy_from_slice(&v.to_be_bytes()[..e - pos]);
                    }
                }
            }
            let src = write(d.path(), "f.qcow2", &data);
            let _ = inspect(&src);
            let _ = info(&src);
            let _ = virtual_size(&src);
            let list = snapshots(&src).unwrap_or_default();
            let mut keys: Vec<Option<String>> = vec![None];
            keys.extend(list.iter().take(3).map(|s| Some(s.id.clone())));
            for key in keys {
                let dst = d.path().join("f.raw");
                let _ = std::fs::remove_file(&dst);
                let o = ConvertOptions {
                    snapshot: key.clone(),
                    threads: 2,
                    ..opts()
                };
                match convert_to_raw_with(&src, &dst, &o) {
                    Ok(_) => {
                        ok += 1;
                        let v = VerifyOptions {
                            threads: 2,
                            ..Default::default()
                        };
                        verify_raw(&src, &dst, key.as_deref(), &v).unwrap();
                    }
                    Err(_) => {
                        ko += 1;
                        assert!(!dst.exists());
                    }
                }
                assert!(!partial_path(&dst).exists());
            }
        }
        assert!(ok > 100 && ko > 100, "mutations variées : ok {ok}, ko {ko}");
    }

    /// Essai facultatif sur un vrai fichier (ignoré par défaut), pour comparer à l'outil de référence :
    /// `FV_QCOW2_SRC=<qcow2> FV_QCOW2_DST=<sortie brute> [FV_QCOW2_SNAPSHOT=<id|nom>]
    /// [FV_QCOW2_THREADS=<n>] [FV_QCOW2_VERIFY_AGAINST=<brut de l'outil de référence>]
    /// cargo test --release -p fv-image essai_reel -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn essai_reel() {
        let src = PathBuf::from(std::env::var("FV_QCOW2_SRC").expect("FV_QCOW2_SRC"));
        let snap = std::env::var("FV_QCOW2_SNAPSHOT").ok();
        let threads = std::env::var("FV_QCOW2_THREADS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        println!("{:#?}", info(&src).unwrap());
        for s in snapshots(&src).unwrap() {
            println!("{s:?}");
        }
        if let Ok(dst) = std::env::var("FV_QCOW2_DST") {
            let t = std::time::Instant::now();
            let o = ConvertOptions {
                snapshot: snap.clone(),
                threads,
                ..opts()
            };
            let st = convert_to_raw_with(&src, Path::new(&dst), &o).unwrap();
            let secs = t.elapsed().as_secs_f64();
            println!(
                "conversion : {:.1} s, {:.0} Mio/s logiques, {} Mio écrits ({st:?})",
                secs,
                st.virtual_size as f64 / secs / 1048576.0,
                st.written >> 20
            );
        }
        if let Ok(other) = std::env::var("FV_QCOW2_VERIFY_AGAINST") {
            let t = std::time::Instant::now();
            let v = VerifyOptions {
                threads,
                ..Default::default()
            };
            let n = verify_raw(&src, Path::new(&other), snap.as_deref(), &v).unwrap();
            println!(
                "vérification de {n} octets : {:.1} s",
                t.elapsed().as_secs_f64()
            );
        }
    }
}
