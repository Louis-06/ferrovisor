//! Tests du serveur FUSE sur des requêtes forgées, dont les tests d'évasion (critère 3 de 19e).

use super::*;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::PathBuf;

const SECRET: &str = "TOPSECRET-HORS-DU-PARTAGE";

struct Fx {
    _outer: tempfile::TempDir,
    outer: PathBuf,
    share: PathBuf,
    srv: FuseServer,
    unique: u64,
}

fn mk(readonly: bool) -> Fx {
    let outer_td = tempfile::tempdir().unwrap();
    let outer = fs::canonicalize(outer_td.path()).unwrap();
    fs::write(outer.join("secret.txt"), SECRET).unwrap();
    fs::create_dir(outer.join("secretdir")).unwrap();
    fs::write(outer.join("secretdir/inside.txt"), SECRET).unwrap();
    let share = outer.join("share");
    fs::create_dir(&share).unwrap();
    let srv = FuseServer::new(
        &share,
        FsConfig {
            readonly,
            ..FsConfig::default()
        },
    )
    .unwrap();
    let mut fx = Fx {
        _outer: outer_td,
        outer,
        share,
        srv,
        unique: 0,
    };
    let mut b = Vec::new();
    for v in [7u32, 38, 131072, 0xffff_ffff] {
        put32(&mut b, v);
    }
    b.resize(64, 0);
    let (e, _) = fx.call(op::INIT, 0, &b);
    assert_eq!(e, 0);
    fx
}

fn name0(n: &str) -> Vec<u8> {
    let mut v = n.as_bytes().to_vec();
    v.push(0);
    v
}

fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

fn le32(x: u32) -> Vec<u8> {
    x.to_le_bytes().to_vec()
}
fn le64(x: u64) -> Vec<u8> {
    x.to_le_bytes().to_vec()
}

fn raw_request(opcode: u32, unique: u64, nodeid: u64, body: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    put32(&mut v, (HDR_IN + body.len()) as u32);
    put32(&mut v, opcode);
    put64(&mut v, unique);
    put64(&mut v, nodeid);
    put32(&mut v, 1000);
    put32(&mut v, 1000);
    put32(&mut v, 42);
    put32(&mut v, 0);
    v.extend_from_slice(body);
    v
}

/// Entrée : nœud, mode, propriétaire, taille, nombre de liens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ent {
    id: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    size: u64,
    nlink: u32,
}

fn parse_attr(a: &[u8]) -> (u32, u32, u32, u64, u32) {
    let u32at = |o: usize| u32::from_le_bytes(a[o..o + 4].try_into().unwrap());
    let size = u64::from_le_bytes(a[8..16].try_into().unwrap());
    (u32at(60), u32at(68), u32at(72), size, u32at(64))
}

fn parse_entry(b: &[u8]) -> Ent {
    let id = u64::from_le_bytes(b[..8].try_into().unwrap());
    let (mode, uid, gid, size, nlink) = parse_attr(&b[40..128]);
    Ent {
        id,
        mode,
        uid,
        gid,
        size,
        nlink,
    }
}

fn setattr_body(valid: u32, fh: u64, size: u64, mode: u32, t: (u64, u64, u32, u32)) -> Vec<u8> {
    cat(&[
        &le32(valid),
        &le32(0),
        &le64(fh),
        &le64(size),
        &le64(0),
        &le64(t.0),
        &le64(t.1),
        &le64(0),
        &le32(t.2),
        &le32(t.3),
        &le32(0),
        &le32(mode),
        &le32(0),
        &le32(0),
        &le32(0),
        &le32(0),
    ])
}

fn rw_body(fh: u64, off: u64, size: u32, data: &[u8]) -> Vec<u8> {
    cat(&[
        &le64(fh),
        &le64(off),
        &le32(size),
        &le32(0),
        &le64(0),
        &le32(0),
        &le32(0),
        data,
    ])
}

impl Fx {
    fn call(&mut self, opcode: u32, nodeid: u64, body: &[u8]) -> (i32, Vec<u8>) {
        self.call_room(opcode, nodeid, body, 4 << 20)
    }

    fn call_room(&mut self, opcode: u32, nodeid: u64, body: &[u8], room: usize) -> (i32, Vec<u8>) {
        self.unique += 1;
        let req = raw_request(opcode, self.unique, nodeid, body);
        let rep = self.srv.handle(&req, room).expect("réponse attendue");
        let len = u32::from_le_bytes(rep[0..4].try_into().unwrap()) as usize;
        let err = i32::from_le_bytes(rep[4..8].try_into().unwrap());
        let uq = u64::from_le_bytes(rep[8..16].try_into().unwrap());
        assert_eq!(len, rep.len(), "longueur de réponse");
        assert_eq!(uq, self.unique, "identifiant de requête repris");
        (-err, rep[16..].to_vec())
    }

    fn handles(&self) -> usize {
        self.srv.handle_count()
    }

    fn lookup(&mut self, parent: u64, name: &str) -> Result<Ent, i32> {
        let (e, b) = self.call(op::LOOKUP, parent, &name0(name));
        if e != 0 {
            return Err(e);
        }
        Ok(parse_entry(&b))
    }

    fn getattr(&mut self, id: u64) -> Result<(u32, u32, u32, u64, u32), i32> {
        let (e, b) = self.call(op::GETATTR, id, &[0u8; 16]);
        if e != 0 {
            return Err(e);
        }
        Ok(parse_attr(&b[16..104]))
    }

    fn create(&mut self, parent: u64, name: &str, mode: u32) -> Result<(Ent, u64), i32> {
        let body = cat(&[
            &le32(0o102), // O_RDWR | O_CREAT (Linux)
            &le32(mode),
            &le32(0o022),
            &le32(0),
            &name0(name),
        ]);
        let (e, b) = self.call(op::CREATE, parent, &body);
        if e != 0 {
            return Err(e);
        }
        let fh = u64::from_le_bytes(b[128..136].try_into().unwrap());
        Ok((parse_entry(&b), fh))
    }

    fn open(&mut self, id: u64, flags: u32) -> Result<u64, i32> {
        let (e, b) = self.call(op::OPEN, id, &cat(&[&le32(flags), &le32(0)]));
        if e != 0 {
            return Err(e);
        }
        Ok(u64::from_le_bytes(b[..8].try_into().unwrap()))
    }

    fn write(&mut self, fh: u64, off: u64, data: &[u8]) -> Result<u32, i32> {
        let (e, b) = self.call(op::WRITE, 0, &rw_body(fh, off, data.len() as u32, data));
        if e != 0 {
            return Err(e);
        }
        Ok(u32::from_le_bytes(b[..4].try_into().unwrap()))
    }

    fn read(&mut self, fh: u64, off: u64, size: u32) -> Result<Vec<u8>, i32> {
        let (e, b) = self.call(op::READ, 0, &rw_body(fh, off, size, &[]));
        if e != 0 {
            return Err(e);
        }
        Ok(b)
    }

    fn release(&mut self, fh: u64) {
        let (e, _) = self.call(
            op::RELEASE,
            0,
            &cat(&[&le64(fh), &le32(0), &le32(0), &le64(0)]),
        );
        assert_eq!(e, 0);
    }

    fn mkdir(&mut self, parent: u64, name: &str) -> Result<Ent, i32> {
        let (e, b) = self.call(
            op::MKDIR,
            parent,
            &cat(&[&le32(0o755), &le32(0o022), &name0(name)]),
        );
        if e != 0 {
            return Err(e);
        }
        Ok(parse_entry(&b))
    }

    fn unlink(&mut self, parent: u64, name: &str) -> i32 {
        self.call(op::UNLINK, parent, &name0(name)).0
    }
    fn rmdir(&mut self, parent: u64, name: &str) -> i32 {
        self.call(op::RMDIR, parent, &name0(name)).0
    }

    fn symlink(&mut self, parent: u64, name: &str, target: &str) -> Result<Ent, i32> {
        let (e, b) = self.call(op::SYMLINK, parent, &cat(&[&name0(name), &name0(target)]));
        if e != 0 {
            return Err(e);
        }
        Ok(parse_entry(&b))
    }

    fn readlink(&mut self, id: u64) -> Result<String, i32> {
        let (e, b) = self.call(op::READLINK, id, &[]);
        if e != 0 {
            return Err(e);
        }
        Ok(String::from_utf8(b).unwrap())
    }

    fn rename(&mut self, from_dir: u64, from: &str, to_dir: u64, to: &str) -> i32 {
        self.call(
            op::RENAME,
            from_dir,
            &cat(&[&le64(to_dir), &name0(from), &name0(to)]),
        )
        .0
    }

    fn rename2(&mut self, from_dir: u64, from: &str, to_dir: u64, to: &str, flags: u32) -> i32 {
        self.call(
            op::RENAME2,
            from_dir,
            &cat(&[
                &le64(to_dir),
                &le32(flags),
                &le32(0),
                &name0(from),
                &name0(to),
            ]),
        )
        .0
    }

