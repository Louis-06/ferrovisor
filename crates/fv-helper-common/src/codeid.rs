//! Identité d'un programme signé : l'empreinte de sa signature (`cdhash`), calculée sur le fichier par l'installateur et
//! demandée au noyau par le démon. Contrairement à l'uid, au nom ou au chemin, un autre programme du même compte ne peut pas
//! l'imiter : elle change dès qu'un octet du code change, et une signature ad hoc suffit.

use std::fmt;
use std::io;
use std::os::fd::RawFd;

use sha2::{Digest, Sha256};

/// Empreinte de signature (`CDHash` de `codesign -dvvv`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CdHash(pub [u8; 20]);

impl fmt::Display for CdHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl fmt::Debug for CdHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

impl std::str::FromStr for CdHash {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let b = s.as_bytes();
        if b.len() != 40 || !b.iter().all(u8::is_ascii_hexdigit) {
            return Err("empreinte de signature illisible (40 chiffres hexadécimaux)".into());
        }
        let mut out = [0u8; 20];
        for (i, o) in out.iter_mut().enumerate() {
            *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|e| e.to_string())?;
        }
        Ok(Self(out))
    }
}

const MH_MAGIC_64: u32 = 0xfeed_facf;
const LC_CODE_SIGNATURE: u32 = 0x1d;
const CSMAGIC_EMBEDDED: u32 = 0xfade_0cc0;
const CSMAGIC_CODEDIRECTORY: u32 = 0xfade_0c02;
const HASH_SHA256: u8 = 2;
/// Signature durcie (`codesign --options runtime`), même bit dans le fichier et dans le noyau.
const CS_RUNTIME: u32 = 0x1_0000;

fn le32(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        b.get(off..off.checked_add(4)?)?.try_into().ok()?,
    ))
}
fn be32(b: &[u8], off: usize) -> Option<u32> {
    le32(b, off).map(u32::swap_bytes)
}

/// Empreinte du Mach-O mince contenu dans `b`. Exige une signature durcie avec un seul répertoire de
/// code, en SHA-256 : le noyau n'a alors pas le choix de l'empreinte qu'il retient.
pub fn cdhash_of_macho(b: &[u8]) -> Result<CdHash, String> {
    let short = || "exécutable tronqué".to_string();
    if le32(b, 0) != Some(MH_MAGIC_64) {
        return Err("pas un exécutable Mach-O 64 bits mince".into());
    }
    let ncmds = le32(b, 16).ok_or_else(short)?.min(4096);
    let mut off = 32usize;
    let mut sig = None;
    for _ in 0..ncmds {
        let cmd = le32(b, off).ok_or_else(short)?;
        let size = le32(b, off + 4).ok_or_else(short)? as usize;
        if size < 8 {
            return Err("commande de chargement incohérente".into());
        }
        if cmd == LC_CODE_SIGNATURE {
            let start = le32(b, off + 8).ok_or_else(short)? as usize;
            let len = le32(b, off + 12).ok_or_else(short)? as usize;
            sig = start.checked_add(len).and_then(|e| b.get(start..e));
        }
        off = off.checked_add(size).ok_or_else(short)?;
    }
    let sig = sig.ok_or("exécutable non signé")?;
    if be32(sig, 0) != Some(CSMAGIC_EMBEDDED) {
        return Err("signature illisible".into());
    }
    let mut found = None;
    for i in 0..be32(sig, 8).ok_or_else(short)?.min(64) as usize {
        let at = be32(sig, 12 + i * 8 + 4).ok_or_else(short)? as usize;
        if be32(sig, at) != Some(CSMAGIC_CODEDIRECTORY) {
            continue;
        }
        let len = be32(sig, at + 4).ok_or_else(short)? as usize;
        let cd = at
            .checked_add(len)
            .and_then(|e| sig.get(at..e))
            .ok_or_else(short)?;
        if found.is_some() || cd.get(37) != Some(&HASH_SHA256) {
            return Err("signature à plusieurs empreintes ou sans SHA-256".into());
        }
        if be32(cd, 12).ok_or_else(short)? & CS_RUNTIME == 0 {
            return Err("programme signé sans protection renforcée (options runtime)".into());
        }
        let mut h = [0u8; 20];
        h.copy_from_slice(&Sha256::digest(cd)[..20]);
        found = Some(CdHash(h));
    }
    found.ok_or_else(|| "signature sans empreinte de code".into())
}

/// Processus à l'autre bout d'un socket Unix, vu par le noyau. Le jeton contient un numéro qui change à chaque `exec` et à
/// chaque réemploi d'un pid : deux jetons égaux désignent la même exécution du même programme.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PeerToken([u32; 8]);

impl PeerToken {
    pub fn pid(&self) -> i32 {
        self.0[5] as i32
    }
}

