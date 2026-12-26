//! Essais du protocole de bout en bout : serveur et client de test reliés par une paire de sockets.

use std::fs;
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::Duration;

use fv_smbd::client::{fid_of, Client, RELATED};
use fv_smbd::crypto::SignAlg;
use fv_smbd::proto::cmd;
use fv_smbd::status::{self, Status};
use fv_smbd::wire::{string_to_utf16le, Rd, Wr};
use fv_smbd::{Config, Server, ShareCfg};

const PW: &str = "Abcdef0123456789ghijklmn";
const USER: &str = "testeur";
const READ: u32 = 0x0012_0089;
const RW: u32 = 0xC000_0000;

struct Env {
    _dir: tempfile::TempDir,
    share: PathBuf,
    transfer: PathBuf,
    outside: PathBuf,
    c: Client<UnixStream>,
    srv: Option<JoinHandle<()>>,
}

impl Env {
    fn new() -> Self {
        Self::with(false, &[0x0311], &[2, 1])
    }

    fn with(gmac: bool, dialects: &[u16], algs: &[u16]) -> Self {
        Self::with_listed(gmac, dialects, algs, fv_smbd::server::MAX_LISTED)
    }

    fn with_listed(gmac: bool, dialects: &[u16], algs: &[u16], max_listed: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        // Les dossiers sont canoniques (sous /private sur macOS) pour comparer des chemins.
        let root = fs::canonicalize(dir.path()).unwrap();
        let share = root.join("partage");
        let transfer = root.join("transfert");
        let outside = root.join("dehors");
        for d in [&share, &transfer, &outside] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(root.join("pw"), PW).unwrap();
        let cfg = Config {
            user: USER.into(),
            password_file: root.join("pw"),
            shares: vec![
                ShareCfg {
                    name: "Mac".into(),
                    path: share.clone(),
                    read_only: false,
                    hidden: false,
                },
                ShareCfg {
                    name: "FerrovisorTransfer".into(),
                    path: transfer.clone(),
                    read_only: true,
                    hidden: true,
                },
            ],
            protected: vec![share.join("secret")],
            log_dir: None,
        };
        let (a, b) = UnixStream::pair().unwrap();
        a.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut server = Server::new(cfg, PW.to_string());
        server.set_prefer_gmac(gmac);
        server.set_max_listed(max_listed);
        server.set_config_path(root.join("conf.json"));
        let srv = std::thread::spawn(move || {
            let mut rd = &b;
            let mut wr = &b;
            let fd = std::os::fd::AsRawFd::as_raw_fd(&b);
            let _ = server.serve_watching(&mut rd, &mut wr, |_| {}, |_| Some(fd));
        });
        let mut c = Client::new(a);
        let r = c.negotiate(dialects, algs);
        assert_eq!(r.status, 0, "NEGOTIATE");
        Self {
            _dir: dir,
            share,
            transfer,
            outside,
            c,
            srv: Some(srv),
        }
    }

    fn login(&mut self) {
        assert_eq!(self.c.login(USER, PW, true, false), 0, "LOGIN");
        let r = self.c.tree_connect("\\\\10.0.2.4\\Mac");
        assert_eq!(r.status, 0, "TREE_CONNECT");
    }

    fn finish(mut self) {
        drop(self.c);
        self.srv
            .take()
            .unwrap()
            .join()
            .expect("le serveur a paniqué");
    }
}

fn names(body: &[u8], class: u8) -> Vec<String> {
    let data_len = u32::from_le_bytes(body[4..8].try_into().unwrap()) as usize;
    let data = &body[8..8 + data_len];
    let mut out = Vec::new();
    let mut off = 0usize;
    loop {
        let e = &data[off..];
        let next = u32::from_le_bytes(e[0..4].try_into().unwrap()) as usize;
        let (len_at, name_at) = match class {
            12 => (8, 12),
            37 => (60, 104),
            38 => (60, 80),
            3 => (60, 94),
            2 => (60, 68),
            1 => (60, 64),
            _ => (60, 88),
        };
        let nlen = u32::from_le_bytes(e[len_at..len_at + 4].try_into().unwrap()) as usize;
        let n = fv_smbd::wire::utf16le_to_string(&e[name_at..name_at + nlen]).unwrap();
        out.push(n);
        if next == 0 {
            break;
        }
        off += next;
    }
    out
}

fn list(
    c: &mut Client<UnixStream>,
    dir: &str,
    class: u8,
    pattern: &str,
) -> Result<Vec<String>, Status> {
    let r = c.create(dir, READ, 1, 0x1);
    if r.status != 0 {
        return Err(r.status);
    }
    let fid = fid_of(&r.body, 64);
    let q = c.query_directory(fid, class, 0, pattern, 65536);
    let res = if q.status == 0 {
        let mut v = names(&q.body, class);
        v.retain(|n| n != "." && n != "..");
        Ok(v)
    } else {
        Err(q.status)
    };
    c.close(fid);
    res
}

fn put(c: &mut Client<UnixStream>, name: &str, data: &[u8]) -> Status {
    let r = c.create(name, RW, 5, 0x40);
    if r.status != 0 {
        return r.status;
    }
    let fid = fid_of(&r.body, 64);
    let mut st = 0;
    for (i, chunk) in data.chunks(1 << 20).enumerate() {
        let w = c.write(fid, (i as u64) << 20, chunk);
        if w.status != 0 {
            st = w.status;
            break;
        }
    }
    c.close(fid);
    st
}

fn get(c: &mut Client<UnixStream>, name: &str) -> Result<Vec<u8>, Status> {
    let fid = c.open_ro(name)?;
    let mut out = Vec::new();
    loop {
        let r = c.read(fid, out.len() as u64, 1 << 20);
        if r.status == status::END_OF_FILE {
            break;
        }
        if r.status != 0 {
            c.close(fid);
            return Err(r.status);
        }
        let n = u32::from_le_bytes(r.body[4..8].try_into().unwrap()) as usize;
        out.extend_from_slice(&r.body[16..16 + n]);
    }
    c.close(fid);
    Ok(out)
}

// ---- négociation et authentification -------------------------------------------------------------

#[test]
fn negociation_et_session_pour_chaque_dialecte() {
    for (gmac, dialects, algs, want_alg) in [
        (false, vec![0x0311u16], vec![2u16, 1], SignAlg::AesCmac),
        (true, vec![0x0311], vec![2, 1], SignAlg::AesGmac),
        (true, vec![0x0311], vec![1], SignAlg::AesCmac),
        (false, vec![0x0302, 0x0300], vec![], SignAlg::AesCmac),
        (false, vec![0x0300], vec![], SignAlg::AesCmac),
        (
            false,
            vec![0x0202, 0x0210, 0x0311, 0x0302],
            vec![1],
            SignAlg::AesCmac,
        ),
    ] {
        let mut e = Env::with(gmac, &dialects, &algs);
        assert_eq!(e.c.alg, want_alg, "{dialects:x?} {algs:?}");
        e.login();
        // Une commande signée aboutit : l'arbre est connecté et la racine s'ouvre.
        assert_eq!(list(&mut e.c, "", 37, "*").unwrap().len(), 0);
        e.finish();
    }
}

#[test]
fn dialecte_trop_ancien_refuse() {
    // Négociation 2.x seulement : refusée.
    let (a, b) = UnixStream::pair().unwrap();
    a.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let d = tempfile::tempdir().unwrap();
    fs::write(d.path().join("pw"), PW).unwrap();
    let cfg = Config {
        user: USER.into(),
        password_file: d.path().join("pw"),
        shares: vec![ShareCfg {
            name: "Mac".into(),
            path: d.path().to_path_buf(),
            read_only: false,
            hidden: false,
        }],
        protected: Vec::new(),
        log_dir: None,
    };
    let mut server = Server::new(cfg, PW.into());
    let h = std::thread::spawn(move || {
        let mut rd = &b;
        let mut wr = &b;
        let _ = server.serve(&mut rd, &mut wr, |_| {});
    });
    let mut c = Client::new(a);
    let r = c.negotiate(&[0x0202, 0x0210], &[]);
    assert_eq!(r.status, status::NOT_SUPPORTED);
    drop(c);
    h.join().unwrap();
}

#[test]
fn mauvais_mot_de_passe_utilisateur_inconnu_anonyme() {
    let mut e = Env::new();
    assert_eq!(
        e.c.login(USER, "pas-le-bon", true, false),
        status::LOGON_FAILURE
    );
    e.finish();
    let mut e = Env::new();
    assert_eq!(e.c.login("autre", PW, true, false), status::LOGON_FAILURE);
    e.finish();
    let mut e = Env::new();
    assert_eq!(e.c.login("", "", true, false), status::LOGON_FAILURE);
    e.finish();
    // Preuve NTLM altérée.
    let mut e = Env::new();
    assert_eq!(e.c.login(USER, PW, true, true), status::LOGON_FAILURE);
    e.finish();
}

