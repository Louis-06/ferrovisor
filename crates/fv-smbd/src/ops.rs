//! Commandes sur les fichiers : CREATE, CLOSE, FLUSH, READ, WRITE, LOCK, IOCTL, QUERY_DIRECTORY,
//! QUERY_INFO, SET_INFO.

use std::os::fd::{AsRawFd, RawFd};

use fv_fspass as fsp;

use crate::fsops::{self, info, Info};
use crate::locks::{share_conflict, Lock};
use crate::names::{self, Pattern, SmbPath};
use crate::proto::*;
use crate::rpc::Pipe;
use crate::server::{Cc, Cx, Kind, Listing, Open, Server, MAX_IO, MAX_OPENS};
use crate::status::{self, Status};
use crate::wire::{slice, string_to_utf16le, utf16le_to_string, Rd, Wr};

// Droits d'accès.
const FILE_READ_DATA: u32 = 0x1;
const FILE_WRITE_DATA: u32 = 0x2;
const FILE_APPEND_DATA: u32 = 0x4;
const FILE_EXECUTE: u32 = 0x20;
const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
const DELETE: u32 = 0x10000;
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
const GENERIC_ALL: u32 = 0x1000_0000;
const GENERIC_EXECUTE: u32 = 0x2000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const GENERIC_READ: u32 = 0x8000_0000;

// Dispositions.
const FILE_SUPERSEDE: u32 = 0;
const FILE_OPEN: u32 = 1;
const FILE_CREATE: u32 = 2;
const FILE_OVERWRITE: u32 = 4;
const FILE_OVERWRITE_IF: u32 = 5;

// Options.
const FILE_DIRECTORY_FILE: u32 = 0x1;
const FILE_NON_DIRECTORY_FILE: u32 = 0x40;
const FILE_DELETE_ON_CLOSE: u32 = 0x1000;
const FILE_OPEN_BY_FILE_ID: u32 = 0x2000;

const ACCESS_FULL: u32 = 0x001F_01FF;
const ACCESS_READONLY: u32 = 0x0012_00A9;

fn can_read(a: u32) -> bool {
    a & (FILE_READ_DATA
        | FILE_EXECUTE
        | GENERIC_READ
        | GENERIC_EXECUTE
        | GENERIC_ALL
        | MAXIMUM_ALLOWED)
        != 0
}
fn can_write(a: u32) -> bool {
    a & (FILE_WRITE_DATA | FILE_APPEND_DATA | GENERIC_WRITE | GENERIC_ALL | MAXIMUM_ALLOWED) != 0
}
/// Accès qui demande réellement d'écrire (MAXIMUM_ALLOWED seul ne le demande pas).
fn wants_write(a: u32) -> bool {
    a & (FILE_WRITE_DATA | FILE_APPEND_DATA | GENERIC_WRITE | GENERIC_ALL) != 0
}

/// Verrous d'octets au plus par ouverture.
const MAX_LOCKS: usize = 1024;

type R<T> = Result<T, Status>;

/// Écrit les données sur le disque ; un échec doit remonter au client (écriture « write-through »
/// et FLUSH), sinon il croit les données en sûreté.
fn sync_fd(fd: RawFd) -> R<()> {
    // SAFETY: `fsync` ne touche pas la mémoire.
    if unsafe { libc::fsync(fd) } != 0 {
        return Err(status::from_errno(fsp::last_errno()));
    }
    Ok(())
}

fn le_name(path: &[Vec<u8>]) -> Vec<u8> {
    path.last().cloned().unwrap_or_default()
}

/// Chemin `\a\b` en UTF-16 (nom de fichier vu depuis la racine du partage).
fn full_name(path: &[Vec<u8>]) -> Vec<u8> {
    let mut s = String::new();
    for c in path {
        s.push('\\');
        s.push_str(&String::from_utf8_lossy(c));
    }
    if s.is_empty() {
        s.push('\\');
    }
    string_to_utf16le(&s)
}

fn put_times(w: &mut Wr, i: &Info) {
    w.u64(i.creation).u64(i.access).u64(i.write).u64(i.change);
}

impl Server {
    // ---- table des ouvertures ------------------------------------------------------------------

    pub(crate) fn fid(&self, cx: &Cx, cc: &Cc, f: &[u8; 16]) -> R<u64> {
        let id = if *f == FID_ANY {
            match cc.file_id {
                Some(i) => i,
                None => {
                    return Err(if cc.last_status != status::SUCCESS {
                        cc.last_status
                    } else {
                        status::INVALID_PARAMETER
                    })
                }
            }
        } else {
            fid_id(f)
        };
        let o = self.opens.get(&id).ok_or(status::FILE_CLOSED)?;
        if o.session != cx.sid || o.tree != cx.tid {
            return Err(status::FILE_CLOSED);
        }
        Ok(id)
    }

    /// Ferme une ouverture ; exécute la suppression à la fermeture si elle était demandée.
    pub(crate) fn close_open(&mut self, id: u64) {
        self.notify_closed(id);
        let Some(o) = self.opens.remove(&id) else {
            return;
        };
        if o.delete_on_close {
            let _ = self.delete_open(&o);
        }
        if !o.locks.is_empty() {
            self.locks_retry();
        }
    }

    fn delete_open(&self, o: &Open) -> R<()> {
        let share = self
            .shares
            .get(o.share)
            .ok_or(status::OBJECT_NAME_NOT_FOUND)?;
        if share.readonly || o.path.is_empty() {
            return Err(status::ACCESS_DENIED);
        }
        let parent = share.parent_dir(&o.path)?;
        let name = le_name(&o.path);
        let f = fsops::lookup(parent.as_raw_fd(), &name)?.ok_or(status::OBJECT_NAME_NOT_FOUND)?;
        // C'est bien l'objet ouvert, et non un autre qui aurait pris sa place.
        if fsp::key(&f.st) != o.ident {
            return Err(status::OBJECT_NAME_NOT_FOUND);
        }
        let flags = if fsp::is_dir(&f.st) {
            libc::AT_REMOVEDIR
        } else {
            0
        };
        // SAFETY: descripteur de dossier valide et nom terminé par NUL.
        let r = unsafe { libc::unlinkat(parent.as_raw_fd(), f.cname.as_ptr(), flags) };
        if r != 0 {
            return Err(status::from_errno(fsp::last_errno()));
        }
        Ok(())
    }

    /// Refuse l'ouverture (droits `access`, partage `share`) incompatible avec une ouverture
    /// existante du même fichier.
    fn check_sharing(&self, ident: (u64, u64), access: u32, share: u32) -> R<()> {
        let clash = self.opens.values().any(|o| {
            !matches!(o.kind, Kind::Pipe(_))
                && o.ident == ident
                && share_conflict((access, share), (o.access, o.share_access))
        });
        if clash {
            return Err(status::SHARING_VIOLATION);
        }
        Ok(())
    }

    /// Une lecture ou une écriture de `id` heurte-t-elle un verrou ? Lire : verrou exclusif d'un
    /// autre ; écrire : tout verrou partagé, ou exclusif d'un autre.
    fn lock_conflict(&self, id: u64, offset: u64, len: u64, write: bool) -> bool {
        let Some(ident) = self.opens.get(&id).map(|o| o.ident) else {
            return false;
        };
        len > 0
            && self
                .opens
                .iter()
                .filter(|(_, o)| o.ident == ident)
                .any(|(owner, o)| {
                    o.locks.iter().any(|l| {
                        let blocks = if l.exclusive { *owner != id } else { write };
                        blocks && l.overlaps(offset, len)
                    })
                })
    }

