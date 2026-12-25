//! Surveillance des dossiers (`CHANGE_NOTIFY`, MS-SMB2 3.3.5.19) : l'Explorateur de Windows se met à
//! jour quand un fichier change sur le Mac.
//!
//! La demande reste en attente (réponse provisoire `STATUS_PENDING`), puis se termine au premier
//! changement, à l'annulation, ou à la fermeture du dossier. Entre deux demandes, les changements sont
//! gardés : le client en renvoie une après chaque réponse. Les verrous d'octets tenus par un autre
//! attendent de la même façon.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::fsevents::{self, Change, FsWatcher};
use crate::fsops;
use crate::locks::Lock;
use crate::proto::*;
use crate::server::{Cc, Cx, Kind, Out, Post, Server};
use crate::status;
use crate::wire::{string_to_utf16le, Rd, Wr};

const ADDED: u32 = 1;
const REMOVED: u32 = 2;
const MODIFIED: u32 = 3;
/// `CompletionFilter` : noms de fichiers et de dossiers.
const FILTER_NAMES: u32 = 0x3;
const ACCESS_LIST: u32 = 0x1;
/// Changements gardés par dossier ; au-delà, Windows relit le dossier.
const MAX_KEPT: usize = 512;
/// Demandes en attente, au plus, par connexion (chacune retient un crédit du client).
const MAX_WAITING: usize = 256;

/// Requête laissée en attente : de quoi lui répondre plus tard.
struct Deferred {
    command: u16,
    async_id: u64,
    message_id: u64,
    credit_charge: u16,
    session: u64,
}

impl Deferred {
    /// Est-ce la requête que `hdr` (un `CANCEL`) désigne ?
    fn is(&self, hdr: &Hdr) -> bool {
        self.session == hdr.session_id
            && if hdr.flags & FLAG_ASYNC != 0 {
                self.async_id == hdr.async_id
            } else {
                self.message_id == hdr.message_id
            }
    }
}

struct Waiting {
    request: Deferred,
    max: usize,
}

/// Verrou d'octets demandé sans `FAIL_IMMEDIATELY` et tenu par un autre.
struct LockWait {
    request: Deferred,
    open: u64,
    lock: Lock,
}

/// État d'un dossier ouvert et surveillé.
struct DirWatch {
    recursive: bool,
    filter: u32,
    kept: Vec<(u32, String)>,
    lost: bool,
    waiting: VecDeque<Waiting>,
}

#[derive(Default)]
pub(crate) struct Notify {
    watcher: Option<FsWatcher>,
    dirs: std::collections::HashMap<u64, DirWatch>,
    /// Dans l'ordre d'arrivée.
    locks: Vec<LockWait>,
    next_async: u64,
    /// La demande en cours de traitement vient d'être mise en attente sous ce numéro.
    pub started: Option<u64>,
    /// Trames à envoyer après la réponse en cours.
    pub frames: Vec<Vec<u8>>,
}

impl Notify {
    fn defer(&mut self, cx: &Cx, hdr: &Hdr) -> Deferred {
        self.next_async += 1;
        self.started = Some(self.next_async);
        Deferred {
            command: hdr.command,
            async_id: self.next_async,
            message_id: hdr.message_id,
            credit_charge: hdr.credit_charge,
            session: cx.sid,
        }
    }
}

/// Chemin réel d'un descripteur (casse et renommages compris).
fn real_path(fd: RawFd) -> Option<PathBuf> {
    let mut b = [0u8; libc::PATH_MAX as usize];
    // SAFETY: `F_GETPATH` écrit au plus `PATH_MAX` octets, terminés par NUL.
    if unsafe { libc::fcntl(fd, libc::F_GETPATH, b.as_mut_ptr()) } != 0 {
        return None;
    }
    let n = b.iter().position(|&c| c == 0)?;
    Some(PathBuf::from(OsStr::from_bytes(&b[..n])))
}

/// Nom vu par Windows de `path` depuis `dir`, ou `None` : hors du dossier ou caché.
fn relative_name(dir: &Path, path: &Path, recursive: bool) -> Option<String> {
    let rel = path.strip_prefix(dir).ok()?;
    let mut out = String::new();
    for (i, c) in rel.iter().enumerate() {
        if i > 0 {
            if !recursive {
                return None;
            }
            out.push('\\');
        }
        out.push_str(&fsops::listing_name(c.as_bytes())?);
    }
    (!out.is_empty()).then_some(out)
}