#[test]
fn trois_echecs_coupent_la_connexion() {
    let mut e = Env::new();
    for _ in 0..3 {
        assert_eq!(e.c.login(USER, "faux", false, false), status::LOGON_FAILURE);
        e.c.session_id = 0;
    }
    // La connexion est fermée par le serveur.
    let m = e.c.build(cmd::ECHO, &[4, 0, 0, 0], 0);
    let _ = e.c.send_frame(&m);
    assert!(e.c.recv_frame().is_err());
    e.finish();
}

#[test]
fn commande_sans_session_ou_non_signee_refusee() {
    let mut e = Env::new();
    // Sans session : refusé.
    let r = e.c.tree_connect("\\\\x\\Mac");
    assert_eq!(r.status, status::USER_SESSION_DELETED);
    e.login();
    // Non signée : refusée (ACCESS_DENIED).
    e.c.sign = false;
    let r = e.c.create("", READ, 1, 1);
    assert_eq!(r.status, status::ACCESS_DENIED);
    // Signature fausse : refusée.
    e.c.sign = true;
    e.c.corrupt_signature = true;
    let r = e.c.create("", READ, 1, 1);
    assert_eq!(r.status, status::ACCESS_DENIED);
    e.c.corrupt_signature = false;
    // Et la bonne passe toujours.
    let r = e.c.create("", READ, 1, 1);
    assert_eq!(r.status, 0);
    e.finish();
}

// ---- fichiers --------------------------------------------------------------------------------------

#[test]
fn ecriture_lecture_gros_fichier() {
    let mut e = Env::new();
    e.login();
    let mut data = vec![0u8; 5 * (1 << 20) + 123];
    let mut x: u64 = 0x1234_5678_9abc_def0;
    for b in data.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = x as u8;
    }
    assert_eq!(put(&mut e.c, "gros.bin", &data), 0);
    assert_eq!(fs::read(e.share.join("gros.bin")).unwrap(), data);
    assert_eq!(get(&mut e.c, "gros.bin").unwrap(), data);
    // Lecture au-delà de la fin.
    let fid = e.c.open_ro("gros.bin").unwrap();
    assert_eq!(
        e.c.read(fid, data.len() as u64, 10).status,
        status::END_OF_FILE
    );
    // Tronquée à la fin du fichier.
    let r = e.c.read(fid, data.len() as u64 - 5, 100);
    assert_eq!(r.status, 0);
    assert_eq!(u32::from_le_bytes(r.body[4..8].try_into().unwrap()), 5);
    // Trop grande.
    assert_eq!(
        e.c.read(fid, 0, (1 << 20) + 1).status,
        status::INVALID_PARAMETER
    );
    e.c.close(fid);
    e.finish();
}

/// Mesure du débit (à lancer à la main : `cargo test --release -p fv-smbd --test protocol -- --ignored
/// --nocapture debit`). Écriture et lecture de 512 Mio, en série (un seul message en vol), puis
/// débit brut de la signature seule.
#[test]
#[ignore]
fn debit_ecriture_lecture_et_signature() {
    use std::time::Instant;
    for gmac in [false, true] {
        let mut e = Env::with(gmac, &[0x0311], &[2, 1]);
        e.login();
        let data = vec![0x5au8; 1 << 20];
        let n = 512u64;
        let r = e.c.create("debit.bin", RW, 5, 0x40);
        let fid = fid_of(&r.body, 64);
        let t = Instant::now();
        for i in 0..n {
            assert_eq!(e.c.write(fid, i << 20, &data).status, 0);
        }
        let w = t.elapsed().as_secs_f64();
        let t = Instant::now();
        for i in 0..n {
            assert_eq!(e.c.read(fid, i << 20, 1 << 20).status, 0);
        }
        let r = t.elapsed().as_secs_f64();
        e.c.close(fid);
        println!(
            "signature {} : écriture {:.0} Mo/s, lecture {:.0} Mo/s",
            if gmac { "GMAC" } else { "CMAC" },
            n as f64 / w,
            n as f64 / r
        );
        e.finish();
    }
    let key = [7u8; 16];
    let mut m = vec![0u8; (1 << 20) + 64];
    {
        use aes::cipher::{BlockEncrypt, KeyInit};
        let c = aes::Aes128::new((&key).into());
        let t = Instant::now();
        let mut st = aes::Block::default();
        for _ in 0..256 {
            for b in m.chunks_exact(16) {
                for i in 0..16 {
                    st[i] ^= b[i];
                }
                c.encrypt_block(&mut st);
            }
        }
        std::hint::black_box(st);
        println!(
            "CBC-MAC maison : {:.0} Mo/s",
            256.0 / t.elapsed().as_secs_f64()
        );
    }
    for alg in [SignAlg::AesCmac, SignAlg::AesGmac] {
        let t = Instant::now();
        for i in 0..256u64 {
            m[0] = i as u8;
            std::hint::black_box(fv_smbd::crypto::sign_message(
                alg, &key, &m, i, false, false,
            ));
        }
        println!(
            "{alg:?} seul : {:.0} Mo/s",
            256.0 / t.elapsed().as_secs_f64()
        );
    }
}

#[test]
fn creation_dispositions_renommage_suppression() {
    let mut e = Env::new();
    e.login();
    // CREATE d'un fichier existant : collision.
    assert_eq!(put(&mut e.c, "a.txt", b"un"), 0);
    assert_eq!(
        e.c.create("a.txt", RW, 2, 0x40).status,
        status::OBJECT_NAME_COLLISION
    );
    // OPEN d'un absent.
    assert_eq!(
        e.c.create("absent", READ, 1, 0x40).status,
        status::OBJECT_NAME_NOT_FOUND
    );
    // Chemin dont le dossier manque.
    assert_eq!(
        e.c.create("rien\\x", RW, 2, 0x40).status,
        status::OBJECT_PATH_NOT_FOUND
    );
    // Dossier puis fichier dedans.
    let r = e.c.create("dos", RW, 2, 0x1);
    assert_eq!(r.status, 0);
    e.c.close(fid_of(&r.body, 64));
    assert_eq!(put(&mut e.c, "dos\\b.txt", b"deux"), 0);
    assert_eq!(list(&mut e.c, "", 37, "*").unwrap(), ["a.txt", "dos"]);
    // Renommage d'un fichier ouvert, puis écrasement refusé sans le drapeau.
    let r = e.c.create("a.txt", 0x0013_01FF, 1, 0x40);
    let fid = fid_of(&r.body, 64);
    assert_eq!(
        e.c.rename(fid, "dos\\b.txt", false).status,
        status::OBJECT_NAME_COLLISION
    );
    assert_eq!(e.c.rename(fid, "dos\\c.txt", false).status, 0);
    assert!(e.share.join("dos/c.txt").exists());
    assert!(!e.share.join("a.txt").exists());
    // L'ouverture suit son fichier : suppression à la fermeture.
    assert_eq!(e.c.set_delete(fid).status, 0);
    e.c.close(fid);
    assert!(!e.share.join("dos/c.txt").exists());
    // Un dossier non vide ne se supprime pas.
    let r = e.c.create("dos", 0x0013_01FF, 1, 0x1);
    let d = fid_of(&r.body, 64);
    assert_eq!(e.c.set_delete(d).status, status::DIRECTORY_NOT_EMPTY);
    e.c.close(d);
    // Vide (b.txt supprimé à la main), il se supprime.
    fs::remove_file(e.share.join("dos/b.txt")).unwrap();
    let r = e.c.create("dos", 0x0013_01FF, 1, 0x1);
    let d = fid_of(&r.body, 64);
    assert_eq!(e.c.set_delete(d).status, 0);
    e.c.close(d);
    assert!(!e.share.join("dos").exists());
    // Écrasement (OVERWRITE_IF) d'un fichier existant.
    assert_eq!(put(&mut e.c, "x", b"123456"), 0);
    assert_eq!(put(&mut e.c, "x", b"ab"), 0);
    assert_eq!(fs::read(e.share.join("x")).unwrap(), b"ab");
    e.finish();
}

