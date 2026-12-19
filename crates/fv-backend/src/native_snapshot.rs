//! Instantanés à froid du moteur natif (phase 10j) : le disque brut (`disk.raw`) est cloné par
//! `clonefile(2)` (APFS : instantané, copie à la demande, aucune place au départ) dans
//! `snapshots/<étiquette>.disk.raw`. Les variables UEFI, l'état du TPM et `config.json` sont
//! capturés par `fv-core` comme pour l'ancien moteur (le disque qcow2 interne y est remplacé par
//! ce fichier).
//!
//! Aucune opération n'est permise sur un disque ouvert par `fv-vmm` : la VM doit être arrêtée
//! (le nettoyage d'un instantané reste possible VM en marche, le fichier n'étant pas utilisé).

use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use fv_config::VmBundle;

use crate::{BackendError, DiskSnapshot};

const SUFFIX: &str = ".disk.raw";
const PARTIAL: &str = ".partial";

/// Fichier du disque cloné pour l'étiquette `tag`.
pub(crate) fn snapshot_file(bundle: &VmBundle, tag: &str) -> PathBuf {
    bundle.snapshots_dir().join(format!("{tag}{SUFFIX}"))
}

/// Fichier du disque d'un instantané à froid natif, étiquette validée (étape 17e : la conversion
/// d'un instantané qcow2 y écrit directement le disque de l'instantané).
pub fn disk_snapshot_path(bundle: &VmBundle, tag: &str) -> Result<PathBuf, BackendError> {
    valid_tag(tag)?;
    Ok(snapshot_file(bundle, tag))
}

pub(crate) fn valid_tag(tag: &str) -> Result<(), BackendError> {
    if !tag.is_empty()
        && tag.len() <= 64
        && tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Ok(())
    } else {
        Err(BackendError::Snapshot(format!(
            "étiquette d'instantané invalide : « {tag} »"
        )))
    }
}

/// Fichier d'état de la machine (en-tête, vCPU, GIC, périphériques) d'un instantané à chaud.
pub(crate) fn state_file(bundle: &VmBundle, tag: &str) -> PathBuf {
    bundle.snapshots_dir().join(format!("{tag}.vmstate"))
}

/// Fichier creux de la RAM d'un instantané à chaud.
pub(crate) fn ram_file(bundle: &VmBundle, tag: &str) -> PathBuf {
    bundle.snapshots_dir().join(format!("{tag}.ram"))
}

/// Taille de l'état de la machine (fichier d'état + RAM réellement occupée), 0 pour un
/// instantané à froid.
pub(crate) fn vm_state_size(bundle: &VmBundle, tag: &str) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let state = fs::metadata(state_file(bundle, tag)).map_or(0, |m| m.len());
    // Fichier creux : seuls les blocs alloués comptent.
    let ram = fs::metadata(ram_file(bundle, tag)).map_or(0, |m| m.blocks() * 512);
    if state == 0 {
        0
    } else {
        state + ram
    }
}

fn snap_err(context: impl Into<String>, e: io::Error) -> BackendError {
    BackendError::io(context, e)
}

/// `clonefile(2)` ; repli sur une copie ordinaire si le volume ne sait pas cloner.
pub(crate) fn clone_or_copy(src: &Path, dst: &Path) -> io::Result<()> {
    let c = |p: &Path| {
        CString::new(p.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "chemin avec NUL"))
    };
    let (s, d) = (c(src)?, c(dst)?);
    // SAFETY: deux chaînes C valides terminées par NUL ; `clonefile` ne les conserve pas.
    #[cfg(target_os = "macos")]
    let rc = unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), 0) };
    #[cfg(not(target_os = "macos"))]
    let rc = {
        let _ = (&s, &d);
        -1
    };
    if rc == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    if matches!(
        e.raw_os_error(),
        Some(libc::ENOTSUP | libc::EXDEV | libc::ENOSYS | libc::EINVAL)
    ) || cfg!(not(target_os = "macos"))
    {
        fs::copy(src, dst).map(|_| ())
    } else {
        Err(e)
    }
}

fn disk_must_exist(bundle: &VmBundle) -> Result<PathBuf, BackendError> {
    let disk = bundle.raw_disk_path();
    if disk.is_file() {
        Ok(disk)
    } else {
        Err(BackendError::Snapshot(format!(
            "disque brut introuvable : {}",
            disk.display()
        )))
    }
}

/// Liste des disques clonés (taille de l'état de la machine : 0, il n'y a pas de mémoire).
pub(crate) fn list(bundle: &VmBundle) -> Vec<DiskSnapshot> {
    let Ok(entries) = fs::read_dir(bundle.snapshots_dir()) else {
        return Vec::new();
    };
    let mut v: Vec<DiskSnapshot> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let tag = name.strip_suffix(SUFFIX)?;
            (!tag.is_empty() && !tag.starts_with('.')).then(|| DiskSnapshot {
                tag: tag.to_string(),
                vm_state_size: vm_state_size(bundle, tag),
            })
        })
        .collect();
    v.sort_by(|a, b| a.tag.cmp(&b.tag));
    v
}