/// Ce qui est arrivé à `change`, d'après son état actuel : macOS regroupe parfois création et
/// suppression. `None` : lien symbolique, tube… que Windows ne voit pas.
fn action(change: &Change) -> Option<u32> {
    match std::fs::symlink_metadata(&change.0) {
        Ok(m) if !m.is_file() && !m.is_dir() => None,
        Ok(_) if change.1 & (fsevents::CREATED | fsevents::RENAMED) != 0 => Some(ADDED),
        Ok(_) => Some(MODIFIED),
        Err(_) => Some(REMOVED),
    }
}

/// `FILE_NOTIFY_INFORMATION`, ou `None` si cela dépasse `max` octets.
fn encode(changes: &[(u32, String)], max: usize) -> Option<Vec<u8>> {
    let mut w = Wr::new();
    for (i, (action, name)) in changes.iter().enumerate() {
        let name = string_to_utf16le(name);
        let len = 12 + name.len();
        let next = if i + 1 < changes.len() {
            len.next_multiple_of(4)
        } else {
            0
        };
        w.u32(next as u32).u32(*action).u32(name.len() as u32);
        w.bytes(&name).zeros(next.saturating_sub(len));
        if w.0.len() > max {
            return None;
        }
    }
    Some(w.0)
}

impl DirWatch {
    /// Réponse à donner maintenant, s'il y a quelque chose à dire.
    fn answer(&mut self, max: usize) -> Option<Reply> {
        if !self.lost && self.kept.is_empty() {
            return None;
        }
        let data = encode(&self.kept, max).filter(|_| !self.lost);
        self.lost = false;
        self.kept.clear();
        let Some(data) = data else {
            return Some(Reply::err(status::NOTIFY_ENUM_DIR));
        };
        let mut w = Wr::new();
        w.u16(9).u16(HDR_LEN as u16 + 8).u32(data.len() as u32);
        w.bytes(&data);
        Some(Reply::ok(w.0))
    }

    fn keep(&mut self, action: u32, name: String) {
        let names = action != MODIFIED;
        if self.lost || self.filter & FILTER_NAMES == 0 && names {
            return;
        }
        if !names && self.filter & !FILTER_NAMES == 0 {
            return;
        }
        if self
            .kept
            .last()
            .is_some_and(|l| l.0 == action && l.1 == name)
        {
            return;
        }
        if self.kept.len() >= MAX_KEPT {
            self.lost = true;
            self.kept.clear();
        } else {
            self.kept.push((action, name));
        }
    }
}

impl Server {
    pub(crate) fn op_change_notify(&mut self, cx: &Cx, cc: &Cc, hdr: &Hdr, body: &[u8]) -> Res {
        let bad = |_| status::INVALID_PARAMETER;
        let mut r = Rd::new(body);
        if r.u16().map_err(bad)? != 32 {
            return Err(status::INVALID_PARAMETER);
        }
        let recursive = r.u16().map_err(bad)? & 1 != 0;
        let max = r.u32().map_err(bad)? as usize;
        let f = parse_fid(&mut r).ok_or(status::INVALID_PARAMETER)?;
        let filter = r.u32().map_err(bad)?;
        if max > self.io_limit {
            return Err(status::INVALID_PARAMETER);
        }
        // Seule la dernière requête d'une trame composée peut rester en attente.
        if hdr.next != 0 {
            return Err(status::NOT_SUPPORTED);
        }
        let id = self.fid(cx, cc, &f)?;
        let o = self.opens.get(&id).ok_or(status::FILE_CLOSED)?;
        if !matches!(o.kind, Kind::Dir(_)) {
            return Err(status::INVALID_PARAMETER);
        }
        if o.access & ACCESS_LIST == 0 {
            return Err(status::ACCESS_DENIED);
        }
        let share = cx.share.ok_or(status::INVALID_PARAMETER)?;
        let root = real_path(self.shares[share].root.as_raw_fd()).ok_or(status::NOT_SUPPORTED)?;
        self.watch_root(&root).map_err(|e| {
            self.log.line(&format!("surveillance des dossiers : {e}"));
            status::NOT_SUPPORTED
        })?;
        let waiting: usize = self.notify.dirs.values().map(|d| d.waiting.len()).sum();
        let d = self.notify.dirs.entry(id).or_insert_with(|| DirWatch {
            recursive,
            filter,
            kept: Vec::new(),
            lost: false,
            waiting: VecDeque::new(),
        });
        d.filter = filter;
        if d.waiting.is_empty() {
            if let Some(reply) = d.answer(max) {
                return Ok(reply);
            }
        }
        if waiting >= MAX_WAITING {
            return Err(status::INSUFFICIENT_RESOURCES);
        }
        let request = self.notify.defer(cx, hdr);
        if let Some(d) = self.notify.dirs.get_mut(&id) {
            d.waiting.push_back(Waiting { request, max });
        }
        Ok(Reply::err(status::PENDING))
    }