#[test]
fn listes_toutes_les_classes_et_motifs() {
    let mut e = Env::new();
    e.login();
    for n in ["alpha.txt", "Beta.TXT", "gamma.md"] {
        fs::write(e.share.join(n), b"x").unwrap();
    }
    fs::create_dir(e.share.join("sous")).unwrap();
    for class in [1u8, 2, 3, 12, 37, 38, 60] {
        let v = list(&mut e.c, "", class, "*").unwrap();
        assert_eq!(
            v,
            ["Beta.TXT", "alpha.txt", "gamma.md", "sous"],
            "classe {class}"
        );
    }
    assert_eq!(
        list(&mut e.c, "", 37, "*.txt").unwrap(),
        ["Beta.TXT", "alpha.txt"]
    );
    assert_eq!(list(&mut e.c, "", 37, "GAMMA.MD").unwrap(), ["gamma.md"]);
    assert_eq!(
        list(&mut e.c, "", 37, "rien*").err(),
        Some(status::NO_SUCH_FILE)
    );
    // Reprise : la seconde requête rend NO_MORE_FILES.
    let r = e.c.create("", READ, 1, 1);
    let fid = fid_of(&r.body, 64);
    assert_eq!(e.c.query_directory(fid, 37, 0, "*", 65536).status, 0);
    assert_eq!(
        e.c.query_directory(fid, 37, 0, "*", 65536).status,
        status::NO_MORE_FILES
    );
    // RESTART_SCANS recommence ; RETURN_SINGLE_ENTRY donne une entrée.
    let q = e.c.query_directory(fid, 37, 0x01 | 0x02, "*", 65536);
    assert_eq!(q.status, 0);
    assert_eq!(names(&q.body, 37).len(), 1);
    // Petit tampon : INFO_LENGTH_MISMATCH.
    assert_eq!(
        e.c.query_directory(fid, 37, 0x01, "*", 50).status,
        status::INFO_LENGTH_MISMATCH
    );
    // Classe inconnue.
    assert_eq!(
        e.c.query_directory(fid, 99, 0, "*", 4096).status,
        status::INVALID_INFO_CLASS
    );
    e.c.close(fid);
    // Nombreux fichiers : plusieurs requêtes.
    for i in 0..300 {
        fs::write(e.share.join(format!("f{i:04}")), b"").unwrap();
    }
    let r = e.c.create("", READ, 1, 1);
    let fid = fid_of(&r.body, 64);
    let mut total = 0;
    let mut first = true;
    loop {
        let q =
            e.c.query_directory(fid, 37, if first { 1 } else { 0 }, "f0*", 4096);
        first = false;
        if q.status != 0 {
            assert_eq!(q.status, status::NO_MORE_FILES);
            break;
        }
        total += names(&q.body, 37).len();
    }
    assert_eq!(total, 300);
    e.c.close(fid);
    e.finish();
}

#[test]
fn informations_fichier_et_systeme_de_fichiers() {
    let mut e = Env::new();
    e.login();
    fs::write(e.share.join("i.txt"), b"0123456789").unwrap();
    let fid = e.c.open_ro("i.txt").unwrap();
    for (class, min) in [
        (4u8, 40usize),
        (5, 24),
        (6, 8),
        (7, 4),
        (8, 4),
        (14, 8),
        (16, 4),
        (17, 4),
        (34, 56),
        (35, 8),
        (59, 24),
        (18, 100),
        (9, 4),
        (22, 0),
    ] {
        let r = e.c.query_info(fid, 1, class, 4096, 0);
        assert_eq!(r.status, 0, "classe fichier {class}");
        let n = u32::from_le_bytes(r.body[4..8].try_into().unwrap()) as usize;
        assert!(n >= min, "classe {class}: {n} < {min}");
    }
    // Taille de fin de fichier dans FileStandardInformation.
    let r = e.c.query_info(fid, 1, 5, 4096, 0);
    assert_eq!(u64::from_le_bytes(r.body[16..24].try_into().unwrap()), 10);
    // Nom complet.
    let r = e.c.query_info(fid, 1, 9, 4096, 0);
    let len = u32::from_le_bytes(r.body[8..12].try_into().unwrap()) as usize;
    assert_eq!(
        fv_smbd::wire::utf16le_to_string(&r.body[12..12 + len]).unwrap(),
        "\\i.txt"
    );
    // Tampon trop petit : taille fixe -> INFO_LENGTH_MISMATCH ; variable -> BUFFER_OVERFLOW.
    assert_eq!(
        e.c.query_info(fid, 1, 5, 8, 0).status,
        status::INFO_LENGTH_MISMATCH
    );
    assert_eq!(
        e.c.query_info(fid, 1, 9, 6, 0).status,
        status::BUFFER_OVERFLOW
    );
    assert_eq!(
        e.c.query_info(fid, 1, 200, 4096, 0).status,
        status::INVALID_INFO_CLASS
    );
    for class in [1u8, 3, 4, 5, 7, 11] {
        let r = e.c.query_info(fid, 2, class, 4096, 0);
        assert_eq!(r.status, 0, "classe système de fichiers {class}");
    }
    // Descripteur de sécurité minimal.
    let r = e.c.query_info(fid, 3, 0, 4096, 0x7);
    assert_eq!(r.status, 0);
    let r = e.c.query_info(fid, 3, 0, 8, 0x7);
    assert_eq!(r.status, status::BUFFER_TOO_SMALL);
    // Dates : SET_INFO FileBasicInformation.
    let r = e.c.create("i.txt", 0x0013_01FF, 1, 0x40);
    let wfid = fid_of(&r.body, 64);
    let mut d = Wr::new();
    let ft = (1_600_000_000u64 + 11_644_473_600) * 10_000_000;
    d.u64(0).u64(ft).u64(ft).u64(0).u32(0).u32(0);
    assert_eq!(e.c.set_info(wfid, 1, 4, &d.0).status, 0);
    let mt = fs::metadata(e.share.join("i.txt")).unwrap();
    use std::os::unix::fs::MetadataExt;
    assert_eq!(mt.mtime(), 1_600_000_000);
    // Attribut lecture seule.
    let mut d = Wr::new();
    d.u64(0).u64(0).u64(0).u64(0).u32(1).u32(0);
    assert_eq!(e.c.set_info(wfid, 1, 4, &d.0).status, 0);
    assert_eq!(mt.mode() & 0o200, 0o200);
    assert_eq!(
        fs::metadata(e.share.join("i.txt")).unwrap().mode() & 0o222,
        0
    );
    // Taille de fin de fichier.
    let mut d = Wr::new();
    d.u64(3);
    let mut d2 = Wr::new();
    d2.u32(0);
    e.c.set_info(wfid, 1, 4, &{
        let mut x = Wr::new();
        x.u64(0).u64(0).u64(0).u64(0).u32(0x80).u32(0);
        x.0
    });
    assert_eq!(e.c.set_info(wfid, 1, 20, &d.0).status, 0);
    assert_eq!(fs::metadata(e.share.join("i.txt")).unwrap().len(), 3);
    e.c.close(wfid);
    e.c.close(fid);
    e.finish();
}

#[test]
fn partage_en_lecture_seule() {
    let mut e = Env::new();
    fs::write(e.transfer.join("t.txt"), b"transfert").unwrap();
    assert_eq!(e.c.login(USER, PW, true, false), 0);
    assert_eq!(
        e.c.tree_connect("\\\\10.0.2.4\\FerrovisorTransfer").status,
        0
    );
    assert_eq!(get(&mut e.c, "t.txt").unwrap(), b"transfert");
    assert_eq!(put(&mut e.c, "n.txt", b"x"), status::ACCESS_DENIED);
    assert_eq!(
        e.c.create("t.txt", RW, 1, 0x40).status,
        status::ACCESS_DENIED
    );
    assert_eq!(
        e.c.create("t.txt", 0x2, 1, 0x40).status,
        status::ACCESS_DENIED
    );
    assert_eq!(e.c.create("d", RW, 2, 0x1).status, status::ACCESS_DENIED);
    assert_eq!(
        e.c.create("t.txt", READ | 0x10000, 1, 0x40 | 0x1000).status,
        status::ACCESS_DENIED
    );
    // Une ouverture en lecture avec DELETE puis disposition : refusée.
    let r = e.c.create("t.txt", READ | 0x10000, 1, 0x40);
    if r.status == 0 {
        let f = fid_of(&r.body, 64);
        assert_eq!(e.c.set_delete(f).status, status::ACCESS_DENIED);
        assert_eq!(e.c.rename(f, "u.txt", false).status, status::ACCESS_DENIED);
        e.c.close(f);
    }
    assert!(e.transfer.join("t.txt").exists());
    // Le partage caché n'est pas listé mais reste joignable.
    assert_eq!(list(&mut e.c, "", 37, "*").unwrap(), ["t.txt"]);
    // Un partage inexistant.
    assert_eq!(
        e.c.tree_connect("\\\\10.0.2.4\\Inconnu").status,
        status::BAD_NETWORK_NAME
    );
    e.finish();
}

// ---- sécurité : rien ne sort du dossier partagé --------------------------------------------------------

/// Un dossier ajouté, changé ou retiré pendant que la connexion reste ouverte.
#[test]
fn partages_relus_a_chaque_montage() {
    let mut e = Env::new();
    e.login();
    fs::write(e.outside.join("d.txt"), "x").unwrap();
    let root = e.share.parent().unwrap().to_path_buf();
    let save = |shares: &[(&str, &PathBuf, bool)]| {
        let shares = shares.iter().map(|(n, p, ro)| ShareCfg {
            name: (*n).into(),
            path: (*p).clone(),
            read_only: *ro,
            hidden: false,
        });
        let cfg = Config {
            user: USER.into(),
            password_file: root.join("pw"),
            shares: shares.collect(),
            protected: Vec::new(),
            log_dir: None,
        };
        fs::write(root.join("conf.json"), serde_json::to_string(&cfg).unwrap()).unwrap();
    };
    let (mac, photos) = ("\\\\10.0.2.4\\Mac", "\\\\10.0.2.4\\Photos");
    assert_eq!(e.c.tree_connect(photos).status, status::BAD_NETWORK_NAME);
    let (share, outside) = (e.share.clone(), e.outside.clone());
    save(&[("Mac", &share, false), ("Photos", &outside, true)]);
    assert_eq!(e.c.tree_connect(photos).status, 0);
    assert_eq!(list(&mut e.c, "", 37, "*").unwrap(), ["d.txt"]);
    assert_eq!(e.c.tree_connect(mac).status, 0);
    assert!(list(&mut e.c, "", 37, "*").unwrap().is_empty());
    // « Mac » désigne maintenant un autre dossier, « Photos » n'est plus partagé.
    save(&[("Mac", &outside, false)]);
    assert_eq!(e.c.tree_connect(mac).status, 0);
    assert_eq!(list(&mut e.c, "", 37, "*").unwrap(), ["d.txt"]);
    assert_eq!(e.c.tree_connect(photos).status, status::BAD_NETWORK_NAME);
    e.finish();
}