    fn opendir(&mut self, id: u64) -> Result<u64, i32> {
        let (e, b) = self.call(op::OPENDIR, id, &[0u8; 8]);
        if e != 0 {
            return Err(e);
        }
        Ok(u64::from_le_bytes(b[..8].try_into().unwrap()))
    }

    fn releasedir(&mut self, id: u64, fh: u64) {
        let (e, _) = self.call(
            op::RELEASEDIR,
            id,
            &cat(&[&le64(fh), &le32(0), &le32(0), &le64(0)]),
        );
        assert_eq!(e, 0);
    }

    /// Liste un dossier avec des tampons de `buf` octets (reprise par décalage).
    fn list(&mut self, id: u64, plus: bool, buf: u32) -> Vec<String> {
        let fh = self.opendir(id).unwrap();
        let mut names = Vec::new();
        let mut off = 0u64;
        loop {
            let (e, b) = self.call(
                if plus { op::READDIRPLUS } else { op::READDIR },
                id,
                &rw_body(fh, off, buf, &[]),
            );
            assert_eq!(e, 0);
            if b.is_empty() {
                break;
            }
            let mut p = 0;
            while p < b.len() {
                if plus {
                    p += 128;
                }
                let o = u64::from_le_bytes(b[p + 8..p + 16].try_into().unwrap());
                let nl = u32::from_le_bytes(b[p + 16..p + 20].try_into().unwrap()) as usize;
                names.push(String::from_utf8(b[p + 24..p + 24 + nl].to_vec()).unwrap());
                off = o;
                p += (24 + nl + 7) & !7;
            }
        }
        self.releasedir(id, fh);
        names.sort();
        names
    }

    fn forget(&mut self, id: u64, n: u64) {
        self.unique += 1;
        let req = raw_request(op::FORGET, self.unique, id, &le64(n));
        assert!(self.srv.handle(&req, 4096).is_none(), "FORGET sans réponse");
    }

    /// Instantané de tout ce qui est hors du partage (contenu et droits).
    fn outside_snapshot(&self) -> Vec<(String, Vec<u8>, u32)> {
        fn walk(p: &Path, out: &mut Vec<(String, Vec<u8>, u32)>, skip: &Path) {
            let mut es: Vec<_> = fs::read_dir(p)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            es.sort();
            for e in es {
                if e == skip {
                    continue;
                }
                let md = fs::symlink_metadata(&e).unwrap();
                if md.is_dir() {
                    out.push((e.display().to_string(), vec![], md.mode()));
                    walk(&e, out, skip);
                } else if md.is_file() {
                    out.push((e.display().to_string(), fs::read(&e).unwrap(), md.mode()));
                } else {
                    out.push((e.display().to_string(), vec![], md.mode()));
                }
            }
        }
        let mut v = Vec::new();
        walk(&self.outer, &mut v, &self.share);
        v
    }
}

// ---- protocole de base ---------------------------------------------------------------------

#[test]
fn init_negocie_version_et_taille() {
    let mut fx = mk(false);
    let mut b = Vec::new();
    for v in [7u32, 38, 131072, 0xffff_ffff] {
        put32(&mut b, v);
    }
    b.resize(64, 0);
    let (e, r) = fx.call(op::INIT, 0, &b);
    assert_eq!(e, 0);
    assert_eq!(r.len(), 64);
    let u32at = |o: usize| u32::from_le_bytes(r[o..o + 4].try_into().unwrap());
    assert_eq!(u32at(0), 7);
    assert_eq!(u32at(4), 31, "minor plafonné à 31");
    let flags = u32at(12);
    assert_ne!(flags & FUSE_DO_READDIRPLUS, 0);
    // Sans cet accord, le noyau invité découpe toute écriture en requêtes de 4 Kio (étape 21a).
    assert_ne!(flags & FUSE_BIG_WRITES, 0, "écritures groupées acceptées");
    let allowed = FUSE_ASYNC_READ
        | FUSE_ATOMIC_O_TRUNC
        | FUSE_BIG_WRITES
        | FUSE_AUTO_INVAL_DATA
        | FUSE_DO_READDIRPLUS
        | FUSE_READDIRPLUS_AUTO
        | FUSE_PARALLEL_DIROPS
        | FUSE_MAX_PAGES;
    assert_eq!(flags & !allowed, 0);
    assert_eq!(u32at(20), MAX_WRITE as u32, "max_write");
    // Noyau plus ancien : minor reflété.
    let mut b2 = Vec::new();
    for v in [7u32, 28, 0, 0] {
        put32(&mut b2, v);
    }
    let (e, r) = fx.call(op::INIT, 0, &b2);
    assert_eq!(e, 0);
    assert_eq!(u32::from_le_bytes(r[4..8].try_into().unwrap()), 28);
    // Version majeure inconnue : refus.
    let mut b3 = Vec::new();
    for v in [8u32, 1, 0, 0] {
        put32(&mut b3, v);
    }
    assert_eq!(fx.call(op::INIT, 0, &b3).0, lx::EPROTO);
}

#[test]
fn operations_avant_init_refusees() {
    let td = tempfile::tempdir().unwrap();
    let mut srv = FuseServer::new(td.path(), FsConfig::default()).unwrap();
    let rep = srv
        .handle(&raw_request(op::LOOKUP, 5, ROOT_ID, &name0("x")), 4096)
        .unwrap();
    assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -lx::EIO);
}

#[test]
fn operation_inconnue_donne_enosys() {
    let mut fx = mk(false);
    for code in [
        21, 22, 23, 24, 31, 32, 33, 37, 39, 40, 41, 43, 46, 47, 48, 49, 999,
    ] {
        let (e, _) = fx.call(code, ROOT_ID, &[0u8; 64]);
        assert_eq!(e, lx::ENOSYS, "opcode {code}");
    }
}

#[test]
fn lookup_getattr_proprietaire_coherent() {
    let mut fx = mk(false);
    fs::write(fx.share.join("a.txt"), "bonjour").unwrap();
    fs::set_permissions(fx.share.join("a.txt"), fs::Permissions::from_mode(0o4755)).unwrap();
    let e = fx.lookup(ROOT_ID, "a.txt").unwrap();
    assert_eq!(e.size, 7);
    assert_eq!(e.mode & 0o170000, 0o100000);
    assert_eq!(e.mode & 0o7777, 0o755, "setuid retiré");
    assert_eq!((e.uid, e.gid), (1000, 1000));
    let (mode, uid, gid, size, nlink) = fx.getattr(e.id).unwrap();
    assert_eq!(
        (mode & 0o777, uid, gid, size, nlink),
        (0o755, 1000, 1000, 7, 1)
    );
    let root = fx.getattr(ROOT_ID).unwrap();
    assert_eq!(root.0 & 0o170000, 0o040000);
    assert_eq!(fx.lookup(ROOT_ID, "absent"), Err(lx::ENOENT));
}

#[test]
fn proprietaire_configurable() {
    let td = tempfile::tempdir().unwrap();
    let mut srv = FuseServer::new(
        td.path(),
        FsConfig {
            readonly: false,
            uid: 1234,
            gid: 4321,
        },
    )
    .unwrap();
    let mut b = Vec::new();
    for v in [7u32, 31, 0, 0] {
        put32(&mut b, v);
    }
    srv.handle(&raw_request(op::INIT, 1, 0, &b), 4096).unwrap();
    let rep = srv
        .handle(&raw_request(op::GETATTR, 2, ROOT_ID, &[0u8; 16]), 4096)
        .unwrap();
    let (_, uid, gid, _, _) = parse_attr(&rep[32..120]);
    assert_eq!((uid, gid), (1234, 4321));
}

#[test]
fn creation_ecriture_lecture_et_vue_du_mac() {
    let mut fx = mk(false);
    let (ent, fh) = fx.create(ROOT_ID, "n.bin", 0o666).unwrap();
    assert_eq!(ent.mode & 0o777, 0o644, "umask 022 appliqué");
    assert_eq!(fx.write(fh, 0, b"hello").unwrap(), 5);
    assert_eq!(fx.write(fh, 5, b" world").unwrap(), 6);
    assert_eq!(fx.read(fh, 0, 100).unwrap(), b"hello world");
    assert_eq!(fx.read(fh, 6, 100).unwrap(), b"world");
    assert_eq!(fx.read(fh, 50, 10).unwrap(), b"", "au-delà de la fin");
    let (e, _) = fx.call(op::FSYNC, 0, &cat(&[&le64(fh), &le32(0), &le32(0)]));
    assert_eq!(e, 0);
    let (e, _) = fx.call(
        op::FLUSH,
        0,
        &cat(&[&le64(fh), &le32(0), &le32(0), &le64(0)]),
    );
    assert_eq!(e, 0);
    fx.release(fh);
    assert_eq!(fs::read(fx.share.join("n.bin")).unwrap(), b"hello world");
    // Propriétaire sur le Mac : l'utilisateur courant, pas 1000.
    let md = fs::metadata(fx.share.join("n.bin")).unwrap();
    // SAFETY: simple lecture de l'identifiant de l'utilisateur.
    assert_eq!(md.uid(), unsafe { libc::getuid() });
    // Réouverture en lecture seule, lecture, et écriture refusée par le système.
    let fh = fx.open(ent.id, 0).unwrap();
    assert_eq!(fx.read(fh, 0, 5).unwrap(), b"hello");
    assert_eq!(fx.write(fh, 0, b"x"), Err(lx::EBADF));
    fx.release(fh);
    assert_eq!(fx.handles(), 0);
}