    fn alloc_open(&mut self, o: Open) -> R<u64> {
        if self.opens.len() >= MAX_OPENS {
            return Err(status::TOO_MANY_OPENED_FILES);
        }
        let id = self.next_open;
        self.next_open += 1;
        self.opens.insert(id, o);
        Ok(id)
    }

    /// Vérifie qu'un nouveau listage de `n` entrées pour l'ouverture `id` tient dans le plafond de
    /// sa session. Les listages entièrement lus des autres dossiers sont libérés d'abord (la liste
    /// reste en place, vide : la requête suivante répond toujours « plus de fichiers »).
    fn reserve_listing(&mut self, session: u64, id: u64, n: usize) -> R<()> {
        let max = self.max_listed;
        let mut others: Vec<&mut Listing> = self
            .opens
            .iter_mut()
            .filter(|(i, o)| **i != id && o.session == session)
            .filter_map(|(_, o)| o.listing.as_mut())
            .collect();
        let mut held: usize = others.iter().map(|l| l.entries.len()).sum();
        for l in &mut others {
            if held + n <= max {
                break;
            }
            if l.pos >= l.entries.len() {
                held -= l.entries.len();
                l.entries = Vec::new();
                l.pos = 0;
            }
        }
        if held + n > max {
            return Err(status::INSUFFICIENT_RESOURCES);
        }
        Ok(())
    }

    // ---- CREATE --------------------------------------------------------------------------------

    pub(crate) fn op_create(&mut self, cx: &Cx, cc: &mut Cc, msg: &[u8], body: &[u8]) -> R<Reply> {
        let mut r = Rd::new(body);
        if r.u16()? != 57 {
            return Err(status::INVALID_PARAMETER);
        }
        let _secflags = r.u8()?;
        let _oplock = r.u8()?;
        let _imp = r.u32()?;
        r.skip(16)?;
        let access = r.u32()?;
        let _attrs = r.u32()?;
        let share_access = r.u32()?;
        let disp = r.u32()?;
        let opts = r.u32()?;
        let name_off = usize::from(r.u16()?);
        let name_len = usize::from(r.u16()?);
        let ctx_off = r.u32()? as usize;
        let ctx_len = r.u32()? as usize;
        let raw_name = slice(msg, name_off, name_len)?;
        let ctx_data = if ctx_len > 0 {
            slice(msg, ctx_off, ctx_len)?
        } else {
            &[]
        };
        let (want_mxac, want_qfid) = parse_create_contexts(ctx_data)?;
        if disp > FILE_OVERWRITE_IF {
            return Err(status::INVALID_PARAMETER);
        }
        if opts & FILE_DIRECTORY_FILE != 0 && opts & FILE_NON_DIRECTORY_FILE != 0 {
            return Err(status::INVALID_PARAMETER);
        }
        if opts & FILE_OPEN_BY_FILE_ID != 0 {
            return Err(status::NOT_SUPPORTED);
        }
        let Some(share_idx) = cx.share else {
            return self.create_pipe(cx, cc, raw_name);
        };
        let path: SmbPath = names::parse_path(raw_name)?;
        let readonly = self.shares[share_idx].readonly;
        if readonly
            && (wants_write(access)
                || opts & FILE_DELETE_ON_CLOSE != 0
                || matches!(
                    disp,
                    FILE_SUPERSEDE | FILE_CREATE | FILE_OVERWRITE | FILE_OVERWRITE_IF
                ))
        {
            return Err(status::ACCESS_DENIED);
        }
        let mut action = 1u32; // FILE_OPENED
        let (kind, st, comps) = if path.comps.is_empty() {
            // Racine du partage.
            if opts & FILE_NON_DIRECTORY_FILE != 0 {
                return Err(status::FILE_IS_A_DIRECTORY);
            }
            if matches!(disp, FILE_CREATE) {
                return Err(status::OBJECT_NAME_COLLISION);
            }
            if matches!(disp, FILE_OVERWRITE | FILE_OVERWRITE_IF | FILE_SUPERSEDE) {
                return Err(status::ACCESS_DENIED);
            }
            let share = &self.shares[share_idx];
            let fd = fsops::reopen_dir(share.root.as_raw_fd())?;
            let st = fsp::fstat(fd.as_raw_fd()).map_err(status::from_errno)?;
            self.check_sharing(fsp::key(&st), access, share_access)?;
            (Kind::Dir(fd), st, Vec::new())
        } else {
            let share = &self.shares[share_idx];
            let parent = share.parent_dir(&path.comps)?;
            let name = path.comps.last().cloned().unwrap_or_default();
            let found = fsops::lookup(parent.as_raw_fd(), &name)?;
            let (is_dir_target, exists) = match &found {
                Some(f) => (fsp::is_dir(&f.st), true),
                None => (opts & FILE_DIRECTORY_FILE != 0, false),
            };
            if exists {
                if disp == FILE_CREATE {
                    return Err(status::OBJECT_NAME_COLLISION);
                }
                if is_dir_target && opts & FILE_NON_DIRECTORY_FILE != 0 {
                    return Err(status::FILE_IS_A_DIRECTORY);
                }
                if !is_dir_target && (opts & FILE_DIRECTORY_FILE != 0 || path.trailing_slash) {
                    return Err(status::NOT_A_DIRECTORY);
                }
                if is_dir_target
                    && matches!(disp, FILE_OVERWRITE | FILE_OVERWRITE_IF | FILE_SUPERSEDE)
                {
                    return Err(status::FILE_IS_A_DIRECTORY);
                }
            } else {
                if matches!(disp, FILE_OPEN | FILE_OVERWRITE) {
                    return Err(status::OBJECT_NAME_NOT_FOUND);
                }
                if readonly {
                    return Err(status::ACCESS_DENIED);
                }
            }
            if let Some(f) = found {
                let truncate = matches!(disp, FILE_OVERWRITE | FILE_OVERWRITE_IF | FILE_SUPERSEDE);
                // Avant toute troncature. Écraser un fichier, c'est y écrire.
                let extra = if truncate { FILE_WRITE_DATA } else { 0 };
                self.check_sharing(fsp::key(&f.st), access | extra, share_access)?;
                if truncate {
                    action = if disp == FILE_SUPERSEDE { 0 } else { 3 };
                }
                if is_dir_target {
                    let fd = fsp::openat(parent.as_raw_fd(), &f.cname, fsp::DIR_FLAGS, 0)
                        .map_err(status::from_errno)?;
                    let st = fsp::fstat(fd.as_raw_fd()).map_err(status::from_errno)?;
                    if !fsp::is_dir(&st) {
                        return Err(status::OBJECT_NAME_NOT_FOUND);
                    }
                    (Kind::Dir(fd), st, path.comps.clone())
                } else {
                    let rw = !readonly && (truncate || wants_write(access));
                    let flags = (if rw { libc::O_RDWR } else { libc::O_RDONLY }) | libc::O_NONBLOCK;
                    let fd = fsp::openat(parent.as_raw_fd(), &f.cname, flags, 0)
                        .map_err(status::from_errno)?;
                    let mut st = fsp::fstat(fd.as_raw_fd()).map_err(status::from_errno)?;
                    if !fsp::is_reg(&st) || fsp::key(&st) != fsp::key(&f.st) {
                        return Err(status::OBJECT_NAME_NOT_FOUND);
                    }
                    if truncate {
                        // SAFETY: descripteur de fichier valide ouvert en écriture.
                        if unsafe { libc::ftruncate(fd.as_raw_fd(), 0) } != 0 {
                            return Err(status::from_errno(fsp::last_errno()));
                        }
                        st = fsp::fstat(fd.as_raw_fd()).map_err(status::from_errno)?;
                    }
                    (Kind::File(fd), st, path.comps.clone())
                }
            } else {
                // Création.
                action = 2;
                let cname = fsp::valid_name(&name).map_err(|_| status::OBJECT_NAME_INVALID)?;
                if opts & FILE_DIRECTORY_FILE != 0 || path.trailing_slash {
                    // SAFETY: descripteur de dossier valide, nom terminé par NUL.
                    if unsafe { libc::mkdirat(parent.as_raw_fd(), cname.as_ptr(), 0o755) } != 0 {
                        return Err(status::from_errno(fsp::last_errno()));
                    }
                    let fd = fsp::openat(parent.as_raw_fd(), &cname, fsp::DIR_FLAGS, 0)
                        .map_err(status::from_errno)?;
                    let st = fsp::fstat(fd.as_raw_fd()).map_err(status::from_errno)?;
                    (Kind::Dir(fd), st, path.comps.clone())
                } else {
                    let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NONBLOCK;
                    let fd = fsp::openat(parent.as_raw_fd(), &cname, flags, 0o644)
                        .map_err(status::from_errno)?;
                    let st = fsp::fstat(fd.as_raw_fd()).map_err(status::from_errno)?;
                    (Kind::File(fd), st, path.comps.clone())
                }
            }
        };
        let ident = fsp::key(&st);
        let delete_on_close = opts & FILE_DELETE_ON_CLOSE != 0;
        let granted = if readonly {
            ACCESS_READONLY
        } else {
            ACCESS_FULL
        };
        let name_for_attr = le_name(&comps);
        let i = info(&st, &name_for_attr);
        let id = self.alloc_open(Open {
            session: cx.sid,
            tree: cx.tid,
            share: share_idx,
            kind,
            path: comps,
            ident,
            access,
            delete_on_close,
            share_access,
            locks: Vec::new(),
            listing: None,
        })?;
        cc.file_id = Some(id);
        Ok(Reply::ok(create_response(
            id,
            action,
            &i,
            granted,
            want_mxac,
            want_qfid,
            &st,
            self.shares[share_idx].key.0,
        )))
    }