    /// Met en attente un verrou tenu par un autre.
    pub(crate) fn lock_wait(&mut self, cx: &Cx, hdr: &Hdr, open: u64, lock: Lock) -> Res {
        if self.notify.locks.len() >= MAX_WAITING {
            return Err(status::INSUFFICIENT_RESOURCES);
        }
        let request = self.notify.defer(cx, hdr);
        self.notify.locks.push(LockWait {
            request,
            open,
            lock,
        });
        Ok(Reply::err(status::PENDING))
    }

    /// Des verrous viennent d'être rendus : accorde ceux qui attendaient et le peuvent.
    pub(crate) fn locks_retry(&mut self) {
        let mut i = 0;
        while i < self.notify.locks.len() {
            let (open, lock) = (self.notify.locks[i].open, self.notify.locks[i].lock);
            if self.lock_clash(open, &lock) {
                i += 1;
                continue;
            }
            let w = self.notify.locks.remove(i);
            if let Some(o) = self.opens.get_mut(&open) {
                o.locks.push(lock);
                self.notify_finish(&w.request, Reply::ok(vec![4, 0, 0, 0]));
            }
        }
    }

    fn watch_root(&mut self, root: &Path) -> io::Result<()> {
        if self.notify.watcher.is_none() {
            self.notify.watcher = Some(FsWatcher::new()?);
        }
        self.notify
            .watcher
            .as_mut()
            .map_or(Ok(()), |w| w.watch(root))
    }

    /// Range les changements signalés par macOS et répond aux demandes en attente.
    pub(crate) fn notify_collect(&mut self) {
        let Some((changes, lost)) = self.notify.watcher.as_mut().map(FsWatcher::take) else {
            return;
        };
        if changes.is_empty() && !lost {
            return;
        }
        // Ce que le partage cache (données de Ferrovisor) ne doit pas se voir ici non plus.
        let hidden: Vec<PathBuf> = self
            .cfg
            .protected
            .iter()
            .filter_map(|p| std::fs::canonicalize(p).ok())
            .collect();
        let changes: Vec<(PathBuf, u32)> = changes
            .into_iter()
            .filter(|(p, _)| !hidden.iter().any(|h| p.starts_with(h)))
            .filter_map(|c| action(&c).map(|a| (c.0, a)))
            .collect();
        let mut done = Vec::new();
        for (id, d) in &mut self.notify.dirs {
            let Some(Kind::Dir(fd)) = self.opens.get(id).map(|o| &o.kind) else {
                continue;
            };
            if lost {
                d.lost = true;
                d.kept.clear();
            } else if let Some(dir) = real_path(fd.as_raw_fd()) {
                for (p, a) in &changes {
                    if let Some(name) = relative_name(&dir, p, d.recursive) {
                        d.keep(*a, name);
                    }
                }
            }
            if let Some(max) = d.waiting.front().map(|w| w.max) {
                if let Some(reply) = d.answer(max) {
                    done.extend(d.waiting.pop_front().map(|w| (w, reply)));
                }
            }
        }
        for (w, reply) in done {
            self.notify_finish(&w.request, reply);
        }
    }

