//! Essais de bout en bout : le vrai binaire `fv-tpmd` (libtpms réelle) pilotée par un faux client
//! qui parle le protocole de swtpm, comme fv-vmm. Ignorés si le binaire est construit sans libtpms.
//!
//! `FV_SWTPM_REF=<chemin d'un ancien swtpm>` active en plus les essais de compatibilité d'état
//! dans les deux sens (ignorés sinon).

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

const CMD_GET_CAPABILITY: u32 = 1;
const CMD_INIT: u32 = 2;
const CMD_SHUTDOWN: u32 = 3;
const CMD_GET_TPMESTABLISHED: u32 = 4;
const CMD_SET_LOCALITY: u32 = 5;
const CMD_CANCEL_TPM_CMD: u32 = 9;
const CMD_STORE_VOLATILE: u32 = 10;
const CMD_GET_STATEBLOB: u32 = 12;
const CMD_SET_STATEBLOB: u32 = 13;
const CMD_STOP: u32 = 14;
const CMD_GET_CONFIG: u32 = 15;
const CMD_SET_DATAFD: u32 = 16;
const CMD_SET_BUFFERSIZE: u32 = 17;

const BIN: &str = env!("CARGO_BIN_EXE_fv-tpmd");

fn has_libtpms() -> bool {
    let out = Command::new(BIN).arg("--version").output().unwrap();
    String::from_utf8_lossy(&out.stdout).contains("(libtpms ")
}

macro_rules! needs_libtpms {
    () => {
        if !has_libtpms() {
            eprintln!("fv-tpmd construit sans libtpms : essai ignoré");
            return;
        }
    };
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// Envoie `payload` avec le descripteur `fd` joint (SCM_RIGHTS).
fn send_with_fd(sock: &UnixStream, payload: &[u8], fd: i32) {
    // SAFETY: structures de sendmsg remplies localement (même code que fv-vmm).
    unsafe {
        let mut iov = libc::iovec {
            iov_base: payload.as_ptr() as *mut _,
            iov_len: payload.len(),
        };
        let space = libc::CMSG_SPACE(4) as usize;
        let mut ctl = vec![0u64; space.div_ceil(8)];
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = ctl.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(4) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(c).cast::<i32>(), fd);
        assert!(libc::sendmsg(sock.as_raw_fd(), &msg, 0) >= 0);
    }
}

fn short_dir(tag: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(tag)
        .tempdir_in("/tmp")
        .unwrap()
}

/// Un démon lancé, avec ses deux canaux.
struct Tpmd {
    child: Child,
    ctrl: UnixStream,
    data: UnixStream,
    sock: PathBuf,
}