    fn create_pipe(&mut self, cx: &Cx, cc: &mut Cc, raw_name: &[u8]) -> R<Reply> {
        let name = utf16le_to_string(raw_name).ok_or(status::OBJECT_NAME_INVALID)?;
        let n = name.trim_start_matches('\\').to_ascii_lowercase();
        if n != "srvsvc" {
            return Err(status::OBJECT_NAME_NOT_FOUND);
        }
        // Les tubes n'ont pas de partage de fichiers : on rattache l'ouverture au premier partage
        // pour les besoins de la table (jamais utilisé pour des opérations de fichier).
        let id = self.alloc_open(Open {
            session: cx.sid,
            tree: cx.tid,
            share: 0,
            kind: Kind::Pipe(Pipe::new()),
            path: vec![b"srvsvc".to_vec()],
            ident: (0, 0),
            access: ACCESS_FULL,
            delete_on_close: false,
            share_access: 7,
            locks: Vec::new(),
            listing: None,
        })?;
        cc.file_id = Some(id);
        let now = fsops::now_filetime();
        let i = Info {
            creation: now,
            access: now,
            write: now,
            change: now,
            size: 0,
            alloc: 0,
            attrs: fsops::ATTR_NORMAL,
            nlink: 1,
            is_dir: false,
            file_id: 0,
        };
        // SAFETY: `stat` entièrement nul : valeur valide pour la structure C.
        let st: libc::stat = unsafe { std::mem::zeroed() };
        Ok(Reply::ok(create_response(
            id,
            1,
            &i,
            ACCESS_FULL,
            false,
            false,
            &st,
            0,
        )))
    }

    // ---- CLOSE / FLUSH ---------------------------------------------------------------------------

    pub(crate) fn op_close(&mut self, cx: &Cx, cc: &mut Cc, body: &[u8]) -> R<Reply> {
        let mut r = Rd::new(body);
        if r.u16()? != 24 {
            return Err(status::INVALID_PARAMETER);
        }
        let flags = r.u16()?;
        r.skip(4)?;
        let f = parse_fid(&mut r).ok_or(status::INVALID_PARAMETER)?;
        let id = self.fid(cx, cc, &f)?;
        let mut w = Wr::new();
        w.u16(60);
        let post = flags & 1 != 0;
        w.u16(if post { 1 } else { 0 }).u32(0);
        let inf = if post {
            let o = &self.opens[&id];
            match &o.kind {
                Kind::File(fd) | Kind::Dir(fd) => fsp::fstat(fd.as_raw_fd())
                    .ok()
                    .map(|st| info(&st, &le_name(&o.path))),
                Kind::Pipe(_) => None,
            }
        } else {
            None
        };
        match inf {
            Some(i) => {
                put_times(&mut w, &i);
                w.u64(i.alloc).u64(i.size).u32(i.attrs);
            }
            None => {
                w.zeros(32 + 8 + 8 + 4);
            }
        }
        self.close_open(id);
        Ok(Reply::ok(w.0))
    }

    pub(crate) fn op_flush(&mut self, cx: &Cx, cc: &mut Cc, body: &[u8]) -> R<Reply> {
        let mut r = Rd::new(body);
        if r.u16()? != 24 {
            return Err(status::INVALID_PARAMETER);
        }
        r.skip(6)?;
        let f = parse_fid(&mut r).ok_or(status::INVALID_PARAMETER)?;
        let id = self.fid(cx, cc, &f)?;
        if let Kind::File(fd) = &self.opens[&id].kind {
            sync_fd(fd.as_raw_fd())?;
        }
        Ok(Reply::ok(vec![4, 0, 0, 0]))
    }

    // ---- READ / WRITE / LOCK ---------------------------------------------------------------------

    pub(crate) fn op_read(&mut self, cx: &Cx, cc: &mut Cc, body: &[u8]) -> R<Reply> {
        let mut r = Rd::new(body);
        if r.u16()? != 49 {
            return Err(status::INVALID_PARAMETER);
        }
        let _pad = r.u8()?;
        let _flags = r.u8()?;
        let len = r.u32()? as usize;
        let offset = r.u64()?;
        let f = parse_fid(&mut r).ok_or(status::INVALID_PARAMETER)?;
        let min = r.u32()? as usize;
        let id = self.fid(cx, cc, &f)?;
        if len > self.io_limit
            || offset > i64::MAX as u64
            || offset
                .checked_add(len as u64)
                .map_or(true, |e| e > i64::MAX as u64)
        {
            return Err(status::INVALID_PARAMETER);
        }
        let locked = self.lock_conflict(id, offset, len as u64, false);
        let o = self.opens.get_mut(&id).ok_or(status::FILE_CLOSED)?;
        let mut w = Wr::with_capacity(16 + len);
        match &mut o.kind {
            Kind::Dir(_) => Err(status::INVALID_DEVICE_REQUEST),
            Kind::Pipe(p) => {
                let (data, over) = p.take_reply(len).ok_or(status::END_OF_FILE)?;
                w.u16(17)
                    .u8(80)
                    .u8(0)
                    .u32(data.len() as u32)
                    .u32(0)
                    .u32(0)
                    .bytes(&data);
                let st = if over {
                    status::BUFFER_OVERFLOW
                } else {
                    status::SUCCESS
                };
                Ok(Reply::with_status(st, w.0))
            }
            Kind::File(fd) => {
                if !can_read(o.access) {
                    return Err(status::ACCESS_DENIED);
                }
                if locked {
                    return Err(status::FILE_LOCK_CONFLICT);
                }
                if len == 0 {
                    w.u16(17).u8(80).u8(0).u32(0).u32(0).u32(0).u8(0);
                    return Ok(Reply::ok(w.0));
                }
                let mut buf = vec![0u8; len];
                let mut got = 0usize;
                while got < len {
                    // SAFETY: tampon valide de `len - got` octets.
                    let n = unsafe {
                        libc::pread(
                            fd.as_raw_fd(),
                            buf[got..].as_mut_ptr().cast(),
                            len - got,
                            (offset + got as u64) as libc::off_t,
                        )
                    };
                    if n < 0 {
                        let e = fsp::last_errno();
                        if e == libc::EINTR {
                            continue;
                        }
                        return Err(status::from_errno(e));
                    }
                    if n == 0 {
                        break;
                    }
                    got += n as usize;
                }
                if got == 0 || got < min {
                    return Err(status::END_OF_FILE);
                }
                buf.truncate(got);
                w.u16(17)
                    .u8(80)
                    .u8(0)
                    .u32(got as u32)
                    .u32(0)
                    .u32(0)
                    .bytes(&buf);
                Ok(Reply::ok(w.0))
            }
        }
    }