#[test]
fn aucun_acces_hors_du_dossier() {
    let mut e = Env::new();
    fs::write(e.outside.join("secret.txt"), b"SECRET").unwrap();
    fs::create_dir_all(e.outside.join("sous")).unwrap();
    fs::write(e.outside.join("sous/autre.txt"), b"AUTRE").unwrap();
    e.login();
    // Parcours « .. » et chemins absolus.
    for bad in [
        "..\\dehors\\secret.txt",
        "..",
        "a\\..\\..\\dehors\\secret.txt",
        "\\..\\dehors\\secret.txt",
        "/etc/passwd",
        "..\\..\\..\\..\\etc\\passwd",
        "C:\\Windows\\win.ini",
        "dossier\\..\\..\\x",
        ".\\x",
    ] {
        let r = e.c.create(bad, READ, 1, 0);
        assert_ne!(r.status, 0, "{bad:?} ne doit pas s'ouvrir");
        let r = e.c.create(bad, RW, 3, 0);
        assert_ne!(r.status, 0, "{bad:?} ne doit pas se créer");
    }
    // Lien symbolique de fichier vers l'extérieur.
    symlink(e.outside.join("secret.txt"), e.share.join("lien-fichier")).unwrap();
    assert_ne!(e.c.create("lien-fichier", READ, 1, 0x40).status, 0);
    assert_ne!(e.c.create("lien-fichier", RW, 5, 0x40).status, 0);
    assert_eq!(fs::read(e.outside.join("secret.txt")).unwrap(), b"SECRET");
    // Lien symbolique de dossier vers l'extérieur : ni lecture ni écriture au travers.
    symlink(&e.outside, e.share.join("lien-dossier")).unwrap();
    assert_ne!(
        e.c.create("lien-dossier\\secret.txt", READ, 1, 0x40).status,
        0
    );
    assert_ne!(
        e.c.create("lien-dossier\\sous\\autre.txt", READ, 1, 0x40)
            .status,
        0
    );
    assert_ne!(e.c.create("lien-dossier\\nouveau", RW, 2, 0x40).status, 0);
    assert_ne!(e.c.create("lien-dossier", READ, 1, 1).status, 0);
    assert!(!e.outside.join("nouveau").exists());
    // Les liens ne figurent pas dans les listes.
    assert!(list(&mut e.c, "", 37, "*").unwrap().is_empty());
    // Lien vers un dossier du partage (même pas suivi).
    fs::create_dir(e.share.join("reel")).unwrap();
    fs::write(e.share.join("reel/f"), b"x").unwrap();
    symlink(e.share.join("reel"), e.share.join("alias")).unwrap();
    assert_ne!(e.c.create("alias\\f", READ, 1, 0x40).status, 0);
    // Renommage vers l'extérieur ou depuis un lien : impossible.
    let r = e.c.create("reel\\f", 0x0013_01FF, 1, 0x40);
    let f = fid_of(&r.body, 64);
    assert_ne!(e.c.rename(f, "..\\dehors\\f", false).status, 0);
    assert_ne!(e.c.rename(f, "lien-dossier\\f", false).status, 0);
    assert!(!e.outside.join("f").exists());
    // Renommer sur le nom d'un lien, avec ou sans remplacement : le lien du Mac reste.
    assert_ne!(e.c.rename(f, "alias", false).status, 0);
    assert_ne!(e.c.rename(f, "alias", true).status, 0);
    assert!(e.share.join("alias").is_symlink());
    e.c.close(f);
    // Un dossier remplacé par un lien pendant que Windows le tient ouvert : les opérations par
    // chemin (renommage, suppression) ne suivent pas le lien.
    fs::create_dir(e.share.join("piege")).unwrap();
    fs::write(e.share.join("piege/f"), b"x").unwrap();
    let r = e.c.create("piege\\f", 0x0013_01FF, 1, 0x40);
    let f = fid_of(&r.body, 64);
    fs::remove_dir_all(e.share.join("piege")).unwrap();
    symlink(&e.outside, e.share.join("piege")).unwrap();
    fs::write(e.outside.join("f"), b"VICTIME").unwrap();
    assert_eq!(e.c.set_delete(f).status, 0);
    e.c.close(f);
    assert_eq!(
        fs::read(e.outside.join("f")).unwrap(),
        b"VICTIME",
        "suppression au travers d'un lien"
    );
    assert_eq!(fs::read(e.outside.join("secret.txt")).unwrap(), b"SECRET");
    e.finish();
}

#[test]
fn noms_interdits_et_flux_de_donnees() {
    let mut e = Env::new();
    e.login();
    for bad in [
        "fichier:flux",
        "fichier:flux:$DATA",
        "a*b",
        "a?b",
        "a<b",
        "a>b",
        "a\"b",
        "a|b",
        "fin.",
        "fin ",
        "a\\\\b",
        "a\u{1}b",
    ] {
        let r = e.c.create(bad, RW, 2, 0x40);
        assert_eq!(r.status, status::OBJECT_NAME_INVALID, "{bad:?}");
    }
    // `fichier::$DATA` est le flux par défaut : c'est le fichier.
    assert_eq!(put(&mut e.c, "plain.txt::$DATA", b"x"), 0);
    assert_eq!(fs::read(e.share.join("plain.txt")).unwrap(), b"x");
    // Nom trop long.
    assert_eq!(
        e.c.create(&"n".repeat(256), RW, 2, 0x40).status,
        status::NAME_TOO_LONG
    );
    // Normalisation : « é » décomposé demandé, composé créé.
    assert_eq!(put(&mut e.c, "e\u{301}.txt", b"x"), 0);
    assert!(list(&mut e.c, "", 37, "*")
        .unwrap()
        .contains(&"é.txt".to_string()));
    // Un nom du Mac inutilisable par Windows est caché.
    fs::write(e.share.join("a:b"), b"x").unwrap();
    fs::write(e.share.join("point."), b"x").unwrap();
    let l = list(&mut e.c, "", 37, "*").unwrap();
    assert!(!l.iter().any(|n| n.contains(':') || n == "point."), "{l:?}");
    e.finish();
}

#[test]
fn limites_et_requetes_hostiles() {
    let mut e = Env::new();
    e.login();
    // FileId inconnu.
    assert_eq!(e.c.close([9u8; 16]).status, status::FILE_CLOSED);
    assert_eq!(e.c.read([1u8; 16], 0, 10).status, status::FILE_CLOSED);
    // Beaucoup d'ouvertures : refus propre à la limite, jamais de panique.
    fs::write(e.share.join("f"), b"x").unwrap();
    let mut fids = Vec::new();
    let mut last = 0;
    for _ in 0..2100 {
        let r = e.c.create("f", READ, 1, 0x40);
        last = r.status;
        if r.status != 0 {
            break;
        }
        fids.push(fid_of(&r.body, 64));
    }
    assert_eq!(last, status::TOO_MANY_OPENED_FILES);
    assert_eq!(fids.len(), 2048);
    for f in fids {
        assert_eq!(e.c.close(f).status, 0);
    }
    assert_eq!(e.c.create("f", READ, 1, 0x40).status, 0);
    // Écriture trop grande ; décalage hors limites.
    let r = e.c.create("g", RW, 2, 0x40);
    let g = fid_of(&r.body, 64);
    assert_eq!(
        e.c.write(g, i64::MAX as u64, &[1, 2, 3]).status,
        status::INVALID_PARAMETER
    );
    assert_eq!(
        e.c.write(g, u64::MAX - 1, &[1, 2, 3]).status,
        status::INVALID_PARAMETER
    );
    let big = vec![0u8; (1 << 20) + 1];
    assert_eq!(e.c.write(g, 0, &big).status, status::INVALID_PARAMETER);
    e.c.close(g);
    // Verrous et ECHO.
    let r = e.c.create("f", READ, 1, 0x40);
    let f = fid_of(&r.body, 64);
    let mut l = Wr::new();
    l.u16(48)
        .u16(1)
        .u32(0)
        .bytes(&f)
        .u64(0)
        .u64(10)
        .u32(2)
        .u32(0);
    assert_eq!(e.c.request(cmd::LOCK, &l.0).status, 0);
    assert_eq!(e.c.request(cmd::ECHO, &[4, 0, 0, 0]).status, 0);
    // IOCTL inconnu : propre.
    let mut io = Wr::new();
    io.u16(57)
        .u16(0)
        .u32(0x0009_00C4)
        .bytes(&f)
        .u32(0)
        .u32(0)
        .u32(0)
        .u32(0)
        .u32(0)
        .u32(0)
        .u32(1)
        .u32(0)
        .u8(0);
    assert_eq!(e.c.request(cmd::IOCTL, &io.0).status, status::NOT_SUPPORTED);
    // CHANGE_NOTIFY : seul un dossier se surveille.
    let mut cn = Wr::new();
    cn.u16(32).u16(0).u32(4096).bytes(&f).u32(0xff).u32(0);
    assert_eq!(
        e.c.request(cmd::CHANGE_NOTIFY, &cn.0).status,
        status::INVALID_PARAMETER
    );
    // Contexte de création MxAc, QFid, DHnQ (ignoré).
    let mut ctxs = Wr::new();
    for (i, (name, data_len)) in [(b"MxAc", 0usize), (b"QFid", 0), (b"DHnQ", 16)]
        .iter()
        .enumerate()
    {
        let start = ctxs.len();
        ctxs.u32(0)
            .u16(16)
            .u16(4)
            .u16(0)
            .u16(24)
            .u32(*data_len as u32);
        ctxs.bytes(*name).zeros(4).zeros(*data_len);
        ctxs.align(8);
        if i < 2 {
            let n = (ctxs.len() - start) as u32;
            ctxs.0[start..start + 4].copy_from_slice(&n.to_le_bytes());
        }
    }
    let body = Client::<UnixStream>::create_body("f", READ, 1, 0x40, &ctxs.0);
    let r = e.c.request(cmd::CREATE, &body);
    assert_eq!(r.status, 0);
    let ctx_len = u32::from_le_bytes(r.body[84..88].try_into().unwrap());
    assert!(ctx_len >= 32 + 56);
    e.finish();
}

