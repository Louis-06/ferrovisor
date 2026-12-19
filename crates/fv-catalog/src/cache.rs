//! Cache des images : un fichier par entrée sous son nom officiel, un `.part` pendant le
//! téléchargement. Une image du cache n'est utilisée qu'après vérification de sa somme.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256, Sha512};

use crate::catalog::{Checksum, Entry, Target};
use crate::fetch::{Phase, Progress};
use crate::CatalogError;

/// État d'une entrée dans le cache (sans lire le contenu : la somme n'est vérifiée qu'à l'usage
/// ou par `verify`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheState {
    Absent,
    /// Téléchargement interrompu, reprenable.
    Partial {
        bytes: u64,
    },
    /// Fichier complet (taille attendue) ; sa somme est vérifiée avant usage.
    Present {
        bytes: u64,
    },
    /// Fichier présent mais de taille inattendue : à supprimer.
    WrongSize {
        bytes: u64,
    },
}

#[derive(Debug, Clone)]
pub struct Cache {
    dir: PathBuf,
}

impl Cache {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Cache du dossier de données courant.
    pub fn default_location() -> Self {
        Self::new(crate::default_cache_dir())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path_of(&self, e: &Entry) -> PathBuf {
        self.dir.join(e.file_name)
    }

    pub fn part_path_of(&self, e: &Entry) -> PathBuf {
        self.dir.join(format!("{}.part", e.file_name))
    }

    pub fn state(&self, e: &Entry) -> CacheState {
        if let Ok(m) = fs::metadata(self.path_of(e)) {
            if m.is_file() {
                return if m.len() == e.size {
                    CacheState::Present { bytes: m.len() }
                } else {
                    CacheState::WrongSize { bytes: m.len() }
                };
            }
        }
        match fs::metadata(self.part_path_of(e)) {
            Ok(m) if m.is_file() && m.len() > 0 => CacheState::Partial { bytes: m.len() },
            _ => CacheState::Absent,
        }
    }

    /// Supprime le fichier et son `.part` ; renvoie les octets libérés.
    pub fn remove(&self, e: &Entry) -> Result<u64, CatalogError> {
        let mut freed = 0;
        for p in [self.path_of(e), self.part_path_of(e)] {
            match fs::metadata(&p) {
                Ok(m) if m.is_file() => {
                    freed += m.len();
                    fs::remove_file(&p)
                        .map_err(|er| CatalogError::path_io("suppression de", &p, er))?;
                }
                _ => {}
            }
        }
        Ok(freed)
    }

    /// Relit le fichier du cache et compare sa somme à celle du catalogue.
    pub fn verify(
        &self,
        e: &Entry,
        cancel: &AtomicBool,
        progress: &dyn Fn(&Progress),
    ) -> Result<(), CatalogError> {
        self.verify_target(&e.target(), cancel, progress)
    }

    /// Comme [`Self::verify`] pour un fichier décrit par un [`Target`].
    pub fn verify_target(
        &self,
        t: &Target<'_>,
        cancel: &AtomicBool,
        progress: &dyn Fn(&Progress),
    ) -> Result<(), CatalogError> {
        let path = self.dir.join(t.file_name);
        let m = fs::metadata(&path).map_err(|er| CatalogError::path_io("lecture de", &path, er))?;
        if m.len() != t.size {
            return Err(CatalogError::Size {
                file: t.file_name.into(),
                expected: t.size,
                actual: m.len(),
            });
        }
        verify_file(t, &path, cancel, progress)
    }
}

/// Somme hexadécimale d'un fichier (SHA-256 ou SHA-512 selon `sum`), avec progression et annulation.
pub fn hash_file(
    path: &Path,
    sum: Checksum,
    cancel: &AtomicBool,
    mut on_bytes: impl FnMut(u64),
) -> Result<String, CatalogError> {
    enum H {
        S256(Sha256),
        S512(Sha512),
    }
    let mut h = match sum {
        Checksum::Sha256(_) => H::S256(Sha256::new()),
        Checksum::Sha512(_) => H::S512(Sha512::new()),
    };
    let mut f = fs::File::open(path).map_err(|e| CatalogError::path_io("ouverture de", path, e))?;
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CatalogError::Cancelled);
        }
        let n = f
            .read(&mut buf)
            .map_err(|e| CatalogError::path_io("lecture de", path, e))?;
        if n == 0 {
            break;
        }
        match &mut h {
            H::S256(x) => x.update(&buf[..n]),
            H::S512(x) => x.update(&buf[..n]),
        }
        done += n as u64;
        on_bytes(done);
    }
    let digest = match h {
        H::S256(x) => x.finalize().to_vec(),
        H::S512(x) => x.finalize().to_vec(),
    };
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// Compare la somme du fichier à celle de l'entrée.
pub(crate) fn verify_file(
    e: &Target<'_>,
    path: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(&Progress),
) -> Result<(), CatalogError> {
    let start = std::time::Instant::now();
    let actual = hash_file(path, e.checksum, cancel, |done| {
        progress(&Progress {
            phase: Phase::Verifying,
            done,
            total: e.size,
            bytes_per_sec: done as f64 / start.elapsed().as_secs_f64().max(1e-3),
            source: String::new(),
        });
    })?;
    if actual.eq_ignore_ascii_case(e.checksum.hex()) {
        Ok(())
    } else {
        Err(CatalogError::Checksum {
            file: e.file_name.into(),
            algo: e.checksum.algorithm(),
            expected: e.checksum.hex().into(),
            actual,
            hint: if e.hint.is_empty() {
                String::new()
            } else {
                format!(" ({})", e.hint)
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::find;

    #[test]
    fn etats_du_cache() {
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path());
        let e = find("debian-13").unwrap();
        assert_eq!(c.state(e), CacheState::Absent);
        fs::write(c.part_path_of(e), vec![0u8; 10]).unwrap();
        assert_eq!(c.state(e), CacheState::Partial { bytes: 10 });
        fs::write(c.path_of(e), vec![0u8; 7]).unwrap();
        assert_eq!(c.state(e), CacheState::WrongSize { bytes: 7 });
        assert_eq!(c.remove(e).unwrap(), 17);
        assert_eq!(c.state(e), CacheState::Absent);
    }

    #[test]
    fn sommes_connues() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("abc");
        fs::write(&p, b"abc").unwrap();
        let no = AtomicBool::new(false);
        let s256 = hash_file(&p, Checksum::Sha256(""), &no, |_| {}).unwrap();
        assert_eq!(
            s256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let s512 = hash_file(&p, Checksum::Sha512(""), &no, |_| {}).unwrap();
        assert!(s512.starts_with("ddaf35a193617aba"));
        let yes = AtomicBool::new(true);
        assert!(matches!(
            hash_file(&p, Checksum::Sha256(""), &yes, |_| {}),
            Err(CatalogError::Cancelled)
        ));
    }
}