#[test]
fn creation_exclusive_et_existant() {
    let mut fx = mk(false);
    let (_, fh) = fx.create(ROOT_ID, "f", 0o644).unwrap();
    fx.release(fh);
    let body = cat(&[&le32(0o302), &le32(0o644), &le32(0), &le32(0), &name0("f")]);
    assert_eq!(fx.call(op::CREATE, ROOT_ID, &body).0, lx::EEXIST);
}

#[test]
fn ecriture_grande_et_decalage_64_bits() {
    let mut fx = mk(false);
    let (_, fh) = fx.create(ROOT_ID, "big", 0o644).unwrap();
    let off = 5u64 << 30; // au-delà de 4 Gio
    fx.write(fh, off, b"fin").unwrap();
    assert_eq!(fx.read(fh, off, 8).unwrap(), b"fin");
    let data = vec![0xabu8; MAX_WRITE];
    assert_eq!(fx.write(fh, 0, &data).unwrap() as usize, MAX_WRITE);
    assert_eq!(fx.read(fh, 0, MAX_WRITE as u32).unwrap(), data);
    fx.release(fh);
    assert_eq!(fs::metadata(fx.share.join("big")).unwrap().len(), off + 3);
}

#[test]
fn limites_de_lecture_et_d_ecriture() {
    let mut fx = mk(false);
    let (_, fh) = fx.create(ROOT_ID, "f", 0o644).unwrap();
    fx.write(fh, 0, &vec![7u8; 5000]).unwrap();
    // Lecture plafonnée par la place de réponse de l'invité.
    let body = rw_body(fh, 0, u32::MAX, &[]);
    let (e, b) = fx.call_room(op::READ, 0, &body, 16 + 100);
    assert_eq!((e, b.len()), (0, 100));
    let (e, b) = fx.call(op::READ, 0, &body);
    assert_eq!((e, b.len()), (0, 5000));
    // Écriture plus grande que max_write, ou plus grande que les données reçues.
    let big = rw_body(fh, 0, MAX_WRITE as u32 + 1, &[]);
    assert_eq!(fx.call(op::WRITE, 0, &big).0, lx::EINVAL);
    let lie = rw_body(fh, 0, 100, b"court");
    assert_eq!(fx.call(op::WRITE, 0, &lie).0, lx::EINVAL);
    // Décalage hors limites.
    let neg = rw_body(fh, u64::MAX, 1, b"x");
    assert_eq!(fx.call(op::WRITE, 0, &neg).0, lx::EFBIG);
    let nr = rw_body(fh, u64::MAX, 1, &[]);
    assert_eq!(fx.call(op::READ, 0, &nr).0, lx::EINVAL);
    // Poignée inconnue.
    assert_eq!(fx.read(9999, 0, 1), Err(lx::EBADF));
    assert_eq!(fx.write(9999, 0, b"x"), Err(lx::EBADF));
    // Place de réponse trop petite pour l'en-tête : pas de réponse du tout.
    let req = raw_request(op::GETATTR, 1, ROOT_ID, &[0u8; 16]);
    assert!(fx.srv.handle(&req, 8).is_none());
    // Réponse qui ne tient pas : erreur d'E/S plutôt qu'une réponse tronquée.
    let (e, b) = fx.call_room(op::GETATTR, ROOT_ID, &[0u8; 16], 40);
    assert_eq!((e, b.len()), (lx::EIO, 0));
}

#[test]
fn dossiers_creation_liste_suppression() {
    let mut fx = mk(false);
    let d = fx.mkdir(ROOT_ID, "d").unwrap();
    assert_eq!(d.mode & 0o170000, 0o040000);
    for n in ["a", "b", "c"] {
        let (_, fh) = fx.create(d.id, n, 0o644).unwrap();
        fx.release(fh);
    }
    assert_eq!(fx.list(d.id, false, 4096), vec![".", "..", "a", "b", "c"]);
    assert_eq!(fx.list(d.id, true, 4096), vec![".", "..", "a", "b", "c"]);
    // Tampons minuscules : reprise correcte, ni doublon ni oubli.
    assert_eq!(fx.list(d.id, false, 64), vec![".", "..", "a", "b", "c"]);
    assert_eq!(fx.list(d.id, true, 256), vec![".", "..", "a", "b", "c"]);
    // Tampon plus petit qu'une entrée : liste vide, pas de boucle.
    let fh = fx.opendir(d.id).unwrap();
    let (e, b) = fx.call(op::READDIR, d.id, &rw_body(fh, 0, 8, &[]));
    assert_eq!((e, b.len()), (0, 0));
    fx.releasedir(d.id, fh);
    // Dossier non vide : ENOTEMPTY de Linux (39), pas celui de macOS (66).
    assert_eq!(fx.rmdir(ROOT_ID, "d"), lx::ENOTEMPTY);
    assert_eq!(fx.unlink(ROOT_ID, "d"), lx::EISDIR);
    for n in ["a", "b", "c"] {
        assert_eq!(fx.unlink(d.id, n), 0);
    }
    assert_eq!(fx.rmdir(ROOT_ID, "d"), 0);
    assert_eq!(fx.lookup(ROOT_ID, "d"), Err(lx::ENOENT));
    assert!(!fx.share.join("d").exists());
    assert!(fx.mkdir(ROOT_ID, "x").is_ok());
    assert_eq!(fx.mkdir(ROOT_ID, "x"), Err(lx::EEXIST));
}

#[test]
fn readdirplus_enregistre_les_noeuds() {
    let mut fx = mk(false);
    for n in ["a", "b"] {
        fs::write(fx.share.join(n), n).unwrap();
    }
    let base = fx.srv.node_count();
    fx.list(ROOT_ID, true, 4096);
    assert_eq!(fx.srv.node_count(), base + 2);
    // Sans « plus » : aucun nœud.
    let mut fx = mk(false);
    fs::write(fx.share.join("a"), "a").unwrap();
    let base = fx.srv.node_count();
    fx.list(ROOT_ID, false, 4096);
    assert_eq!(fx.srv.node_count(), base);
}

#[test]
fn renommage_remplacement_et_drapeaux() {
    let mut fx = mk(false);
    fs::write(fx.share.join("a"), "A").unwrap();
    fs::write(fx.share.join("b"), "B").unwrap();
    let d = fx.mkdir(ROOT_ID, "d").unwrap();
    assert_eq!(fx.rename(ROOT_ID, "a", ROOT_ID, "c"), 0);
    assert_eq!(fs::read(fx.share.join("c")).unwrap(), b"A");
    // Remplacement.
    assert_eq!(fx.rename(ROOT_ID, "c", ROOT_ID, "b"), 0);
    assert_eq!(fs::read(fx.share.join("b")).unwrap(), b"A");
    // NOREPLACE sur existant.
    fs::write(fx.share.join("z"), "Z").unwrap();
    assert_eq!(fx.rename2(ROOT_ID, "z", ROOT_ID, "b", 1), lx::EEXIST);
    // NOREPLACE sur libre.
    assert_eq!(fx.rename2(ROOT_ID, "z", ROOT_ID, "y", 1), 0);
    // EXCHANGE.
    fs::write(fx.share.join("p"), "P").unwrap();
    assert_eq!(fx.rename2(ROOT_ID, "p", ROOT_ID, "y", 2), 0);
    assert_eq!(fs::read(fx.share.join("p")).unwrap(), b"Z");
    assert_eq!(fs::read(fx.share.join("y")).unwrap(), b"P");
    // Drapeaux inconnus ou incompatibles.
    assert_eq!(fx.rename2(ROOT_ID, "p", ROOT_ID, "q", 4), lx::EINVAL);
    assert_eq!(fx.rename2(ROOT_ID, "p", ROOT_ID, "q", 3), lx::EINVAL);
    // Vers un autre dossier, source absente.
    assert_eq!(fx.rename(ROOT_ID, "p", d.id, "p2"), 0);
    assert!(fx.share.join("d/p2").exists());
    assert_eq!(fx.rename(ROOT_ID, "inexistant", ROOT_ID, "w"), lx::ENOENT);
}

#[test]
fn renommer_un_dossier_garde_les_enfants_joignables() {
    let mut fx = mk(false);
    let d = fx.mkdir(ROOT_ID, "d").unwrap();
    let sub = fx.mkdir(d.id, "sub").unwrap();
    let (f, fh) = fx.create(sub.id, "f", 0o644).unwrap();
    fx.release(fh);
    assert_eq!(fx.rename(ROOT_ID, "d", ROOT_ID, "d2"), 0);
    // Les anciens numéros de nœud suivent le dossier déplacé.
    assert_eq!(fx.getattr(f.id).unwrap().3, 0);
    assert!(fx.open(f.id, 0).is_ok());
    assert_eq!(fx.lookup(ROOT_ID, "d2").unwrap().id, d.id);
}

