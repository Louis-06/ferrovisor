//! Copies de fichiers du bundle : clones APFS (`clonefile`, copie à la demande) avec repli sur
//! une copie classique (volume non APFS, autre volume).

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

fn cstr(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "chemin contenant un NUL"))
}

/// `clonefile(2)` : le clone d'un fichier ou d'un dossier entier ne consomme rien au départ.
#[cfg(target_os = "macos")]
fn try_clonefile(src: &Path, dst: &Path) -> io::Result<()> {
    let (s, d) = (cstr(src)?, cstr(dst)?);
    // SAFETY: deux chaînes C valides et terminées par NUL ; `clonefile` ne les conserve pas.
    let rc = unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), 0) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "macos"))]
fn try_clonefile(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::from_raw_os_error(libc::ENOTSUP))
}

/// Erreur « ce système de fichiers ne sait pas cloner » (donc repli sur la copie).
fn unsupported(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc::ENOTSUP | libc::EXDEV | libc::ENOSYS | libc::EINVAL)
    )
}

/// Copie récursive classique d'un dossier (`dst` ne doit pas exister).
pub fn copy_tree(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let (from, to) = (entry.path(), dst.join(entry.file_name()));
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_tree(&from, &to)?;
        } else if ty.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(&from)?, &to)?;
        } else if ty.is_file() {
            fs::copy(&from, &to)?;
        }
        // Sockets et autres fichiers spéciaux : ignorés (un bundle arrêté n'en contient pas).
    }
    Ok(())
}

/// Clone un fichier (`dst` ne doit pas exister) : clonefile, sinon copie.
pub fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
    match try_clonefile(src, dst) {
        Err(e) if unsupported(&e) => fs::copy(src, dst).map(|_| ()),
        r => r,
    }
}

/// Clone un dossier entier (`dst` ne doit pas exister) : clonefile, sinon copie récursive.
pub fn clone_tree(src: &Path, dst: &Path) -> io::Result<()> {
    match try_clonefile(src, dst) {
        Err(e) if unsupported(&e) => {
            let _ = fs::remove_dir_all(dst);
            copy_tree(src, dst)
        }
        r => r,
    }
}

/// Écrase le contenu d'un fichier en gardant son inode (`dst` est ouvert par QEMU : un
/// remplacement par rename ou clonefile laisserait QEMU sur l'ancien fichier).
pub fn overwrite_in_place(src: &Path, dst: &Path) -> io::Result<()> {
    let mut from = File::open(src)?;
    let mut to = OpenOptions::new().write(true).truncate(true).open(dst)?;
    io::copy(&mut from, &mut to)?;
    to.sync_all()
}

/// Supprime un fichier ou un dossier, sans erreur s'il n'existe pas.
pub fn remove_any(p: &Path) -> io::Result<()> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(p),
        Ok(_) => fs::remove_file(p),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_et_copie_de_dossier() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src");
        fs::create_dir_all(src.join("sous")).unwrap();
        fs::write(src.join("a"), b"A").unwrap();
        fs::write(src.join("sous/b"), b"B").unwrap();
        let dst = d.path().join("dst");
        clone_tree(&src, &dst).unwrap();
        assert_eq!(fs::read(dst.join("sous/b")).unwrap(), b"B");
        let dst2 = d.path().join("dst2");
        copy_tree(&src, &dst2).unwrap();
        assert_eq!(fs::read(dst2.join("a")).unwrap(), b"A");
        // Le clone est indépendant de la source.
        fs::write(dst.join("a"), b"X").unwrap();
        assert_eq!(fs::read(src.join("a")).unwrap(), b"A");
    }

    #[test]
    fn ecrasement_en_place_garde_l_inode() {
        use std::os::unix::fs::MetadataExt;
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        fs::write(&a, b"nouveau").unwrap();
        fs::write(&b, b"ancien contenu plus long").unwrap();
        let ino = fs::metadata(&b).unwrap().ino();
        overwrite_in_place(&a, &b).unwrap();
        assert_eq!(fs::read(&b).unwrap(), b"nouveau");
        assert_eq!(fs::metadata(&b).unwrap().ino(), ino);
    }

    #[test]
    fn suppression_tolerante() {
        let d = tempfile::tempdir().unwrap();
        remove_any(&d.path().join("absent")).unwrap();
        fs::create_dir(d.path().join("x")).unwrap();
        remove_any(&d.path().join("x")).unwrap();
        assert!(!d.path().join("x").exists());
    }
}
