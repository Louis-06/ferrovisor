//! Serveur FUSE minimal pour virtio-fs (étape 19e) : un « passthrough » macOS, sans `virtiofsd`.
//!
//! Le noyau Linux de l'invité parle FUSE (protocole 7.31) dans les files virtio ; ce module décode
//! une requête (en-tête `fuse_in_header` + arguments) et produit la réponse (en-tête
//! `fuse_out_header` + corps). Il ne connaît ni virtio ni la mémoire de l'invité : voir
//! `virtio_fs.rs` pour le transport.
//!
//! # Cloisonnement
//!
//! - La racine du partage est ouverte **une seule fois** (descripteur de dossier). Toute opération
//!   passe ensuite par `openat`/`fstatat`/`unlinkat`… **relatifs** à un descripteur de dossier, avec
//!   un seul élément de nom à la fois.
//! - Un nœud FUSE retient `(parent, nom)`. Pour y accéder, le chemin est **re-parcouru depuis la
//!   racine, un élément à la fois, avec `O_NOFOLLOW | O_DIRECTORY`** : aucun lien symbolique n'est
//!   jamais suivi, `..` n'est jamais utilisé, donc aucun parcours ne peut sortir de l'arbre partagé,
//!   même si le Mac remplace un dossier par un lien pendant l'exécution (course renommage / lien).
//!   L'identité `(périphérique, inode)` du résultat est comparée à celle du nœud : sinon `ESTALE`.
//! - Les noms de la requête sont validés : ni vides, ni `.`, ni `..`, ni `/`, ni NUL, 255 octets au plus.
//! - `READLINK` renvoie le texte du lien ; c'est l'invité qui le suit, chez lui.
//! - Mode lecture seule : toute opération qui écrit renvoie `EROFS`.
//!
//! # Propriétaire
//!
//! L'invité voit tous les fichiers appartenant à `uid:gid` (1000 par défaut, réglable) ; les droits
//! sont ceux du Mac (sans `setuid`/`setgid`). Les fichiers créés appartiennent à l'utilisateur du
//! Mac qui lance `fv-vmm` ; `chown` est ignoré sans erreur (comme une « squash » NFS).
//!
//! # Erreurs
//!
//! Les `errno` de macOS sont traduits en `errno` Linux (ils diffèrent : `ENOTEMPTY`, `ELOOP`,
//! `ENAMETOOLONG`, `ENOSYS`, `ESTALE`, `ENODATA`…).

use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::Path;

/// Numéro du nœud racine.
pub const ROOT_ID: u64 = 1;
/// Taille maximale d'une écriture annoncée au noyau (`max_write`).
pub const MAX_WRITE: usize = 1 << 20;
/// Taille maximale d'une lecture servie d'un coup.
pub const MAX_READ: usize = 1 << 20;
/// Taille maximale d'une requête acceptée : en-tête, arguments, noms et données d'écriture.
pub const MAX_REQUEST: usize = MAX_WRITE + 64 * 1024;

const HDR_IN: usize = 40;
const HDR_OUT: usize = 16;
const NAME_MAX: usize = 255;
const LINK_MAX_LEN: usize = 1024;
/// Profondeur maximale d'un chemin re-parcouru (garde-fou contre un cycle de parents).
const MAX_DEPTH: usize = 1024;
/// Nombre maximal de fichiers et dossiers ouverts en même temps.
const MAX_HANDLES: usize = 4096;
/// Nombre maximal de nœuds suivis (nombre de références `lookup` distinctes).
const MAX_NODES: usize = 4_000_000;
/// Durée de validité (secondes) des entrées et attributs côté noyau invité.
const TTL_SECS: u64 = 1;

type R<T> = Result<T, i32>;

/// Numéros d'erreur de Linux (AArch64).
pub mod lx {
    pub const EPERM: i32 = 1;
    pub const ENOENT: i32 = 2;
    pub const EIO: i32 = 5;
    pub const ENXIO: i32 = 6;
    pub const E2BIG: i32 = 7;
    pub const EBADF: i32 = 9;
    pub const EAGAIN: i32 = 11;
    pub const ENOMEM: i32 = 12;
    pub const EACCES: i32 = 13;
    pub const EBUSY: i32 = 16;
    pub const EEXIST: i32 = 17;
    pub const EXDEV: i32 = 18;
    pub const ENODEV: i32 = 19;
    pub const ENOTDIR: i32 = 20;
    pub const EISDIR: i32 = 21;
    pub const EINVAL: i32 = 22;
    pub const ENFILE: i32 = 23;
    pub const EMFILE: i32 = 24;
    pub const ENOTTY: i32 = 25;
    pub const ETXTBSY: i32 = 26;
    pub const EFBIG: i32 = 27;
    pub const ENOSPC: i32 = 28;
    pub const ESPIPE: i32 = 29;
    pub const EROFS: i32 = 30;
    pub const EMLINK: i32 = 31;
    pub const EPIPE: i32 = 32;
    pub const ERANGE: i32 = 34;
    pub const EDEADLK: i32 = 35;
    pub const ENAMETOOLONG: i32 = 36;
    pub const ENOLCK: i32 = 37;
    pub const ENOSYS: i32 = 38;
    pub const ENOTEMPTY: i32 = 39;
    pub const ELOOP: i32 = 40;
    pub const ENODATA: i32 = 61;
    pub const EPROTO: i32 = 71;
    pub const EOVERFLOW: i32 = 75;
    pub const EOPNOTSUPP: i32 = 95;
    pub const ESTALE: i32 = 116;
    pub const EDQUOT: i32 = 122;
    pub const ECANCELED: i32 = 125;
}

/// Traduit un `errno` de macOS en `errno` Linux. Inconnu : `EIO`.
pub fn errno_to_linux(e: i32) -> i32 {
    use lx::*;
    match e {
        libc::EPERM => EPERM,
        libc::ENOENT => ENOENT,
        libc::EINTR => 4,
        libc::EIO => EIO,
        libc::ENXIO => ENXIO,
        libc::E2BIG => E2BIG,
        libc::EBADF => EBADF,
        libc::EDEADLK => EDEADLK,
        libc::ENOMEM => ENOMEM,
        libc::EACCES => EACCES,
        libc::EBUSY => EBUSY,
        libc::EEXIST => EEXIST,
        libc::EXDEV => EXDEV,
        libc::ENODEV => ENODEV,
        libc::ENOTDIR => ENOTDIR,
        libc::EISDIR => EISDIR,
        libc::EINVAL => EINVAL,
        libc::ENFILE => ENFILE,
        libc::EMFILE => EMFILE,
        libc::ENOTTY => ENOTTY,
        libc::ETXTBSY => ETXTBSY,
        libc::EFBIG => EFBIG,
        libc::ENOSPC => ENOSPC,
        libc::ESPIPE => ESPIPE,
        libc::EROFS => EROFS,
        libc::EMLINK => EMLINK,
        libc::EPIPE => EPIPE,
        libc::ERANGE => ERANGE,
        libc::EAGAIN => EAGAIN,
        libc::ELOOP => ELOOP,
        libc::ENAMETOOLONG => ENAMETOOLONG,
        libc::ENOTEMPTY => ENOTEMPTY,
        libc::EDQUOT => EDQUOT,
        libc::ESTALE => ESTALE,
        libc::ENOLCK => ENOLCK,
        libc::ENOSYS => ENOSYS,
        libc::EOVERFLOW => EOVERFLOW,
        libc::ECANCELED => ECANCELED,
        libc::ENOATTR => ENODATA,
        libc::ENOTSUP => EOPNOTSUPP, // ENOTSUP == EOPNOTSUPP côté Linux
        libc::EOPNOTSUPP => EOPNOTSUPP,
        libc::EFTYPE | libc::EILSEQ => EINVAL,
        _ => EIO,
    }
}

fn last_errno() -> i32 {
    errno_to_linux(fv_fspass::last_errno())
}

// ---- codes d'opération FUSE ---------------------------------------------------------------