#[test]
fn requetes_composees_avec_fileid_relatif() {
    let mut e = Env::new();
    e.login();
    fs::write(e.share.join("c.txt"), "composé".as_bytes()).unwrap();
    // CREATE + QUERY_INFO + CLOSE en une trame, les deux derniers avec FileId = 0xFF…
    let any = [0xFFu8; 16];
    let create = fv_smbd::client::Client::<UnixStream>::create_body("c.txt", READ, 1, 0x40, &[]);
    let mut qi = Wr::new();
    qi.u16(41)
        .u8(1)
        .u8(5)
        .u32(4096)
        .u16(0)
        .u16(0)
        .u32(0)
        .u32(0)
        .u32(0)
        .bytes(&any);
    let close = Client::<UnixStream>::close_body(any);
    let parts = [
        (cmd::CREATE, create, 0u32),
        (cmd::QUERY_INFO, qi.0, RELATED),
        (cmd::CLOSE, close, RELATED),
    ];
    // Messages construits sans signature, chaînés (NextCommand, remplissage), puis signés un à un.
    e.c.sign = false;
    let mut msgs: Vec<Vec<u8>> = parts.iter().map(|(c, b, f)| e.c.build(*c, b, *f)).collect();
    e.c.sign = true;
    let n = msgs.len();
    let mut all = Vec::new();
    for (i, m) in msgs.iter_mut().enumerate() {
        while m.len() % 8 != 0 {
            m.push(0);
        }
        if i + 1 < n {
            let l = m.len() as u32;
            m[20..24].copy_from_slice(&l.to_le_bytes());
        }
        let fl = u32::from_le_bytes(m[16..20].try_into().unwrap()) | 0x8;
        m[16..20].copy_from_slice(&fl.to_le_bytes());
        // Tous portent l'arbre courant (les requêtes liées l'héritent de la première).
        m[36..40].copy_from_slice(&e.c.tree_id.to_le_bytes());
        e.c.sign_in_place(m);
        all.extend_from_slice(m);
    }
    e.c.send_frame(&all).unwrap();
    let resp = e.c.recv_frame().unwrap();
    // Trois réponses chaînées, toutes réussies.
    let mut off = 0;
    let mut statuses = Vec::new();
    loop {
        let next = u32::from_le_bytes(resp[off + 20..off + 24].try_into().unwrap()) as usize;
        let end = if next == 0 { resp.len() } else { off + next };
        let r = e.c.parse_resp(&resp[off..end], true);
        statuses.push(r.status);
        if next == 0 {
            break;
        }
        off += next;
    }
    assert_eq!(statuses, [0, 0, 0]);
    // La chaîne ne laisse aucune ouverture.
    assert_eq!(e.c.close([1u8; 16]).status, status::FILE_CLOSED);
    e.finish();
}

#[test]
fn tube_srvsvc_liste_les_partages() {
    let mut e = Env::new();
    assert_eq!(e.c.login(USER, PW, true, false), 0);
    assert_eq!(e.c.tree_connect("\\\\10.0.2.4\\IPC$").status, 0);
    let r = e.c.create("srvsvc", 0x0012_019F, 1, 0x40);
    assert_eq!(r.status, 0);
    let fid = fid_of(&r.body, 64);
    // Liaison puis NetrShareEnum niveau 1, par FSCTL_PIPE_TRANSCEIVE.
    let mut bind = Wr::new();
    bind.u16(4280).u16(4280).u32(0).u8(1).zeros(3);
    bind.u16(0).u8(1).u8(0);
    bind.bytes(&[
        0xC8, 0x4F, 0x32, 0x4B, 0x70, 0x16, 0xD3, 0x01, 0x12, 0x78, 0x5A, 0x47, 0xBF, 0x6E, 0xE1,
        0x88,
    ])
    .u32(3);
    bind.bytes(&[
        0x04, 0x5D, 0x88, 0x8A, 0xEB, 0x1C, 0xC9, 0x11, 0x9F, 0xE8, 0x08, 0x00, 0x2B, 0x10, 0x48,
        0x60,
    ])
    .u32(2);
    let pdu = |ptype: u8, body: &[u8]| {
        let mut w = Wr::new();
        w.u8(5)
            .u8(0)
            .u8(ptype)
            .u8(3)
            .bytes(&[0x10, 0, 0, 0])
            .u16((16 + body.len()) as u16)
            .u16(0)
            .u32(1)
            .bytes(body);
        w.0
    };
    let transceive = |c: &mut Client<UnixStream>, data: &[u8]| {
        let mut io = Wr::new();
        io.u16(57)
            .u16(0)
            .u32(0x0011_C017)
            .bytes(&fid)
            .u32(64 + 56)
            .u32(data.len() as u32)
            .u32(0)
            .u32(0)
            .u32(0)
            .u32(4096)
            .u32(1)
            .u32(0);
        io.bytes(data);
        c.request(cmd::IOCTL, &io.0)
    };
    let r = transceive(&mut e.c, &pdu(11, &bind.0));
    assert_eq!(r.status, 0);
    let mut stub = Wr::new();
    stub.u32(0)
        .u32(1)
        .u32(1)
        .u32(0x0002_0000)
        .u32(0)
        .u32(0)
        .u32(0xFFFF_FFFF)
        .u32(0x0002_0004)
        .u32(0);
    let mut req = Wr::new();
    req.u32(stub.len() as u32).u16(0).u16(15).bytes(&stub.0);
    let r = transceive(&mut e.c, &pdu(0, &req.0));
    assert_eq!(r.status, 0);
    let out_len = u32::from_le_bytes(r.body[36..40].try_into().unwrap()) as usize;
    let out = &r.body[48..48 + out_len];
    let mac = string_to_utf16le("Mac");
    assert!(out.windows(mac.len()).any(|w| w == mac.as_slice()));
    let hidden = string_to_utf16le("FerrovisorTransfer");
    assert!(
        !out.windows(hidden.len()).any(|w| w == hidden.as_slice()),
        "partage caché listé"
    );
    // Tube inconnu.
    assert_eq!(
        e.c.create("lsarpc", 0x0012_019F, 1, 0x40).status,
        status::OBJECT_NAME_NOT_FOUND
    );
    e.finish();
}

#[test]
fn validate_negotiate_info() {
    let mut e = Env::with(false, &[0x0302, 0x0300], &[]);
    e.login();
    let mut v = Wr::new();
    v.u32(0x7f)
        .bytes(&[7u8; 16])
        .u16(1)
        .u16(2)
        .u16(0x0302)
        .u16(0x0300);
    let mut io = Wr::new();
    io.u16(57)
        .u16(0)
        .u32(0x0014_0204)
        .bytes(&[0xFF; 16])
        .u32(64 + 56)
        .u32(v.len() as u32)
        .u32(0)
        .u32(0)
        .u32(0)
        .u32(24)
        .u32(1)
        .u32(0);
    io.bytes(&v.0);
    let r = e.c.request(cmd::IOCTL, &io.0);
    assert_eq!(r.status, 0);
    let out_len = u32::from_le_bytes(r.body[36..40].try_into().unwrap());
    assert_eq!(out_len, 24);
    let dialect = u16::from_le_bytes(r.body[48 + 22..48 + 24].try_into().unwrap());
    assert_eq!(dialect, 0x0302);
    // Une liste de dialectes différente (rétrogradation) coupe la connexion.
    let mut v = Wr::new();
    v.u32(0x7f).bytes(&[7u8; 16]).u16(1).u16(1).u16(0x0300);
    let mut io = Wr::new();
    io.u16(57)
        .u16(0)
        .u32(0x0014_0204)
        .bytes(&[0xFF; 16])
        .u32(64 + 56)
        .u32(v.len() as u32)
        .u32(0)
        .u32(0)
        .u32(0)
        .u32(24)
        .u32(1)
        .u32(0);
    io.bytes(&v.0);
    let r = e.c.request(cmd::IOCTL, &io.0);
    assert_ne!(r.status, 0);
    e.finish();
}