    /// Réponse définitive d'une demande mise en attente.
    fn notify_finish(&mut self, w: &Deferred, reply: Reply) {
        let Some(key) = self.session_key(w.session) else {
            return;
        };
        let out = Out {
            command: w.command,
            status: reply.status,
            credit_charge: w.credit_charge,
            // Déjà accordés par la réponse provisoire.
            credit: 0,
            message_id: w.message_id,
            tree_id: 0,
            session_id: w.session,
            async_id: Some(w.async_id),
            body: reply.body,
            sign: Some((self.sign_alg(), key)),
            post: Post::None,
        };
        if let Some(f) = self.assemble(vec![out]) {
            self.notify.frames.push(f);
        }
    }

    /// L'ouverture se ferme : ce qu'elle attendait se termine.
    pub(crate) fn notify_closed(&mut self, id: u64) {
        if let Some(d) = self.notify.dirs.remove(&id) {
            for w in d.waiting {
                self.notify_finish(&w.request, Reply::err(status::NOTIFY_CLEANUP));
            }
        }
        let locks = std::mem::take(&mut self.notify.locks);
        let (gone, kept): (Vec<_>, Vec<_>) = locks.into_iter().partition(|w| w.open == id);
        self.notify.locks = kept;
        for w in gone {
            self.notify_finish(&w.request, Reply::err(status::RANGE_NOT_LOCKED));
        }
    }

    /// `CANCEL` d'une demande en attente, désignée par son numéro asynchrone ou son message.
    pub(crate) fn notify_cancel(&mut self, hdr: &Hdr) {
        let n = &mut self.notify;
        let watch = n.dirs.values_mut().find_map(|d| {
            let i = d.waiting.iter().position(|w| w.request.is(hdr))?;
            d.waiting.remove(i).map(|w| w.request)
        });
        let found = watch.or_else(|| {
            let i = n.locks.iter().position(|w| w.request.is(hdr))?;
            Some(n.locks.remove(i).request)
        });
        if let Some(w) = found {
            self.notify_finish(&w, Reply::err(status::CANCELLED));
        }
    }

    /// Attend la prochaine requête sur `input`, en envoyant entre-temps les changements.
    pub(crate) fn notify_wait<W: Write>(&mut self, input: RawFd, w: &mut W) -> io::Result<()> {
        while let Some(events) = self.notify.watcher.as_ref().map(FsWatcher::fd) {
            let want = |fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let mut p = [want(input), want(events)];
            // SAFETY: tableau de deux descripteurs ouverts.
            if unsafe { libc::poll(p.as_mut_ptr(), 2, -1) } < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if p[1].revents != 0 {
                self.notify_collect();
                self.notify_flush(w)?;
            }
            if p[0].revents != 0 {
                break;
            }
        }
        Ok(())
    }

    pub(crate) fn notify_flush<W: Write>(&mut self, w: &mut W) -> io::Result<()> {
        for f in std::mem::take(&mut self.notify.frames) {
            crate::server::write_frame(w, &f)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noms_relatifs() {
        let d = Path::new("/p/dossier");
        let n = |p: &str, r| relative_name(d, Path::new(p), r);
        assert_eq!(n("/p/dossier/a", false).as_deref(), Some("a"));
        assert_eq!(
            n("/p/dossier/a/b:c", true).as_deref(),
            Some("a\\b\u{F022}c")
        );
        assert_eq!(n("/p/dossier/a/b", false), None);
        assert_eq!(n("/p/dossier", true), None);
        assert_eq!(n("/p/dossier2/a", true), None);
    }

    #[test]
    fn tampon_trop_petit_demande_une_relecture() {
        let mut d = DirWatch {
            recursive: false,
            filter: 0x13,
            kept: Vec::new(),
            lost: false,
            waiting: VecDeque::new(),
        };
        assert!(d.answer(100).is_none());
        d.keep(ADDED, "abc".into());
        d.keep(ADDED, "abc".into());
        assert_eq!(d.kept.len(), 1);
        assert_eq!(d.answer(8).unwrap().status, status::NOTIFY_ENUM_DIR);
        assert!(d.answer(100).is_none());
        for i in 0..=MAX_KEPT {
            d.keep(ADDED, format!("f{i}"));
        }
        assert_eq!(d.answer(1 << 20).unwrap().status, status::NOTIFY_ENUM_DIR);
    }
}