mod op {
    pub const LOOKUP: u32 = 1;
    pub const FORGET: u32 = 2;
    pub const GETATTR: u32 = 3;
    pub const SETATTR: u32 = 4;
    pub const READLINK: u32 = 5;
    pub const SYMLINK: u32 = 6;
    pub const MKNOD: u32 = 8;
    pub const MKDIR: u32 = 9;
    pub const UNLINK: u32 = 10;
    pub const RMDIR: u32 = 11;
    pub const RENAME: u32 = 12;
    pub const LINK: u32 = 13;
    pub const OPEN: u32 = 14;
    pub const READ: u32 = 15;
    pub const WRITE: u32 = 16;
    pub const STATFS: u32 = 17;
    pub const RELEASE: u32 = 18;
    pub const FSYNC: u32 = 20;
    pub const FLUSH: u32 = 25;
    pub const INIT: u32 = 26;
    pub const OPENDIR: u32 = 27;
    pub const READDIR: u32 = 28;
    pub const RELEASEDIR: u32 = 29;
    pub const FSYNCDIR: u32 = 30;
    pub const ACCESS: u32 = 34;
    pub const CREATE: u32 = 35;
    pub const INTERRUPT: u32 = 36;
    pub const DESTROY: u32 = 38;
    pub const BATCH_FORGET: u32 = 42;
    pub const READDIRPLUS: u32 = 44;
    pub const RENAME2: u32 = 45;
}

const FATTR_MODE: u32 = 1 << 0;
const FATTR_UID: u32 = 1 << 1;
const FATTR_GID: u32 = 1 << 2;
const FATTR_SIZE: u32 = 1 << 3;
const FATTR_ATIME: u32 = 1 << 4;
const FATTR_MTIME: u32 = 1 << 5;
const FATTR_FH: u32 = 1 << 6;
const FATTR_ATIME_NOW: u32 = 1 << 7;
const FATTR_MTIME_NOW: u32 = 1 << 8;

const FUSE_ASYNC_READ: u32 = 1 << 0;
const FUSE_ATOMIC_O_TRUNC: u32 = 1 << 3;
/// Écritures de plus d'une page par requête (sans lui, le noyau envoie une requête par page de 4 Kio).
const FUSE_BIG_WRITES: u32 = 1 << 5;
const FUSE_AUTO_INVAL_DATA: u32 = 1 << 12;
const FUSE_DO_READDIRPLUS: u32 = 1 << 13;
const FUSE_READDIRPLUS_AUTO: u32 = 1 << 14;
const FUSE_PARALLEL_DIROPS: u32 = 1 << 18;
const FUSE_MAX_PAGES: u32 = 1 << 22;

const FOPEN_KEEP_CACHE: u32 = 1 << 1;

const GETATTR_FH: u32 = 1 << 0;

/// Version du protocole annoncée au noyau (le noyau prend le minimum avec la sienne).
const PROTO_MINOR: u32 = 31;

// ---- indicateurs `open` de Linux (AArch64) -------------------------------------------------

const LX_O_ACCMODE: u32 = 3;
const LX_O_EXCL: u32 = 0o200;
const LX_O_TRUNC: u32 = 0o1000;
const LX_O_DSYNC: u32 = 0o10000;
const LX_O_SYNC: u32 = 0o4010000;

const RENAME_NOREPLACE: u32 = 1;
const RENAME_EXCHANGE: u32 = 2;

/// Convertit les indicateurs `open` de Linux en indicateurs macOS.
///
/// `O_APPEND` est retiré (le noyau invité calcule lui-même la position d'ajout), `O_DIRECT` et les
/// autres indicateurs sont ignorés. `O_NOFOLLOW`, `O_CLOEXEC`, `O_NONBLOCK` et `O_NOCTTY` sont
/// toujours ajoutés : jamais de lien suivi, jamais de blocage sur un tube.
pub fn open_flags_from_linux(lx_flags: u32) -> R<i32> {
    let mut f = match lx_flags & LX_O_ACCMODE {
        0 => libc::O_RDONLY,
        1 => libc::O_WRONLY,
        2 => libc::O_RDWR,
        _ => return Err(lx::EINVAL),
    };
    if lx_flags & LX_O_TRUNC != 0 {
        f |= libc::O_TRUNC;
    }
    // O_SYNC contient le bit de O_DSYNC.
    if lx_flags & LX_O_SYNC == LX_O_SYNC {
        f |= libc::O_SYNC;
    } else if lx_flags & LX_O_DSYNC != 0 {
        f |= libc::O_DSYNC;
    }
    Ok(f | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOCTTY)
}

// ---- lecture et écriture d'octets ----------------------------------------------------------

struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, p: 0 }
    }
    fn bytes(&mut self, n: usize) -> R<&'a [u8]> {
        let end = self.p.checked_add(n).ok_or(lx::EINVAL)?;
        let s = self.b.get(self.p..end).ok_or(lx::EINVAL)?;
        self.p = end;
        Ok(s)
    }
    fn u32(&mut self) -> R<u32> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> R<u64> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap()))
    }
    /// Texte terminé par un NUL (consommé). Un NUL manquant est une erreur.
    fn cstr(&mut self) -> R<&'a [u8]> {
        let tail = &self.b[self.p..];
        let n = tail.iter().position(|&c| c == 0).ok_or(lx::EINVAL)?;
        self.p += n + 1;
        Ok(&tail[..n])
    }
    /// Plus aucun octet attendu (un nom suivi d'octets en trop contenait un NUL).
    fn end(&self) -> R<()> {
        if self.p == self.b.len() {
            Ok(())
        } else {
            Err(lx::EINVAL)
        }
    }
}

fn put32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn put64(v: &mut Vec<u8>, x: u64) {
    v.extend_from_slice(&x.to_le_bytes());
}

/// Nom d'un seul élément : ni vide, ni `.`/`..`, ni `/`, ni NUL, au plus 255 octets (voir `fv-fspass`).
pub fn valid_name(n: &[u8]) -> R<CString> {
    fv_fspass::valid_name(n).map_err(|e| match e {
        fv_fspass::NameError::Invalid => lx::EINVAL,
        fv_fspass::NameError::TooLong => lx::ENAMETOOLONG,
    })
}

// ---- appels système ------------------------------------------------------------------------

// Primitives cloisonnées partagées avec le serveur SMB (`fv-fspass`) : seule la traduction des
// `errno` de macOS vers Linux est propre à FUSE.

fn sys_fstatat(dirfd: RawFd, name: &CStr) -> R<libc::stat> {
    fv_fspass::fstatat(dirfd, name).map_err(errno_to_linux)
}

fn sys_fstat(fd: RawFd) -> R<libc::stat> {
    fv_fspass::fstat(fd).map_err(errno_to_linux)
}

fn sys_openat(dirfd: RawFd, name: &CStr, flags: i32, mode: u32) -> R<OwnedFd> {
    fv_fspass::openat(dirfd, name, flags, mode).map_err(errno_to_linux)
}

use fv_fspass::{is_dir, is_lnk, is_reg, key, DIR_FLAGS};

// ---- tables --------------------------------------------------------------------------------

struct Node {
    dev_ino: (u64, u64),
    parent: u64,
    name: Vec<u8>,
    /// Références de recherche (`lookup`) que le noyau n'a pas encore oubliées (`FORGET`).
    nlookup: u64,
}

struct DirStream {
    dirp: *mut libc::DIR,
    /// Index de la prochaine entrée à lire.
    pos: u64,
    /// Entrée lue mais pas encore envoyée (tampon plein) : `(ino, nom, type)`.
    pending: Option<(u64, Vec<u8>, u8)>,
}

// SAFETY: le flux de dossier n'est utilisé que par le fil qui traite les requêtes.
unsafe impl Send for DirStream {}

impl Drop for DirStream {
    fn drop(&mut self) {
        // SAFETY: `dirp` vient de `fdopendir` et n'est fermé qu'ici.
        unsafe {
            libc::closedir(self.dirp);
        }
    }
}