#[test]
fn deconnexion_ferme_les_ouvertures() {
    let mut e = Env::new();
    e.login();
    fs::write(e.share.join("d.txt"), b"x").unwrap();
    let r = e.c.create("d.txt", 0x0013_01FF, 1, 0x40 | 0x1000);
    assert_eq!(r.status, 0);
    // TREE_DISCONNECT : la suppression à la fermeture s'exécute.
    assert_eq!(e.c.request(cmd::TREE_DISCONNECT, &[4, 0, 0]).status, 0);
    assert!(!e.share.join("d.txt").exists());
    assert_eq!(e.c.request(cmd::LOGOFF, &[4, 0, 0]).status, 0);
    assert_eq!(
        e.c.create("x", READ, 1, 0).status,
        status::USER_SESSION_DELETED
    );
    e.finish();
}

// ---- robustesse : octets hostiles ---------------------------------------------------------------------

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn fuzz_corps_de_requetes_signees() {
    // Chaque requête valide est mutée (octets, troncatures, remplissages extrêmes) puis re-signée :
    // le décodeur de chaque commande doit répondre proprement, sans panique ni blocage.
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut e = Env::new();
    e.login();
    fs::write(e.share.join("f.txt"), b"contenu").unwrap();
    fs::create_dir(e.share.join("d")).unwrap();
    let r = e.c.create("f.txt", 0x0013_01FF, 1, 0x40);
    let f = fid_of(&r.body, 64);
    let r = e.c.create("d", READ, 1, 1);
    let d = fid_of(&r.body, 64);
    let seeds: Vec<(u16, Vec<u8>)> = vec![
        (
            cmd::CREATE,
            Client::<UnixStream>::create_body("f.txt", READ, 1, 0x40, &[]),
        ),
        (
            cmd::CREATE,
            Client::<UnixStream>::create_body("d\\nouveau", RW, 3, 0x1, &[]),
        ),
        (cmd::CLOSE, Client::<UnixStream>::close_body([5; 16])),
        (cmd::READ, {
            let mut w = Wr::new();
            w.u16(49)
                .u8(0)
                .u8(0)
                .u32(10)
                .u64(0)
                .bytes(&f)
                .u32(0)
                .u32(0)
                .u32(0)
                .u16(0)
                .u16(0)
                .u8(0);
            w.0
        }),
        (cmd::WRITE, {
            let mut w = Wr::new();
            w.u16(49)
                .u16(112)
                .u32(4)
                .u64(0)
                .bytes(&f)
                .u32(0)
                .u32(0)
                .u16(0)
                .u16(0)
                .u32(0)
                .bytes(b"abcd");
            w.0
        }),
        (cmd::QUERY_DIRECTORY, {
            let p = string_to_utf16le("*");
            let mut w = Wr::new();
            w.u16(33)
                .u8(37)
                .u8(0)
                .u32(0)
                .bytes(&d)
                .u16(96)
                .u16(2)
                .u32(4096)
                .bytes(&p);
            w.0
        }),
        (cmd::QUERY_INFO, {
            let mut w = Wr::new();
            w.u16(41)
                .u8(1)
                .u8(18)
                .u32(4096)
                .u16(0)
                .u16(0)
                .u32(0)
                .u32(0)
                .u32(0)
                .bytes(&f);
            w.0
        }),
        (cmd::SET_INFO, {
            let n = string_to_utf16le("renomme");
            let mut data = Wr::new();
            data.u8(0).zeros(7).u64(0).u32(n.len() as u32).bytes(&n);
            let mut w = Wr::new();
            w.u16(33)
                .u8(1)
                .u8(10)
                .u32(data.len() as u32)
                .u16(96)
                .u16(0)
                .u32(0)
                .bytes(&f)
                .bytes(&data.0);
            w.0
        }),
        (cmd::IOCTL, {
            let mut w = Wr::new();
            w.u16(57)
                .u16(0)
                .u32(0x0014_0204)
                .bytes(&[0xFF; 16])
                .u32(0)
                .u32(0)
                .u32(0)
                .u32(0)
                .u32(0)
                .u32(64)
                .u32(1)
                .u32(0)
                .u8(0);
            w.0
        }),
        (cmd::LOCK, {
            let mut w = Wr::new();
            w.u16(48)
                .u16(1)
                .u32(0)
                .bytes(&f)
                .u64(0)
                .u64(1)
                .u32(1)
                .u32(0);
            w.0
        }),
        (cmd::TREE_CONNECT, {
            let p = string_to_utf16le("\\\\x\\Mac");
            let mut w = Wr::new();
            w.u16(9).u16(0).u16(72).u16(p.len() as u16).bytes(&p);
            w.0
        }),
    ];
    let mut alive = true;
    'outer: for round in 0..1200 {
        for (c, body) in &seeds {
            let mut b = body.clone();
            match rng.next() % 5 {
                0 => {
                    let i = (rng.next() as usize) % b.len();
                    b[i] ^= (rng.next() as u8) | 1;
                }
                1 => {
                    for _ in 0..4 {
                        let i = (rng.next() as usize) % b.len();
                        b[i] = rng.next() as u8;
                    }
                }
                2 => {
                    let n = (rng.next() as usize) % (b.len() + 1);
                    b.truncate(n);
                }
                3 => {
                    let i = (rng.next() as usize) % b.len();
                    let j = (i + 4).min(b.len());
                    for x in &mut b[i..j] {
                        *x = 0xFF;
                    }
                }
                _ => {
                    b.extend((0..(rng.next() % 64)).map(|_| rng.next() as u8));
                }
            }
            if *c == cmd::TREE_CONNECT || *c == cmd::LOGOFF {
                // Ne pas perdre la session pendant l'essai.
            }
            let m = e.c.build(*c, &b, 0);
            if e.c.send_frame(&m).is_err() {
                alive = false;
                break 'outer;
            }
            match e.c.recv_frame() {
                Ok(f) => {
                    let r = e.c.parse_resp(&f, false);
                    // Si l'arbre a été remplacé par un TREE_CONNECT muté, on le rétablit.
                    if *c == cmd::TREE_CONNECT && r.status == 0 && r.tree_id != 0 {
                        e.c.tree_id = r.tree_id;
                    }
                }
                Err(_) => {
                    alive = false;
                    break 'outer;
                }
            }
            let _ = round;
        }
    }
    let _ = alive;
    // Le serveur doit toujours être joignable ou s'être arrêté proprement (jamais paniqué).
    e.finish();
}

#[test]
fn fuzz_en_tetes_et_trames() {
    let mut rng = Rng(0x1234_5678_dead_beef);
    for _ in 0..300 {
        let mut e = Env::new();
        e.login();
        let m = e.c.build(
            cmd::CREATE,
            &Client::<UnixStream>::create_body("x", READ, 1, 0x40, &[]),
            0,
        );
        let mut b = m.clone();
        for _ in 0..(1 + rng.next() % 6) {
            let i = (rng.next() as usize) % b.len();
            b[i] = rng.next() as u8;
        }
        if rng.next() % 4 == 0 {
            let n = (rng.next() as usize) % b.len();
            b.truncate(n);
        }
        let _ = e.c.send_frame(&b);
        let _ = e.c.recv_frame();
        e.finish();
    }
}

#[test]
fn trame_gigantesque_ou_incoherente_coupe_la_connexion() {
    let mut e = Env::new();
    // Longueur annoncée au-delà de la borne avant l'authentification.
    use std::io::Write;
    e.c.s.write_all(&[0, 0xFF, 0xFF, 0xFF]).unwrap();
    assert!(e.c.recv_frame().is_err());
    e.finish();
    let mut e = Env::new();
    e.c.s.write_all(&[0x81, 0, 0, 0]).unwrap();
    assert!(e.c.recv_frame().is_err());
    e.finish();
}

