//! Média d'amorçage et de réponses (`answers.iso`) d'une installation automatique.
//!
//! ISO 9660 + Joliet amorçable en UEFI (El Torito). L'image FAT contient shim et GRUB signés
//! **extraits de l'ISO de l'utilisateur** et un `grub.cfg` généré qui charge noyau et initrd
//! depuis cette ISO, avec les paramètres de l'installateur, sans menu. La racine de l'ISO porte
//! les fichiers de réponses et l'agent. Le hachage du mot de passe n'est jamais dans les
//! paramètres du noyau.

use super::answers::{autoinstall, fv_script, kickstart, preseed, Plan};
use super::detect::IsoInfo;
use super::{invalid, safe_token, Installer};
use crate::cpio::{self, CpioFile};
use crate::fatimg::FatBuilder;
use crate::iso9660::{self, IsoFile};
use crate::ImageError;

/// Marqueur dans l'image FAT : GRUB y retrouve ce média (`search --file`).
const MARKER: &str = "FV-ANSW";
/// Second initrd (Debian, Kali) dans l'image FAT.
const EXTRA_INITRD: &str = "PRESEED.GZ";

/// Paramètres du noyau de l'installateur.
pub fn kernel_args(plan: &Plan<'_>) -> String {
    match plan.installer {
        Installer::Debian | Installer::Kali => {
            "auto=true priority=critical file=/preseed.cfg console=ttyAMA0 console=tty0 ---".into()
        }
        Installer::Ubuntu => "autoinstall console=ttyAMA0 console=tty0 ---".into(),
        Installer::Fedora => format!(
            "inst.stage2=hd:LABEL={} inst.ks=hd:LABEL=OEMDRV:/ks.cfg inst.text \
             console=ttyAMA0 console=tty0",
            plan.iso_label
        ),
    }
}

/// `grub.cfg` : aucun menu, aucun délai.
pub fn grub_cfg(plan: &Plan<'_>, info: &IsoInfo) -> Result<String, ImageError> {
    let (kernel, initrd) = match (&info.kernel, &info.initrd) {
        (Some(k), Some(i)) => (k, i),
        _ => return Err(invalid("noyau de l'installateur inconnu")),
    };
    safe_token("chemin du noyau", kernel)?;
    safe_token("chemin de l'initrd", initrd)?;
    let extra = match plan.installer {
        Installer::Debian | Installer::Kali => format!(" ($fvroot)/{EXTRA_INITRD}"),
        _ => String::new(),
    };
    Ok(format!(
        "# Généré par Ferrovisor (étape 16f) : installation sans menu.\n\
         set timeout=0\n\
         set default=0\n\
         search --no-floppy --file --set=fvroot /{MARKER}\n\
         search --no-floppy --file --set=isoroot {kernel}\n\
         echo \"Ferrovisor : installation automatique ({desc})\"\n\
         linux ($isoroot){kernel} {args}\n\
         initrd ($isoroot){initrd}{extra}\n\
         boot\n\
         echo \"Ferrovisor : le démarrage de l'installateur a échoué.\"\n\
         sleep 30\n",
        desc = plan.installer.key(),
        args = kernel_args(plan),
    ))
}

/// Nom d'un fichier d'amorçage dans l'arbre ISO : les `GRUB.CFG` suivent la casse des préfixes des
/// GRUB signés (`EFI/debian`, `EFI/BOOT`, `boot/grub`).
fn iso_tree_name(name: &str) -> String {
    match name.strip_suffix("/GRUB.CFG") {
        Some("EFI/BOOT") => "EFI/BOOT/grub.cfg".to_string(),
        Some(dir) if dir.starts_with("EFI/") => format!("EFI/{}/grub.cfg", dir[4..].to_lowercase()),
        Some(dir) => format!("{}/grub.cfg", dir.to_lowercase()),
        None => name.to_string(),
    }
}

