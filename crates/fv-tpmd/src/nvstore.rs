//! Stockage de l'état du TPM : dossier `tpm/` de la VM, **au format exact de swtpm 0.10**
//! (backend `dir://`, sans chiffrement), en lecture comme en écriture.
//!
//! Fichier `tpm2-00.<nom>` (`permall`, `volatilestate`, `savestate`), écrit d'abord sous le nom
//! `TMP2-00.<nom>` puis renommé :
//!
//! ```text
//! octet 0      version de l'en-tête (2)
//! octet 1      version minimale requise pour lire (1)
//! octets 2-3   taille de l'en-tête (10), gros-boutiste
//! octets 4-5   drapeaux (0 : ni chiffré, ni donnée de migration), gros-boutiste
//! octets 6-9   longueur totale du fichier (en-tête compris), gros-boutiste
//! puis         un TLV : étiquette 1 (TAG_DATA) u16 BE, longueur u32 BE, les octets de libtpms
//! ```
//!
//! Le blob échangé par `CMD_GET_STATEBLOB` / `CMD_SET_STATEBLOB` (instantanés) a le même en-tête,
//! drapeau « donnée de migration » (0x04) et un TLV d'étiquette 4 qui contient le TLV précédent.
//! Le chiffrement par clé (`--key`, `--migration-key`) n'est pas géré : un fichier ou un blob
//! chiffré est refusé (`TPM_KEYNOTFOUND`), jamais mal lu.

use std::fs;
use std::io::Write;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::consts::*;

const BLOB_HEADER_VERSION: u8 = 2;
const BLOB_HEADER_MIN_VERSION: u8 = 1;
const HEADER_SIZE: usize = 10;
const TLV_HEADER_SIZE: usize = 6;
const FLAG_ENCRYPTED: u16 = 0x01;
const FLAG_MIGRATION_ENCRYPTED: u16 = 0x02;
pub const FLAG_MIGRATION_DATA: u16 = 0x04;

const TAG_DATA: u16 = 1;
const TAG_MIGRATION_DATA: u16 = 4;

/// Taille maximale d'un fichier d'état ou d'un blob accepté (l'état réel : quelques Kio).
pub const MAX_STATE_SIZE: usize = 16 << 20;
/// `FILENAME_MAX` de macOS et marge de swtpm (`TPM_FILENAME_MAX`).
const FILENAME_MAX: usize = 1024;
const TPM_FILENAME_MAX: usize = 20;
/// Mode par défaut des fichiers d'état (plus strict que swtpm, qui met 0640).
pub const DEFAULT_MODE: u32 = 0o600;

/// Écrit un TLV : étiquette u16, longueur u32 (gros-boutiste), valeur.
fn tlv(tag: u16, value: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(TLV_HEADER_SIZE + value.len());
    v.extend_from_slice(&tag.to_be_bytes());
    v.extend_from_slice(&(value.len() as u32).to_be_bytes());
    v.extend_from_slice(value);
    v
}

/// Cherche l'étiquette `tag` dans un flux de TLV (comme `tlv_data_find_tag` : sans débordement,
/// un TLV tronqué met fin à la recherche).
fn tlv_find(buf: &[u8], tag: u16) -> Option<&[u8]> {
    let mut off = 0usize;
    while off < buf.len() {
        let head = buf.get(off..off.checked_add(TLV_HEADER_SIZE)?)?;
        let t = u16::from_be_bytes([head[0], head[1]]);
        let len = u32::from_be_bytes([head[2], head[3], head[4], head[5]]) as usize;
        off += TLV_HEADER_SIZE;
        let value = buf.get(off..off.checked_add(len)?)?;
        if t == tag {
            return Some(value);
        }
        off += len;
    }
    None
}

fn with_header(flags: u16, body: &[u8]) -> Vec<u8> {
    let total = (HEADER_SIZE + body.len()) as u32;
    let mut v = Vec::with_capacity(total as usize);
    v.push(BLOB_HEADER_VERSION);
    v.push(BLOB_HEADER_MIN_VERSION);
    v.extend_from_slice(&(HEADER_SIZE as u16).to_be_bytes());
    v.extend_from_slice(&flags.to_be_bytes());
    v.extend_from_slice(&total.to_be_bytes());
    v.extend_from_slice(body);
    v
}