struct Handle {
    fd: OwnedFd,
    node: u64,
    dir: Option<DirStream>,
    /// Indicateurs macOS de l'ouverture (pour rouvrir à la restauration d'un instantané).
    flags: i32,
}

/// Réglages d'un partage.
#[derive(Clone, Debug)]
pub struct FsConfig {
    pub readonly: bool,
    /// Propriétaire présenté à l'invité.
    pub uid: u32,
    pub gid: u32,
}

impl Default for FsConfig {
    fn default() -> Self {
        Self {
            readonly: false,
            uid: 1000,
            gid: 1000,
        }
    }
}

/// Un emplacement dans l'arbre : un dossier (descripteur) et un nom à l'intérieur.
struct Loc {
    /// Parent possédé (`None` pour la racine : on utilise alors le descripteur racine).
    _owned: Option<OwnedFd>,
    fd: RawFd,
    name: CString,
    st: libc::stat,
}

pub struct FuseServer {
    root_fd: OwnedFd,
    root_key: (u64, u64),
    cfg: FsConfig,
    nodes: HashMap<u64, Node>,
    by_key: HashMap<(u64, u64), u64>,
    next_node: u64,
    handles: HashMap<u64, Handle>,
    next_fh: u64,
    initialized: bool,
}

use fv_fspass::raise_nofile_limit;

impl FuseServer {
    /// Ouvre la racine du partage (une seule fois). `root` doit être un dossier.
    pub fn new(root: &Path, cfg: FsConfig) -> std::io::Result<Self> {
        let root_fd = fv_fspass::open_root(root)?;
        let st = sys_fstat(root_fd.as_raw_fd()).map_err(std::io::Error::from_raw_os_error)?;
        raise_nofile_limit();
        let mut s = Self {
            root_fd,
            root_key: key(&st),
            cfg,
            nodes: HashMap::new(),
            by_key: HashMap::new(),
            next_node: ROOT_ID + 1,
            handles: HashMap::new(),
            next_fh: 1,
            initialized: false,
        };
        s.reset();
        Ok(s)
    }

    /// Oublie tout ce que le noyau savait (nouveau montage, réinitialisation du périphérique).
    pub fn reset(&mut self) {
        self.nodes.clear();
        self.by_key.clear();
        self.handles.clear();
        self.next_fh = 1;
        self.initialized = false;
        self.nodes.insert(
            ROOT_ID,
            Node {
                dev_ino: self.root_key,
                parent: ROOT_ID,
                name: Vec::new(),
                nlookup: 1,
            },
        );
        self.by_key.insert(self.root_key, ROOT_ID);
    }