    pub(crate) fn op_write(&mut self, cx: &Cx, cc: &mut Cc, msg: &[u8], body: &[u8]) -> R<Reply> {
        let mut r = Rd::new(body);
        if r.u16()? != 49 {
            return Err(status::INVALID_PARAMETER);
        }
        let data_off = usize::from(r.u16()?);
        let len = r.u32()? as usize;
        let offset = r.u64()?;
        let f = parse_fid(&mut r).ok_or(status::INVALID_PARAMETER)?;
        let _channel = r.u32()?;
        let _remaining = r.u32()?;
        let _ci_off = r.u16()?;
        let _ci_len = r.u16()?;
        let flags = r.u32()?;
        let id = self.fid(cx, cc, &f)?;
        if len > self.io_limit {
            return Err(status::INVALID_PARAMETER);
        }
        let data = slice(msg, data_off, len)?;
        let shares_ro = cx.share.is_some_and(|i| self.shares[i].readonly);
        let server_name = crate::ntlm::SERVER_NAME;
        let entries = self.share_entries();
        // « À la fin du fichier » : la plage à contrôler commence à la taille actuelle.
        let at = match self.opens.get(&id).map(|o| &o.kind) {
            Some(Kind::File(fd)) if offset == u64::MAX => fsp::fstat(fd.as_raw_fd())
                .map_err(status::from_errno)?
                .st_size
                .max(0) as u64,
            _ => offset,
        };
        let locked = self.lock_conflict(id, at, len as u64, true);
        let o = self.opens.get_mut(&id).ok_or(status::FILE_CLOSED)?;
        let count = match &mut o.kind {
            Kind::Dir(_) => return Err(status::INVALID_DEVICE_REQUEST),
            Kind::Pipe(p) => {
                p.write(data, &entries, server_name)
                    .map_err(|_| status::INVALID_PARAMETER)?;
                len
            }
            Kind::File(fd) => {
                if shares_ro || !can_write(o.access) {
                    return Err(status::ACCESS_DENIED);
                }
                if locked {
                    return Err(status::FILE_LOCK_CONFLICT);
                }
                let off = at;
                if off > i64::MAX as u64
                    || off
                        .checked_add(len as u64)
                        .map_or(true, |e| e > i64::MAX as u64)
                {
                    return Err(status::INVALID_PARAMETER);
                }
                let mut done = 0usize;
                while done < len {
                    // SAFETY: `data[done..]` est valide.
                    let n = unsafe {
                        libc::pwrite(
                            fd.as_raw_fd(),
                            data[done..].as_ptr().cast(),
                            len - done,
                            (off + done as u64) as libc::off_t,
                        )
                    };
                    if n < 0 {
                        let e = fsp::last_errno();
                        if e == libc::EINTR {
                            continue;
                        }
                        return Err(status::from_errno(e));
                    }
                    if n == 0 {
                        return Err(status::DISK_FULL);
                    }
                    done += n as usize;
                }
                if flags & 1 != 0 {
                    sync_fd(fd.as_raw_fd())?;
                }
                len
            }
        };
        let mut w = Wr::new();
        w.u16(17).u16(0).u32(count as u32).u32(0).u16(0).u16(0);
        Ok(Reply::ok(w.0))
    }

    /// Le verrou demandé par `id` en heurte-t-il un autre du même fichier ? Un exclusif heurte tout
    /// recouvrement, le sien compris ; un partagé seulement l'exclusif d'un autre.
    pub(crate) fn lock_clash(&self, id: u64, want: &Lock) -> bool {
        let Some(ident) = self.opens.get(&id).map(|o| o.ident) else {
            return false;
        };
        let same = self.opens.iter().filter(|(_, o)| o.ident == ident);
        same.flat_map(|(owner, o)| o.locks.iter().map(move |l| (*owner, l)))
            .any(|(owner, l)| {
                (want.exclusive || (l.exclusive && owner != id)) && l.overlaps(want.start, want.len)
            })
    }

    pub(crate) fn op_lock(&mut self, cx: &Cx, cc: &mut Cc, hdr: &Hdr, body: &[u8]) -> R<Reply> {
        let mut r = Rd::new(body);
        if r.u16()? != 48 {
            return Err(status::INVALID_PARAMETER);
        }
        let n = usize::from(r.u16()?);
        let _seq = r.u32()?;
        let f = parse_fid(&mut r).ok_or(status::INVALID_PARAMETER)?;
        let id = self.fid(cx, cc, &f)?;
        if n == 0 || n > 64 {
            return Err(status::INVALID_PARAMETER);
        }
        const SHARED: u32 = 0x1;
        const EXCLUSIVE: u32 = 0x2;
        const UNLOCK: u32 = 0x4;
        const FAIL_IMMEDIATELY: u32 = 0x10;
        let mut ranges = Vec::with_capacity(n);
        for _ in 0..n {
            let (start, len, flags) = (r.u64()?, r.u64()?, r.u32()?);
            r.skip(4)?;
            if u128::from(start) + u128::from(len) > 1 << 64 {
                return Err(status::INVALID_LOCK_RANGE);
            }
            ranges.push((start, len, flags));
        }
        if !matches!(self.opens.get(&id).map(|o| &o.kind), Some(Kind::File(_))) {
            return Err(status::INVALID_PARAMETER);
        }
        let unlock = ranges[0].2 == UNLOCK;
        let valid = |fl: u32| {
            if unlock {
                fl == UNLOCK
            } else {
                matches!(fl & !FAIL_IMMEDIATELY, SHARED | EXCLUSIVE)
            }
        };
        if !ranges.iter().all(|x| valid(x.2)) {
            return Err(status::INVALID_PARAMETER);
        }
        if unlock {
            let o = self.opens.get_mut(&id).ok_or(status::FILE_CLOSED)?;
            for (start, len, _) in ranges {
                let i = o
                    .locks
                    .iter()
                    .position(|l| l.start == start && l.len == len)
                    .ok_or(status::RANGE_NOT_LOCKED)?;
                o.locks.swap_remove(i);
            }
            self.locks_retry();
        } else {
            // Tout ou rien : un refus rend les plages déjà prises par cette requête.
            let held = self.opens[&id].locks.len();
            if held + ranges.len() > MAX_LOCKS {
                return Err(status::INSUFFICIENT_RESOURCES);
            }
            for (start, len, flags) in ranges {
                let lock = Lock {
                    start,
                    len,
                    exclusive: flags & EXCLUSIVE != 0,
                };
                let clash = self.lock_clash(id, &lock);
                // Une plage seule peut attendre son tour ; plusieurs, ou une trame composée, non.
                if clash && n == 1 && flags & FAIL_IMMEDIATELY == 0 && hdr.next == 0 {
                    return self.lock_wait(cx, hdr, id, lock);
                }
                let o = self.opens.get_mut(&id).ok_or(status::FILE_CLOSED)?;
                if clash {
                    o.locks.truncate(held);
                    return Err(status::LOCK_NOT_GRANTED);
                }
                o.locks.push(lock);
            }
        }
        Ok(Reply::ok(vec![4, 0, 0, 0]))
    }