/// Vérifie l'en-tête (`SWTPM_NVRAM_CheckHeader`) ; renvoie (version, drapeaux, données).
fn check_header(data: &[u8]) -> Result<(u8, u16, &[u8]), u32> {
    if data.len() < HEADER_SIZE {
        return Err(TPM_BAD_PARAMETER);
    }
    let total = u32::from_be_bytes([data[6], data[7], data[8], data[9]]) as usize;
    if total != data.len() {
        return Err(TPM_BAD_PARAMETER);
    }
    if data[1] > BLOB_HEADER_VERSION {
        return Err(TPM_BAD_VERSION);
    }
    if u16::from_be_bytes([data[2], data[3]]) as usize != HEADER_SIZE {
        return Err(TPM_BAD_DATASIZE);
    }
    let flags = u16::from_be_bytes([data[4], data[5]]);
    Ok((data[0], flags, &data[HEADER_SIZE..]))
}

/// Données en clair d'un corps (`SWTPM_NVRAM_GetPlainData`) : version 1 = brut, version 2 = TLV.
fn plain_data(version: u8, body: &[u8], tag: u16) -> Result<Vec<u8>, u32> {
    match version {
        1 => Ok(body.to_vec()),
        2 => tlv_find(body, tag).map(<[u8]>::to_vec).ok_or(TPM_FAIL),
        _ => Err(TPM_FAIL),
    }
}

/// Contenu d'un fichier d'état `tpm2-00.*` à partir des octets de libtpms.
pub fn encode_file(plain: &[u8]) -> Result<Vec<u8>, u32> {
    if plain.len() > MAX_STATE_SIZE {
        return Err(TPM_SIZE);
    }
    Ok(with_header(0, &tlv(TAG_DATA, plain)))
}

/// Octets de libtpms contenus dans un fichier d'état (sans clé : un fichier chiffré est refusé).
pub fn decode_file(file: &[u8]) -> Result<Vec<u8>, u32> {
    let (version, flags, body) = check_header(file)?;
    if flags & (FLAG_ENCRYPTED | FLAG_MIGRATION_ENCRYPTED) != 0 {
        return Err(TPM_KEYNOTFOUND);
    }
    plain_data(version, body, TAG_DATA)
}

/// Blob de `CMD_GET_STATEBLOB` (non chiffré) : en-tête, drapeau migration, TLV 4 ⊃ TLV 1.
pub fn encode_blob(plain: &[u8]) -> Result<Vec<u8>, u32> {
    if plain.len() > MAX_STATE_SIZE {
        return Err(TPM_SIZE);
    }
    let inner = tlv(TAG_DATA, plain);
    Ok(with_header(
        FLAG_MIGRATION_DATA,
        &tlv(TAG_MIGRATION_DATA, &inner),
    ))
}

/// Octets de libtpms contenus dans un blob de `CMD_SET_STATEBLOB`
/// (`SWTPM_NVRAM_SetStateBlob`, sans clé de fichier ni de migration). `encrypted` : l'appelant
/// annonce un blob chiffré (drapeau d'état).
pub fn decode_blob(blob: &[u8], encrypted: bool) -> Result<Vec<u8>, u32> {
    let (version, flags, body) = check_header(blob)?;
    if body.is_empty() {
        return Ok(Vec::new());
    }
    if flags & FLAG_MIGRATION_ENCRYPTED != 0 || encrypted || flags & FLAG_ENCRYPTED != 0 {
        return Err(TPM_KEYNOTFOUND);
    }
    let mig = plain_data(version, body, TAG_MIGRATION_DATA)?;
    plain_data(version, &mig, TAG_DATA)
}

/// Nom de fichier d'état de libtpms accepté (jamais de séparateur de chemin).
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Dossier d'état d'un TPM (`--tpmstate dir=…`).
#[derive(Debug, Clone)]
pub struct NvDir {
    dir: PathBuf,
    mode: u32,
    mode_is_default: bool,
}