#[allow(dead_code)]
fn _p(_: &Path, _: &mut Rd<'_>) {}

#[test]
fn negociation_smb1_multi_protocole_de_windows() {
    use std::io::{Read, Write};
    let (a, b) = UnixStream::pair().unwrap();
    a.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let d = tempfile::tempdir().unwrap();
    fs::write(d.path().join("pw"), PW).unwrap();
    let cfg = Config {
        user: USER.into(),
        password_file: d.path().join("pw"),
        shares: vec![ShareCfg {
            name: "Mac".into(),
            path: d.path().to_path_buf(),
            read_only: false,
            hidden: false,
        }],
        protected: Vec::new(),
        log_dir: None,
    };
    let mut server = Server::new(cfg, PW.into());
    let h = std::thread::spawn(move || {
        let mut rd = &b;
        let mut wr = &b;
        let _ = server.serve(&mut rd, &mut wr, |_| {});
    });
    // NEGOTIATE SMB1 : « NT LM 0.12 », « SMB 2.002 », « SMB 2.??? ».
    let mut data = Vec::new();
    for d in ["NT LM 0.12", "SMB 2.002", "SMB 2.???"] {
        data.push(2u8);
        data.extend_from_slice(d.as_bytes());
        data.push(0);
    }
    let mut m = vec![0xFF, b'S', b'M', b'B', 0x72];
    m.extend_from_slice(&[0u8; 27]);
    m.push(0);
    m.extend_from_slice(&(data.len() as u16).to_le_bytes());
    m.extend_from_slice(&data);
    let mut a = a;
    a.write_all(&[0, 0, (m.len() >> 8) as u8, m.len() as u8])
        .unwrap();
    a.write_all(&m).unwrap();
    let mut h4 = [0u8; 4];
    a.read_exact(&mut h4).unwrap();
    let n = u32::from_be_bytes([0, h4[1], h4[2], h4[3]]) as usize;
    let mut resp = vec![0u8; n];
    a.read_exact(&mut resp).unwrap();
    assert_eq!(&resp[..4], &[0xFE, b'S', b'M', b'B']);
    assert_eq!(u16::from_le_bytes([resp[64 + 4], resp[64 + 5]]), 0x02FF);
    // Le vrai NEGOTIATE SMB2 suit sur la même connexion.
    let mut c = Client::new(a);
    assert_eq!(c.negotiate(&[0x0311], &[2, 1]).status, 0);
    assert_eq!(c.login(USER, PW, true, false), 0);
    drop(c);
    h.join().unwrap();
}

/// Le total des entrées de listage gardées par session est borné ; un listage entièrement lu est
/// libéré pour faire de la place, sans que le client le voie.
#[test]
fn listages_bornes_par_session() {
    // Deux dossiers ouverts de 12 entrées (« . », « .. » et 10 fichiers) pour un plafond de 20.
    let mut e = Env::with_listed(false, &[0x0311], &[2, 1], 20);
    for i in 0..10 {
        fs::write(e.share.join(format!("f{i}")), b"").unwrap();
    }
    e.login();
    let a = fid_of(&e.c.create("", READ, 1, 1).body, 64);
    let b = fid_of(&e.c.create("", READ, 1, 1).body, 64);
    // Lecture partielle (une entrée) : la liste reste due au client.
    assert_eq!(e.c.query_directory(a, 37, 0x02, "*", 65536).status, 0);
    assert_eq!(
        e.c.query_directory(b, 37, 0, "*", 65536).status,
        status::INSUFFICIENT_RESOURCES
    );
    // A lu jusqu'au bout : la place est reprise, et A répond toujours « plus de fichiers ».
    assert_eq!(e.c.query_directory(a, 37, 0, "*", 65536).status, 0);
    assert_eq!(e.c.query_directory(b, 37, 0, "*", 65536).status, 0);
    assert_eq!(
        e.c.query_directory(a, 37, 0, "*", 65536).status,
        status::NO_MORE_FILES
    );
    e.finish();
}

/// Ouvre `name` avec un mode de partage donné.
fn create_shared(
    c: &mut Client<UnixStream>,
    name: &str,
    access: u32,
    share: u32,
    disp: u32,
) -> (Status, [u8; 16]) {
    let mut b = Client::<UnixStream>::create_body(name, access, disp, 0x40, &[]);
    b[32..36].copy_from_slice(&share.to_le_bytes());
    let r = c.request(cmd::CREATE, &b);
    let mut fid = [0u8; 16];
    if r.status == status::SUCCESS {
        fid.copy_from_slice(&r.body[64..80]);
    }
    (r.status, fid)
}

fn lock_body(fid: [u8; 16], ranges: &[(u64, u64, u32)]) -> Vec<u8> {
    let mut w = Wr::new();
    w.u16(48).u16(ranges.len() as u16).u32(0).bytes(&fid);
    for (start, len, flags) in ranges {
        w.u64(*start).u64(*len).u32(*flags).u32(0);
    }
    w.0
}

#[test]
fn modes_de_partage() {
    let mut e = Env::new();
    e.login();
    assert_eq!(put(&mut e.c, "p.txt", b"contenu"), 0);
    // Écriture exclusive (comme un document ouvert dans Office : lecture partagée seulement).
    let (st, a) = create_shared(&mut e.c, "p.txt", 0x0012_019F, 1, 1);
    assert_eq!(st, 0);
    assert_eq!(
        create_shared(&mut e.c, "p.txt", RW, 7, 1).0,
        status::SHARING_VIOLATION
    );
    // Lire sans partager l'écriture, ou supprimer : refusés aussi.
    assert_eq!(
        create_shared(&mut e.c, "p.txt", READ, 1, 1).0,
        status::SHARING_VIOLATION
    );
    assert_eq!(
        create_shared(&mut e.c, "p.txt", 0x0001_0000, 7, 1).0,
        status::SHARING_VIOLATION
    );
    // Écrasement refusé avant toute troncature.
    assert_eq!(
        create_shared(&mut e.c, "p.txt", 0x80, 7, 5).0,
        status::SHARING_VIOLATION
    );
    assert_eq!(fs::read(e.share.join("p.txt")).unwrap(), b"contenu");
    // Attributs seuls : toujours possible.
    let (st, meta) = create_shared(&mut e.c, "p.txt", 0x0010_0080, 0, 1);
    assert_eq!(st, 0);
    e.c.close(meta);
    let (st, b) = create_shared(&mut e.c, "p.txt", READ, 7, 1);
    assert_eq!(st, 0);
    e.c.close(b);
    e.c.close(a);
    let (st, c) = create_shared(&mut e.c, "p.txt", RW, 0, 1);
    assert_eq!(st, 0);
    e.c.close(c);
    e.finish();
}

#[test]
fn verrous_d_octets() {
    const SHARED: u32 = 0x1;
    const EXCL: u32 = 0x2;
    const UNLOCK: u32 = 0x4;
    const NOW: u32 = 0x10;
    let mut e = Env::new();
    e.login();
    assert_eq!(put(&mut e.c, "v.bin", &[1u8; 100]), 0);
    let (_, a) = create_shared(&mut e.c, "v.bin", RW, 7, 1);
    let (_, b) = create_shared(&mut e.c, "v.bin", RW, 7, 1);
    let lock =
        |e: &mut Env, fid, r: &[(u64, u64, u32)]| e.c.request(cmd::LOCK, &lock_body(fid, r)).status;
    assert_eq!(lock(&mut e, a, &[(0, 10, EXCL | NOW)]), 0);
    assert_eq!(
        lock(&mut e, b, &[(5, 10, SHARED | NOW)]),
        status::LOCK_NOT_GRANTED
    );
    // Tout ou rien : la première plage est rendue.
    assert_eq!(
        lock(&mut e, b, &[(50, 5, EXCL | NOW), (0, 1, EXCL)]),
        status::LOCK_NOT_GRANTED
    );
    assert_eq!(e.c.write(a, 50, b"x").status, 0);
    assert_eq!(e.c.read(b, 0, 10).status, status::FILE_LOCK_CONFLICT);
    assert_eq!(e.c.write(b, 9, b"zz").status, status::FILE_LOCK_CONFLICT);
    assert_eq!(e.c.write(b, 10, b"zz").status, 0);
    assert_eq!(e.c.read(a, 0, 10).status, 0);
    assert_eq!(
        lock(&mut e, b, &[(0, 10, UNLOCK)]),
        status::RANGE_NOT_LOCKED
    );
    assert_eq!(lock(&mut e, a, &[(0, 10, UNLOCK)]), 0);
    // Verrou partagé : lecture permise, écriture refusée à tous.
    assert_eq!(lock(&mut e, a, &[(0, 10, SHARED)]), 0);
    assert_eq!(e.c.read(b, 0, 10).status, 0);
    assert_eq!(e.c.write(a, 0, b"y").status, status::FILE_LOCK_CONFLICT);
    // La fermeture libère.
    e.c.close(a);
    assert_eq!(e.c.write(b, 0, b"y").status, 0);
    assert_eq!(lock(&mut e, b, &[(0, 10, EXCL | NOW)]), 0);
    assert_eq!(
        lock(&mut e, b, &[(u64::MAX, 2, EXCL | NOW)]),
        status::INVALID_LOCK_RANGE
    );
    e.c.close(b);
    e.finish();
}

#[test]
fn dossier_avec_entree_cachee_au_listage_non_supprimable() {
    let mut e = Env::new();
    e.login();
    fs::create_dir(e.share.join("d")).unwrap();
    symlink("nulle-part", e.share.join("d/lien")).unwrap();
    let r = e.c.create("d", 0x0013_01FF, 1, 0x1);
    let d = fid_of(&r.body, 64);
    assert_eq!(e.c.set_delete(d).status, status::DIRECTORY_NOT_EMPTY);
    e.c.close(d);
    e.finish();
}

// ---- surveillance des dossiers (CHANGE_NOTIFY) ---------------------------------------------------

const TREE: u16 = 1;

fn notify_body(fid: [u8; 16], flags: u16, max: u32) -> Vec<u8> {
    let mut w = Wr::new();
    w.u16(32).u16(flags).u32(max).bytes(&fid).u32(0x17f).u32(0);
    w.0
}

/// Changements `(action, nom)` d'une réponse.
fn changes(body: &[u8]) -> Vec<(u32, String)> {
    let mut r = Rd::new(body);
    assert_eq!((r.u16().unwrap(), r.u16().unwrap()), (9, 72));
    let len = r.u32().unwrap() as usize;
    let data = &body[8..8 + len];
    let (mut off, mut out) = (0, Vec::new());
    loop {
        let mut r = Rd::new(&data[off..]);
        let (next, action, n) = (r.u32().unwrap(), r.u32().unwrap(), r.u32().unwrap());
        let name = &data[off + 12..off + 12 + n as usize];
        out.push((action, fv_smbd::wire::utf16le_to_string(name).unwrap()));
        if next == 0 {
            return out;
        }
        off += next as usize;
    }
}

impl Env {
    fn ready() -> Self {
        let mut e = Self::new();
        e.login();
        e
    }

    fn open_dir(&mut self, name: &str) -> [u8; 16] {
        let r = self.c.create(name, READ, 1, 1);
        assert_eq!(r.status, status::SUCCESS);
        fid_of(&r.body, 64)
    }

    /// Lance une surveillance ; rend son numéro asynchrone.
    fn watch(&mut self, fid: [u8; 16], flags: u16) -> [u8; 8] {
        let r = self
            .c
            .request(cmd::CHANGE_NOTIFY, &notify_body(fid, flags, 4096));
        assert_eq!((r.status, r.flags & 2), (status::PENDING, 2));
        r.msg[32..40].try_into().unwrap()
    }

    fn next(&mut self) -> fv_smbd::client::Resp {
        let f = self.c.recv_frame().expect("réponse différée");
        let r = self.c.parse_resp(&f, true);
        assert_ne!(r.flags & 8, 0, "réponse définitive non signée");
        r
    }

    /// Relance la surveillance jusqu'à voir `want`.
    fn wait_change(&mut self, fid: [u8; 16], flags: u16, want: (u32, &str)) {
        let mut seen = Vec::new();
        for _ in 0..40 {
            let mut r = self
                .c
                .request(cmd::CHANGE_NOTIFY, &notify_body(fid, flags, 4096));
            if r.status == status::PENDING {
                r = self.next();
            }
            assert_eq!(r.status, status::SUCCESS);
            seen.extend(changes(&r.body));
            if seen.iter().any(|(a, n)| (*a, n.as_str()) == want) {
                return;
            }
        }
        panic!("{want:?} jamais vu : {seen:?}");
    }
}

#[test]
fn surveillance_ajout_modification_suppression() {
    let mut e = Env::ready();
    let d = e.open_dir("");
    e.watch(d, 0);
    fs::write(e.share.join("nouveau:é.txt"), b"x").unwrap();
    let r = e.next();
    assert_eq!(r.command, cmd::CHANGE_NOTIFY);
    assert!(changes(&r.body)
        .iter()
        .any(|(_, n)| n == "nouveau\u{F022}é.txt"));
    fs::rename(e.share.join("nouveau:é.txt"), e.share.join("b")).unwrap();
    e.wait_change(d, 0, (1, "b"));
    fs::remove_file(e.share.join("b")).unwrap();
    e.wait_change(d, 0, (2, "b"));
}

#[test]
fn surveillance_des_sous_dossiers() {
    let mut e = Env::ready();
    fs::create_dir_all(e.share.join("a/b")).unwrap();
    let d = e.open_dir("");
    e.watch(d, TREE);
    fs::write(e.share.join("a/b/f"), b"x").unwrap();
    e.next();
    fs::write(e.share.join("a/b/g"), b"x").unwrap();
    e.wait_change(d, TREE, (1, "a\\b\\g"));
}

#[test]
fn surveillance_annulee_ou_fermee_sans_bloquer_le_reste() {
    let mut e = Env::ready();
    fs::write(e.share.join("f"), b"contenu").unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let d = e.open_dir("");
    let id = e.watch(d, 0);
    // Le serveur répond aux autres requêtes pendant l'attente.
    let f = e.c.open_ro("f").unwrap();
    assert_eq!(e.c.read(f, 0, 7).status, status::SUCCESS);
    let mut m = e.c.build(cmd::CANCEL, &[4, 0, 0, 0], 0);
    m[16] |= 2;
    m[32..40].copy_from_slice(&id);
    e.c.sign_in_place(&mut m);
    // La signature d'une annulation a son propre nonce en GMAC ; ici CMAC : la même.
    e.c.send_frame(&m).unwrap();
    assert_eq!(e.next().status, status::CANCELLED);
    e.watch(d, 0);
    assert_eq!(e.c.close(d).status, status::SUCCESS);
    assert_eq!(e.next().status, status::NOTIFY_CLEANUP);
    // Un fichier ne se surveille pas.
    let r = e.c.request(cmd::CHANGE_NOTIFY, &notify_body(f, 0, 4096));
    assert_eq!(r.status, status::INVALID_PARAMETER);
}

/// Cent fichiers d'un coup, puis plus rien : tous annoncés, ou une relecture demandée.
#[test]
fn surveillance_rafale() {
    let mut e = Env::ready();
    let d = e.open_dir("");
    e.watch(d, 0);
    for i in 0..100 {
        fs::write(e.share.join(format!("r{i}")), b"x").unwrap();
    }
    let mut seen = std::collections::HashSet::new();
    let mut r = e.next();
    while seen.len() < 100 {
        if r.status == status::NOTIFY_ENUM_DIR {
            return;
        }
        seen.extend(changes(&r.body).into_iter().map(|(_, n)| n));
        if seen.len() < 100 {
            r = e.c.request(cmd::CHANGE_NOTIFY, &notify_body(d, 0, 65536));
            if r.status == status::PENDING {
                r = e.next();
            }
        }
    }
}

/// Les données de Ferrovisor cachées par le partage n'apparaissent pas non plus ici.
#[test]
fn surveillance_ne_revele_pas_les_dossiers_proteges() {
    let mut e = Env::ready();
    fs::create_dir(e.share.join("secret")).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let d = e.open_dir("");
    e.watch(d, TREE);
    fs::write(e.share.join("secret/cle"), b"x").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    fs::write(e.share.join("public"), b"x").unwrap();
    let r = e.next();
    let seen = changes(&r.body);
    assert!(seen.iter().all(|(_, n)| !n.contains("secret")), "{seen:?}");
}

/// Un verrou tenu par un autre attend son tour (déverrouillage, fermeture), s'annule, et finit avec
/// l'ouverture qui l'a demandé.
#[test]
fn verrou_en_attente() {
    const EXCL: u32 = 0x2;
    const UNLOCK: u32 = 0x4;
    let mut e = Env::ready();
    assert_eq!(put(&mut e.c, "v.bin", &[1u8; 100]), 0);
    let (_, a) = create_shared(&mut e.c, "v.bin", RW, 7, 1);
    let (_, b) = create_shared(&mut e.c, "v.bin", RW, 7, 1);
    let lock = |e: &mut Env, fid, flags| e.c.request(cmd::LOCK, &lock_body(fid, &[(0, 10, flags)]));
    assert_eq!(lock(&mut e, a, EXCL).status, 0);
    // b attend ; les autres requêtes passent ; le déverrouillage de a lui donne la plage.
    let r = lock(&mut e, b, EXCL);
    assert_eq!((r.status, r.flags & 2), (status::PENDING, 2));
    assert_eq!(e.c.read(a, 0, 10).status, 0);
    assert_eq!(lock(&mut e, a, UNLOCK).status, 0);
    let r = e.next();
    assert_eq!((r.status, r.body), (0, vec![4, 0, 0, 0]));
    assert_eq!(e.c.read(a, 0, 10).status, status::FILE_LOCK_CONFLICT);
    // Annulation : a ne prend rien ensuite.
    let r = lock(&mut e, a, EXCL);
    assert_eq!(r.status, status::PENDING);
    let mut m = e.c.build(cmd::CANCEL, &[4, 0, 0, 0], 0);
    m[16] |= 2;
    m[32..40].copy_from_slice(&r.msg[32..40]);
    e.c.sign_in_place(&mut m);
    e.c.send_frame(&m).unwrap();
    assert_eq!(e.next().status, status::CANCELLED);
    // L'ouverture qui attend se ferme.
    assert_eq!(lock(&mut e, a, EXCL).status, status::PENDING);
    assert_eq!(e.c.close(a).status, 0);
    assert_eq!(e.next().status, status::RANGE_NOT_LOCKED);
    // La fermeture du détenteur donne la plage.
    let (_, c) = create_shared(&mut e.c, "v.bin", RW, 7, 1);
    assert_eq!(lock(&mut e, c, EXCL).status, status::PENDING);
    assert_eq!(e.c.close(b).status, 0);
    assert_eq!(e.next().status, 0);
    assert_eq!(e.c.write(c, 0, b"z").status, 0);
    e.c.close(c);
    e.finish();
}