#[test]
fn liens_symboliques_et_durs() {
    let mut fx = mk(false);
    fs::write(fx.share.join("t"), "texte").unwrap();
    let t = fx.lookup(ROOT_ID, "t").unwrap();
    let l = fx.symlink(ROOT_ID, "l", "t").unwrap();
    assert_eq!(l.mode & 0o170000, 0o120000);
    assert_eq!(fx.readlink(l.id).unwrap(), "t");
    assert_eq!(
        fs::read_link(fx.share.join("l")).unwrap(),
        PathBuf::from("t")
    );
    // Un lien symbolique ne s'ouvre jamais : ELOOP (40 chez Linux, 62 chez macOS).
    assert_eq!(fx.open(l.id, 0), Err(lx::ELOOP));
    assert_eq!(fx.readlink(t.id), Err(lx::EINVAL));
    // Lien dur : même nœud, nlink 2.
    let (e, b) = fx.call(op::LINK, ROOT_ID, &cat(&[&le64(t.id), &name0("t2")]));
    assert_eq!(e, 0);
    let h = parse_entry(&b);
    assert_eq!(h.id, t.id);
    assert_eq!(h.nlink, 2);
    assert_eq!(fs::read(fx.share.join("t2")).unwrap(), b"texte");
    // Pas de lien dur vers un dossier ni vers la racine.
    let d = fx.mkdir(ROOT_ID, "d").unwrap();
    assert_eq!(
        fx.call(op::LINK, ROOT_ID, &cat(&[&le64(d.id), &name0("d2")]))
            .0,
        lx::EPERM
    );
    assert_eq!(
        fx.call(op::LINK, ROOT_ID, &cat(&[&le64(ROOT_ID), &name0("r")]))
            .0,
        lx::EPERM
    );
    // Cible vide ou trop longue.
    assert_eq!(fx.symlink(ROOT_ID, "m", ""), Err(lx::ENOENT));
    assert_eq!(
        fx.symlink(ROOT_ID, "m", &"x".repeat(2000)),
        Err(lx::ENAMETOOLONG)
    );
    // Lien relatif ou absolu : texte conservé, jamais interprété.
    let a = fx.symlink(ROOT_ID, "abs", "/").unwrap();
    assert_eq!(fx.readlink(a.id).unwrap(), "/");
    let r = fx.symlink(ROOT_ID, "rel", "../../../etc/passwd").unwrap();
    assert_eq!(fx.readlink(r.id).unwrap(), "../../../etc/passwd");
}

#[test]
fn mode_de_la_racine_non_modifiable() {
    let mut fx = mk(false);
    let before = fs::metadata(&fx.share).unwrap().mode() & 0o7777;
    let chmod = |fx: &mut Fx, id: u64, mode: u32| {
        fx.call(
            op::SETATTR,
            id,
            &setattr_body(FATTR_MODE, 0, 0, mode, (0, 0, 0, 0)),
        )
        .0
    };
    assert_eq!(chmod(&mut fx, ROOT_ID, before ^ 0o007), lx::EPERM);
    assert_eq!(fs::metadata(&fx.share).unwrap().mode() & 0o7777, before);
    // Le même mode (copie avec préservation) passe.
    assert_eq!(chmod(&mut fx, ROOT_ID, before), 0);
}

#[test]
fn setattr_mode_taille_dates() {
    let mut fx = mk(false);
    let (ent, fh) = fx.create(ROOT_ID, "f", 0o644).unwrap();
    fx.write(fh, 0, b"0123456789").unwrap();
    // chmod, sans setuid.
    let (e, b) = fx.call(
        op::SETATTR,
        ent.id,
        &setattr_body(FATTR_MODE, 0, 0, 0o4750, (0, 0, 0, 0)),
    );
    assert_eq!(e, 0);
    assert_eq!(parse_attr(&b[16..104]).0 & 0o7777, 0o750);
    assert_eq!(
        fs::metadata(fx.share.join("f")).unwrap().mode() & 0o7777,
        0o750
    );
    // Troncature par poignée puis par chemin.
    let (e, b) = fx.call(
        op::SETATTR,
        ent.id,
        &setattr_body(FATTR_SIZE | FATTR_FH, fh, 4, 0, (0, 0, 0, 0)),
    );
    assert_eq!(e, 0);
    assert_eq!(parse_attr(&b[16..104]).3, 4);
    let (e, _) = fx.call(
        op::SETATTR,
        ent.id,
        &setattr_body(FATTR_SIZE, 0, 2, 0, (0, 0, 0, 0)),
    );
    assert_eq!(e, 0);
    assert_eq!(fs::metadata(fx.share.join("f")).unwrap().len(), 2);
    // Dates.
    let (e, _) = fx.call(
        op::SETATTR,
        ent.id,
        &setattr_body(
            FATTR_ATIME | FATTR_MTIME,
            0,
            0,
            0,
            (1_000_000_000, 1_500_000_000, 5, 6),
        ),
    );
    assert_eq!(e, 0);
    let md = fs::metadata(fx.share.join("f")).unwrap();
    assert_eq!(
        (md.atime(), md.mtime(), md.mtime_nsec()),
        (1_000_000_000, 1_500_000_000, 6)
    );
    let (e, _) = fx.call(
        op::SETATTR,
        ent.id,
        &setattr_body(FATTR_MTIME_NOW, 0, 0, 0, (0, 0, 0, 0)),
    );
    assert_eq!(e, 0);
    assert!(fs::metadata(fx.share.join("f")).unwrap().mtime() > 1_600_000_000);
    // nsec hors limites.
    let (e, _) = fx.call(
        op::SETATTR,
        ent.id,
        &setattr_body(FATTR_MTIME, 0, 0, 0, (0, 1, 0, 2_000_000_000)),
    );
    assert_eq!(e, lx::EINVAL);
    // chown : ignoré sans erreur.
    let (e, _) = fx.call(
        op::SETATTR,
        ent.id,
        &setattr_body(FATTR_UID | FATTR_GID, 0, 0, 0, (0, 0, 0, 0)),
    );
    assert_eq!(e, 0);
    // Taille absurde.
    let (e, _) = fx.call(
        op::SETATTR,
        ent.id,
        &setattr_body(FATTR_SIZE, 0, u64::MAX, 0, (0, 0, 0, 0)),
    );
    assert_eq!(e, lx::EFBIG);
    fx.release(fh);
}

#[test]
fn mknod_seulement_fichiers_ordinaires() {
    let mut fx = mk(false);
    let node = |fx: &mut Fx, name: &str, mode: u32| {
        fx.call(
            op::MKNOD,
            ROOT_ID,
            &cat(&[&le32(mode), &le32(0), &le32(0o22), &le32(0), &name0(name)]),
        )
        .0
    };
    assert_eq!(node(&mut fx, "reg", 0o100644), 0);
    assert!(fx.share.join("reg").is_file());
    for (n, m) in [
        ("chr", 0o020666),
        ("blk", 0o060666),
        ("fifo", 0o010644),
        ("sock", 0o140644),
    ] {
        assert_eq!(node(&mut fx, n, m), lx::EPERM, "{n}");
        assert!(!fx.share.join(n).exists());
    }
}

#[test]
fn ouvrir_un_tube_ou_un_dossier_est_refuse() {
    let mut fx = mk(false);
    let d = fx.mkdir(ROOT_ID, "d").unwrap();
    assert_eq!(fx.open(d.id, 0), Err(lx::EISDIR));
    // Tube créé côté Mac : jamais bloquant, jamais ouvert.
    let p = CString::new(fx.share.join("fifo").as_os_str().as_bytes()).unwrap();
    // SAFETY: chemin valide.
    assert_eq!(unsafe { libc::mkfifo(p.as_ptr(), 0o644) }, 0);
    let f = fx.lookup(ROOT_ID, "fifo").unwrap();
    assert!(fx.open(f.id, 0).is_err());
    assert!(fx.open(f.id, 1).is_err());
    assert_eq!(fx.handles(), 0);
}

#[test]
fn statfs_et_access() {
    let mut fx = mk(false);
    let (e, b) = fx.call(op::STATFS, ROOT_ID, &[]);
    assert_eq!((e, b.len()), (0, 80));
    let blocks = u64::from_le_bytes(b[..8].try_into().unwrap());
    let namelen = u32::from_le_bytes(b[44..48].try_into().unwrap());
    assert!(blocks > 0);
    assert_eq!(namelen, 255);
    assert_eq!(
        fx.call(op::ACCESS, ROOT_ID, &cat(&[&le32(4), &le32(0)])).0,
        0
    );
    assert_eq!(
        fx.call(op::ACCESS, 777, &cat(&[&le32(4), &le32(0)])).0,
        lx::ESTALE
    );
}