impl NvDir {
    /// `mode` : bits de permission des fichiers créés (défaut 0600).
    pub fn new(dir: &Path, mode: Option<u32>) -> Result<Self, String> {
        let len = dir.as_os_str().len();
        if len == 0 {
            return Err("dossier d'état vide".into());
        }
        if len + TPM_FILENAME_MAX > FILENAME_MAX {
            return Err(format!("chemin d'état trop long : {}", dir.display()));
        }
        Ok(Self {
            dir: dir.to_path_buf(),
            mode: mode.unwrap_or(DEFAULT_MODE),
            mode_is_default: mode.is_none(),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `tpm2-00.<nom>` ou, pour le fichier temporaire, `TMP2-00.<nom>`.
    pub fn file_path(&self, name: &str, temp: bool) -> Result<PathBuf, u32> {
        if !valid_name(name) {
            return Err(TPM_FAIL);
        }
        let prefix = if temp { "TMP2" } else { "tpm2" };
        Ok(self.dir.join(format!("{prefix}-00.{name}")))
    }

    /// Octets bruts du fichier. `TPM_RETRY` : il n'existe pas (premier démarrage).
    pub fn load_raw(&self, name: &str) -> Result<Vec<u8>, u32> {
        let path = self.file_path(name, false)?;
        let f = match fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(TPM_RETRY),
            Err(_) => return Err(TPM_FAIL),
        };
        let meta = f.metadata().map_err(|_| TPM_FAIL)?;
        if !meta.is_file() || meta.len() > MAX_STATE_SIZE as u64 {
            return Err(TPM_FAIL);
        }
        let mut data = Vec::with_capacity(meta.len() as usize);
        std::io::Read::read_to_end(
            &mut std::io::Read::take(&f, MAX_STATE_SIZE as u64 + 1),
            &mut data,
        )
        .map_err(|_| TPM_FAIL)?;
        if data.len() > MAX_STATE_SIZE {
            return Err(TPM_FAIL);
        }
        // swtpm : un fichier d'état sans droit d'écriture est rendu inscriptible (mode par défaut).
        if self.mode_is_default && meta.permissions().mode() & 0o200 == 0 {
            let _ = f.set_permissions(fs::Permissions::from_mode(self.mode | 0o200));
        } else if !self.mode_is_default {
            let _ = f.set_permissions(fs::Permissions::from_mode(self.mode));
        }
        Ok(data)
    }

    /// Octets de libtpms d'un fichier d'état.
    pub fn load(&self, name: &str) -> Result<Vec<u8>, u32> {
        decode_file(&self.load_raw(name)?)
    }

    /// Écrit l'état (fichier temporaire, synchronisation, renommage : un arrêt brutal ou une coupure
    /// laisse l'ancien état ou le nouveau, jamais un fichier partiel).
    pub fn store(&self, name: &str, plain: &[u8]) -> Result<(), u32> {
        let file = encode_file(plain)?;
        let path = self.file_path(name, false)?;
        let tmp = self.file_path(name, true)?;
        let res = (|| -> std::io::Result<()> {
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(self.mode)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&tmp)?;
            if !self.mode_is_default {
                f.set_permissions(fs::Permissions::from_mode(self.mode))?;
            }
            f.write_all(&file)?;
            // Le contenu doit être sur le disque avant que le nom ne le désigne.
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, &path)
        })();
        match res {
            Ok(()) => {
                // Rend le renommage durable. Un échec n'est pas remonté : le nouvel état est en
                // place, et le TPM passerait en panne pour une écriture faite.
                let _ = fs::File::open(&self.dir).and_then(|d| d.sync_all());
                Ok(())
            }
            Err(_) => {
                let _ = fs::remove_file(&tmp);
                Err(TPM_FAIL)
            }
        }
    }

    /// Supprime un fichier d'état. Absent : succès, sauf si `must_exist`.
    pub fn delete(&self, name: &str, must_exist: bool) -> Result<(), u32> {
        let path = self.file_path(name, false)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !must_exist => Ok(()),
            Err(_) => Err(TPM_FAIL),
        }
    }

    /// Taille d'un fichier d'état (`--print-states`). `Ok(None)` : absent.
    pub fn state_size(&self, name: &str) -> Result<Option<u64>, u32> {
        let path = self.file_path(name, false)?;
        match fs::metadata(&path) {
            Ok(m) if m.is_file() => Ok(Some(m.len())),
            Ok(_) => Err(TPM_FAIL),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(TPM_FAIL),
        }
    }
}