impl Tpmd {
    /// Lance `program` (fv-tpmd ou un ancien swtpm) sur le dossier d'état `state`, sans INIT.
    fn launch(program: &str, state: &Path, run: &Path, tag: &str) -> Tpmd {
        let sock = run.join(format!("{tag}.sock"));
        let child = Command::new(program)
            .args(["socket", "--tpm2", "--tpmstate"])
            .arg(format!("dir={}", state.display()))
            .arg("--ctrl")
            .arg(format!("type=unixio,path={}", sock.display()))
            .arg("--log")
            .arg(format!("file={}", run.join(format!("{tag}.log")).display()))
            .arg("--pid")
            .arg(format!("file={}", run.join(format!("{tag}.pid")).display()))
            .arg("--terminate")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let t0 = Instant::now();
        while !sock.exists() {
            assert!(t0.elapsed() < Duration::from_secs(10), "pas de socket");
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut ctrl = UnixStream::connect(&sock).unwrap();
        ctrl.set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let (mine, theirs) = UnixStream::pair().unwrap();
        send_with_fd(&ctrl, &CMD_SET_DATAFD.to_be_bytes(), theirs.as_raw_fd());
        let mut r = [0u8; 4];
        ctrl.read_exact(&mut r).unwrap();
        assert_eq!(be32(&r), 0, "SET_DATAFD");
        mine.set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        Tpmd {
            child,
            ctrl,
            data: mine,
            sock,
        }
    }

    /// Comme fv-vmm : SET_BUFFERSIZE puis INIT.
    fn power_on(&mut self) {
        let mut req = CMD_SET_BUFFERSIZE.to_be_bytes().to_vec();
        req.extend_from_slice(&0xf80u32.to_be_bytes());
        let r = self.ctrl_cmd(&req, 16);
        assert_eq!(be32(&r), 0, "SET_BUFFERSIZE");
        let mut req = CMD_INIT.to_be_bytes().to_vec();
        req.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(be32(&self.ctrl_cmd(&req, 4)), 0, "INIT");
    }

    fn ctrl_cmd(&mut self, req: &[u8], resp_len: usize) -> Vec<u8> {
        self.ctrl.write_all(req).unwrap();
        let mut r = vec![0u8; resp_len];
        self.ctrl.read_exact(&mut r).unwrap();
        r
    }

    fn simple(&mut self, cmd: u32) -> u32 {
        be32(&self.ctrl_cmd(&cmd.to_be_bytes(), 4))
    }

    fn tpm(&mut self, cmd: &[u8]) -> Vec<u8> {
        self.data.write_all(cmd).unwrap();
        let mut hdr = [0u8; 10];
        self.data.read_exact(&mut hdr).unwrap();
        let len = be32(&hdr[2..6]) as usize;
        let mut out = hdr.to_vec();
        out.resize(len, 0);
        self.data.read_exact(&mut out[10..]).unwrap();
        out
    }

    fn blob(&mut self, kind: u32) -> Vec<u8> {
        let mut req = CMD_GET_STATEBLOB.to_be_bytes().to_vec();
        for v in [1u32, kind, 0] {
            req.extend_from_slice(&v.to_be_bytes());
        }
        self.ctrl.write_all(&req).unwrap();
        let mut hdr = [0u8; 16];
        self.ctrl.read_exact(&mut hdr).unwrap();
        assert_eq!(be32(&hdr[0..4]), 0, "GET_STATEBLOB {kind}");
        let mut v = vec![0u8; be32(&hdr[12..16]) as usize];
        self.ctrl.read_exact(&mut v).unwrap();
        v
    }

    fn set_blob(&mut self, kind: u32, data: &[u8]) -> u32 {
        let mut req = CMD_SET_STATEBLOB.to_be_bytes().to_vec();
        for v in [1u32, kind, data.len() as u32] {
            req.extend_from_slice(&v.to_be_bytes());
        }
        req.extend_from_slice(data);
        be32(&self.ctrl_cmd(&req, 4))
    }

    /// Attend la fin du processus (après STOP/fermeture des canaux).
    fn wait_exit(mut self) {
        let _ = self.data.shutdown(std::net::Shutdown::Both);
        let _ = self.ctrl.shutdown(std::net::Shutdown::Both);
        let t0 = Instant::now();
        loop {
            if self.child.try_wait().unwrap().is_some() {
                return;
            }
            assert!(
                t0.elapsed() < Duration::from_secs(10),
                "le démon ne s'arrête pas"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Tpmd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.sock);
    }
}

// ----- commandes TPM 2.0 -----------------------------------------------------------------------

const PW_AUTH: [u8; 13] = [
    0, 0, 0, 9, // taille de la zone d'autorisation
    0x40, 0, 0, 9, // TPM_RS_PW
    0, 0, // nonce vide
    0, // attributs
    0, 0, // hmac vide
];

fn cmd_no_session(cc: u32, params: &[u8]) -> Vec<u8> {
    let mut v = vec![0x80, 0x01];
    v.extend_from_slice(&((10 + params.len()) as u32).to_be_bytes());
    v.extend_from_slice(&cc.to_be_bytes());
    v.extend_from_slice(params);
    v
}

fn cmd_pw(cc: u32, handles: &[u32], params: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    for h in handles {
        body.extend_from_slice(&h.to_be_bytes());
    }
    body.extend_from_slice(&PW_AUTH);
    body.extend_from_slice(params);
    let mut v = vec![0x80, 0x02];
    v.extend_from_slice(&((10 + body.len()) as u32).to_be_bytes());
    v.extend_from_slice(&cc.to_be_bytes());
    v.extend_from_slice(&body);
    v
}

fn rc(resp: &[u8]) -> u32 {
    be32(&resp[6..10])
}

fn startup(t: &mut Tpmd, su: u16) -> u32 {
    rc(&t.tpm(&cmd_no_session(0x144, &su.to_be_bytes())))
}

fn pcr_extend(t: &mut Tpmd, pcr: u32, digest: &[u8; 32]) -> u32 {
    let mut p = 1u32.to_be_bytes().to_vec();
    p.extend_from_slice(&0x000bu16.to_be_bytes());
    p.extend_from_slice(digest);
    rc(&t.tpm(&cmd_pw(0x182, &[pcr], &p)))
}

fn pcr_read(t: &mut Tpmd, pcr: u32) -> Vec<u8> {
    let mut p = 1u32.to_be_bytes().to_vec();
    p.extend_from_slice(&0x000bu16.to_be_bytes());
    p.push(3);
    let mut sel = [0u8; 3];
    sel[(pcr / 8) as usize] = 1 << (pcr % 8);
    p.extend_from_slice(&sel);
    let r = t.tpm(&cmd_no_session(0x17e, &p));
    assert_eq!(rc(&r), 0, "PCR_Read");
    // Réponse : ... compteur(4) sélection(4+2+1+3=10) nombre(4) taille(2) digest(32)
    let n = r.len();
    r[n - 32..].to_vec()
}

const NV_INDEX: u32 = 0x0150_0001;

fn nv_define(t: &mut Tpmd, size: u16) -> u32 {
    let mut public = NV_INDEX.to_be_bytes().to_vec();
    public.extend_from_slice(&0x000bu16.to_be_bytes());
    public.extend_from_slice(&0x0002_0002u32.to_be_bytes()); // OWNERWRITE | OWNERREAD
    public.extend_from_slice(&0u16.to_be_bytes());
    public.extend_from_slice(&size.to_be_bytes());
    let mut p = vec![0, 0]; // auth vide
    p.extend_from_slice(&(public.len() as u16).to_be_bytes());
    p.extend_from_slice(&public);
    rc(&t.tpm(&cmd_pw(0x12a, &[0x4000_0001], &p)))
}

fn nv_write(t: &mut Tpmd, data: &[u8]) -> u32 {
    let mut p = (data.len() as u16).to_be_bytes().to_vec();
    p.extend_from_slice(data);
    p.extend_from_slice(&0u16.to_be_bytes());
    rc(&t.tpm(&cmd_pw(0x137, &[0x4000_0001, NV_INDEX], &p)))
}

fn nv_read(t: &mut Tpmd, len: u16) -> Result<Vec<u8>, u32> {
    let mut p = len.to_be_bytes().to_vec();
    p.extend_from_slice(&0u16.to_be_bytes());
    let r = t.tpm(&cmd_pw(0x14e, &[0x4000_0001, NV_INDEX], &p));
    if rc(&r) != 0 {
        return Err(rc(&r));
    }
    // tag(2) taille(4) rc(4) paramSize(4) TPM2B(2+len)
    Ok(r[16..16 + len as usize].to_vec())
}

/// Clé primaire ECC dans la hiérarchie d'endossement : déterministe d'après la graine EPS.
fn create_primary_ek(t: &mut Tpmd) -> Vec<u8> {
    let mut public = Vec::new();
    public.extend_from_slice(&0x0023u16.to_be_bytes()); // ECC
    public.extend_from_slice(&0x000bu16.to_be_bytes()); // SHA-256
    public.extend_from_slice(&0x0004_0072u32.to_be_bytes()); // fixedTPM|fixedParent|sensitiveDataOrigin|userWithAuth|sign
    public.extend_from_slice(&0u16.to_be_bytes()); // authPolicy
    for v in [0x0010u16, 0x0010, 0x0003, 0x0010] {
        public.extend_from_slice(&v.to_be_bytes()); // sym NULL, schéma NULL, P-256, kdf NULL
    }
    public.extend_from_slice(&[0, 0, 0, 0]); // unique x, y vides
    let mut p = vec![0, 4, 0, 0, 0, 0]; // inSensitive
    p.extend_from_slice(&(public.len() as u16).to_be_bytes());
    p.extend_from_slice(&public);
    p.extend_from_slice(&[0, 0]); // outsideInfo
    p.extend_from_slice(&0u32.to_be_bytes()); // creationPCR
    let r = t.tpm(&cmd_pw(0x131, &[0x4000_000b], &p));
    assert_eq!(rc(&r), 0, "CreatePrimary");
    // On garde tout sauf le numéro de l'objet transitoire.
    [&r[..10], &r[14..]].concat()
}

fn sha256_cat(a: &[u8], b: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(a);
    h.update(b);
    h.finalize().into()
}

// ----- les essais ------------------------------------------------------------------------------

#[test]
fn etat_nv_et_pcr_survivent_a_un_redemarrage() {
    needs_libtpms!();
    let state = short_dir("fvt-s");
    let run = short_dir("fvt-r");
    let digest = [0x5au8; 32];

    let mut t = Tpmd::launch(BIN, state.path(), run.path(), "a");
    // Capacités et configuration, comme swtpm.
    let caps = t.ctrl_cmd(&CMD_GET_CAPABILITY.to_be_bytes(), 8);
    assert_eq!(be32(&caps[0..4]), 0);
    assert_ne!(be32(&caps[4..8]) & (1 << 12), 0, "SET_DATAFD annoncé");
    assert_eq!(t.ctrl_cmd(&CMD_GET_CONFIG.to_be_bytes(), 8), [0u8; 8]);
    // Hors tension : commande refusée par une réponse d'échec TPM, pas de blocage.
    let r = t.tpm(&cmd_no_session(0x144, &[0, 0]));
    assert_eq!(rc(&r), 0x101);
    t.power_on();
    assert_eq!(startup(&mut t, 0), 0);
    assert_eq!(nv_define(&mut t, 16), 0);
    assert_eq!(nv_write(&mut t, b"persistant-16oct"), 0);
    assert_eq!(pcr_extend(&mut t, 10, &digest), 0);
    let pcr = pcr_read(&mut t, 10);
    assert_eq!(pcr, sha256_cat(&[0u8; 32], &digest));
    let ek1 = create_primary_ek(&mut t);
    // Établissement : octet de résultat à 0 puis bit.
    let est = t.ctrl_cmd(&CMD_GET_TPMESTABLISHED.to_be_bytes(), 8);
    assert_eq!(be32(&est[0..4]), 0);
    // Coupure par fermeture des canaux : Shutdown(STATE) automatique, puis arrêt (--terminate).
    t.wait_exit();
    let permall = state.path().join("tpm2-00.permall");
    let bytes = std::fs::read(&permall).unwrap();
    assert_eq!(&bytes[..4], [2, 1, 0, 10], "en-tête swtpm");
    assert_eq!(be32(&bytes[6..10]) as usize, bytes.len());
    assert!(bytes.len() > 100);

    // Deuxième démarrage : l'état est relu.
    let mut t = Tpmd::launch(BIN, state.path(), run.path(), "b");
    t.power_on();
    assert_eq!(startup(&mut t, 1), 0, "Startup(STATE)");
    assert_eq!(nv_read(&mut t, 16).unwrap(), b"persistant-16oct");
    assert_eq!(
        pcr_read(&mut t, 10),
        pcr,
        "PCR conservé par Shutdown(STATE)"
    );
    assert_eq!(create_primary_ek(&mut t), ek1, "même clé d'endossement");
    // Redémarrage « machine » : STOP puis INIT sans fermer les canaux, Startup(CLEAR).
    assert_eq!(t.simple(CMD_STOP), 0);
    t.power_on();
    assert_eq!(startup(&mut t, 0), 0);
    assert_eq!(
        pcr_read(&mut t, 10),
        [0u8; 32],
        "PCR remis à zéro par Startup(CLEAR)"
    );
    assert_eq!(nv_read(&mut t, 16).unwrap(), b"persistant-16oct");
    assert_eq!(t.simple(CMD_SHUTDOWN), 0);
    t.wait_exit();
}

#[test]
fn instantane_blobs_permanent_et_volatil() {
    needs_libtpms!();
    let state1 = short_dir("fvt-s1");
    let state2 = short_dir("fvt-s2");
    let run = short_dir("fvt-r");
    let digest = [0x11u8; 32];

    let mut t = Tpmd::launch(BIN, state1.path(), run.path(), "a");
    t.power_on();
    assert_eq!(startup(&mut t, 0), 0);
    assert_eq!(nv_define(&mut t, 16), 0);
    assert_eq!(nv_write(&mut t, b"dans-l-instantan"), 0);
    assert_eq!(pcr_extend(&mut t, 10, &digest), 0);
    let ek = create_primary_ek(&mut t);
    let pcr = pcr_read(&mut t, 10);
    let perm = t.blob(1);
    let vol = t.blob(2);
    // Le fichier d'état volatil ne reste pas sur le disque.
    assert!(!state1.path().join("tpm2-00.volatilestate").exists());
    // En-tête de blob de migration : drapeau 0x04, version 2.
    assert_eq!(&perm[..6], [2, 1, 0, 10, 0, 4]);
    assert_eq!(be32(&perm[6..10]) as usize, perm.len());
    // Type inconnu : erreur, pas de blocage.
    let mut req = CMD_GET_STATEBLOB.to_be_bytes().to_vec();
    for v in [1u32, 9, 0] {
        req.extend_from_slice(&v.to_be_bytes());
    }
    let r = t.ctrl_cmd(&req, 16);
    assert_ne!(be32(&r[0..4]), 0);
    // Restauration dans un TPM neuf (autre dossier) : arrêt, blobs, INIT (sans Startup).
    let mut u = Tpmd::launch(BIN, state2.path(), run.path(), "b");
    // SET_STATEBLOB exige le TPM arrêté : il l'est (aucun INIT encore).
    assert_eq!(u.set_blob(1, &perm), 0);
    assert_eq!(u.set_blob(2, &vol), 0);
    u.power_on();
    assert_eq!(nv_read(&mut u, 16).unwrap().len(), 16);
    assert_eq!(pcr_read(&mut u, 10), pcr, "PCR du volatil restauré");
    assert_eq!(create_primary_ek(&mut u), ek);
    // Pendant que le TPM tourne, SET_STATEBLOB est refusé (TPM_BAD_ORDINAL = 10).
    assert_eq!(u.set_blob(1, &perm), 10);
    drop(t);
    drop(u);
}

#[test]
fn entrees_hostiles_sur_le_canal_de_controle() {
    needs_libtpms!();
    let state = short_dir("fvt-s");
    let run = short_dir("fvt-r");
    let mut t = Tpmd::launch(BIN, state.path(), run.path(), "a");
    // Commande inconnue → TPM_BAD_ORDINAL (10).
    assert_eq!(t.simple(0x7777), 10);
    // Commande sans corps alors qu'il en faut un → TPM_BAD_PARAMETER (3).
    assert_eq!(t.simple(CMD_INIT), 3);
    // Ni TPM en marche, ni état : commandes qui l'exigent → TPM_BAD_ORDINAL.
    for c in [
        CMD_GET_TPMESTABLISHED,
        CMD_CANCEL_TPM_CMD,
        CMD_STORE_VOLATILE,
    ] {
        assert_eq!(t.simple(c), 10, "cmd {c}");
    }
    // Localité hors limites.
    let mut req = CMD_SET_LOCALITY.to_be_bytes().to_vec();
    req.push(9);
    assert_eq!(be32(&t.ctrl_cmd(&req, 4)), 61);
    // Blob annoncé énorme : refus (TPM_SIZE = 23) puis fermeture, sans allouer.
    let mut req = CMD_SET_STATEBLOB.to_be_bytes().to_vec();
    for v in [1u32, 1, 0xffff_fff0] {
        req.extend_from_slice(&v.to_be_bytes());
    }
    assert_eq!(be32(&t.ctrl_cmd(&req, 4)), 23);
    let mut b = [0u8; 1];
    assert_eq!(t.ctrl.read(&mut b).unwrap_or(0), 0, "connexion fermée");
    // Le démon continue : nouveau client de contrôle.
    let mut c2 = UnixStream::connect(&t.sock).unwrap();
    c2.write_all(&CMD_GET_CAPABILITY.to_be_bytes()).unwrap();
    let mut r = [0u8; 8];
    c2.read_exact(&mut r).unwrap();
    assert_eq!(be32(&r[0..4]), 0);
    // Blob de contenu absurde.
    c2.write_all(&CMD_SET_STATEBLOB.to_be_bytes()).unwrap();
    let mut req = Vec::new();
    for v in [1u32, 1, 16] {
        req.extend_from_slice(&v.to_be_bytes());
    }
    req.extend_from_slice(&[0xaa; 16]);
    c2.write_all(&req).unwrap();
    let mut r = [0u8; 4];
    c2.read_exact(&mut r).unwrap();
    assert_ne!(be32(&r), 0, "blob invalide refusé");
    drop(c2);
    // Octets aléatoires (générateur fixe) : jamais de panique, le démon reste en vie.
    let mut x = 0x1234_5678_9abc_def0u64;
    for _ in 0..200 {
        let mut junk = Vec::new();
        for _ in 0..(x % 64) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            junk.push((x >> 24) as u8);
        }
        let Ok(mut c) = UnixStream::connect(&t.sock) else {
            panic!("démon disparu");
        };
        let _ = c.write_all(&junk);
        let _ = c.set_read_timeout(Some(Duration::from_millis(30)));
        let mut sink = [0u8; 64];
        let _ = c.read(&mut sink);
    }
    assert!(t.child.try_wait().unwrap().is_none(), "le démon a survécu");
}

#[test]
fn entrees_hostiles_sur_le_canal_de_donnees() {
    needs_libtpms!();
    let state = short_dir("fvt-s");
    let run = short_dir("fvt-r");
    let mut t = Tpmd::launch(BIN, state.path(), run.path(), "a");
    t.power_on();
    assert_eq!(startup(&mut t, 0), 0);
    // Taille déclarée plus petite que l'en-tête, énorme, ou incohérente : erreur TPM, pas de blocage.
    for bad in [
        vec![0x80u8, 1, 0, 0, 0, 3, 0, 0, 1, 0x44, 0, 0],
        vec![0x80u8, 1, 0xff, 0xff, 0xff, 0xff, 0, 0, 1, 0x44, 0, 0],
        vec![0x80u8, 1, 0, 0, 0, 12, 0, 0, 0xff, 0xff, 0, 0],
        vec![0u8; 10],
    ] {
        let r = t.tpm(&bad);
        assert_ne!(rc(&r), 0, "{bad:?}");
    }
    // Une commande valide passe encore ensuite.
    assert_eq!(pcr_read(&mut t, 0).len(), 32);
    // Commande coupée en deux morceaux : réassemblée.
    let p = {
        let mut p = 1u32.to_be_bytes().to_vec();
        p.extend_from_slice(&0x000bu16.to_be_bytes());
        p.extend_from_slice(&[3, 1, 0, 0]);
        cmd_no_session(0x17e, &p)
    };
    t.data.write_all(&p[..7]).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    t.data.write_all(&p[7..]).unwrap();
    let mut hdr = [0u8; 10];
    t.data.read_exact(&mut hdr).unwrap();
    assert_eq!(be32(&hdr[6..10]), 0);
}

#[test]
fn arret_propre_sur_sigterm_avec_shutdown_automatique() {
    needs_libtpms!();
    let state = short_dir("fvt-s");
    let run = short_dir("fvt-r");
    let mut t = Tpmd::launch(BIN, state.path(), run.path(), "a");
    t.power_on();
    assert_eq!(startup(&mut t, 0), 0);
    let digest = [7u8; 32];
    assert_eq!(pcr_extend(&mut t, 10, &digest), 0);
    let pid = t.child.id() as i32;
    // SAFETY: signal envoyé à notre propre enfant.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let t0 = Instant::now();
    while t.child.try_wait().unwrap().is_none() {
        assert!(t0.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!t.sock.exists(), "socket supprimé");
    assert!(!run.path().join("a.pid").exists(), "pid supprimé");
    // Le PCR a été conservé : un Shutdown(STATE) a été envoyé avant l'arrêt.
    let mut u = Tpmd::launch(BIN, state.path(), run.path(), "b");
    u.power_on();
    assert_eq!(startup(&mut u, 1), 0);
    assert_eq!(pcr_read(&mut u, 10), sha256_cat(&[0u8; 32], &digest));
}

// ----- compatibilité avec l'ancien swtpm (FV_SWTPM_REF) ------------------------------------------

fn swtpm_ref() -> Option<String> {
    std::env::var("FV_SWTPM_REF")
        .ok()
        .filter(|p| Path::new(p).is_file())
}

/// Écrit des données avec `writer`, les relit avec `reader` (même dossier d'état).
fn cross(writer: &str, reader: &str) {
    let state = short_dir("fvt-x");
    let run = short_dir("fvt-r");
    let digest = [0x33u8; 32];
    let mut w = Tpmd::launch(writer, state.path(), run.path(), "w");
    w.power_on();
    assert_eq!(startup(&mut w, 0), 0);
    assert_eq!(nv_define(&mut w, 16), 0);
    assert_eq!(nv_write(&mut w, b"compat-swtpm-16o"), 0);
    assert_eq!(pcr_extend(&mut w, 10, &digest), 0);
    let ek = create_primary_ek(&mut w);
    let pcr = pcr_read(&mut w, 10);
    let blob = w.blob(1);
    w.wait_exit();

    let mut r = Tpmd::launch(reader, state.path(), run.path(), "r");
    r.power_on();
    assert_eq!(startup(&mut r, 1), 0, "Startup(STATE)");
    assert_eq!(nv_read(&mut r, 16).unwrap(), b"compat-swtpm-16o", "NV relu");
    assert_eq!(pcr_read(&mut r, 10), pcr, "PCR relu");
    assert_eq!(create_primary_ek(&mut r), ek, "même clé d'endossement");
    // Un blob de migration écrit par l'un est accepté par l'autre.
    let blob2 = r.blob(1);
    assert_eq!(blob2[..6], blob[..6], "en-tête de blob identique");
    r.wait_exit();
    // Fichiers de même forme.
    let f = std::fs::read(state.path().join("tpm2-00.permall")).unwrap();
    assert_eq!(&f[..6], [2, 1, 0, 10, 0, 0]);
}

#[test]
#[ignore = "FV_SWTPM_REF=<ancien swtpm>"]
fn compat_etat_ecrit_par_swtpm_lu_par_fv_tpmd() {
    needs_libtpms!();
    let Some(old) = swtpm_ref() else {
        eprintln!("FV_SWTPM_REF absent");
        return;
    };
    cross(&old, BIN);
}

#[test]
#[ignore = "FV_SWTPM_REF=<ancien swtpm>"]
fn compat_etat_ecrit_par_fv_tpmd_lu_par_swtpm() {
    needs_libtpms!();
    let Some(old) = swtpm_ref() else {
        eprintln!("FV_SWTPM_REF absent");
        return;
    };
    cross(BIN, &old);
}

#[test]
#[ignore = "FV_SWTPM_REF=<ancien swtpm>"]
fn compat_blobs_d_instantane_entre_les_deux() {
    needs_libtpms!();
    let Some(old) = swtpm_ref() else {
        eprintln!("FV_SWTPM_REF absent");
        return;
    };
    for (a, b) in [(old.as_str(), BIN), (BIN, old.as_str())] {
        let s1 = short_dir("fvt-b1");
        let s2 = short_dir("fvt-b2");
        let run = short_dir("fvt-r");
        let mut w = Tpmd::launch(a, s1.path(), run.path(), "w");
        w.power_on();
        assert_eq!(startup(&mut w, 0), 0);
        assert_eq!(pcr_extend(&mut w, 10, &[9u8; 32]), 0);
        let ek = create_primary_ek(&mut w);
        let pcr = pcr_read(&mut w, 10);
        let (perm, vol) = (w.blob(1), w.blob(2));
        let mut r = Tpmd::launch(b, s2.path(), run.path(), "r");
        assert_eq!(r.set_blob(1, &perm), 0);
        assert_eq!(r.set_blob(2, &vol), 0);
        r.power_on();
        assert_eq!(pcr_read(&mut r, 10), pcr);
        assert_eq!(create_primary_ek(&mut r), ek);
    }
}