#[test]
fn forget_et_compteurs_de_references() {
    let mut fx = mk(false);
    fs::write(fx.share.join("a"), "x").unwrap();
    let base = fx.srv.node_count();
    let e1 = fx.lookup(ROOT_ID, "a").unwrap();
    let e2 = fx.lookup(ROOT_ID, "a").unwrap();
    assert_eq!(e1.id, e2.id);
    assert_eq!(fx.srv.node_count(), base + 1);
    fx.forget(e1.id, 1);
    assert_eq!(fx.srv.node_count(), base + 1, "une référence reste");
    assert!(fx.getattr(e1.id).is_ok());
    fx.forget(e1.id, 1);
    assert_eq!(fx.srv.node_count(), base);
    assert_eq!(fx.getattr(e1.id), Err(lx::ESTALE));
    // Oublis absurdes : racine, inconnu, excès.
    fx.forget(ROOT_ID, 1000);
    fx.forget(424242, 1);
    assert!(fx.getattr(ROOT_ID).is_ok());
    // BATCH_FORGET : lot honnête, puis compte mensonger sans données.
    let a = fx.lookup(ROOT_ID, "a").unwrap();
    let b = cat(&[&le32(1), &le32(0), &le64(a.id), &le64(1)]);
    assert!(fx
        .srv
        .handle(&raw_request(op::BATCH_FORGET, 9, 0, &b), 4096)
        .is_none());
    assert_eq!(fx.srv.node_count(), base);
    let lie = cat(&[&le32(u32::MAX), &le32(0), &le64(1), &le64(1)]);
    assert!(fx
        .srv
        .handle(&raw_request(op::BATCH_FORGET, 9, 0, &lie), 4096)
        .is_none());
    // INTERRUPT : jamais de réponse.
    assert!(fx
        .srv
        .handle(&raw_request(op::INTERRUPT, 9, 0, &le64(5)), 4096)
        .is_none());
}

#[test]
fn fichier_supprime_reste_lisible_par_sa_poignee() {
    let mut fx = mk(false);
    let (_, fh) = fx.create(ROOT_ID, "tmp", 0o644).unwrap();
    fx.write(fh, 0, b"vivant").unwrap();
    assert_eq!(fx.unlink(ROOT_ID, "tmp"), 0);
    assert_eq!(fx.read(fh, 0, 10).unwrap(), b"vivant");
    fx.release(fh);
}

#[test]
fn fichier_supprime_se_tronque_et_se_mesure_par_sa_poignee() {
    let mut fx = mk(false);
    let (ent, fh) = fx.create(ROOT_ID, "tmp", 0o644).unwrap();
    fx.write(fh, 0, b"0123456789").unwrap();
    assert_eq!(fx.unlink(ROOT_ID, "tmp"), 0);
    // `ftruncate` (poignée donnée), puis `fstat` sans poignée.
    let body = setattr_body(FATTR_SIZE | FATTR_FH, fh, 4, 0, (0, 0, 0, 0));
    assert_eq!(fx.call(op::SETATTR, ent.id, &body).0, 0);
    assert_eq!(fx.read(fh, 0, 10).unwrap(), b"0123");
    assert!(fx.getattr(ent.id).is_ok());
    // Une poignée d'un autre fichier ne sert pas.
    let body = setattr_body(FATTR_SIZE | FATTR_FH, fh + 100, 1, 0, (0, 0, 0, 0));
    assert_eq!(fx.call(op::SETATTR, ent.id, &body).0, lx::ENOENT);
    fx.release(fh);
    assert!(fx.getattr(ent.id).is_err());
}

#[test]
fn numero_d_inode_reutilise_ne_reprend_pas_l_ancien_noeud() {
    let mut fx = mk(false);
    fs::write(fx.share.join("a"), "1").unwrap();
    let a = fx.lookup(ROOT_ID, "a").unwrap();
    assert_eq!(fx.unlink(ROOT_ID, "a"), 0);
    fs::write(fx.share.join("b"), "2").unwrap();
    let b = fx.lookup(ROOT_ID, "b").unwrap();
    assert_ne!(a.id, b.id, "même si l'inode est réutilisé");
    // L'ancien nœud ne doit plus servir.
    assert!(fx.getattr(a.id).is_err());
}

#[test]
fn re_init_oublie_l_etat() {
    let mut fx = mk(false);
    fs::write(fx.share.join("a"), "1").unwrap();
    let a = fx.lookup(ROOT_ID, "a").unwrap();
    let (_, fh) = fx.create(ROOT_ID, "c", 0o644).unwrap();
    let mut b = Vec::new();
    for v in [7u32, 38, 0, 0] {
        put32(&mut b, v);
    }
    assert_eq!(fx.call(op::INIT, 0, &b).0, 0);
    assert_eq!(fx.srv.node_count(), 1);
    assert_eq!(fx.getattr(a.id), Err(lx::ESTALE));
    assert_eq!(fx.read(fh, 0, 1), Err(lx::EBADF));
    assert_eq!(fx.call(op::DESTROY, 0, &[]).0, 0);
    assert_eq!(fx.call(op::LOOKUP, ROOT_ID, &name0("a")).0, lx::EIO);
}

// ---- lecture seule -------------------------------------------------------------------------

#[test]
fn lecture_seule_refuse_toute_ecriture() {
    let mut fx = mk(true);
    fs::write(fx.share.join("f"), "intact").unwrap();
    fs::create_dir(fx.share.join("d")).unwrap();
    let f = fx.lookup(ROOT_ID, "f").unwrap();
    // Lectures permises.
    let fh = fx.open(f.id, 0).unwrap();
    assert_eq!(fx.read(fh, 0, 10).unwrap(), b"intact");
    assert_eq!(fx.list(ROOT_ID, true, 4096), vec![".", "..", "d", "f"]);
    assert_eq!(fx.write(fh, 0, b"x"), Err(lx::EROFS));
    fx.release(fh);
    // Ouvertures en écriture ou avec troncature.
    for flags in [1, 2, 0o1000, 0o1001, 0o1002] {
        assert_eq!(fx.open(f.id, flags), Err(lx::EROFS), "flags {flags:o}");
    }
    assert_eq!(fx.create(ROOT_ID, "n", 0o644).err(), Some(lx::EROFS));
    assert_eq!(fx.mkdir(ROOT_ID, "m").err(), Some(lx::EROFS));
    assert_eq!(fx.unlink(ROOT_ID, "f"), lx::EROFS);
    assert_eq!(fx.rmdir(ROOT_ID, "d"), lx::EROFS);
    assert_eq!(fx.rename(ROOT_ID, "f", ROOT_ID, "g"), lx::EROFS);
    assert_eq!(fx.rename2(ROOT_ID, "f", ROOT_ID, "g", 1), lx::EROFS);
    assert_eq!(fx.symlink(ROOT_ID, "s", "f").err(), Some(lx::EROFS));
    assert_eq!(
        fx.call(op::LINK, ROOT_ID, &cat(&[&le64(f.id), &name0("h")]))
            .0,
        lx::EROFS
    );
    let mknod = cat(&[&le32(0o100644), &le32(0), &le32(0), &le32(0), &name0("k")]);
    assert_eq!(fx.call(op::MKNOD, ROOT_ID, &mknod).0, lx::EROFS);
    for valid in [FATTR_MODE, FATTR_SIZE, FATTR_MTIME, FATTR_UID] {
        assert_eq!(
            fx.call(
                op::SETATTR,
                f.id,
                &setattr_body(valid, 0, 0, 0, (0, 0, 0, 0))
            )
            .0,
            lx::EROFS
        );
    }
    assert_eq!(
        fx.call(op::ACCESS, f.id, &cat(&[&le32(2), &le32(0)])).0,
        lx::EROFS
    );
    // Rien n'a changé sur le Mac.
    assert_eq!(fs::read(fx.share.join("f")).unwrap(), b"intact");
    assert_eq!(fx.list(ROOT_ID, false, 4096), vec![".", "..", "d", "f"]);
}

// ---- noms hostiles -------------------------------------------------------------------------

fn hostile_names() -> Vec<Vec<u8>> {
    let long = vec![b'a'; 300];
    vec![
        b"".to_vec(),
        b".".to_vec(),
        b"..".to_vec(),
        b"a/b".to_vec(),
        b"/".to_vec(),
        b"/etc/passwd".to_vec(),
        b"../secret.txt".to_vec(),
        b"../../etc".to_vec(),
        b"x/".to_vec(),
        b"./x".to_vec(),
        b"a\0b".to_vec(),
        b"\0".to_vec(),
        b"\0\0".to_vec(),
        long,
    ]
}

/// Nom d'une requête : tel quel, avec son NUL final, pour que `a\0b` arrive en entier.
fn raw_name(n: &[u8]) -> Vec<u8> {
    let mut v = n.to_vec();
    v.push(0);
    v
}