    // ---- IOCTL ---------------------------------------------------------------------------------

    pub(crate) fn op_ioctl(&mut self, cx: &Cx, cc: &mut Cc, msg: &[u8], body: &[u8]) -> R<Reply> {
        let mut r = Rd::new(body);
        if r.u16()? != 57 {
            return Err(status::INVALID_PARAMETER);
        }
        r.skip(2)?;
        let ctl = r.u32()?;
        let f = parse_fid(&mut r).ok_or(status::INVALID_PARAMETER)?;
        let in_off = r.u32()? as usize;
        let in_cnt = r.u32()? as usize;
        let _max_in = r.u32()?;
        let _out_off = r.u32()?;
        let _out_cnt = r.u32()?;
        let max_out = r.u32()? as usize;
        let flags = r.u32()?;
        if in_cnt > MAX_IO {
            return Err(status::INVALID_PARAMETER);
        }
        let input = if in_cnt > 0 {
            slice(msg, in_off, in_cnt)?
        } else {
            &[]
        };
        if flags & 1 == 0 {
            return Err(status::NOT_SUPPORTED);
        }
        let mut overflow = false;
        let output: Vec<u8> = match ctl {
            0x0014_0204 => self.validate_negotiate(input)?,
            0x0011_C017 => {
                // FSCTL_PIPE_TRANSCEIVE.
                let id = self.fid(cx, cc, &f)?;
                let entries = self.share_entries();
                let o = self.opens.get_mut(&id).ok_or(status::FILE_CLOSED)?;
                let Kind::Pipe(p) = &mut o.kind else {
                    return Err(status::NOT_SUPPORTED);
                };
                p.write(input, &entries, crate::ntlm::SERVER_NAME)
                    .map_err(|_| status::INVALID_PARAMETER)?;
                let (data, over) = p
                    .take_reply(max_out.min(MAX_IO))
                    .ok_or(status::INVALID_PARAMETER)?;
                overflow = over;
                data
            }
            0x0006_0194 | 0x0006_01B0 => return Err(status::FS_DRIVER_REQUIRED),
            0x0009_00A8 => return Err(status::NOT_A_REPARSE_POINT),
            _ => return Err(status::NOT_SUPPORTED),
        };
        let mut w = Wr::new();
        w.u16(49).u16(0).u32(ctl);
        let fid_out = f;
        w.bytes(&fid_out);
        w.u32(112)
            .u32(0)
            .u32(112)
            .u32(output.len() as u32)
            .u32(0)
            .u32(0);
        w.bytes(&output);
        let st = if overflow {
            status::BUFFER_OVERFLOW
        } else {
            status::SUCCESS
        };
        Ok(Reply::with_status(st, w.0))
    }

    // ---- QUERY_DIRECTORY ---------------------------------------------------------------------------

    pub(crate) fn op_query_directory(
        &mut self,
        cx: &Cx,
        cc: &mut Cc,
        msg: &[u8],
        body: &[u8],
    ) -> R<Reply> {
        let mut r = Rd::new(body);
        if r.u16()? != 33 {
            return Err(status::INVALID_PARAMETER);
        }
        let class = r.u8()?;
        let flags = r.u8()?;
        let file_index = r.u32()?;
        let f = parse_fid(&mut r).ok_or(status::INVALID_PARAMETER)?;
        let name_off = usize::from(r.u16()?);
        let name_len = usize::from(r.u16()?);
        let out_len = (r.u32()? as usize).min(MAX_IO);
        let pat_raw = slice(msg, name_off, name_len)?;
        let id = self.fid(cx, cc, &f)?;
        let pat = if pat_raw.is_empty() {
            "*".to_string()
        } else {
            utf16le_to_string(pat_raw).ok_or(status::INVALID_PARAMETER)?
        };
        if pat.len() > 1024 {
            return Err(status::INVALID_PARAMETER);
        }
        if !matches!(class, 1 | 2 | 3 | 12 | 37 | 38 | 60) {
            return Err(status::INVALID_INFO_CLASS);
        }
        let o = self.opens.get_mut(&id).ok_or(status::FILE_CLOSED)?;
        let Kind::Dir(fd) = &o.kind else {
            return Err(status::INVALID_PARAMETER);
        };
        let restart = flags & (0x01 | 0x10) != 0 || o.listing.is_none();
        let mut first = false;
        if restart {
            o.listing = None; // l'ancienne liste ne compte plus
            let entries = fsops::read_dir(fd.as_raw_fd(), &Pattern::new(&pat))?;
            self.reserve_listing(cx.sid, id, entries.len())?;
            first = true;
            let o = self.opens.get_mut(&id).ok_or(status::FILE_CLOSED)?;
            o.listing = Some(Listing { entries, pos: 0 });
        }
        let o = self.opens.get_mut(&id).ok_or(status::FILE_CLOSED)?;
        let l = o.listing.as_mut().ok_or(status::INVALID_PARAMETER)?;
        if flags & 0x04 != 0 {
            l.pos = l
                .entries
                .iter()
                .position(|e| e.index > file_index)
                .unwrap_or(l.entries.len());
        }
        let single = flags & 0x02 != 0;
        let mut out: Vec<u8> = Vec::new();
        let mut last_start: Option<usize> = None;
        let mut n_entries = 0;
        while l.pos < l.entries.len() {
            let e = &l.entries[l.pos];
            let mut rec = encode_entry(class, e);
            while rec.len() % 8 != 0 {
                rec.push(0);
            }
            if out.len() + rec.len() > out_len {
                // Le dernier enregistrement n'a pas besoin du remplissage : tolère un octet de moins.
                break;
            }
            if let Some(s) = last_start {
                let next = (out.len() - s) as u32;
                out[s..s + 4].copy_from_slice(&next.to_le_bytes());
            }
            last_start = Some(out.len());
            out.extend_from_slice(&rec);
            l.pos += 1;
            n_entries += 1;
            if single {
                break;
            }
        }
        if n_entries == 0 {
            if l.pos < l.entries.len() {
                return Err(status::INFO_LENGTH_MISMATCH);
            }
            return Err(if first {
                status::NO_SUCH_FILE
            } else {
                status::NO_MORE_FILES
            });
        }
        let mut w = Wr::new();
        w.u16(9).u16(72).u32(out.len() as u32).bytes(&out);
        Ok(Reply::ok(w.0))
    }

    // ---- QUERY_INFO ------------------------------------------------------------------------------