/// Clone `disk.raw` dans `snapshots/<tag>.disk.raw` (VM arrêtée, vérifiée par l'appelant).
pub(crate) fn create(bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
    valid_tag(tag)?;
    let disk = disk_must_exist(bundle)?;
    let dir = bundle.snapshots_dir();
    fs::create_dir_all(&dir).map_err(|e| snap_err(format!("création de {}", dir.display()), e))?;
    let dst = snapshot_file(bundle, tag);
    if dst.exists() {
        return Err(BackendError::Snapshot(format!(
            "l'instantané « {tag} » existe déjà"
        )));
    }
    let tmp = dir.join(format!("{tag}{SUFFIX}{PARTIAL}"));
    let _ = fs::remove_file(&tmp);
    clone_or_copy(&disk, &tmp).map_err(|e| snap_err("clonage du disque", e))?;
    fs::rename(&tmp, &dst).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        snap_err("publication de l'instantané du disque", e)
    })
}

/// Remplace `disk.raw` par le clone de l'instantané : le nouveau disque est d'abord cloné à côté
/// puis renommé par-dessus (atomique : un échec laisse le disque d'origine intact).
pub(crate) fn apply(bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
    valid_tag(tag)?;
    let src = snapshot_file(bundle, tag);
    if !src.is_file() {
        return Err(BackendError::Snapshot(format!(
            "instantané du disque « {tag} » introuvable"
        )));
    }
    let disk = bundle.raw_disk_path();
    let tmp = bundle.root().join("disk.raw.restore");
    let _ = fs::remove_file(&tmp);
    clone_or_copy(&src, &tmp).map_err(|e| snap_err("clonage de l'instantané", e))?;
    fs::rename(&tmp, &disk).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        snap_err("remplacement du disque", e)
    })
}

/// Supprime le clone (sans erreur s'il a déjà disparu).
pub(crate) fn delete(bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
    valid_tag(tag)?;
    for extra in [state_file(bundle, tag), ram_file(bundle, tag)] {
        match fs::remove_file(&extra) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(snap_err("suppression de l'état de la machine", e)),
        }
    }
    match fs::remove_file(snapshot_file(bundle, tag)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(snap_err("suppression de l'instantané du disque", e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle_with_disk(data: &[u8]) -> (tempfile::TempDir, VmBundle) {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("t.fvm"));
        fs::create_dir_all(b.root()).unwrap();
        fs::write(b.raw_disk_path(), data).unwrap();
        (d, b)
    }

    #[test]
    fn cycle_complet_creation_modification_restauration_suppression() {
        let (_d, b) = bundle_with_disk(b"disque-v1");
        assert!(list(&b).is_empty());
        create(&b, "a1b2c3d4").unwrap();
        assert_eq!(
            list(&b),
            vec![DiskSnapshot {
                tag: "a1b2c3d4".into(),
                vm_state_size: 0
            }]
        );
        // Le disque évolue, l'instantané garde l'ancien contenu (copie à la demande).
        fs::write(b.raw_disk_path(), b"disque-v2").unwrap();
        assert_eq!(
            fs::read(snapshot_file(&b, "a1b2c3d4")).unwrap(),
            b"disque-v1"
        );
        apply(&b, "a1b2c3d4").unwrap();
        assert_eq!(fs::read(b.raw_disk_path()).unwrap(), b"disque-v1");
        assert!(!b.root().join("disk.raw.restore").exists());
        // L'instantané reste disponible après la restauration.
        assert_eq!(list(&b).len(), 1);
        delete(&b, "a1b2c3d4").unwrap();
        assert!(list(&b).is_empty());
        delete(&b, "a1b2c3d4").unwrap();
    }

    #[test]
    fn refus_etiquette_invalide_doublon_et_disque_absent() {
        let (_d, b) = bundle_with_disk(b"x");
        assert!(create(&b, "../evil").is_err());
        assert!(create(&b, "").is_err());
        create(&b, "t1").unwrap();
        assert!(create(&b, "t1").is_err(), "doublon");
        assert!(apply(&b, "inconnu").is_err());
        fs::remove_file(b.raw_disk_path()).unwrap();
        assert!(create(&b, "t2").is_err(), "pas de disque brut");
        // Fichiers étrangers et partiels ignorés dans la liste.
        fs::write(b.snapshots_dir().join("t9.disk.raw.partial"), b"p").unwrap();
        fs::write(b.snapshots_dir().join(".x.disk.raw"), b"p").unwrap();
        assert_eq!(list(&b).len(), 1);
    }
}
