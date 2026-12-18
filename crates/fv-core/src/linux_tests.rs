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
        catalog: None,
        username: Some("louis".into()),
        password: Some(Secret::new("Tr3s-Secret!")),
        ..Default::default()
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
    // Pas de média Windows : Linux reçoit le média FVTOOLS-LINUX (agent) ou une erreur si
    // l'agent est introuvable ; cela dépend de la machine (variable FV_AGENT_LINUX posée par
    // d'autres tests en parallèle), pas de ce test.
    let _ = m.attach_tools("alp", None);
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

// --- Étape 16b : images du catalogue ---------------------------------------------------------

fn catalog_req(name: &str, id: &str, user: &str) -> CreateRequest {
    linux_req(
        name,
        LinuxCreate {
            catalog: Some(id.into()),
            username: Some(user.into()),
            password: Some(Secret::new("Tr3s-Secret!")),
            ..Default::default()
        },
    )
}

#[test]
fn catalogue_image_absente_ou_inutilisable_refusee_sans_effet_de_bord() {
    let d = tempfile::tempdir().unwrap();
    let cache = d.path().join("images");
    fs::create_dir_all(&cache).unwrap();
    let (m, _) = manager(d.path());
    let m = m.with_image_cache(fv_catalog::Cache::new(&cache));
    // Identifiant inconnu.
    let e = m.create(catalog_req("a", "nope", "louis")).unwrap_err();
    assert!(
        matches!(e, CoreError::Image(fv_catalog::CatalogError::Unknown(_))),
        "{e}"
    );
    // Absente : message qui indique la commande de téléchargement.
    let e = m
        .create(catalog_req("b", "debian-13", "louis"))
        .unwrap_err()
        .to_string();
    assert!(e.contains("fvctl images pull debian-13"), "{e}");
    // Téléchargement partiel : même refus.
    let entry = fv_catalog::find("debian-13").unwrap();
    fs::write(m.image_cache().part_path_of(entry), vec![0u8; 100]).unwrap();
    assert!(m.create(catalog_req("c", "debian-13", "louis")).is_err());
    // Mauvaise taille.
    fs::write(m.image_cache().path_of(entry), vec![0u8; 100]).unwrap();
    let e = m
        .create(catalog_req("d", "debian-13", "louis"))
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("taille inattendue") && e.contains("images remove"),
        "{e}"
    );
    // Bonne taille, mauvais contenu : somme refusée (fichier creux de zéros).
    let f = fs::File::create(m.image_cache().path_of(entry)).unwrap();
    f.set_len(entry.size).unwrap();
    let e = m
        .create(catalog_req("e", "debian-13", "louis"))
        .unwrap_err();
    assert!(
        matches!(
            e,
            CoreError::Image(fv_catalog::CatalogError::Checksum { .. })
        ),
        "{e}"
    );
    assert!(e.to_string().contains("refusé"));
    // --image / --iso exclus.
    let mut r = catalog_req("f", "debian-13", "louis");
    r.iso = Some(d.path().join("x.iso"));
    assert!(m.create(r).is_err());
    for n in "abcdef".chars() {
        assert!(!m.root().join(format!("{n}.fvm")).exists(), "{n}");
    }
    // Le fichier du cache n'est jamais supprimé par un refus.
    assert!(m.image_cache().path_of(entry).exists());
    // Inventaire : l'état du cache est lu sans le contenu.
    let states = m.images();
    assert_eq!(states.len(), 4);
    assert!(matches!(
        states.iter().find(|(e, _)| e.id == "debian-13").unwrap().1,
        fv_catalog::CacheState::Present { .. }
    ));
}

/// Dossier des images de l'utilisateur pour les essais réels (facultatif : sans lui, le test
/// passe sans rien vérifier).
fn real_images_dir() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    let p = std::path::Path::new(&home).join("Library/Application Support/Ferrovisor-tests/images");
    p.join("debian-13-genericcloud-arm64.qcow2")
        .is_file()
        .then_some(p)
}