    pub(crate) fn op_query_info(
        &mut self,
        cx: &Cx,
        cc: &mut Cc,
        msg: &[u8],
        body: &[u8],
    ) -> R<Reply> {
        let mut r = Rd::new(body);
        if r.u16()? != 41 {
            return Err(status::INVALID_PARAMETER);
        }
        let info_type = r.u8()?;
        let class = r.u8()?;
        let out_len = (r.u32()? as usize).min(MAX_IO);
        let _in_off = r.u16()?;
        r.skip(2)?;
        let _in_len = r.u32()?;
        let additional = r.u32()?;
        let _flags = r.u32()?;
        let f = parse_fid(&mut r).ok_or(status::INVALID_PARAMETER)?;
        let _ = msg;
        let id = self.fid(cx, cc, &f)?;
        let o = &self.opens[&id];
        let (fd, is_pipe): (RawFd, bool) = match &o.kind {
            Kind::File(fd) | Kind::Dir(fd) => (fd.as_raw_fd(), false),
            Kind::Pipe(_) => (-1, true),
        };
        if is_pipe {
            return Err(status::INVALID_PARAMETER);
        }
        let st = fsp::fstat(fd).map_err(status::from_errno)?;
        let name = le_name(&o.path);
        let i = info(&st, &name);
        let readonly = self.shares[o.share].readonly;
        let share_root = self.shares[o.share].root.as_raw_fd();
        let (data, variable): (Vec<u8>, bool) = match info_type {
            1 => file_info(class, &i, &o.path, &st)?,
            2 => fs_info(class, share_root, readonly, &self.shares[o.share].name)?,
            3 => return security_info(additional, out_len),
            _ => return Err(status::INVALID_PARAMETER),
        };
        let mut w = Wr::new();
        if data.len() > out_len {
            if !variable {
                return Err(status::INFO_LENGTH_MISMATCH);
            }
            w.u16(9).u16(72).u32(out_len as u32).bytes(&data[..out_len]);
            return Ok(Reply::with_status(status::BUFFER_OVERFLOW, w.0));
        }
        w.u16(9).u16(72).u32(data.len() as u32).bytes(&data);
        Ok(Reply::ok(w.0))
    }

    // ---- SET_INFO --------------------------------------------------------------------------------

    pub(crate) fn op_set_info(
        &mut self,
        cx: &Cx,
        cc: &mut Cc,
        msg: &[u8],
        body: &[u8],
    ) -> R<Reply> {
        let mut r = Rd::new(body);
        if r.u16()? != 33 {
            return Err(status::INVALID_PARAMETER);
        }
        let info_type = r.u8()?;
        let class = r.u8()?;
        let len = r.u32()? as usize;
        let off = usize::from(r.u16()?);
        r.skip(2)?;
        let _additional = r.u32()?;
        let f = parse_fid(&mut r).ok_or(status::INVALID_PARAMETER)?;
        if len > 64 * 1024 {
            return Err(status::INVALID_PARAMETER);
        }
        let data = slice(msg, off, len)?;
        let id = self.fid(cx, cc, &f)?;
        match info_type {
            1 => self.set_file_info(id, class, data)?,
            // Descripteur de sécurité : accepté et ignoré (les droits sont ceux du Mac).
            3 => {
                let _ = &self.opens[&id];
            }
            _ => return Err(status::NOT_SUPPORTED),
        }
        Ok(Reply::ok(vec![2, 0]))
    }

    fn set_file_info(&mut self, id: u64, class: u8, data: &[u8]) -> R<()> {
        let (readonly, access) = {
            let o = &self.opens[&id];
            (self.shares[o.share].readonly, o.access)
        };
        let mut r = Rd::new(data);
        match class {
            // FileBasicInformation.
            4 => {
                if readonly {
                    return Err(status::ACCESS_DENIED);
                }
                let _creation = r.u64()?;
                let atime = r.u64()?;
                let mtime = r.u64()?;
                let _change = r.u64()?;
                let attrs = r.u32()?;
                let o = &self.opens[&id];
                let fd = match &o.kind {
                    Kind::File(fd) | Kind::Dir(fd) => fd.as_raw_fd(),
                    Kind::Pipe(_) => return Err(status::INVALID_PARAMETER),
                };
                let omit = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: libc::UTIME_OMIT,
                };
                let ts = [
                    fsops::unix_time(atime).unwrap_or(omit),
                    fsops::unix_time(mtime).unwrap_or(omit),
                ];
                if atime != 0 && atime != u64::MAX || mtime != 0 && mtime != u64::MAX {
                    // SAFETY: descripteur valide, tableau de deux `timespec`.
                    if unsafe { libc::futimens(fd, ts.as_ptr()) } != 0 {
                        return Err(status::from_errno(fsp::last_errno()));
                    }
                }
                if attrs != 0 && attrs != u32::MAX {
                    let st = fsp::fstat(fd).map_err(status::from_errno)?;
                    let mode = u32::from(st.st_mode) & 0o7777;
                    let want_ro = attrs & fsops::ATTR_READONLY != 0;
                    let new = if want_ro { mode & !0o222 } else { mode | 0o200 };
                    if new != mode {
                        // SAFETY: descripteur valide.
                        if unsafe { libc::fchmod(fd, new as libc::mode_t) } != 0 {
                            return Err(status::from_errno(fsp::last_errno()));
                        }
                    }
                }
                Ok(())
            }
            // FileRenameInformation / FileRenameInformationEx.
            10 | 65 => {
                if readonly {
                    return Err(status::ACCESS_DENIED);
                }
                let flags = r.u8()?;
                r.skip(7)?;
                let _root = r.u64()?;
                let nlen = r.u32()? as usize;
                let name = r.bytes(nlen)?;
                let replace = flags & 1 != 0;
                self.rename_open(id, name, replace)
            }
            // FileDispositionInformation / Ex.
            13 | 64 => {
                if readonly {
                    return Err(status::ACCESS_DENIED);
                }
                let v = r.u8()?;
                let del = if class == 13 { v != 0 } else { v & 1 != 0 };
                if del {
                    if access & DELETE == 0 && access & (GENERIC_ALL | MAXIMUM_ALLOWED) == 0 {
                        return Err(status::ACCESS_DENIED);
                    }
                    let o = &self.opens[&id];
                    if o.path.is_empty() {
                        return Err(status::CANNOT_DELETE);
                    }
                    if let Kind::Dir(fd) = &o.kind {
                        if !fsops::dir_is_empty(fd.as_raw_fd())? {
                            return Err(status::DIRECTORY_NOT_EMPTY);
                        }
                    }
                }
                if let Some(o) = self.opens.get_mut(&id) {
                    o.delete_on_close = del;
                }
                Ok(())
            }
            // FileEndOfFileInformation.
            20 => {
                if readonly {
                    return Err(status::ACCESS_DENIED);
                }
                let size = r.u64()?;
                if size > i64::MAX as u64 {
                    return Err(status::INVALID_PARAMETER);
                }
                let o = &self.opens[&id];
                if !can_write(o.access) && o.access & FILE_WRITE_ATTRIBUTES == 0 {
                    return Err(status::ACCESS_DENIED);
                }
                let Kind::File(fd) = &o.kind else {
                    return Err(status::INVALID_PARAMETER);
                };
                // SAFETY: descripteur valide ouvert en écriture.
                if unsafe { libc::ftruncate(fd.as_raw_fd(), size as libc::off_t) } != 0 {
                    return Err(status::from_errno(fsp::last_errno()));
                }
                Ok(())
            }
            // FileAllocationInformation, FilePositionInformation, FileModeInformation,
            // FileValidDataLengthInformation : acceptés sans effet.
            19 | 14 | 16 | 39 => {
                r.u32()?;
                Ok(())
            }
            11 => Err(status::NOT_SUPPORTED),
            _ => Err(status::INVALID_INFO_CLASS),
        }
    }

    /// Renomme l'objet de l'ouverture `id` vers `raw_name` (chemin depuis la racine du partage).
    fn rename_open(&mut self, id: u64, raw_name: &[u8], replace: bool) -> R<()> {
        let new = names::parse_path(raw_name)?;
        if new.comps.is_empty() {
            return Err(status::INVALID_PARAMETER);
        }
        let (share_idx, old_path, ident) = {
            let o = &self.opens[&id];
            (o.share, o.path.clone(), o.ident)
        };
        if old_path.is_empty() {
            return Err(status::ACCESS_DENIED);
        }
        // Un dossier ne peut pas être déplacé dans lui-même.
        if new.comps.len() > old_path.len() && new.comps[..old_path.len()] == old_path[..] {
            return Err(status::INVALID_PARAMETER);
        }
        let share = &self.shares[share_idx];
        let src_parent = share.parent_dir(&old_path)?;
        let src_name = le_name(&old_path);
        let src = fsops::lookup(src_parent.as_raw_fd(), &src_name)?
            .ok_or(status::OBJECT_NAME_NOT_FOUND)?;
        if fsp::key(&src.st) != ident {
            return Err(status::OBJECT_NAME_NOT_FOUND);
        }
        let dst_parent = share.parent_dir(&new.comps)?;
        let dst_name = le_name(&new.comps);
        let dst_c = fsp::valid_name(&dst_name).map_err(|_| status::OBJECT_NAME_INVALID)?;
        let existing = fsops::lookup(dst_parent.as_raw_fd(), &dst_name)?;
        for st in std::iter::once(&src).chain(&existing).map(|i| &i.st) {
            fsp::check_movable(st).map_err(status::from_errno)?;
        }
        if existing.is_none() && fsp::fstatat(dst_parent.as_raw_fd(), &dst_c).is_ok() {
            // Lien symbolique, tube… du Mac, invisible pour l'invité : jamais écrasé.
            return Err(status::OBJECT_NAME_COLLISION);
        }
        if let Some(existing) = existing {
            let same = fsp::key(&existing.st) == ident;
            if !same {
                if !replace {
                    return Err(status::OBJECT_NAME_COLLISION);
                }
                if fsp::is_dir(&existing.st) || fsp::is_dir(&src.st) {
                    return Err(status::ACCESS_DENIED);
                }
            }
        }
        // SAFETY: descripteurs de dossiers valides, noms terminés par NUL.
        let r = unsafe {
            libc::renameat(
                src_parent.as_raw_fd(),
                src.cname.as_ptr(),
                dst_parent.as_raw_fd(),
                dst_c.as_ptr(),
            )
        };
        if r != 0 {
            return Err(status::from_errno(fsp::last_errno()));
        }
        // Les ouvertures sous l'ancien chemin suivent le déplacement.
        for o in self.opens.values_mut() {
            if o.share == share_idx
                && !matches!(o.kind, Kind::Pipe(_))
                && o.path.len() >= old_path.len()
                && o.path[..old_path.len()] == old_path[..]
            {
                let mut p = new.comps.clone();
                p.extend_from_slice(&o.path[old_path.len()..]);
                o.path = p;
            }
        }
        Ok(())
    }
}