#[test]
fn noms_hostiles_refuses_partout() {
    let mut fx = mk(false);
    fs::write(fx.share.join("ok"), "x").unwrap();
    let ok = fx.lookup(ROOT_ID, "ok").unwrap();
    let before = fx.outside_snapshot();
    for bad in hostile_names() {
        let n = raw_name(&bad);
        let expect_long = bad.len() > 255 && !bad.contains(&0);
        let check = |e: i32, what: &str| {
            assert!(
                e == lx::EINVAL || (expect_long && e == lx::ENAMETOOLONG),
                "{what} avec {:?} : errno {e}",
                String::from_utf8_lossy(&bad)
            );
        };
        check(fx.call(op::LOOKUP, ROOT_ID, &n).0, "lookup");
        check(fx.call(op::UNLINK, ROOT_ID, &n).0, "unlink");
        check(fx.call(op::RMDIR, ROOT_ID, &n).0, "rmdir");
        check(
            fx.call(op::MKDIR, ROOT_ID, &cat(&[&le32(0o755), &le32(0), &n]))
                .0,
            "mkdir",
        );
        check(
            fx.call(
                op::CREATE,
                ROOT_ID,
                &cat(&[&le32(0o102), &le32(0o644), &le32(0), &le32(0), &n]),
            )
            .0,
            "create",
        );
        check(
            fx.call(
                op::MKNOD,
                ROOT_ID,
                &cat(&[&le32(0o100644), &le32(0), &le32(0), &le32(0), &n]),
            )
            .0,
            "mknod",
        );
        check(
            fx.call(op::SYMLINK, ROOT_ID, &cat(&[&n, &name0("cible")]))
                .0,
            "symlink nom",
        );
        check(
            fx.call(op::LINK, ROOT_ID, &cat(&[&le64(ok.id), &n])).0,
            "link",
        );
        check(
            fx.call(
                op::RENAME,
                ROOT_ID,
                &cat(&[&le64(ROOT_ID), &n, &name0("w")]),
            )
            .0,
            "rename source",
        );
        check(
            fx.call(
                op::RENAME,
                ROOT_ID,
                &cat(&[&le64(ROOT_ID), &name0("ok"), &n]),
            )
            .0,
            "rename cible",
        );
        check(
            fx.call(
                op::RENAME2,
                ROOT_ID,
                &cat(&[&le64(ROOT_ID), &le32(0), &le32(0), &n, &name0("w")]),
            )
            .0,
            "rename2 source",
        );
    }
    // Rien de créé, rien de détruit.
    assert_eq!(fx.list(ROOT_ID, false, 4096), vec![".", "..", "ok"]);
    assert_eq!(fx.outside_snapshot(), before);
    // Noms sans NUL final, ou avec des octets en trop après le NUL.
    assert_eq!(fx.call(op::LOOKUP, ROOT_ID, b"ok").0, lx::EINVAL);
    assert_eq!(fx.call(op::LOOKUP, ROOT_ID, b"ok\0extra").0, lx::EINVAL);
    assert_eq!(fx.call(op::LOOKUP, ROOT_ID, &[]).0, lx::EINVAL);
    // Un nom de 255 octets passe, un de 256 non.
    let n255 = "n".repeat(255);
    assert!(fx.create(ROOT_ID, &n255, 0o644).is_ok());
    assert_eq!(
        fx.create(ROOT_ID, &"n".repeat(256), 0o644).err(),
        Some(lx::ENAMETOOLONG)
    );
}

// ---- évasion -------------------------------------------------------------------------------

#[test]
fn lien_cree_cote_mac_vers_l_exterieur_n_est_jamais_suivi() {
    let mut fx = mk(false);
    let abs_out = fx.outer.join("secret.txt");
    symlink(&abs_out, fx.share.join("abs_file")).unwrap();
    symlink(fx.outer.join("secretdir"), fx.share.join("abs_dir")).unwrap();
    symlink("../secret.txt", fx.share.join("rel_file")).unwrap();
    symlink("../secretdir", fx.share.join("rel_dir")).unwrap();
    symlink("/", fx.share.join("root")).unwrap();
    symlink("/Users", fx.share.join("users")).unwrap();
    symlink(".", fx.share.join("self")).unwrap();
    symlink("loop", fx.share.join("loop")).unwrap();
    let before = fx.outside_snapshot();
    for n in [
        "abs_file", "abs_dir", "rel_file", "rel_dir", "root", "users", "self", "loop",
    ] {
        let e = fx.lookup(ROOT_ID, n).unwrap();
        assert_eq!(e.mode & 0o170000, 0o120000, "{n} est présenté comme lien");
        // Ni ouverture, ni liste, ni troncature à travers le lien.
        assert_eq!(fx.open(e.id, 0), Err(lx::ELOOP), "open {n}");
        assert_eq!(fx.open(e.id, 1), Err(lx::ELOOP), "open w {n}");
        assert!(fx.opendir(e.id).is_err(), "opendir {n}");
        let (r, _) = fx.call(
            op::SETATTR,
            e.id,
            &setattr_body(FATTR_SIZE, 0, 0, 0, (0, 0, 0, 0)),
        );
        assert!(r != 0, "truncate {n}");
        // Rien « sous » le lien : le serveur ne suit jamais le lien pour une recherche.
        assert!(fx.lookup(e.id, "secret.txt").is_err(), "lookup sous {n}");
        assert!(fx.lookup(e.id, "inside.txt").is_err());
        assert!(fx.mkdir(e.id, "piege").is_err(), "mkdir sous {n}");
        assert!(fx.create(e.id, "piege", 0o644).is_err());
        // Le texte du lien est donné tel quel : c'est l'invité qui le suit, chez lui.
        let t = fx.readlink(e.id).unwrap();
        assert_eq!(
            t,
            fs::read_link(fx.share.join(n)).unwrap().to_str().unwrap()
        );
    }
    // chmod du lien : jamais de la cible.
    let e = fx.lookup(ROOT_ID, "abs_file").unwrap();
    let mode_before = fs::metadata(&abs_out).unwrap().mode();
    let _ = fx.call(
        op::SETATTR,
        e.id,
        &setattr_body(FATTR_MODE, 0, 0, 0o777, (0, 0, 0, 0)),
    );
    assert_eq!(fs::metadata(&abs_out).unwrap().mode(), mode_before);
    // Suppression du lien : le lien disparaît, jamais la cible.
    assert_eq!(fx.unlink(ROOT_ID, "abs_file"), 0);
    assert!(abs_out.exists());
    assert_eq!(fx.outside_snapshot(), before);
}

#[test]
fn lien_cree_par_l_invite_n_est_jamais_suivi() {
    let mut fx = mk(false);
    let before = fx.outside_snapshot();
    // Absolu vers le Mac, relatif vers le Mac, vers « / ».
    let targets = [
        fx.outer.to_str().unwrap().to_string(),
        fx.outer.join("secret.txt").to_str().unwrap().to_string(),
        "..".to_string(),
        "../secret.txt".to_string(),
        "../secretdir".to_string(),
        "/".to_string(),
        "/etc/passwd".to_string(),
        "/Users".to_string(),
    ];
    for (i, t) in targets.iter().enumerate() {
        let name = format!("l{i}");
        let e = fx.symlink(ROOT_ID, &name, t).unwrap();
        assert_eq!(fx.readlink(e.id).unwrap(), *t);
        assert_eq!(fx.open(e.id, 0), Err(lx::ELOOP));
        assert!(fx.opendir(e.id).is_err());
        assert!(fx.lookup(e.id, "secret.txt").is_err());
        assert!(fx.lookup(e.id, "inside.txt").is_err());
        assert!(fx.lookup(e.id, "etc").is_err());
        // Écrire « à travers » : création sous le lien, jamais hors du partage.
        assert!(fx.create(e.id, "intrus", 0o644).is_err());
    }
    assert!(!fx.outer.join("intrus").exists());
    assert!(!Path::new("/intrus").exists());
    assert_eq!(fx.outside_snapshot(), before);
    // Un lien dur d'un lien symbolique reste un lien symbolique (jamais sa cible).
    let l0 = fx.lookup(ROOT_ID, "l1").unwrap();
    let (e, b) = fx.call(op::LINK, ROOT_ID, &cat(&[&le64(l0.id), &name0("dur")]));
    assert_eq!(e, 0);
    assert_eq!(parse_entry(&b).mode & 0o170000, 0o120000);
    assert_eq!(fx.open(parse_entry(&b).id, 0), Err(lx::ELOOP));
    assert_eq!(fx.outside_snapshot(), before);
}

