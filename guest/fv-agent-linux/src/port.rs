//! Port virtio-série du canal de l'hôte : `/dev/virtio-ports/<nom>` (lien créé par udev), ou, à
//! défaut, le `/dev/vportNpM` dont `/sys/class/virtio-ports/*/name` porte le nom.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use fv_agent_proto::PORT_NAME;

/// Cherche le port sous `dev` (`/dev`) et `sys` (`/sys/class/virtio-ports`).
pub fn find_in(dev: &Path, sys: &Path) -> Option<PathBuf> {
    let link = dev.join("virtio-ports").join(PORT_NAME);
    if link.exists() {
        return Some(link);
    }
    for entry in fs::read_dir(sys).ok()?.flatten() {
        let name = fs::read_to_string(entry.path().join("name")).unwrap_or_default();
        if name.trim() == PORT_NAME {
            let node = dev.join(entry.file_name());
            if node.exists() {
                return Some(node);
            }
        }
    }
    None
}

pub fn find() -> Option<PathBuf> {
    find_in(Path::new("/dev"), Path::new("/sys/class/virtio-ports"))
}

pub fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lien_udev_puis_repli_sysfs() {
        let d = tempfile::tempdir().unwrap();
        let (dev, sys) = (d.path().join("dev"), d.path().join("sys"));
        fs::create_dir_all(dev.join("virtio-ports")).unwrap();
        fs::create_dir_all(sys.join("vport0p1")).unwrap();
        fs::create_dir_all(sys.join("vport0p2")).unwrap();
        assert_eq!(find_in(&dev, &sys), None);
        fs::write(sys.join("vport0p1/name"), "autre\n").unwrap();
        fs::write(sys.join("vport0p2/name"), format!("{PORT_NAME}\n")).unwrap();
        fs::write(dev.join("vport0p2"), "").unwrap();
        assert_eq!(find_in(&dev, &sys), Some(dev.join("vport0p2")));
        fs::write(dev.join("virtio-ports").join(PORT_NAME), "").unwrap();
        assert_eq!(
            find_in(&dev, &sys),
            Some(dev.join("virtio-ports").join(PORT_NAME))
        );
    }
}
