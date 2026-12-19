//! Lecture complète d'une vraie ISO virtio-win (877 Mo) par `IsoReader`, en lecture seule.
//!
//! Ignoré sans la variable `FV_VIRTIO_ISO` (chemin de l'ISO en cache). Si `FV_TREE_OUT` est
//! fournie, écrit une ligne `<sha256>  <chemin>` par fichier (même format que `shasum -a 256`),
//! pour comparer avec un montage système fait à la main.

use std::fmt::Write as _;
use std::path::PathBuf;

use fv_image::isoread::IsoReader;
use sha2::{Digest, Sha256};

fn walk(
    r: &mut IsoReader<std::fs::File>,
    dir: &str,
    out: &mut Vec<(String, u32, [u8; 32])>,
    dirs: &mut usize,
) {
    let mut entries = r.list_dir(dir).expect("list_dir");
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    for e in entries {
        let path = format!("{}/{}", dir.trim_end_matches('/'), e.name);
        if e.is_dir {
            *dirs += 1;
            walk(r, &path, out, dirs);
        } else {
            let data = r.read_file(&path, 1 << 30).expect("read_file");
            assert_eq!(data.len() as u32, e.size, "{path}");
            out.push((path, e.size, Sha256::digest(&data).into()));
        }
    }
}

#[test]
fn lecture_complete_de_l_iso_virtio_win() {
    let Some(iso) = std::env::var_os("FV_VIRTIO_ISO").map(PathBuf::from) else {
        eprintln!("FV_VIRTIO_ISO absente : essai réel ignoré");
        return;
    };
    let mut r = IsoReader::open(&iso).expect("ouverture");
    eprintln!("étiquette : {:?}", r.label());
    let (mut files, mut dirs) = (Vec::new(), 0usize);
    walk(&mut r, "/", &mut files, &mut dirs);
    let total: u64 = files.iter().map(|f| f.1 as u64).sum();
    eprintln!(
        "{} fichiers, {} dossiers, {} octets",
        files.len(),
        dirs,
        total
    );
    assert!(files.len() > 100 && dirs > 10);
    // Les pilotes attendus par le média « Outils » sont lisibles avec leur casse d'origine.
    for p in [
        "/NetKVM/w11/ARM64/netkvm.sys",
        "/viostor/w11/ARM64/viostor.inf",
    ] {
        assert!(r.exists(p), "{p}");
    }
    if let Some(out) = std::env::var_os("FV_TREE_OUT") {
        let mut s = String::new();
        for (p, _, h) in &files {
            let hex: String = h.iter().map(|b| format!("{b:02x}")).collect();
            writeln!(s, "{hex}  .{p}").unwrap();
        }
        std::fs::write(out, s).unwrap();
    }
}