#[test]
fn dossier_remplace_par_un_lien_apres_la_recherche() {
    let mut fx = mk(false);
    fs::create_dir(fx.share.join("d")).unwrap();
    fs::write(fx.share.join("d/f"), "interieur").unwrap();
    let d = fx.lookup(ROOT_ID, "d").unwrap();
    let f = fx.lookup(d.id, "f").unwrap();
    let dh = fx.opendir(d.id).unwrap();
    // Le Mac remplace « d » par un lien vers un dossier extérieur contenant « f ».
    fs::write(fx.outer.join("secretdir/f"), SECRET).unwrap();
    fs::rename(fx.share.join("d"), fx.share.join("d.vrai")).unwrap();
    symlink(fx.outer.join("secretdir"), fx.share.join("d")).unwrap();
    // Plus rien d'accessible par les anciens numéros de nœud.
    assert!(fx.getattr(f.id).is_err());
    assert!(fx.open(f.id, 0).is_err());
    assert!(fx.getattr(d.id).is_err());
    assert!(fx.lookup(d.id, "f").is_err());
    assert!(fx.opendir(d.id).is_err());
    assert!(fx.create(d.id, "nouveau", 0o644).is_err());
    assert!(fx.unlink(d.id, "f") != 0);
    assert!(fx.mkdir(d.id, "x").is_err());
    assert!(!fx.outer.join("secretdir/nouveau").exists());
    assert!(fx.outer.join("secretdir/f").exists());
    // Une recherche à la racine ne montre que le lien.
    let l = fx.lookup(ROOT_ID, "d").unwrap();
    assert_eq!(l.mode & 0o170000, 0o120000);
    // La liste ouverte avant reste dans l'ancien dossier (par descripteur), jamais l'extérieur.
    let (e, b) = fx.call(op::READDIR, d.id, &rw_body(dh, 0, 4096, &[]));
    assert_eq!(e, 0);
    assert!(!String::from_utf8_lossy(&b).contains("inside.txt"));
}

#[test]
fn nom_de_noeud_remplace_par_un_lien_avant_l_ouverture() {
    let mut fx = mk(false);
    fs::write(fx.share.join("f"), "interieur").unwrap();
    let f = fx.lookup(ROOT_ID, "f").unwrap();
    fs::remove_file(fx.share.join("f")).unwrap();
    symlink(fx.outer.join("secret.txt"), fx.share.join("f")).unwrap();
    assert!(fx.open(f.id, 0).is_err());
    assert!(fx.getattr(f.id).is_err(), "identité différente : ESTALE");
    // Remplacé par un autre fichier ordinaire : identité différente aussi.
    fs::remove_file(fx.share.join("f")).unwrap();
    fs::write(fx.share.join("f"), "autre").unwrap();
    assert_eq!(fx.open(f.id, 0), Err(lx::ESTALE));
}

#[test]
fn chemins_relatifs_et_numeros_forges() {
    let mut fx = mk(false);
    fs::create_dir(fx.share.join("d")).unwrap();
    // « .. » et chemins ne passent que comme noms uniques : refusés.
    for n in ["..", "../secretdir", "d/../..", "/etc", "d/./f"] {
        assert!(fx.lookup(ROOT_ID, n).is_err(), "{n}");
        assert!(fx.lookup(2, n).is_err());
    }
    // Numéros de nœud forgés : jamais autre chose que ce que le serveur a donné.
    for id in [0u64, 2, 3, 99, u64::MAX, ROOT_ID + 1000] {
        assert!(fx.lookup(id, "x").is_err(), "nœud {id}");
        assert!(fx.getattr(id).is_err());
        assert!(fx.open(id, 0).is_err());
        assert!(fx.opendir(id).is_err());
        assert!(fx.mkdir(id, "m").is_err());
    }
    assert!(!fx.outer.join("m").exists());
}

#[test]
fn course_entre_renommage_et_lien() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    let mut fx = mk(false);
    fs::create_dir(fx.share.join("d")).unwrap();
    fs::create_dir(fx.share.join("d/sub")).unwrap();
    fs::write(fx.share.join("d/sub/f"), "interieur").unwrap();
    // Contenu extérieur au même chemin relatif.
    fs::create_dir_all(fx.outer.join("ext/sub")).unwrap();
    fs::write(fx.outer.join("ext/sub/f"), SECRET).unwrap();
    let d = fx.lookup(ROOT_ID, "d").unwrap();
    let sub = fx.lookup(d.id, "sub").unwrap();
    let f = fx.lookup(sub.id, "f").unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let (share, ext) = (fx.share.clone(), fx.outer.join("ext"));
    let flipper = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut n = 0u64;
            while !stop.load(Ordering::Relaxed) {
                // d <-> lien vers l'extérieur, en boucle.
                let _ = fs::rename(share.join("d"), share.join("d.vrai"));
                let _ = symlink(&ext, share.join("d"));
                std::thread::yield_now();
                let _ = fs::remove_file(share.join("d"));
                let _ = fs::rename(share.join("d.vrai"), share.join("d"));
                n += 1;
            }
            n
        })
    };
    let t0 = std::time::Instant::now();
    let mut rounds = 0u64;
    while t0.elapsed() < std::time::Duration::from_millis(1500) {
        rounds += 1;
        // Lecture à travers l'ancien nœud : jamais le secret.
        if let Ok(fh) = fx.open(f.id, 0) {
            let data = fx.read(fh, 0, 100).unwrap();
            assert!(
                !String::from_utf8_lossy(&data).contains("TOPSECRET"),
                "évasion !"
            );
            fx.release(fh);
        }
        if let Ok(e) = fx.lookup(sub.id, "f") {
            assert_eq!(e.mode & 0o170000, 0o100000);
        }
        let _ = fx.getattr(f.id);
        let _ = fx.getattr(sub.id);
        if let Ok(fh) = fx.opendir(sub.id) {
            let (_, b) = fx.call(op::READDIR, sub.id, &rw_body(fh, 0, 4096, &[]));
            assert!(!String::from_utf8_lossy(&b).contains("inside.txt"));
            fx.releasedir(sub.id, fh);
        }
        // Écritures à travers l'ancien nœud : rien ne doit apparaître à l'extérieur.
        let _ = fx.create(sub.id, "piege", 0o644);
        let _ = fx.mkdir(sub.id, "piegedir");
        let _ = fx.symlink(sub.id, "piegelnk", "/");
        let _ = fx.unlink(sub.id, "f2");
    }
    stop.store(true, Ordering::Relaxed);
    let flips = flipper.join().unwrap();
    assert!(
        rounds > 100 && flips > 10,
        "course trop courte : {rounds} / {flips}"
    );
    assert_eq!(
        fs::read(fx.outer.join("ext/sub/f")).unwrap(),
        SECRET.as_bytes()
    );
    for p in [
        "ext/sub/piege",
        "ext/sub/piegedir",
        "ext/sub/piegelnk",
        "ext/piege",
        "piege",
    ] {
        assert!(!fx.outer.join(p).exists(), "{p} créé hors du partage");
    }
    assert_eq!(
        fs::read(fx.outer.join("secret.txt")).unwrap(),
        SECRET.as_bytes()
    );
}

// ---- requêtes mal formées ------------------------------------------------------------------

#[test]
fn requetes_tronquees_ne_paniquent_jamais() {
    let mut fx = mk(false);
    fs::write(fx.share.join("a"), "x").unwrap();
    let (_, fh) = fx.create(ROOT_ID, "w", 0o644).unwrap();
    let reqs: Vec<(u32, Vec<u8>)> = vec![
        (op::LOOKUP, name0("a")),
        (op::GETATTR, vec![0; 16]),
        (op::OPEN, cat(&[&le32(0), &le32(0)])),
        (
            op::CREATE,
            cat(&[&le32(0o102), &le32(0o644), &le32(0), &le32(0), &name0("c")]),
        ),
        (op::MKDIR, cat(&[&le32(0o755), &le32(0), &name0("m")])),
        (op::RENAME, cat(&[&le64(1), &name0("a"), &name0("b")])),
        (
            op::RENAME2,
            cat(&[&le64(1), &le32(0), &le32(0), &name0("a"), &name0("b")]),
        ),
        (op::SYMLINK, cat(&[&name0("s"), &name0("t")])),
        (op::LINK, cat(&[&le64(1), &name0("h")])),
        (op::READDIR, rw_body(fh, 0, 100, &[])),
        (op::WRITE, rw_body(fh, 0, 3, b"abc")),
        (op::SETATTR, vec![0; 88]),
        (op::INIT, vec![0; 16]),
        (
            op::BATCH_FORGET,
            cat(&[&le32(2), &le32(0), &le64(5), &le64(1)]),
        ),
        (op::FORGET, le64(3)),
    ];
    for (opc, body) in reqs {
        let full = raw_request(opc, 7, ROOT_ID, &body);
        for cut in 0..=full.len() {
            let mut r = full[..cut].to_vec();
            // En-tête qui annonce la longueur tronquée (cas honnête) ou la longueur d'origine (menteur).
            let _ = fx.srv.handle(&r, 65536);
            if cut >= 4 {
                r[0..4].copy_from_slice(&(cut as u32).to_le_bytes());
            }
            let _ = fx.srv.handle(&r, 65536);
        }
    }
}