/// Contextes de CREATE demandés : `(MxAc, QFid)`. Tous les autres (durabilité, baux, allocation…)
/// sont ignorés : le serveur n'accorde rien de tout cela.
fn parse_create_contexts(data: &[u8]) -> R<(bool, bool)> {
    let (mut mxac, mut qfid) = (false, false);
    let mut off = 0usize;
    for _ in 0..32 {
        if off >= data.len() {
            break;
        }
        let rest = &data[off..];
        let mut r = Rd::new(rest);
        let next = r.u32()? as usize;
        let name_off = usize::from(r.u16()?);
        let name_len = usize::from(r.u16()?);
        r.skip(2)?;
        let data_off = usize::from(r.u16()?);
        let data_len = r.u32()? as usize;
        let name = slice(rest, name_off, name_len)?;
        if data_len > 0 {
            slice(rest, data_off, data_len)?;
        }
        match name {
            b"MxAc" => mxac = true,
            b"QFid" => qfid = true,
            _ => {}
        }
        if next == 0 {
            return Ok((mxac, qfid));
        }
        if next % 8 != 0 || next < 16 {
            return Err(status::INVALID_PARAMETER);
        }
        off += next;
    }
    Ok((mxac, qfid))
}

#[allow(clippy::too_many_arguments)]
fn create_response(
    id: u64,
    action: u32,
    i: &Info,
    granted: u32,
    mxac: bool,
    qfid: bool,
    st: &libc::stat,
    volume: u64,
) -> Vec<u8> {
    let mut w = Wr::new();
    w.u16(89).u8(0).u8(0).u32(action);
    put_times(&mut w, i);
    w.u64(i.alloc).u64(i.size).u32(i.attrs).u32(0);
    w.bytes(&fid_bytes(id));
    let ctx_off_pos = w.len();
    w.u32(0).u32(0);
    let mut ctx = Wr::new();
    let mut chain: Vec<Vec<u8>> = Vec::new();
    let context = |name: &[u8; 4], data: &[u8]| -> Vec<u8> {
        let mut c = Wr::new();
        c.u32(0)
            .u16(16)
            .u16(4)
            .u16(0)
            .u16(24)
            .u32(data.len() as u32);
        c.bytes(name).zeros(4).bytes(data);
        c.align(8);
        c.0
    };
    if mxac {
        let mut d = Wr::new();
        d.u32(0).u32(granted);
        chain.push(context(b"MxAc", &d.0));
    }
    if qfid {
        let mut d = Wr::new();
        d.u64(st.st_ino).u64(volume).zeros(16);
        chain.push(context(b"QFid", &d.0));
    }
    let n = chain.len();
    for (k, c) in chain.into_iter().enumerate() {
        let start = ctx.len();
        ctx.bytes(&c);
        if k + 1 < n {
            let len = ctx.len() - start;
            ctx.0[start..start + 4].copy_from_slice(&(len as u32).to_le_bytes());
        }
    }
    if ctx.is_empty() {
        w.u8(0);
    } else {
        w.align(8);
        w.put_u32_at(ctx_off_pos, (HDR_LEN + w.len()) as u32);
        w.put_u32_at(ctx_off_pos + 4, ctx.len() as u32);
        w.bytes(&ctx.0);
    }
    w.0
}

// ---- classes d'information -------------------------------------------------------------------