    /// Nombre de nœuds suivis (tests).
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }
    /// Nombre de fichiers ou dossiers ouverts (tests).
    pub fn handle_count(&self) -> usize {
        self.handles.len()
    }

    // ---- instantanés à chaud ---------------------------------------------------------------

    /// Sérialise ce que le noyau de l'invité connaît : nœuds (avec leurs références), poignées
    /// ouvertes (rouvertes par chemin à la restauration). Version 1.
    pub fn save_state(&self, w: &mut crate::snap::SnapWriter) {
        w.bool(self.initialized);
        w.u64(self.next_node);
        w.u64(self.next_fh);
        let mut ids: Vec<&u64> = self.nodes.keys().filter(|id| **id != ROOT_ID).collect();
        ids.sort();
        w.u32(ids.len() as u32);
        for id in ids {
            let n = &self.nodes[id];
            w.u64(*id);
            w.u64(n.dev_ino.0);
            w.u64(n.dev_ino.1);
            w.u64(n.parent);
            w.bytes(&n.name);
            w.u64(n.nlookup);
        }
        let mut fhs: Vec<&u64> = self.handles.keys().collect();
        fhs.sort();
        w.u32(fhs.len() as u32);
        for fh in fhs {
            let h = &self.handles[fh];
            w.u64(*fh);
            w.u64(h.node);
            w.bool(h.dir.is_some());
            w.i32(h.flags);
        }
    }

    /// Recharge l'état sauvegardé. Les nœuds sont repris tels quels ; les poignées sont rouvertes
    /// par leur chemin (celles qui ne se rouvrent plus sont abandonnées : `EBADF` côté invité).
    pub fn load_state(&mut self, r: &mut crate::snap::SnapReader) -> crate::snap::SnapResult<()> {
        self.reset();
        self.initialized = r.bool()?;
        self.next_node = r.u64()?.max(ROOT_ID + 1);
        self.next_fh = r.u64()?.max(1);
        let n = r.u32()? as usize;
        if n > MAX_NODES {
            return crate::snap::err("virtio-fs : trop de nœuds dans l'état");
        }
        for _ in 0..n {
            let id = r.u64()?;
            let dev_ino = (r.u64()?, r.u64()?);
            let parent = r.u64()?;
            let name = r.bytes()?.to_vec();
            let nlookup = r.u64()?;
            if id == ROOT_ID || valid_name(&name).is_err() {
                return crate::snap::err("virtio-fs : nœud invalide dans l'état");
            }
            self.nodes.insert(
                id,
                Node {
                    dev_ino,
                    parent,
                    name,
                    nlookup,
                },
            );
            self.by_key.insert(dev_ino, id);
        }
        let hn = r.u32()? as usize;
        if hn > MAX_HANDLES {
            return crate::snap::err("virtio-fs : trop de poignées dans l'état");
        }
        for _ in 0..hn {
            let (fh, node, is_dir, flags) = (r.u64()?, r.u64()?, r.bool()?, r.i32()?);
            if let Some(h) = self.reopen(node, is_dir, flags) {
                self.handles.insert(fh, h);
            }
        }
        Ok(())
    }

    fn reopen(&self, node: u64, is_dir: bool, flags: i32) -> Option<Handle> {
        // Passé en lecture seule depuis l'enregistrement : pas de fichier rouvert en écriture.
        if self.cfg.readonly && flags & libc::O_ACCMODE != libc::O_RDONLY {
            return None;
        }
        if is_dir {
            let dir = self.walk(node).ok()?;
            let fd = sys_openat(dir.as_raw_fd(), c".", DIR_FLAGS, 0).ok()?;
            // SAFETY: `dup` d'un descripteur ouvert ; `fdopendir` en prend possession.
            let dirp = unsafe {
                let d = libc::dup(fd.as_raw_fd());
                if d < 0 {
                    return None;
                }
                let p = libc::fdopendir(d);
                if p.is_null() {
                    libc::close(d);
                    return None;
                }
                p
            };
            return Some(Handle {
                fd,
                node,
                dir: Some(DirStream {
                    dirp,
                    pos: 0,
                    pending: None,
                }),
                flags: DIR_FLAGS,
            });
        }
        let loc = self.locate(node).ok()?;
        let flags = flags & !(libc::O_TRUNC | libc::O_CREAT | libc::O_EXCL);
        let fd = sys_openat(loc.fd, &loc.name, flags, 0).ok()?;
        let st = sys_fstat(fd.as_raw_fd()).ok()?;
        (key(&st) == self.nodes.get(&node)?.dev_ino && is_reg(&st)).then_some(Handle {
            fd,
            node,
            dir: None,
            flags,
        })
    }

    // ---- résolution ------------------------------------------------------------------------

    /// Ouvre le dossier du nœud `id` en re-parcourant son chemin depuis la racine, un élément à la
    /// fois, sans jamais suivre de lien ni utiliser `..`.
    fn walk(&self, id: u64) -> R<OwnedFd> {
        let mut names: Vec<&[u8]> = Vec::new();
        let mut cur = id;
        while cur != ROOT_ID {
            let n = self.nodes.get(&cur).ok_or(lx::ESTALE)?;
            names.push(&n.name);
            cur = n.parent;
            if names.len() > MAX_DEPTH {
                return Err(lx::ELOOP);
            }
        }
        let mut fd = sys_openat(self.root_fd.as_raw_fd(), c".", DIR_FLAGS, 0)?;
        for n in names.iter().rev() {
            let c = valid_name(n).map_err(|_| lx::ESTALE)?;
            fd = sys_openat(fd.as_raw_fd(), &c, DIR_FLAGS, 0)?;
        }
        if id != ROOT_ID {
            let st = sys_fstat(fd.as_raw_fd())?;
            if self.nodes.get(&id).map(|n| n.dev_ino) != Some(key(&st)) {
                return Err(lx::ESTALE);
            }
        }
        Ok(fd)
    }

    /// Emplacement du nœud `id` (son dossier parent et son nom) et sa fiche, vérifiée contre
    /// l'identité connue du nœud.
    fn locate(&self, id: u64) -> R<Loc> {
        if id == ROOT_ID {
            let fd = self.root_fd.as_raw_fd();
            return Ok(Loc {
                _owned: None,
                fd,
                name: c".".to_owned(),
                st: sys_fstat(fd)?,
            });
        }
        let node = self.nodes.get(&id).ok_or(lx::ESTALE)?;
        let parent = self.walk(node.parent)?;
        let name = valid_name(&node.name).map_err(|_| lx::ESTALE)?;
        let st = sys_fstatat(parent.as_raw_fd(), &name)?;
        if key(&st) != node.dev_ino {
            return Err(lx::ESTALE);
        }
        Ok(Loc {
            fd: parent.as_raw_fd(),
            _owned: Some(parent),
            name,
            st,
        })
    }

    /// Enregistre (ou retrouve) le nœud de `st` trouvé sous `(parent, name)` et ajoute une référence.
    fn register(&mut self, parent: u64, name: &[u8], st: &libc::stat) -> R<u64> {
        let k = key(st);
        if let Some(&id) = self.by_key.get(&k) {
            if id == ROOT_ID {
                return Err(lx::EIO);
            }
            if let Some(n) = self.nodes.get_mut(&id) {
                n.parent = parent;
                n.name = name.to_vec();
                n.nlookup += 1;
                return Ok(id);
            }
        }
        if self.nodes.len() >= MAX_NODES {
            return Err(lx::ENOMEM);
        }
        let id = self.next_node;
        self.next_node += 1;
        self.nodes.insert(
            id,
            Node {
                dev_ino: k,
                parent,
                name: name.to_vec(),
                nlookup: 1,
            },
        );
        self.by_key.insert(k, id);
        Ok(id)
    }

    fn forget(&mut self, id: u64, n: u64) {
        if id == ROOT_ID {
            return;
        }
        let Some(node) = self.nodes.get_mut(&id) else {
            return;
        };
        node.nlookup = node.nlookup.saturating_sub(n);
        if node.nlookup == 0 {
            let k = node.dev_ino;
            self.nodes.remove(&id);
            if self.by_key.get(&k) == Some(&id) {
                self.by_key.remove(&k);
            }
        }
    }

    /// Le fichier `st` vient d'être supprimé : si c'était son dernier lien, son numéro d'inode peut
    /// être réutilisé par un autre fichier, qui ne doit pas hériter de ce nœud.
    fn unlinked(&mut self, st: &libc::stat) {
        if is_dir(st) || st.st_nlink <= 1 {
            self.by_key.remove(&key(st));
        }
    }

    // ---- attributs -------------------------------------------------------------------------

    fn attr(&self, st: &libc::stat) -> Vec<u8> {
        let mut v = Vec::with_capacity(88);
        put64(&mut v, st.st_ino);
        put64(&mut v, st.st_size.max(0) as u64);
        put64(&mut v, st.st_blocks.max(0) as u64);
        put64(&mut v, st.st_atime as u64);
        put64(&mut v, st.st_mtime as u64);
        put64(&mut v, st.st_ctime as u64);
        put32(&mut v, st.st_atime_nsec as u32);
        put32(&mut v, st.st_mtime_nsec as u32);
        put32(&mut v, st.st_ctime_nsec as u32);
        // Type et droits du Mac, sans setuid/setgid ; périphériques non présentés comme tels.
        put32(&mut v, u32::from(st.st_mode) & !0o6000);
        put32(&mut v, u32::from(st.st_nlink));
        put32(&mut v, self.cfg.uid);
        put32(&mut v, self.cfg.gid);
        put32(&mut v, 0); // rdev
        put32(&mut v, st.st_blksize.max(512) as u32);
        put32(&mut v, 0); // remplissage
        v
    }

    fn entry(&self, id: u64, st: &libc::stat) -> Vec<u8> {
        let mut v = Vec::with_capacity(128);
        put64(&mut v, id);
        put64(&mut v, 0); // génération
        put64(&mut v, TTL_SECS);
        put64(&mut v, TTL_SECS);
        put32(&mut v, 0);
        put32(&mut v, 0);
        v.extend_from_slice(&self.attr(st));
        v
    }

    fn attr_out(&self, st: &libc::stat) -> Vec<u8> {
        let mut v = Vec::with_capacity(104);
        put64(&mut v, TTL_SECS);
        put32(&mut v, 0);
        put32(&mut v, 0);
        v.extend_from_slice(&self.attr(st));
        v
    }

    fn check_writable(&self) -> R<()> {
        if self.cfg.readonly {
            Err(lx::EROFS)
        } else {
            Ok(())
        }
    }

    // ---- point d'entrée --------------------------------------------------------------------

    /// Traite une requête FUSE complète (`fuse_in_header` + arguments + données). Renvoie la
    /// réponse complète (en-tête `fuse_out_header` compris), ou `None` si l'opération n'en a pas
    /// (`FORGET`, `BATCH_FORGET`, `INTERRUPT`) ou si la requête est trop courte pour qu'on sache y
    /// répondre. `max_reply` : place disponible pour la réponse dans les tampons de l'invité.
    pub fn handle(&mut self, req: &[u8], max_reply: usize) -> Option<Vec<u8>> {
        let mut h = Rd::new(req);
        let len = h.u32().ok()? as usize;
        let opcode = h.u32().ok()?;
        let unique = h.u64().ok()?;
        let nodeid = h.u64().ok()?;
        // uid, gid, pid de l'appelant et remplissage : ignorés (voir le module).
        h.bytes(16).ok()?;
        let reply = |err: i32, body: Vec<u8>| -> Option<Vec<u8>> {
            let total = HDR_OUT + body.len();
            let (err, body) = if total > max_reply {
                (lx::EIO, Vec::new())
            } else {
                (err, body)
            };
            if HDR_OUT > max_reply {
                return None;
            }
            let mut out = Vec::with_capacity(HDR_OUT + body.len());
            put32(&mut out, (HDR_OUT + body.len()) as u32);
            out.extend_from_slice(&(-err).to_le_bytes());
            put64(&mut out, unique);
            out.extend_from_slice(&body);
            Some(out)
        };
        if len < HDR_IN || len > req.len() {
            return match opcode {
                op::FORGET | op::BATCH_FORGET | op::INTERRUPT => None,
                _ => reply(lx::EINVAL, Vec::new()),
            };
        }
        let mut body = Rd::new(&req[HDR_IN..len]);
        match opcode {
            op::FORGET => {
                if let Ok(n) = body.u64() {
                    self.forget(nodeid, n);
                }
                return None;
            }
            op::BATCH_FORGET => {
                self.batch_forget(&mut body);
                return None;
            }
            op::INTERRUPT => return None,
            _ => {}
        }
        if opcode != op::INIT && !self.initialized {
            return reply(lx::EIO, Vec::new());
        }
        let result = match opcode {
            op::INIT => self.op_init(&mut body),
            op::DESTROY => {
                self.reset();
                Ok(Vec::new())
            }
            op::LOOKUP => self.op_lookup(nodeid, &mut body),
            op::GETATTR => self.op_getattr(nodeid, &mut body),
            op::SETATTR => self.op_setattr(nodeid, &mut body),
            op::READLINK => self.op_readlink(nodeid),
            op::SYMLINK => self.op_symlink(nodeid, &mut body),
            op::MKNOD => self.op_mknod(nodeid, &mut body),
            op::MKDIR => self.op_mkdir(nodeid, &mut body),
            op::UNLINK => self.op_unlink(nodeid, &mut body, false),
            op::RMDIR => self.op_unlink(nodeid, &mut body, true),
            op::RENAME => self.op_rename(nodeid, &mut body, false),
            op::RENAME2 => self.op_rename(nodeid, &mut body, true),
            op::LINK => self.op_link(nodeid, &mut body),
            op::OPEN => self.op_open(nodeid, &mut body),
            op::READ => self.op_read(&mut body, max_reply.saturating_sub(HDR_OUT)),
            op::WRITE => self.op_write(&mut body),
            op::STATFS => self.op_statfs(),
            op::RELEASE | op::RELEASEDIR => self.op_release(&mut body),
            op::FSYNC | op::FSYNCDIR => self.op_fsync(&mut body),
            op::FLUSH => Ok(Vec::new()),
            op::OPENDIR => self.op_opendir(nodeid),
            op::READDIR => {
                self.op_readdir(nodeid, &mut body, max_reply.saturating_sub(HDR_OUT), false)
            }
            op::READDIRPLUS => {
                self.op_readdir(nodeid, &mut body, max_reply.saturating_sub(HDR_OUT), true)
            }
            op::ACCESS => self.op_access(nodeid, &mut body),
            op::CREATE => self.op_create(nodeid, &mut body),
            _ => Err(lx::ENOSYS),
        };
        match result {
            Ok(b) => reply(0, b),
            Err(e) => reply(e, Vec::new()),
        }
    }

    fn batch_forget(&mut self, body: &mut Rd) {
        let Ok(count) = body.u32() else { return };
        if body.u32().is_err() {
            return;
        }
        // Le nombre annoncé est borné par ce que la requête contient réellement.
        for _ in 0..count {
            let (Ok(id), Ok(n)) = (body.u64(), body.u64()) else {
                return;
            };
            self.forget(id, n);
        }
    }

    // ---- opérations ------------------------------------------------------------------------

    fn op_init(&mut self, body: &mut Rd) -> R<Vec<u8>> {
        let major = body.u32()?;
        let minor = body.u32()?;
        let max_readahead = body.u32()?;
        let kflags = body.u32()?;
        if major != 7 || minor < 27 {
            return Err(lx::EPROTO);
        }
        self.reset();
        self.initialized = true;
        let want = FUSE_ASYNC_READ
            | FUSE_ATOMIC_O_TRUNC
            | FUSE_BIG_WRITES
            | FUSE_AUTO_INVAL_DATA
            | FUSE_DO_READDIRPLUS
            | FUSE_READDIRPLUS_AUTO
            | FUSE_PARALLEL_DIROPS
            | FUSE_MAX_PAGES;
        let mut v = Vec::with_capacity(64);
        put32(&mut v, 7);
        put32(&mut v, minor.min(PROTO_MINOR));
        put32(&mut v, max_readahead);
        put32(&mut v, kflags & want);
        v.extend_from_slice(&64u16.to_le_bytes()); // max_background
        v.extend_from_slice(&48u16.to_le_bytes()); // congestion_threshold
        put32(&mut v, MAX_WRITE as u32);
        put32(&mut v, 1); // time_gran (ns)
        v.extend_from_slice(&((MAX_WRITE / 4096) as u16).to_le_bytes()); // max_pages
        v.extend_from_slice(&0u16.to_le_bytes()); // map_alignment
        v.resize(64, 0);
        Ok(v)
    }

    fn op_lookup(&mut self, parent: u64, body: &mut Rd) -> R<Vec<u8>> {
        let name = body.cstr()?;
        body.end()?;
        let cname = valid_name(name)?;
        let dir = self.walk(parent)?;
        let st = sys_fstatat(dir.as_raw_fd(), &cname)?;
        let id = self.register(parent, name, &st)?;
        Ok(self.entry(id, &st))
    }

    fn op_getattr(&mut self, id: u64, body: &mut Rd) -> R<Vec<u8>> {
        let flags = body.u32().unwrap_or(0);
        let _dummy = body.u32();
        let fh = body.u64().unwrap_or(0);
        if flags & GETATTR_FH != 0 {
            if let Some(h) = self.handles.get(&fh) {
                if h.node == id {
                    let st = sys_fstat(h.fd.as_raw_fd())?;
                    return Ok(self.attr_out(&st));
                }
            }
        }
        match self.locate(id) {
            Ok(loc) => Ok(self.attr_out(&loc.st)),
            Err(e) => {
                // Fichier supprimé mais encore ouvert : il existe par ses poignées.
                let h = self.open_file(id, None).ok_or(e)?;
                let st = sys_fstat(h)?;
                Ok(self.attr_out(&st))
            }
        }
    }

    /// Descripteur d'un fichier ordinaire ouvert du nœud `id` : la poignée `fh` si elle est donnée,
    /// sinon n'importe laquelle.
    fn open_file(&self, id: u64, fh: Option<u64>) -> Option<RawFd> {
        self.handles
            .iter()
            .find(|(k, h)| h.node == id && h.dir.is_none() && fh.map_or(true, |f| f == **k))
            .map(|(_, h)| h.fd.as_raw_fd())
    }

    /// `SETATTR` d'un fichier supprimé mais encore ouvert (fichier temporaire d'un programme) : par son
    /// descripteur, il n'a plus de nom.
    fn setattr_by_fd(
        &self,
        fd: RawFd,
        valid: u32,
        size: u64,
        mode: u32,
        times: &[libc::timespec; 2],
    ) -> R<Vec<u8>> {
        if valid & FATTR_SIZE != 0 {
            let size = libc::off_t::try_from(size).map_err(|_| lx::EFBIG)?;
            // SAFETY: descripteur ouvert que nous possédons.
            if unsafe { libc::ftruncate(fd, size) } != 0 {
                return Err(last_errno());
            }
        }
        // SAFETY: idem.
        if valid & FATTR_MODE != 0
            && unsafe { libc::fchmod(fd, (mode & 0o1777) as libc::mode_t) } != 0
        {
            return Err(last_errno());
        }
        // SAFETY: idem ; deux `timespec` valides.
        if unsafe { libc::futimens(fd, times.as_ptr()) } != 0 {
            return Err(last_errno());
        }
        let st = sys_fstat(fd)?;
        Ok(self.attr_out(&st))
    }

    fn op_setattr(&mut self, id: u64, body: &mut Rd) -> R<Vec<u8>> {
        let valid = body.u32()?;
        body.u32()?;
        let fh = body.u64()?;
        let size = body.u64()?;
        body.u64()?; // lock_owner
        let atime = body.u64()?;
        let mtime = body.u64()?;
        body.u64()?; // ctime
        let atimensec = body.u32()?;
        let mtimensec = body.u32()?;
        body.u32()?; // ctimensec
        let mode = body.u32()?;
        // uid et gid (FATTR_UID/GID) sont ignorés sans erreur : voir le module.
        let _ = (FATTR_UID, FATTR_GID);
        self.check_writable()?;
        let ts = |set: bool, now: bool, sec: u64, nsec: u32| -> R<libc::timespec> {
            let (tv_sec, tv_nsec) = if now {
                (0, libc::UTIME_NOW)
            } else if !set {
                (0, libc::UTIME_OMIT)
            } else if nsec >= 1_000_000_000 {
                return Err(lx::EINVAL);
            } else {
                (sec as i64, i64::from(nsec))
            };
            Ok(libc::timespec { tv_sec, tv_nsec })
        };
        let times = [
            ts(
                valid & FATTR_ATIME != 0,
                valid & FATTR_ATIME_NOW != 0,
                atime,
                atimensec,
            )?,
            ts(
                valid & FATTR_MTIME != 0,
                valid & FATTR_MTIME_NOW != 0,
                mtime,
                mtimensec,
            )?,
        ];
        let loc = match self.locate(id) {
            Ok(l) => l,
            Err(e) => {
                let fh = (valid & FATTR_FH != 0).then_some(fh);
                let fd = self.open_file(id, fh).ok_or(e)?;
                return self.setattr_by_fd(fd, valid, size, mode, &times);
            }
        };
        let node_key = self.nodes.get(&id).map(|n| n.dev_ino).ok_or(lx::ESTALE)?;

        // Le mode de la racine partagée est celui du dossier choisi sur le Mac : l'invité ne le
        // change pas (le redemander tel quel, comme `cp -a`, reste accepté).
        if valid & FATTR_MODE != 0
            && id == ROOT_ID
            && mode & 0o1777 != u32::from(loc.st.st_mode) & 0o1777
        {
            return Err(lx::EPERM);
        }
        if valid & FATTR_MODE != 0 && id != ROOT_ID && !is_lnk(&loc.st) {
            // SAFETY: nom terminé par NUL ; `AT_SYMLINK_NOFOLLOW` : jamais le lien lui-même suivi.
            let r = unsafe {
                libc::fchmodat(
                    loc.fd,
                    loc.name.as_ptr(),
                    (mode & 0o1777) as libc::mode_t,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if r != 0 {
                return Err(last_errno());
            }
        }
        if valid & FATTR_SIZE != 0 {
            if size > i64::MAX as u64 {
                return Err(lx::EFBIG);
            }
            let by_handle = if valid & FATTR_FH != 0 {
                self.handles
                    .get(&fh)
                    .filter(|h| h.node == id && h.dir.is_none())
                    .map(|h| h.fd.as_raw_fd())
            } else {
                None
            };
            let opened;
            let fd = match by_handle {
                Some(fd) => fd,
                None => {
                    let f = sys_openat(
                        loc.fd,
                        &loc.name,
                        libc::O_WRONLY
                            | libc::O_NOFOLLOW
                            | libc::O_CLOEXEC
                            | libc::O_NONBLOCK
                            | libc::O_NOCTTY,
                        0,
                    )?;
                    let st = sys_fstat(f.as_raw_fd())?;
                    if key(&st) != node_key {
                        return Err(lx::ESTALE);
                    }
                    if !is_reg(&st) {
                        return Err(if is_dir(&st) { lx::EISDIR } else { lx::EACCES });
                    }
                    opened = f;
                    opened.as_raw_fd()
                }
            };
            // SAFETY: `fd` est un descripteur ouvert que nous possédons.
            if unsafe { libc::ftruncate(fd, size as libc::off_t) } != 0 {
                return Err(last_errno());
            }
        }
        if valid & (FATTR_ATIME | FATTR_MTIME | FATTR_ATIME_NOW | FATTR_MTIME_NOW) != 0 {
            // SAFETY: `times` contient deux `timespec` valides ; nom terminé par NUL.
            let r = unsafe {
                libc::utimensat(
                    loc.fd,
                    loc.name.as_ptr(),
                    times.as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if r != 0 {
                return Err(last_errno());
            }
        }
        let st = sys_fstatat(loc.fd, &loc.name)?;
        Ok(self.attr_out(&st))
    }

    fn op_readlink(&mut self, id: u64) -> R<Vec<u8>> {
        let loc = self.locate(id)?;
        if !is_lnk(&loc.st) {
            return Err(lx::EINVAL);
        }
        let mut buf = vec![0u8; LINK_MAX_LEN + 1];
        // SAFETY: tampon valide de `buf.len()` octets ; nom terminé par NUL.
        let n = unsafe {
            libc::readlinkat(
                loc.fd,
                loc.name.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if n < 0 {
            return Err(last_errno());
        }
        buf.truncate((n as usize).min(LINK_MAX_LEN));
        Ok(buf)
    }

    fn op_symlink(&mut self, parent: u64, body: &mut Rd) -> R<Vec<u8>> {
        self.check_writable()?;
        let name = body.cstr()?;
        let target = body.cstr()?;
        body.end()?;
        let cname = valid_name(name)?;
        if target.is_empty() || target.len() > LINK_MAX_LEN {
            return Err(if target.is_empty() {
                lx::ENOENT
            } else {
                lx::ENAMETOOLONG
            });
        }
        let ctarget = CString::new(target).map_err(|_| lx::EINVAL)?;
        let dir = self.walk(parent)?;
        // Le texte du lien est enregistré tel quel : il n'est jamais interprété côté Mac.
        // SAFETY: deux chaînes terminées par NUL.
        if unsafe { libc::symlinkat(ctarget.as_ptr(), dir.as_raw_fd(), cname.as_ptr()) } != 0 {
            return Err(last_errno());
        }
        let st = sys_fstatat(dir.as_raw_fd(), &cname)?;
        let id = self.register(parent, name, &st)?;
        Ok(self.entry(id, &st))
    }

    fn op_mknod(&mut self, parent: u64, body: &mut Rd) -> R<Vec<u8>> {
        self.check_writable()?;
        let mode = body.u32()?;
        let _rdev = body.u32()?;
        let umask = body.u32()?;
        body.u32()?;
        let name = body.cstr()?;
        body.end()?;
        let cname = valid_name(name)?;
        // Seuls les fichiers ordinaires : jamais de périphérique, de tube ni de socket.
        let fmt = mode & 0o170000;
        if fmt != 0o100000 && fmt != 0 {
            return Err(lx::EPERM);
        }
        let dir = self.walk(parent)?;
        let fd = sys_openat(
            dir.as_raw_fd(),
            &cname,
            libc::O_WRONLY
                | libc::O_CREAT
                | libc::O_EXCL
                | libc::O_NOFOLLOW
                | libc::O_CLOEXEC
                | libc::O_NONBLOCK,
            mode & !umask & 0o777,
        )?;
        let st = sys_fstat(fd.as_raw_fd())?;
        drop(fd);
        let id = self.register(parent, name, &st)?;
        Ok(self.entry(id, &st))
    }

    fn op_mkdir(&mut self, parent: u64, body: &mut Rd) -> R<Vec<u8>> {
        self.check_writable()?;
        let mode = body.u32()?;
        let umask = body.u32()?;
        let name = body.cstr()?;
        body.end()?;
        let cname = valid_name(name)?;
        let dir = self.walk(parent)?;
        // SAFETY: nom terminé par NUL.
        let r = unsafe {
            libc::mkdirat(
                dir.as_raw_fd(),
                cname.as_ptr(),
                (mode & !umask & 0o1777) as libc::mode_t,
            )
        };
        if r != 0 {
            return Err(last_errno());
        }
        let st = sys_fstatat(dir.as_raw_fd(), &cname)?;
        let id = self.register(parent, name, &st)?;
        Ok(self.entry(id, &st))
    }

    fn op_unlink(&mut self, parent: u64, body: &mut Rd, rmdir: bool) -> R<Vec<u8>> {
        self.check_writable()?;
        let name = body.cstr()?;
        body.end()?;
        let cname = valid_name(name)?;
        let dir = self.walk(parent)?;
        let before = sys_fstatat(dir.as_raw_fd(), &cname)?;
        if !rmdir && is_dir(&before) {
            return Err(lx::EISDIR);
        }
        // SAFETY: nom terminé par NUL.
        let r = unsafe {
            libc::unlinkat(
                dir.as_raw_fd(),
                cname.as_ptr(),
                if rmdir { libc::AT_REMOVEDIR } else { 0 },
            )
        };
        if r != 0 {
            return Err(last_errno());
        }
        self.unlinked(&before);
        Ok(Vec::new())
    }

    fn op_rename(&mut self, old_parent: u64, body: &mut Rd, v2: bool) -> R<Vec<u8>> {
        self.check_writable()?;
        let new_parent = body.u64()?;
        let flags = if v2 {
            let f = body.u32()?;
            body.u32()?;
            f
        } else {
            0
        };
        let old = body.cstr()?;
        let new = body.cstr()?;
        body.end()?;
        let cold = valid_name(old)?;
        let cnew = valid_name(new)?;
        if flags & !(RENAME_NOREPLACE | RENAME_EXCHANGE) != 0
            || flags == (RENAME_NOREPLACE | RENAME_EXCHANGE)
        {
            return Err(lx::EINVAL);
        }
        let od = self.walk(old_parent)?;
        let nd = self.walk(new_parent)?;
        let src = sys_fstatat(od.as_raw_fd(), &cold)?;
        let dst = match sys_fstatat(nd.as_raw_fd(), &cnew) {
            Ok(st) => Some(st),
            Err(lx::ENOENT) => None,
            Err(e) => return Err(e),
        };
        for st in std::iter::once(&src).chain(&dst) {
            fv_fspass::check_movable(st).map_err(errno_to_linux)?;
        }
        let r = if flags == 0 {
            // SAFETY: noms terminés par NUL, descripteurs de dossiers ouverts.
            unsafe { libc::renameat(od.as_raw_fd(), cold.as_ptr(), nd.as_raw_fd(), cnew.as_ptr()) }
        } else {
            let m = if flags & RENAME_EXCHANGE != 0 {
                libc::RENAME_SWAP
            } else {
                libc::RENAME_EXCL
            };
            // SAFETY: idem.
            unsafe {
                libc::renameatx_np(
                    od.as_raw_fd(),
                    cold.as_ptr(),
                    nd.as_raw_fd(),
                    cnew.as_ptr(),
                    m,
                )
            }
        };
        if r != 0 {
            return Err(last_errno());
        }
        let same = dst.as_ref().is_some_and(|d| key(d) == key(&src));
        if same {
            return Ok(Vec::new());
        }
        if let Some(&id) = self.by_key.get(&key(&src)) {
            if let Some(n) = self.nodes.get_mut(&id) {
                n.parent = new_parent;
                n.name = new.to_vec();
            }
        }
        if let Some(d) = &dst {
            if flags & RENAME_EXCHANGE != 0 {
                if let Some(&id) = self.by_key.get(&key(d)) {
                    if let Some(n) = self.nodes.get_mut(&id) {
                        n.parent = old_parent;
                        n.name = old.to_vec();
                    }
                }
            } else {
                self.unlinked(d);
            }
        }
        Ok(Vec::new())
    }

    fn op_link(&mut self, new_parent: u64, body: &mut Rd) -> R<Vec<u8>> {
        self.check_writable()?;
        let old_id = body.u64()?;
        let name = body.cstr()?;
        body.end()?;
        let cname = valid_name(name)?;
        if old_id == ROOT_ID {
            return Err(lx::EPERM);
        }
        let src = self.locate(old_id)?;
        if is_dir(&src.st) {
            return Err(lx::EPERM);
        }
        let nd = self.walk(new_parent)?;
        // Sans `AT_SYMLINK_FOLLOW` : un lien symbolique est lié lui-même, jamais sa cible.
        // SAFETY: noms terminés par NUL, descripteurs de dossiers ouverts.
        let r =
            unsafe { libc::linkat(src.fd, src.name.as_ptr(), nd.as_raw_fd(), cname.as_ptr(), 0) };
        if r != 0 {
            return Err(last_errno());
        }
        let st = sys_fstatat(nd.as_raw_fd(), &cname)?;
        let id = self.register(new_parent, name, &st)?;
        Ok(self.entry(id, &st))
    }

    fn new_handle(&mut self, h: Handle) -> R<u64> {
        if self.handles.len() >= MAX_HANDLES {
            return Err(lx::EMFILE);
        }
        let fh = self.next_fh;
        self.next_fh += 1;
        self.handles.insert(fh, h);
        Ok(fh)
    }

    fn open_out(fh: u64, flags: u32) -> Vec<u8> {
        let mut v = Vec::with_capacity(16);
        put64(&mut v, fh);
        put32(&mut v, flags);
        put32(&mut v, 0);
        v
    }

    fn op_open(&mut self, id: u64, body: &mut Rd) -> R<Vec<u8>> {
        let lx_flags = body.u32()?;
        let flags = open_flags_from_linux(lx_flags)?;
        if self.cfg.readonly
            && (flags & libc::O_ACCMODE != libc::O_RDONLY || flags & libc::O_TRUNC != 0)
        {
            return Err(lx::EROFS);
        }
        let loc = self.locate(id)?;
        if is_dir(&loc.st) {
            return Err(lx::EISDIR);
        }
        let node_key = self.nodes.get(&id).map(|n| n.dev_ino).ok_or(lx::ESTALE)?;
        let fd = sys_openat(loc.fd, &loc.name, flags, 0)?;
        let st = sys_fstat(fd.as_raw_fd())?;
        if key(&st) != node_key {
            return Err(lx::ESTALE);
        }
        if !is_reg(&st) {
            return Err(lx::EACCES);
        }
        let fh = self.new_handle(Handle {
            fd,
            node: id,
            dir: None,
            flags,
        })?;
        Ok(Self::open_out(fh, FOPEN_KEEP_CACHE))
    }

    fn op_create(&mut self, parent: u64, body: &mut Rd) -> R<Vec<u8>> {
        self.check_writable()?;
        let lx_flags = body.u32()?;
        let mode = body.u32()?;
        let umask = body.u32()?;
        body.u32()?;
        let name = body.cstr()?;
        body.end()?;
        let cname = valid_name(name)?;
        let mut flags = open_flags_from_linux(lx_flags)? | libc::O_CREAT;
        if lx_flags & LX_O_EXCL != 0 {
            flags |= libc::O_EXCL;
        }
        let dir = self.walk(parent)?;
        let fd = sys_openat(dir.as_raw_fd(), &cname, flags, mode & !umask & 0o777)?;
        let st = sys_fstat(fd.as_raw_fd())?;
        if !is_reg(&st) {
            return Err(lx::EACCES);
        }
        let id = self.register(parent, name, &st)?;
        let fh = match self.new_handle(Handle {
            fd,
            node: id,
            dir: None,
            flags: flags & !(libc::O_CREAT | libc::O_EXCL),
        }) {
            Ok(fh) => fh,
            Err(e) => {
                self.forget(id, 1);
                return Err(e);
            }
        };
        let mut v = self.entry(id, &st);
        v.extend_from_slice(&Self::open_out(fh, FOPEN_KEEP_CACHE));
        Ok(v)
    }

    fn op_read(&mut self, body: &mut Rd, room: usize) -> R<Vec<u8>> {
        let fh = body.u64()?;
        let offset = body.u64()?;
        let size = body.u32()? as usize;
        let h = self.handles.get(&fh).ok_or(lx::EBADF)?;
        if offset > i64::MAX as u64 {
            return Err(lx::EINVAL);
        }
        let n = size.min(MAX_READ).min(room);
        let mut buf = vec![0u8; n];
        let mut done = 0;
        while done < n {
            // SAFETY: la zone `buf[done..]` est valide pour `n - done` octets.
            let r = unsafe {
                libc::pread(
                    h.fd.as_raw_fd(),
                    buf[done..].as_mut_ptr().cast(),
                    n - done,
                    (offset + done as u64) as libc::off_t,
                )
            };
            if r < 0 {
                if done > 0 {
                    break;
                }
                return Err(last_errno());
            }
            if r == 0 {
                break;
            }
            done += r as usize;
        }
        buf.truncate(done);
        Ok(buf)
    }

    fn op_write(&mut self, body: &mut Rd) -> R<Vec<u8>> {
        self.check_writable()?;
        let fh = body.u64()?;
        let offset = body.u64()?;
        let size = body.u32()? as usize;
        body.u32()?; // write_flags
        body.u64()?; // lock_owner
        body.u32()?; // flags
        body.u32()?;
        if size > MAX_WRITE {
            return Err(lx::EINVAL);
        }
        let data = body.bytes(size)?;
        let h = self.handles.get(&fh).ok_or(lx::EBADF)?;
        if h.dir.is_some() {
            return Err(lx::EISDIR);
        }
        if offset > i64::MAX as u64 || offset + size as u64 > i64::MAX as u64 {
            return Err(lx::EFBIG);
        }
        let mut done = 0;
        while done < size {
            // SAFETY: la zone `data[done..]` est valide pour `size - done` octets.
            let r = unsafe {
                libc::pwrite(
                    h.fd.as_raw_fd(),
                    data[done..].as_ptr().cast(),
                    size - done,
                    (offset + done as u64) as libc::off_t,
                )
            };
            if r < 0 {
                if done > 0 {
                    break;
                }
                return Err(last_errno());
            }
            if r == 0 {
                break;
            }
            done += r as usize;
        }
        let mut v = Vec::with_capacity(8);
        put32(&mut v, done as u32);
        put32(&mut v, 0);
        Ok(v)
    }

    fn op_statfs(&mut self) -> R<Vec<u8>> {
        // SAFETY: structure valide à remplir.
        let s = unsafe {
            let mut s: libc::statfs = std::mem::zeroed();
            if libc::fstatfs(self.root_fd.as_raw_fd(), &mut s) != 0 {
                return Err(last_errno());
            }
            s
        };
        let mut v = Vec::with_capacity(80);
        put64(&mut v, s.f_blocks);
        put64(&mut v, s.f_bfree);
        put64(&mut v, s.f_bavail);
        put64(&mut v, s.f_files);
        put64(&mut v, s.f_ffree);
        put32(&mut v, s.f_bsize);
        put32(&mut v, NAME_MAX as u32);
        put32(&mut v, s.f_bsize); // frsize
        put32(&mut v, 0);
        v.resize(80, 0);
        Ok(v)
    }

    fn op_release(&mut self, body: &mut Rd) -> R<Vec<u8>> {
        let fh = body.u64()?;
        self.handles.remove(&fh);
        Ok(Vec::new())
    }

    fn op_fsync(&mut self, body: &mut Rd) -> R<Vec<u8>> {
        let fh = body.u64()?;
        let h = self.handles.get(&fh).ok_or(lx::EBADF)?;
        // `fsync` de macOS s'arrête au cache du disque ; un repli reste utile sur un volume réseau.
        let fd = h.fd.as_raw_fd();
        // SAFETY: descripteur ouvert que nous possédons.
        if unsafe { libc::fcntl(fd, libc::F_FULLFSYNC) } == -1 && unsafe { libc::fsync(fd) } != 0 {
            return Err(last_errno());
        }
        Ok(Vec::new())
    }

    fn op_access(&mut self, id: u64, body: &mut Rd) -> R<Vec<u8>> {
        let mask = body.u32()?;
        let loc = self.locate(id)?;
        if mask & 2 != 0 && self.cfg.readonly {
            return Err(lx::EROFS);
        }
        // Les droits eux-mêmes sont vérifiés par le noyau invité (`default_permissions`).
        let _ = loc;
        Ok(Vec::new())
    }

    fn op_opendir(&mut self, id: u64) -> R<Vec<u8>> {
        let dir = self.walk(id)?;
        let fd = sys_openat(dir.as_raw_fd(), c".", DIR_FLAGS, 0)?;
        // SAFETY: `dup` d'un descripteur ouvert.
        let dupfd = unsafe { libc::dup(fd.as_raw_fd()) };
        if dupfd < 0 {
            return Err(last_errno());
        }
        // SAFETY: `fdopendir` prend possession de `dupfd` ; en cas d'échec on le ferme.
        let dirp = unsafe { libc::fdopendir(dupfd) };
        if dirp.is_null() {
            let e = last_errno();
            // SAFETY: `dupfd` n'a pas été pris en charge.
            unsafe {
                libc::close(dupfd);
            }
            return Err(e);
        }
        let fh = self.new_handle(Handle {
            fd,
            node: id,
            dir: Some(DirStream {
                dirp,
                pos: 0,
                pending: None,
            }),
            flags: DIR_FLAGS,
        })?;
        Ok(Self::open_out(fh, 0))
    }

    fn op_readdir(&mut self, id: u64, body: &mut Rd, room: usize, plus: bool) -> R<Vec<u8>> {
        let fh = body.u64()?;
        let offset = body.u64()?;
        let size = (body.u32()? as usize).min(room).min(MAX_READ);
        // Le flux est sorti de la table le temps de l'appel (les nœuds se modifient pendant).
        let mut h = self.handles.remove(&fh).ok_or(lx::EBADF)?;
        let out = (|| {
            if h.node != id {
                return Err(lx::EBADF);
            }
            let ds = h.dir.as_mut().ok_or(lx::ENOTDIR)?;
            if offset != ds.pos {
                // SAFETY: flux ouvert.
                unsafe { libc::rewinddir(ds.dirp) };
                ds.pos = 0;
                ds.pending = None;
                while ds.pos < offset {
                    if next_entry(ds)?.is_none() {
                        return Ok(Vec::new());
                    }
                }
            }
            let mut out = Vec::new();
            #[allow(clippy::while_let_loop)]
            loop {
                let Some((ino, name, typ)) = (match ds.pending.take() {
                    Some(e) => Some(e),
                    None => read_raw(ds)?,
                }) else {
                    break;
                };
                let dirent_len = (24 + name.len() + 7) & !7;
                let need = dirent_len + if plus { 128 } else { 0 };
                if out.len() + need > size {
                    ds.pending = Some((ino, name, typ));
                    break;
                }
                let st = if plus && name != b"." && name != b".." {
                    valid_name(&name)
                        .ok()
                        .and_then(|c| sys_fstatat(h.fd.as_raw_fd(), &c).ok())
                } else {
                    None
                };
                if plus {
                    match &st {
                        Some(st) => {
                            let nid = self.register(id, &name, st)?;
                            out.extend_from_slice(&self.entry(nid, st));
                        }
                        // « . », « .. » ou fichier disparu : entrée sans nœud (identifiant nul).
                        None => out.extend_from_slice(&[0u8; 128]),
                    }
                }
                ds.pos += 1;
                put64(&mut out, ino);
                put64(&mut out, ds.pos);
                put32(&mut out, name.len() as u32);
                put32(&mut out, u32::from(typ));
                out.extend_from_slice(&name);
                out.resize(out.len() + (dirent_len - 24 - name.len()), 0);
            }
            Ok(out)
        })();
        self.handles.insert(fh, h);
        out
    }
}

/// Lit l'entrée suivante et avance la position.
fn next_entry(ds: &mut DirStream) -> R<Option<(u64, Vec<u8>, u8)>> {
    let e = read_raw(ds)?;
    if e.is_some() {
        ds.pos += 1;
    }
    Ok(e)
}

/// Lit une entrée valide du flux (sans toucher à la position).
fn read_raw(ds: &mut DirStream) -> R<Option<(u64, Vec<u8>, u8)>> {
    loop {
        // SAFETY: `errno` remis à zéro pour distinguer la fin d'une erreur ; flux ouvert ; le nom
        // est une chaîne C valide jusqu'au prochain appel.
        let (ent, err) = unsafe {
            *libc::__error() = 0;
            let ent = libc::readdir(ds.dirp);
            (ent, *libc::__error())
        };
        if ent.is_null() {
            return if err == 0 {
                Ok(None)
            } else {
                Err(errno_to_linux(err))
            };
        }
        // SAFETY: `ent` pointe sur une entrée valide jusqu'au prochain `readdir`.
        let (ino, name, typ) = unsafe {
            let e = &*ent;
            (
                e.d_ino,
                CStr::from_ptr(e.d_name.as_ptr()).to_bytes().to_vec(),
                e.d_type,
            )
        };
        // Entrées supprimées (inode 0) ou noms hors limites : ignorés.
        if ino == 0 || name.is_empty() || name.len() > NAME_MAX {
            continue;
        }
        return Ok(Some((ino, name, typ)));
    }
}

#[cfg(test)]
mod tests;