#[test]
fn fuzz_requetes_aleatoires_et_mutees() {
    // Générateur xorshift déterministe : reproductible, sans dépendance.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }
    let mut fx = mk(false);
    fs::write(fx.share.join("a"), "contenu").unwrap();
    fs::create_dir(fx.share.join("d")).unwrap();
    symlink(fx.outer.join("secret.txt"), fx.share.join("lnk")).unwrap();
    symlink("/", fx.share.join("lnk2")).unwrap();
    let a = fx.lookup(ROOT_ID, "a").unwrap();
    let d = fx.lookup(ROOT_ID, "d").unwrap();
    let l = fx.lookup(ROOT_ID, "lnk").unwrap();
    let (_, fh) = fx.create(ROOT_ID, "w", 0o644).unwrap();
    let dh = fx.opendir(d.id).unwrap();
    let before = fx.outside_snapshot();
    let ids = [ROOT_ID, a.id, d.id, l.id, 0, 2, 77, u64::MAX];
    let fhs = [fh, dh, 0, 1, 2, 99, u64::MAX];
    let names: Vec<Vec<u8>> = {
        let mut v = hostile_names();
        v.extend([
            b"a".to_vec(),
            b"d".to_vec(),
            b"lnk".to_vec(),
            b"zz".to_vec(),
        ]);
        v
    };
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let codes = [
        1u32, 3, 4, 5, 6, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 20, 25, 27, 28, 29, 30, 34, 35,
        42, 44, 45, 2, 36, 38, 26, 0, 7, 100,
    ];
    for i in 0..30_000u64 {
        let opc = codes[rng.below(codes.len())];
        let node = ids[rng.below(ids.len())];
        let mut body = Vec::new();
        match rng.below(3) {
            // Corps aléatoire pur.
            0 => {
                for _ in 0..rng.below(160) {
                    body.push(rng.next() as u8);
                }
            }
            // Champs plausibles : nœuds, poignées, noms.
            1 => {
                for _ in 0..rng.below(6) {
                    match rng.below(4) {
                        0 => body.extend(le64(ids[rng.below(ids.len())])),
                        1 => body.extend(le64(fhs[rng.below(fhs.len())])),
                        2 => body.extend(le32(rng.next() as u32)),
                        _ => {
                            let n = &names[rng.below(names.len())];
                            body.extend(n);
                            if rng.below(4) != 0 {
                                body.push(0);
                            }
                        }
                    }
                }
            }
            // Requête valide mutée.
            _ => {
                body = match opc {
                    1 | 10 | 11 => name0("a"),
                    9 => cat(&[&le32(0o755), &le32(0), &name0("fz")]),
                    16 => rw_body(fh, 0, 4, b"abcd"),
                    _ => vec![0; 40],
                };
                for _ in 0..rng.below(4) {
                    if !body.is_empty() {
                        let p = rng.below(body.len());
                        body[p] = rng.next() as u8;
                    }
                }
            }
        }
        // INIT / DESTROY seulement de temps en temps (ils réinitialisent tout).
        if (opc == 26 || opc == 38) && i % 50 != 0 {
            continue;
        }
        let mut req = raw_request(opc, i, node, &body);
        if rng.below(8) == 0 {
            // En-tête mensonger sur la longueur.
            let l = rng.next() as u32;
            req[0..4].copy_from_slice(&l.to_le_bytes());
        }
        let room = [0usize, 15, 16, 17, 100, 4096, 1 << 20][rng.below(7)];
        if let Some(r) = fx.srv.handle(&req, room) {
            assert!(r.len() <= room.max(16));
            assert_eq!(
                r.len() as u32,
                u32::from_le_bytes(r[0..4].try_into().unwrap())
            );
        }
        if opc == 26 || opc == 38 {
            // Après INIT/DESTROY, ré-initialise proprement pour la suite.
            let mut b = Vec::new();
            for v in [7u32, 38, 0, 0] {
                put32(&mut b, v);
            }
            fx.srv.handle(&raw_request(26, 1, 0, &b), 4096).unwrap();
        }
    }
    // Les créations éventuelles sont restées dans le partage ; l'extérieur est intact.
    assert_eq!(fx.outside_snapshot(), before);
    assert!(!Path::new("/intrus").exists());
}

// ---- traductions ---------------------------------------------------------------------------

#[test]
fn errno_macos_vers_linux() {
    assert_eq!(libc::ENOTEMPTY, 66);
    assert_eq!(errno_to_linux(libc::ENOTEMPTY), 39);
    assert_eq!(errno_to_linux(libc::ELOOP), 40);
    assert_eq!(errno_to_linux(libc::ENAMETOOLONG), 36);
    assert_eq!(errno_to_linux(libc::ENOSYS), 38);
    assert_eq!(errno_to_linux(libc::ESTALE), 116);
    assert_eq!(errno_to_linux(libc::EAGAIN), 11);
    assert_eq!(errno_to_linux(libc::EDEADLK), 35);
    assert_eq!(errno_to_linux(libc::ENOATTR), 61);
    assert_eq!(errno_to_linux(libc::ENOTSUP), 95);
    assert_eq!(errno_to_linux(libc::EDQUOT), 122);
    assert_eq!(errno_to_linux(libc::ENOENT), 2);
    assert_eq!(errno_to_linux(libc::EEXIST), 17);
    assert_eq!(errno_to_linux(libc::ENOSPC), 28);
    assert_eq!(errno_to_linux(libc::EROFS), 30);
    assert_eq!(errno_to_linux(libc::EFTYPE), 22);
    assert_eq!(errno_to_linux(12345), lx::EIO);
}

#[test]
fn indicateurs_open_linux_vers_macos() {
    // Linux AArch64 : O_APPEND 0o2000, O_DIRECT 0o200000, O_LARGEFILE 0o400000, O_NOATIME 0o1000000.
    let f = open_flags_from_linux(0o2 | 0o2000 | 0o200000 | 0o400000 | 0o1000000).unwrap();
    assert_eq!(f & libc::O_ACCMODE, libc::O_RDWR);
    assert_eq!(f & libc::O_APPEND, 0, "O_APPEND retiré");
    assert_ne!(f & libc::O_NOFOLLOW, 0);
    assert_ne!(f & libc::O_NONBLOCK, 0);
    assert_ne!(f & libc::O_CLOEXEC, 0);
    assert_eq!(f & libc::O_TRUNC, 0);
    let f = open_flags_from_linux(0o1 | 0o1000).unwrap();
    assert_eq!(f & libc::O_ACCMODE, libc::O_WRONLY);
    assert_ne!(f & libc::O_TRUNC, 0);
    let f = open_flags_from_linux(0o4010000).unwrap();
    assert_ne!(f & libc::O_SYNC, 0);
    let f = open_flags_from_linux(0o10000).unwrap();
    assert_ne!(f & libc::O_DSYNC, 0);
    assert_eq!(open_flags_from_linux(3), Err(lx::EINVAL));
}

#[test]
fn validation_des_noms() {
    for ok in ["a", "a b", "é", ".caché", "...", "a..b", "x.txt"] {
        assert!(valid_name(ok.as_bytes()).is_ok(), "{ok}");
    }
    for bad in ["", ".", "..", "a/b", "/", "a\0b"] {
        assert!(valid_name(bad.as_bytes()).is_err(), "{bad:?}");
    }
    assert_eq!(valid_name(&[b'a'; 256]).err(), Some(lx::ENAMETOOLONG));
    assert!(valid_name(&[b'a'; 255]).is_ok());
}

#[test]
fn racine_inexistante_ou_fichier_refuses() {
    assert!(FuseServer::new(Path::new("/chemin/qui/n/existe/pas"), FsConfig::default()).is_err());
    let td = tempfile::tempdir().unwrap();
    let f = td.path().join("f");
    fs::write(&f, "x").unwrap();
    assert!(FuseServer::new(&f, FsConfig::default()).is_err());
}

#[test]
fn etat_sauvegarde_et_restaure_les_noeuds_et_les_poignees() {
    use crate::snap::{SnapReader, SnapWriter};
    let mut fx = mk(false);
    let d = fx.mkdir(ROOT_ID, "d").unwrap();
    let (f, fh) = fx.create(d.id, "f", 0o644).unwrap();
    fx.write(fh, 0, b"avant").unwrap();
    let dh = fx.opendir(d.id).unwrap();
    let mut w = SnapWriter::new();
    fx.srv.save_state(&mut w);
    let bytes = w.into_bytes();
    // Nouveau serveur (autre processus) sur le même dossier : état rechargé.
    let mut other = FuseServer::new(&fx.share, FsConfig::default()).unwrap();
    other.load_state(&mut SnapReader::new(&bytes)).unwrap();
    assert_eq!(other.node_count(), fx.srv.node_count());
    assert_eq!(other.handle_count(), 2);
    fx.srv = other;
    assert_eq!(fx.getattr(f.id).unwrap().3, 5);
    assert_eq!(fx.read(fh, 0, 10).unwrap(), b"avant");
    fx.write(fh, 5, b"+apres").unwrap();
    assert_eq!(fs::read(fx.share.join("d/f")).unwrap(), b"avant+apres");
    let (e, b) = fx.call(op::READDIR, d.id, &rw_body(dh, 0, 4096, &[]));
    assert_eq!(e, 0);
    assert!(String::from_utf8_lossy(&b).contains('f'));
    // Les nouveaux numéros ne recouvrent pas les anciens.
    let g = fx.mkdir(d.id, "g").unwrap();
    assert!(g.id > f.id);
    // État tronqué : erreur, pas de panique.
    for cut in 0..bytes.len() {
        let mut s = FuseServer::new(&fx.share, FsConfig::default()).unwrap();
        let _ = s.load_state(&mut SnapReader::new(&bytes[..cut]));
    }
}