/// Verrou du dossier d'état (`--tpmstate …,lock`) : fichier `.lock`, verrou d'écriture `fcntl`
/// gardé tant que l'objet vit.
pub struct DirLock {
    _fd: OwnedFd,
}

impl DirLock {
    pub fn acquire(dir: &Path, retries: u32) -> Result<Self, String> {
        let file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(dir.join(".lock"))
            .map_err(|e| format!("verrou : {e}"))?;
        let fd: OwnedFd = file.into();
        let mut left = retries;
        loop {
            // SAFETY: `flock` est une structure C de zéros remplie champ par champ ; `fd` est un
            // descripteur ouvert que nous possédons.
            let r = unsafe {
                let mut fl: libc::flock = std::mem::zeroed();
                fl.l_type = libc::F_WRLCK as _;
                fl.l_whence = libc::SEEK_SET as _;
                libc::fcntl(fd.as_raw_fd(), libc::F_SETLK, &fl)
            };
            if r == 0 {
                return Ok(Self { _fd: fd });
            }
            if left == 0 {
                return Err("le dossier d'état est déjà verrouillé".into());
            }
            left -= 1;
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disposition_exacte_d_un_fichier_d_etat() {
        let f = encode_file(b"ABC").unwrap();
        assert_eq!(
            f,
            [
                2, 1, 0, 10, 0, 0, 0, 0, 0, 19, // en-tête : total 10 + 6 + 3
                0, 1, 0, 0, 0, 3, b'A', b'B', b'C'
            ]
        );
        assert_eq!(decode_file(&f).unwrap(), b"ABC");
    }

    #[test]
    fn disposition_exacte_d_un_blob_de_migration() {
        let b = encode_blob(b"XY").unwrap();
        assert_eq!(
            b,
            [
                2, 1, 0, 10, 0, 4, 0, 0, 0, 24, // drapeau 0x04, total 10 + 6 + 8
                0, 4, 0, 0, 0, 8, // TAG_MIGRATION_DATA
                0, 1, 0, 0, 0, 2, b'X', b'Y' // TAG_DATA
            ]
        );
        assert_eq!(decode_blob(&b, false).unwrap(), b"XY");
    }

    #[test]
    fn en_tete_refuse_ce_que_swtpm_refuse() {
        // Trop court.
        assert_eq!(decode_file(&[2, 1, 0]), Err(TPM_BAD_PARAMETER));
        // Longueur totale fausse.
        let mut f = encode_file(b"A").unwrap();
        f[9] ^= 1;
        assert_eq!(decode_file(&f), Err(TPM_BAD_PARAMETER));
        // Version minimale trop récente.
        let mut f = encode_file(b"A").unwrap();
        f[1] = 3;
        assert_eq!(decode_file(&f), Err(TPM_BAD_VERSION));
        // Taille d'en-tête fausse.
        let mut f = encode_file(b"A").unwrap();
        f[3] = 12;
        assert_eq!(decode_file(&f), Err(TPM_BAD_DATASIZE));
        // Fichier chiffré : jamais lu sans clé.
        let mut f = encode_file(b"A").unwrap();
        f[5] = 1;
        assert_eq!(decode_file(&f), Err(TPM_KEYNOTFOUND));
    }

    #[test]
    fn version_1_est_un_corps_brut() {
        let mut f = vec![1, 1, 0, 10, 0, 0, 0, 0, 0, 13];
        f.extend_from_slice(b"RAW");
        assert_eq!(decode_file(&f).unwrap(), b"RAW");
    }

    #[test]
    fn tlv_tronque_ou_absent_ne_panique_pas() {
        let mut body = tlv(7, b"zz");
        body.extend_from_slice(&[0, 1, 0xff, 0xff, 0xff, 0xff, 1]);
        assert!(tlv_find(&body, 1).is_none());
        assert_eq!(tlv_find(&body, 7).unwrap(), b"zz");
        let f = with_header(0, &body);
        assert_eq!(decode_file(&f), Err(TPM_FAIL));
        // Longueur annoncée énorme : pas de dépassement d'entier.
        let f = with_header(0, &[0, 1, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(decode_file(&f), Err(TPM_FAIL));
    }

    #[test]
    fn blob_chiffre_ou_sans_cle_refuse() {
        let b = encode_blob(b"Z").unwrap();
        assert_eq!(decode_blob(&b, true), Err(TPM_KEYNOTFOUND));
        let mut b2 = b.clone();
        b2[5] |= 0x02;
        assert_eq!(decode_blob(&b2, false), Err(TPM_KEYNOTFOUND));
        // Corps vide : état vidé.
        let vide = with_header(FLAG_MIGRATION_DATA, &[]);
        assert_eq!(decode_blob(&vide, false).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn dossier_ecriture_lecture_suppression() {
        let d = tempfile::tempdir().unwrap();
        let nv = NvDir::new(d.path(), None).unwrap();
        assert_eq!(nv.load("permall"), Err(TPM_RETRY));
        nv.store("permall", b"hello").unwrap();
        assert_eq!(nv.load("permall").unwrap(), b"hello");
        assert!(d.path().join("tpm2-00.permall").is_file());
        assert!(!d.path().join("TMP2-00.permall").exists());
        let mode = fs::metadata(d.path().join("tpm2-00.permall"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode & !0o600, 0, "pas plus de droits que 0600 : {mode:o}");
        assert_eq!(nv.state_size("permall").unwrap(), Some(21));
        assert_eq!(nv.state_size("savestate").unwrap(), None);
        nv.delete("permall", true).unwrap();
        assert_eq!(nv.delete("permall", false), Ok(()));
        assert_eq!(nv.delete("permall", true), Err(TPM_FAIL));
    }

    #[test]
    fn ecriture_ratee_sans_temporaire() {
        let d = tempfile::tempdir().unwrap();
        let nv = NvDir::new(d.path(), None).unwrap();
        // La destination est un dossier : le renommage échoue.
        let path = nv.file_path("permall", false).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(nv.store("permall", b"etat"), Err(TPM_FAIL));
        assert!(!nv.file_path("permall", true).unwrap().exists());
    }

    #[test]
    fn noms_et_chemins_hostiles_refuses() {
        let d = tempfile::tempdir().unwrap();
        let nv = NvDir::new(d.path(), None).unwrap();
        for n in ["", "../x", "a/b", "A", "x y", &"a".repeat(40)] {
            assert_eq!(nv.store(n, b"x"), Err(TPM_FAIL), "{n:?}");
            assert_eq!(nv.load(n), Err(TPM_FAIL), "{n:?}");
        }
        assert!(NvDir::new(Path::new(""), None).is_err());
        assert!(NvDir::new(Path::new(&"d".repeat(1010)), None).is_err());
    }

    #[test]
    fn fichier_trop_gros_ou_lien_symbolique_refuses() {
        let d = tempfile::tempdir().unwrap();
        let nv = NvDir::new(d.path(), None).unwrap();
        let big = vec![0u8; MAX_STATE_SIZE + 1];
        fs::write(d.path().join("tpm2-00.permall"), &big).unwrap();
        assert_eq!(nv.load("permall"), Err(TPM_FAIL));
        assert_eq!(nv.store("permall", &big), Err(TPM_SIZE));
        // Le fichier temporaire est un lien : O_NOFOLLOW refuse de l'écrire.
        fs::remove_file(d.path().join("tpm2-00.permall")).unwrap();
        std::os::unix::fs::symlink(d.path().join("cible"), d.path().join("TMP2-00.permall"))
            .unwrap();
        assert_eq!(nv.store("permall", b"x"), Err(TPM_FAIL));
        assert!(!d.path().join("cible").exists());
    }

    #[test]
    fn verrou_exclusif() {
        let d = tempfile::tempdir().unwrap();
        let a = DirLock::acquire(d.path(), 0).unwrap();
        // fcntl F_SETLK est par processus : le second essai du même processus réussit ; le test
        // vérifie seulement que le fichier de verrou existe et que la création ne plante pas.
        assert!(d.path().join(".lock").exists());
        drop(a);
    }
}