/// Jeton du dernier processus à s'être servi de l'autre bout (`LOCAL_PEERTOKEN`).
pub fn peer_token(sock: RawFd) -> io::Result<PeerToken> {
    let mut t = [0u32; 8];
    let mut len = std::mem::size_of_val(&t) as libc::socklen_t;
    // SOL_LOCAL = 0, LOCAL_PEERTOKEN = 6 (sys/un.h).
    // SAFETY: tampon local de la taille annoncée.
    let r = unsafe { libc::getsockopt(sock, 0, 6, t.as_mut_ptr().cast(), &mut len) };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != std::mem::size_of_val(&t) {
        return Err(io::Error::other("jeton du pair incomplet"));
    }
    Ok(PeerToken(t))
}

const CS_VALID: u32 = 0x1;
const CS_GET_TASK_ALLOW: u32 = 0x4;
const CS_DEBUGGED: u32 = 0x1000_0000;

/// Le code en mémoire est-il bien celui de la signature, sans porte ouverte à un débogueur ?
fn flags_ok(flags: u32) -> bool {
    flags & (CS_VALID | CS_RUNTIME) == CS_VALID | CS_RUNTIME
        && flags & (CS_GET_TASK_ALLOW | CS_DEBUGGED) == 0
}

fn csops(t: &PeerToken, op: libc::c_uint, out: &mut [u8]) -> io::Result<()> {
    extern "C" {
        fn csops_audittoken(
            pid: libc::pid_t,
            ops: libc::c_uint,
            addr: *mut libc::c_void,
            size: libc::size_t,
            token: *const [u32; 8],
        ) -> libc::c_int;
    }
    // SAFETY: tampon et jeton valides, taille exacte ; le noyau refuse un jeton périmé.
    let r = unsafe { csops_audittoken(t.pid(), op, out.as_mut_ptr().cast(), out.len(), &t.0) };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Le processus désigné par `t` exécute-t-il le programme `want`, intact ?
pub fn check_peer(t: &PeerToken, want: &CdHash) -> Result<(), String> {
    let mut flags = [0u8; 4];
    csops(t, 0, &mut flags).map_err(|e| format!("état de signature : {e}"))?;
    let flags = u32::from_ne_bytes(flags);
    if !flags_ok(flags) {
        return Err(format!("signature non protégée (état {flags:#x})"));
    }
    let mut h = [0u8; 20];
    csops(t, 5, &mut h).map_err(|e| format!("empreinte de signature : {e}"))?;
    if h != want.0 {
        return Err(format!("empreinte {} inconnue", CdHash(h)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::process::Command;

    /// Copie de `/bin/echo` en arm64 mince, signée ad hoc.
    fn signed(dir: &std::path::Path, runtime: bool) -> Option<std::path::PathBuf> {
        let p = dir.join("prog");
        let ok = |c: &mut Command| c.output().is_ok_and(|o| o.status.success());
        let mut sign = Command::new("/usr/bin/codesign");
        sign.args(["--force", "-s", "-"]);
        if runtime {
            sign.args(["--options", "runtime"]);
        }
        (ok(Command::new("/usr/bin/lipo")
            .args(["/bin/echo", "-thin", "arm64e", "-output"])
            .arg(&p))
            && ok(sign.arg(&p)))
        .then_some(p)
    }

    #[test]
    fn empreinte_identique_a_codesign() {
        let d = tempfile::tempdir().unwrap();
        let Some(p) = signed(d.path(), true) else {
            return;
        };
        let o = Command::new("/usr/bin/codesign")
            .arg("-dvvv")
            .arg(&p)
            .output()
            .unwrap();
        let txt = String::from_utf8_lossy(&o.stderr).into_owned();
        let want = txt.lines().find_map(|l| l.strip_prefix("CDHash=")).unwrap();
        let mut bytes = std::fs::read(&p).unwrap();
        let h = cdhash_of_macho(&bytes).unwrap();
        assert_eq!(h.to_string(), want);
        assert_eq!(want.parse::<CdHash>().unwrap(), h);
        // Tronqué n'importe où : une erreur, jamais une panique.
        for cut in (0..bytes.len()).step_by(997) {
            assert!(cdhash_of_macho(&bytes[..cut]).is_err());
        }
        bytes[0] = 0;
        assert!(cdhash_of_macho(&bytes).is_err());
        let d2 = tempfile::tempdir().unwrap();
        let q = signed(d2.path(), false).unwrap();
        assert!(cdhash_of_macho(&std::fs::read(q).unwrap())
            .unwrap_err()
            .contains("runtime"));
    }

    #[test]
    fn empreintes_mal_ecrites() {
        for bad in ["", "ab", &"g".repeat(40), &"é".repeat(20), &"a".repeat(41)] {
            assert!(bad.parse::<CdHash>().is_err(), "{bad}");
        }
    }

    #[test]
    fn etats_de_signature() {
        assert!(flags_ok(0x1_0001));
        for bad in [0x1, 0x1_0000, 0x1_0005, 0x1001_0001] {
            assert!(!flags_ok(bad), "{bad:#x}");
        }
    }

    #[test]
    fn jeton_du_pair() {
        let (a, _b) = UnixStream::pair().unwrap();
        let t = peer_token(a.as_raw_fd()).unwrap();
        assert_eq!(t.pid(), std::process::id() as i32);
        // Le programme de test n'est pas signé avec la protection renforcée.
        assert!(check_peer(&t, &CdHash([0; 20])).is_err());
    }
}