fn file_info(class: u8, i: &Info, path: &[Vec<u8>], st: &libc::stat) -> R<(Vec<u8>, bool)> {
    let mut w = Wr::new();
    let mut variable = false;
    match class {
        // FileBasicInformation
        4 => {
            put_times(&mut w, i);
            w.u32(i.attrs).u32(0);
        }
        // FileStandardInformation
        5 => {
            w.u64(i.alloc)
                .u64(i.size)
                .u32(i.nlink)
                .u8(0)
                .u8(u8::from(i.is_dir))
                .u16(0);
        }
        // FileInternalInformation
        6 => {
            w.u64(i.file_id);
        }
        // FileEaInformation
        7 => {
            w.u32(0);
        }
        // FileAccessInformation
        8 => {
            w.u32(ACCESS_FULL);
        }
        // FileNameInformation, FileNormalizedNameInformation
        9 | 48 => {
            let n = full_name(path);
            w.u32(n.len() as u32).bytes(&n);
            variable = true;
        }
        // FilePositionInformation
        14 => {
            w.u64(0);
        }
        // FileModeInformation, FileAlignmentInformation
        16 | 17 => {
            w.u32(0);
        }
        // FileAllInformation
        18 => {
            put_times(&mut w, i);
            w.u32(i.attrs).u32(0);
            w.u64(i.alloc)
                .u64(i.size)
                .u32(i.nlink)
                .u8(0)
                .u8(u8::from(i.is_dir))
                .u16(0);
            w.u64(i.file_id);
            w.u32(0); // EaSize
            w.u32(ACCESS_FULL);
            w.u64(0); // Position
            w.u32(0).u32(0); // Mode, Alignment
            let n = full_name(path);
            w.u32(n.len() as u32).bytes(&n);
            variable = true;
        }
        // FileCompressionInformation
        28 => {
            w.u64(i.size).u16(0).u8(0).u8(0).u8(0).zeros(3);
        }
        // FileStreamInformation : le flux de données par défaut seulement.
        22 => {
            if !i.is_dir {
                let n = string_to_utf16le("::$DATA");
                w.u32(0)
                    .u32(n.len() as u32)
                    .u64(i.size)
                    .u64(i.alloc)
                    .bytes(&n);
            }
            variable = true;
        }
        // FileNetworkOpenInformation
        34 => {
            put_times(&mut w, i);
            w.u64(i.alloc).u64(i.size).u32(i.attrs).u32(0);
        }
        // FileAttributeTagInformation
        35 => {
            w.u32(i.attrs).u32(0);
        }
        // FileIdInformation
        59 => {
            w.u64(u64::from(st.st_dev as u32)).u64(i.file_id).u64(0);
        }
        // FileAlternateNameInformation : pas de nom court.
        21 => return Err(status::OBJECT_NAME_NOT_FOUND),
        _ => return Err(status::INVALID_INFO_CLASS),
    }
    Ok((w.0, variable))
}

fn fs_info(class: u8, root_fd: RawFd, readonly: bool, share: &str) -> R<(Vec<u8>, bool)> {
    let mut w = Wr::new();
    let mut variable = false;
    let (total, avail, free, bs) = fsops::statfs(root_fd)?;
    const UNIT: u64 = 4096;
    let _ = bs;
    match class {
        // FileFsVolumeInformation
        1 => {
            let label = string_to_utf16le(share);
            w.u64(0)
                .u32(0x4652_5649)
                .u32(label.len() as u32)
                .u8(0)
                .u8(0)
                .bytes(&label);
            variable = true;
        }
        // FileFsSizeInformation
        3 => {
            w.u64(total / UNIT).u64(avail / UNIT).u32(8).u32(512);
        }
        // FileFsDeviceInformation : disque (7), monté ; lecture seule : 0x1.
        4 => {
            w.u32(7).u32(if readonly { 0x21 } else { 0x20 });
        }
        // FileFsAttributeInformation
        5 => {
            let n = string_to_utf16le("NTFS");
            // Casse conservée, recherche sensible à la casse non annoncée, Unicode sur le disque.
            w.u32(0x0000_0006 | if readonly { 0x0008_0000 } else { 0 })
                .u32(255)
                .u32(n.len() as u32)
                .bytes(&n);
            variable = true;
        }
        // FileFsFullSizeInformation
        7 => {
            w.u64(total / UNIT)
                .u64(avail / UNIT)
                .u64(free / UNIT)
                .u32(8)
                .u32(512);
        }
        // FileFsSectorSizeInformation
        11 => {
            w.u32(512)
                .u32(4096)
                .u32(4096)
                .u32(4096)
                .u32(0x3)
                .u32(0)
                .u32(0);
        }
        _ => return Err(status::INVALID_INFO_CLASS),
    }
    Ok((w.0, variable))
}

/// Descripteur de sécurité minimal : propriétaire et groupe « Tout le monde », une entrée de
/// contrôle d'accès qui autorise tout (les droits réels sont ceux du Mac).
fn security_info(additional: u32, out_len: usize) -> R<Reply> {
    // SID S-1-1-0 (Tout le monde).
    let sid: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0];
    let mut body = Wr::new();
    let mut owner_off = 0u32;
    let mut group_off = 0u32;
    let mut dacl_off = 0u32;
    let mut control: u16 = 0x8000; // SE_SELF_RELATIVE
    let mut tail = Wr::new();
    let base = 20u32;
    if additional & 0x1 != 0 {
        owner_off = base + tail.len() as u32;
        tail.bytes(&sid);
    }
    if additional & 0x2 != 0 {
        group_off = base + tail.len() as u32;
        tail.bytes(&sid);
    }
    if additional & 0x4 != 0 {
        control |= 0x0004; // SE_DACL_PRESENT
        dacl_off = base + tail.len() as u32;
        // ACL : révision 2, une entrée ACCESS_ALLOWED pour Tout le monde, accès complet.
        let ace_len = 8 + sid.len() as u16;
        tail.u8(2).u8(0).u16(8 + ace_len).u16(1).u16(0);
        tail.u8(0).u8(0).u16(ace_len).u32(0x001F_01FF).bytes(&sid);
    }
    body.u8(1)
        .u8(0)
        .u16(control)
        .u32(owner_off)
        .u32(group_off)
        .u32(0)
        .u32(dacl_off);
    body.bytes(&tail.0);
    let sd = body.0;
    if sd.len() > out_len {
        // STATUS_BUFFER_TOO_SMALL avec la taille nécessaire dans les données d'erreur.
        let mut w = Wr::new();
        w.u16(9).u8(0).u8(0).u32(4).u32(sd.len() as u32);
        return Ok(Reply::with_status(status::BUFFER_TOO_SMALL, w.0));
    }
    let mut w = Wr::new();
    w.u16(9).u16(72).u32(sd.len() as u32).bytes(&sd);
    Ok(Reply::ok(w.0))
}

// ---- enregistrements de QUERY_DIRECTORY ----------------------------------------------------------

fn encode_entry(class: u8, e: &fsops::DirEntry) -> Vec<u8> {
    let i = info(&e.st, e.name.as_bytes());
    let mut attrs = i.attrs;
    if e.name == "." || e.name == ".." {
        attrs &= !fsops::ATTR_HIDDEN;
    }
    let name = string_to_utf16le(&e.name);
    let mut w = Wr::new();
    w.u32(0).u32(e.index); // NextEntryOffset, FileIndex
    if class == 12 {
        w.u32(name.len() as u32).bytes(&name);
        return w.0;
    }
    put_times(&mut w, &i);
    w.u64(i.size).u64(i.alloc).u32(attrs).u32(name.len() as u32);
    match class {
        1 => {}
        2 => {
            w.u32(0);
        }
        3 => {
            w.u32(0).u8(0).u8(0).zeros(24);
        }
        37 => {
            w.u32(0).u8(0).u8(0).zeros(24).u16(0).u64(i.file_id);
        }
        38 => {
            w.u32(0).u32(0).u64(i.file_id);
        }
        // FileIdExtdDirectoryInformation : EaSize, ReparsePointTag, FileId (128 bits).
        _ => {
            w.u32(0).u32(0).u64(i.file_id).u64(0);
        }
    }
    w.bytes(&name);
    w.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echec_de_fsync_signale() {
        let mut fds = [0; 2];
        // SAFETY: tableau de deux descripteurs, fermés aussitôt après.
        unsafe {
            assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
        }
        assert!(sync_fd(fds[0]).is_err());
        // SAFETY: descripteurs ouverts ci-dessus.
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }
}