/// Construit `answers.iso`.
///
/// `efi` : fichiers `EFI/BOOT/*.EFI` de l'ISO (voir [`super::detect::collect_efi`]) ;
/// `agent` : binaire de l'agent Linux (obligatoire si le plan l'annonce).
pub fn build(
    plan: &Plan<'_>,
    info: &IsoInfo,
    efi: &[(String, Vec<u8>)],
    agent: Option<&[u8]>,
) -> Result<Vec<u8>, ImageError> {
    plan.validate()?;
    if plan.agent != agent.is_some() {
        return Err(invalid(
            "le plan et le média ne s'accordent pas sur la présence de l'agent",
        ));
    }
    if !efi.iter().any(|(n, _)| n == "BOOTAA64.EFI") {
        return Err(invalid(
            "BOOTAA64.EFI manquant : pas de démarrage UEFI arm64",
        ));
    }
    if info.installer != Some(plan.installer) {
        return Err(invalid("l'ISO n'est pas celle de l'installateur du plan"));
    }
    let cfg = grub_cfg(plan, info)?;
    let script = fv_script(plan);

    // Tout ce qui est dans l'image FAT d'amorçage est aussi dans l'arbre ISO 9660 : le firmware
    // démarre par l'image El Torito, mais GRUB (signé) lit sa configuration sur le CD lui-même,
    // `(cd0)/EFI/<distribution>/grub.cfg`, comme sur une ISO de distribution (la FAT d'amorçage
    // n'est pas un périphérique GRUB ; constaté sur Debian, étape 16f).
    let mut boot: Vec<(String, Vec<u8>)> = Vec::new();
    for (name, data) in efi {
        boot.push((format!("EFI/BOOT/{name}"), data.clone()));
    }
    // `grub.cfg` partout où un GRUB signé peut le chercher (préfixe intégré à l'image).
    for dir in [
        "EFI/BOOT",
        "EFI/DEBIAN",
        "EFI/UBUNTU",
        "EFI/FEDORA",
        "EFI/KALI",
        "EFI/REDHAT",
        "BOOT/GRUB",
    ] {
        boot.push((format!("{dir}/GRUB.CFG"), cfg.clone().into_bytes()));
    }
    boot.push((MARKER.to_string(), b"ferrovisor\n".to_vec()));

    let mut files: Vec<(String, Vec<u8>)> = vec![("fv.sh".into(), script.clone().into_bytes())];
    if let Some(a) = agent {
        files.push(("fv-agent".into(), a.to_vec()));
    }
    match plan.installer {
        Installer::Debian | Installer::Kali => {
            let preseed_cfg = preseed(plan)?;
            let gz = cpio::build_gz(&[
                CpioFile {
                    path: "preseed.cfg",
                    mode: 0o600,
                    data: preseed_cfg.as_bytes(),
                },
                CpioFile {
                    path: "fv.sh",
                    mode: 0o755,
                    data: script.as_bytes(),
                },
            ])?;
            boot.push((EXTRA_INITRD.to_string(), gz));
        }
        Installer::Ubuntu => {
            files.push(("user-data".into(), autoinstall(plan)?.into_bytes()));
            files.push(("meta-data".into(), b"instance-id: fvinstall\n".to_vec()));
        }
        Installer::Fedora => files.push(("ks.cfg".into(), kickstart(plan)?.into_bytes())),
    }
    let mut fat = FatBuilder::new("FVBOOT");
    for (name, data) in &boot {
        fat.add_file(name, data.clone())?;
    }
    // Dans l'arbre ISO 9660 (Joliet), GRUB compare les noms en respectant la casse : les
    // répertoires de distribution sont en minuscules (`(cd0)/EFI/debian/grub.cfg`, préfixe des
    // GRUB signés), `EFI/BOOT` en majuscules. L'image FAT, elle, n'y est pas sensible.
    files.extend(boot.into_iter().map(|(n, d)| (iso_tree_name(&n), d)));
    let fat = fat.build()?;
    let iso_files: Vec<IsoFile<'_>> = files
        .iter()
        .map(|(n, d)| IsoFile { name: n, data: d })
        .collect();
    iso9660::build_bootable(plan.installer.media_label(), &iso_files, &fat)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloudinit::DesktopSeed;
    use crate::crypt::hash_password;
    use crate::fatimg::FatReader;
    use crate::isoread::IsoReader;
    use fv_agent_proto::regional::Regional;
    use std::io::Cursor;

    fn info(i: Installer) -> IsoInfo {
        let (k, r) = match i {
            Installer::Ubuntu => ("/casper/vmlinuz", "/casper/initrd"),
            Installer::Fedora => ("/images/pxeboot/vmlinuz", "/images/pxeboot/initrd.img"),
            _ => ("/install.a64/vmlinuz", "/install.a64/initrd.gz"),
        };
        IsoInfo {
            label: "X".into(),
            description: "x".into(),
            installer: Some(i),
            arch: super::super::Arch::Aarch64,
            kernel: Some(k.into()),
            initrd: Some(r.into()),
            blockers: vec![],
        }
    }

    #[test]
    fn media_complet_pour_chaque_installateur() {
        let secret = "un-mot-de-passe-secret";
        let h = hash_password(secret);
        let reg = Regional::new("fr_FR.UTF-8", "Europe/Paris", "fr", "").unwrap();
        let efi = vec![
            ("BOOTAA64.EFI".to_string(), vec![1u8; 70_000]),
            ("GRUBAA64.EFI".to_string(), vec![2u8; 90_000]),
        ];
        for i in [
            Installer::Debian,
            Installer::Kali,
            Installer::Ubuntu,
            Installer::Fedora,
        ] {
            let plan = Plan {
                installer: i,
                hostname: "vm",
                username: "louis",
                password_hash: &h,
                regional: &reg,
                desktop: Some(DesktopSeed {
                    kind: "gnome",
                    keyboard: "fr",
                    autologin: true,
                }),
                agent: true,
                iso_label: "Fedora-E-dvd-aarch64-45",
            };
            let iso = build(&plan, &info(i), &efi, Some(&[7u8; 5000])).unwrap();
            let mut r = IsoReader::new(Cursor::new(iso.clone())).unwrap();
            assert!(r.label().eq_ignore_ascii_case(i.media_label()));
            assert_eq!(r.read_file("/fv-agent", 1 << 20).unwrap().len(), 5000);
            // GRUB lit sa configuration sur le CD lui-même, pas seulement dans l'image FAT.
            for p in [
                "/EFI/BOOT/BOOTAA64.EFI",
                "/EFI/debian/grub.cfg",
                "/EFI/ubuntu/grub.cfg",
                "/EFI/BOOT/grub.cfg",
                "/boot/grub/grub.cfg",
                "/FV-ANSW",
            ] {
                assert!(r.exists(p), "{p} absent de l'arbre ISO");
            }
            let sh = String::from_utf8(r.read_file("/fv.sh", 1 << 20).unwrap()).unwrap();
            assert!(sh.contains("target-setup"));
            match i {
                Installer::Ubuntu => {
                    assert!(r.exists("/user-data") && r.exists("/meta-data"));
                }
                Installer::Fedora => assert!(r.exists("/ks.cfg")),
                _ => assert!(!r.exists("/user-data") && !r.exists("/ks.cfg")),
            }
            let imgs = r.boot_images();
            assert_eq!(imgs.len(), 1);
            let bytes = r.read_boot_image(&imgs[0], 64 << 20).unwrap();
            let fat = FatReader::new(&bytes).unwrap();
            assert_eq!(
                fat.read("EFI/BOOT/BOOTAA64.EFI").unwrap().unwrap().len(),
                70_000
            );
            assert_eq!(
                fat.read("EFI/BOOT/GRUBAA64.EFI").unwrap().unwrap().len(),
                90_000
            );
            let cfg = String::from_utf8(fat.read("EFI/BOOT/GRUB.CFG").unwrap().unwrap()).unwrap();
            for d in ["EFI/UBUNTU", "EFI/DEBIAN", "EFI/FEDORA", "BOOT/GRUB"] {
                assert!(fat.read(&format!("{d}/GRUB.CFG")).unwrap().is_some(), "{d}");
            }
            assert!(cfg.contains("set timeout=0") && cfg.contains("boot\n"));
            assert!(cfg.contains(&format!(
                "search --no-floppy --file --set=isoroot {}",
                info(i).kernel.unwrap()
            )));
            // Jamais le hachage ni le mot de passe sur la ligne de commande du noyau.
            assert!(!cfg.contains(&h) && !cfg.contains(secret), "{cfg}");
            assert!(fat.read("FV-ANSW").unwrap().is_some());
            let has_extra = fat.read("PRESEED.GZ").unwrap().is_some();
            assert_eq!(has_extra, matches!(i, Installer::Debian | Installer::Kali));
            assert_eq!(cfg.contains("PRESEED.GZ"), has_extra);
            if i == Installer::Fedora {
                assert!(cfg.contains("inst.stage2=hd:LABEL=Fedora-E-dvd-aarch64-45"));
                assert!(cfg.contains("inst.ks=hd:LABEL=OEMDRV:/ks.cfg"));
            }
            // Le secret en clair n'est nulle part dans l'ISO entière (même le gzip).
            assert!(!iso.windows(secret.len()).any(|w| w == secret.as_bytes()));
        }
    }

    #[test]
    fn refus() {
        let h = hash_password("x");
        let reg = Regional::new("fr_FR.UTF-8", "Europe/Paris", "fr", "").unwrap();
        let plan = Plan {
            installer: Installer::Ubuntu,
            hostname: "vm",
            username: "louis",
            password_hash: &h,
            regional: &reg,
            desktop: None,
            agent: false,
            iso_label: "x",
        };
        let efi = vec![("BOOTAA64.EFI".to_string(), vec![1u8; 10])];
        assert!(build(&plan, &info(Installer::Ubuntu), &efi, None).is_ok());
        assert!(build(&plan, &info(Installer::Ubuntu), &[], None).is_err());
        assert!(build(&plan, &info(Installer::Debian), &efi, None).is_err());
        assert!(build(&plan, &info(Installer::Ubuntu), &efi, Some(&[1])).is_err());
        let mut bad = info(Installer::Ubuntu);
        bad.kernel = Some("/x y".into());
        assert!(build(&plan, &bad, &efi, None).is_err());
    }
}