#[test]
fn creation_depuis_le_catalogue_avec_les_vraies_images_si_presentes() {
    let (Some(images), true) = (real_images_dir(), crate::native_firmware_reads_cdrom()) else {
        return;
    };
    let d = tempfile::tempdir().unwrap();
    let (m, _) = manager(d.path());
    let m = m.with_image_cache(fv_catalog::Cache::new(&images));
    // Compte réservé par l'image : refusé avant tout effet de bord.
    let mut r = catalog_req("deb", "debian-13", "debian");
    r.disk_gib = Some(4);
    let e = m.create(r).unwrap_err().to_string();
    assert!(e.contains("crée elle-même"), "{e}");
    // Disque plus petit que l'image : refusé.
    let mut r = catalog_req("deb", "debian-13", "louis");
    r.disk_gib = Some(1);
    assert!(m.create(r).is_err());
    assert!(!m.root().join("deb.fvm").exists());
    // Création réelle (Debian : qcow2 de 3 Gio -> brut).
    let mut r = catalog_req("deb", "debian-13", "louis");
    r.disk_gib = Some(4);
    let info = m.create(r).unwrap();
    let l = info.config.linux.as_ref().unwrap();
    assert_eq!(
        (l.distro, l.source),
        (LinuxDistro::Debian, LinuxSource::CloudImage)
    );
    let b = m.existing_bundle("deb").unwrap();
    assert_eq!(fs::metadata(b.raw_disk_path()).unwrap().len(), 4 << 30);
    let ci = String::from_utf8_lossy(&fs::read(b.cidata_iso()).unwrap()).into_owned();
    assert!(ci.contains("groups: [sudo, adm]") && ci.contains("name: louis"));
    assert!(!ci.contains("Tr3s-Secret"));
}

#[test]
fn bureau_refus_clairs_sans_effet_de_bord() {
    let d = tempfile::tempdir().unwrap();
    let (m, _) = manager(d.path());
    let img = d.path().join("cloud.img");
    fs::write(&img, vec![0u8; 512]).unwrap();
    let with = |desktop, disk, mem| {
        let mut l = cloud(LinuxDistro::Ubuntu, &img);
        l.desktop = desktop;
        let mut r = linux_req("bur", l);
        r.disk_gib = Some(disk);
        r.memory_mib = Some(mem);
        r
    };
    // Disque ou mémoire trop petits : message qui dit combien.
    let e = m
        .create(with(fv_config::LinuxDesktop::Gnome, 8, 4096))
        .unwrap_err()
        .to_string();
    assert!(e.contains("20 Gio") && e.contains("8 Gio"), "{e}");
    let e = m
        .create(with(fv_config::LinuxDesktop::Gnome, 32, 1024))
        .unwrap_err()
        .to_string();
    assert!(e.contains("2048 Mio") && e.contains("1024"), "{e}");
    // Xfce n'est pas le bureau d'Ubuntu ici ; sans image cloud, pas de bureau.
    let e = m
        .create(with(fv_config::LinuxDesktop::Xfce, 32, 4096))
        .unwrap_err()
        .to_string();
    assert!(e.contains("Xfce") && e.contains("GNOME"), "{e}");
    let mut l = LinuxCreate {
        distro: LinuxDistro::Ubuntu,
        desktop: fv_config::LinuxDesktop::Gnome,
        ..Default::default()
    };
    l.image = None;
    let e = m.create(linux_req("bur", l)).unwrap_err().to_string();
    assert!(e.contains("image cloud"), "{e}");
    assert!(m.existing_bundle("bur").is_err(), "aucune VM créée");
}

#[test]
fn bureau_ecrit_dans_la_config_et_dans_cidata() {
    if !crate::native_firmware_reads_cdrom()
        || fv_backend::tools_media::find_linux_agent().is_none()
    {
        return; // moteur natif ou agent Linux indisponible sur cette machine
    }
    let d = tempfile::tempdir().unwrap();
    let (m, _) = manager(d.path());
    let img = d.path().join("cloud.img");
    fs::write(&img, vec![7u8; 4096]).unwrap();
    let mut l = cloud(LinuxDistro::Kali, &img);
    l.desktop = fv_config::LinuxDesktop::Xfce;
    let mut r = linux_req("kali-bureau", l);
    r.disk_gib = Some(32);
    r.memory_mib = Some(4096);
    let info = m.create(r).unwrap();
    assert_eq!(
        info.config.linux.as_ref().unwrap().desktop,
        fv_config::LinuxDesktop::Xfce
    );
    let b = m.existing_bundle("kali-bureau").unwrap();
    let ci = fs::read(b.cidata_iso()).unwrap();
    let text = String::from_utf8_lossy(&ci);
    assert!(text.contains("desktop setup xfce --user louis --keyboard fr;"));
}
