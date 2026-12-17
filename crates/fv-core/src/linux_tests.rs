//! Création de VM Linux (étape 16a) : ISO et image cloud, sans mot de passe en clair.

use std::fs;

use fv_config::{LinuxDistro, LinuxSource};

use crate::testutil::{manager, req};
use crate::{
    native_blockers_with, plan_backend_with, CoreError, CreateRequest, LinuxCreate, Secret,
};

fn linux_req(name: &str, l: LinuxCreate) -> CreateRequest {
    let mut r = req(name);
    r.backend = Some(fv_config::BackendKind::Native);
    r.linux = Some(l);
    r
}

fn cloud(distro: LinuxDistro, image: &std::path::Path) -> LinuxCreate {
    LinuxCreate {
        distro,
        image: Some(image.to_path_buf()),
        username: Some("louis".into()),
        password: Some(Secret::new("Tr3s-Secret!")),
    }
}

#[test]
fn le_mot_de_passe_n_apparait_jamais_dans_debug() {
    let l = cloud(LinuxDistro::Ubuntu, std::path::Path::new("/x"));
    assert!(!format!("{l:?}").contains("Tr3s-Secret"));
    assert!(format!("{l:?}").contains("Secret(***)"));
}

#[test]
fn le_natif_gere_linux_et_l_image_exige_le_lecteur_de_cd() {
    let mut r = req("l");
    r.linux = Some(LinuxCreate::default());
    r.backend = None;
    // ISO ou non, Linux ne bloque plus le natif.
    assert!(native_blockers_with(&r, true).is_empty());
    assert_eq!(
        plan_backend_with(&r, true).unwrap().kind,
        fv_config::BackendKind::Native
    );
    // L'image cloud attache `cidata` sur le lecteur de CD : le firmware doit le savoir lire.
    r.linux = Some(cloud(LinuxDistro::Ubuntu, std::path::Path::new("/x")));
    assert!(native_blockers_with(&r, true).is_empty());
    assert_eq!(native_blockers_with(&r, false).len(), 1);
}

#[test]
fn creation_depuis_iso_alpine_sans_secure_boot_et_sans_autokey() {
    if !crate::native_firmware_reads_cdrom() {
        return; // le moteur natif n'est pas installé sur cette machine
    }
    let d = tempfile::tempdir().unwrap();
    let (m, _) = manager(d.path());
    let iso = d.path().join("a.iso");
    fs::write(&iso, b"iso").unwrap();
    let mut r = linux_req(
        "alp",
        LinuxCreate {
            distro: LinuxDistro::Alpine,
            ..Default::default()
        },
    );
    r.iso = Some(iso);
    r.secure_boot = crate::SecureBootChoice::Auto;
    let info = m.create(r).unwrap();
    let c = &info.config;
    assert!(c.is_linux() && !c.unattended);
    let l = c.linux.as_ref().unwrap();
    assert_eq!(
        (l.distro, l.source),
        (LinuxDistro::Alpine, LinuxSource::Iso)
    );
    assert!(!c.firmware.secure_boot, "Alpine : pas de shim signé");
    assert!(c.install_iso.is_some());
    let b = m.existing_bundle("alp").unwrap();
    assert_eq!(fs::metadata(b.raw_disk_path()).unwrap().len(), 1 << 30);
    assert!(!b.cidata_iso().exists());
    assert!(!m.needs_autokey("alp").unwrap(), "pas de touche dans GRUB");
    // Pas de média Windows.
    assert!(m.attach_tools("alp", None).is_err());
}

#[test]
fn creation_depuis_image_cloud_ecrit_cidata_sans_secret_dans_la_config() {
    if !crate::native_firmware_reads_cdrom() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let (m, _) = manager(d.path());
    let img = d.path().join("cloud.img");
    fs::write(&img, vec![7u8; 4096]).unwrap(); // image brute : copiée puis agrandie
    let info = m
        .create(linux_req("Mon Ubuntu", cloud(LinuxDistro::Ubuntu, &img)))
        .unwrap();
    let c = &info.config;
    let l = c.linux.as_ref().unwrap();
    assert_eq!(l.source, LinuxSource::CloudImage);
    assert_eq!(l.username.as_deref(), Some("louis"));
    assert!(c.install_iso.is_none());
    let b = m.existing_bundle("Mon Ubuntu").unwrap();
    let disk = fs::read(b.raw_disk_path()).unwrap();
    assert_eq!(disk.len(), 1 << 30);
    assert!(disk[..4096].iter().all(|x| *x == 7));
    // Jamais le mot de passe en clair, ni dans la config ni dans le média (haché).
    let cfg = fs::read_to_string(b.config_path()).unwrap();
    assert!(!cfg.contains("Tr3s-Secret") && !cfg.contains("$6$"));
    let ci = fs::read(b.cidata_iso()).unwrap();
    let text = String::from_utf8_lossy(&ci);
    assert!(!text.contains("Tr3s-Secret"));
    assert!(text.contains("passwd: '$6$") && text.contains("local-hostname: mon-ubuntu"));
    assert!(text.contains("name: louis") && text.contains("groups: [sudo, adm]"));
}

#[test]
fn image_cloud_refus_sans_effet_de_bord() {
    let d = tempfile::tempdir().unwrap();
    let (m, _) = manager(d.path());
    let img = d.path().join("cloud.img");
    fs::write(&img, vec![0u8; 512]).unwrap();
    let mut l = cloud(LinuxDistro::Fedora, &img);
    l.password = None;
    for (name, l, iso) in [
        ("sans-mdp", l, false),
        (
            "root",
            LinuxCreate {
                username: Some("root".into()),
                ..cloud(LinuxDistro::Debian, &img)
            },
            false,
        ),
        ("deux", cloud(LinuxDistro::Debian, &img), true),
    ] {
        let mut r = linux_req(name, l);
        if iso {
            r.iso = Some(img.clone());
        }
        let e = m.create(r);
        assert!(
            matches!(
                e,
                Err(CoreError::InvalidIso { .. }) | Err(CoreError::BackendChoice(_))
            ),
            "{name} : {e:?}"
        );
        assert!(!m.root().join(format!("{name}.fvm")).exists(), "{name}");
    }
    // QEMU : pas d'image cloud.
    let mut r = linux_req("q", cloud(LinuxDistro::Ubuntu, &img));
    r.backend = Some(fv_config::BackendKind::Qemu);
    assert!(m.create(r).is_err());
    // --unattended n'est pas pour Linux.
    let mut r = linux_req("u", LinuxCreate::default());
    r.iso = Some(img.clone());
    r.unattended = true;
    assert!(m.create(r).is_err());
}
