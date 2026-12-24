//! Reconnaissance d'une ISO d'installateur Linux : étiquette, `.disk/info`, `.treeinfo`, noyau
//! et initrd de l'installateur, fichiers EFI. Lecture seule et bornée (voir [`crate::isoread`]).

use std::io::{Read, Seek};
use std::path::Path;

use super::{Arch, Installer};
use crate::fatimg::FatReader;
use crate::isoread::IsoReader;
use crate::ImageError;

/// Ce que l'on sait d'une ISO.
#[derive(Debug, Clone)]
pub struct IsoInfo {
    pub label: String,
    /// Description lisible (première ligne de `.disk/info`, ou nom et version de `.treeinfo`).
    pub description: String,
    pub installer: Option<Installer>,
    pub arch: Arch,
    /// Noyau et initrd de l'installateur (chemins dans l'ISO, avec `/` initial).
    pub kernel: Option<String>,
    pub initrd: Option<String>,
    /// Raisons pour lesquelles l'installation automatique est impossible (vide : possible).
    pub blockers: Vec<String>,
}

impl IsoInfo {
    /// L'installation automatique est possible.
    pub fn supported(&self) -> bool {
        self.installer.is_some() && self.blockers.is_empty()
    }

    /// Phrase à montrer à l'utilisateur.
    pub fn message(&self) -> String {
        match (self.installer, self.blockers.is_empty()) {
            (Some(i), true) => format!(
                "ISO reconnue : {} ({}). Installation automatique possible ({}).",
                self.description,
                i.label(),
                i.answer_format()
            ),
            (Some(_), false) => format!(
                "ISO reconnue : {}, mais l'installation automatique est impossible : {}. \
                 L'installation assistée (manuelle) reste possible.",
                self.description,
                self.blockers.join(" ; ")
            ),
            (None, _) => format!(
                "ISO non reconnue{} : {}. L'installation automatique n'est pas disponible ; \
                 l'installation assistée (manuelle) reste possible.",
                if self.label.is_empty() {
                    String::new()
                } else {
                    format!(" (« {} »)", self.label)
                },
                self.blockers.join(" ; ")
            ),
        }
    }
}

fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect::<String>()
        .trim()
        .to_string()
}

fn arch_of_text(t: &str) -> Arch {
    let l = t.to_ascii_lowercase();
    if l.contains("arm64") || l.contains("aarch64") {
        Arch::Aarch64
    } else if l.contains("amd64") || l.contains("x86_64") || l.contains("x86-64") {
        Arch::X86_64
    } else {
        Arch::Unknown
    }
}

/// Valeur d'une clé d'un fichier INI (`.treeinfo`), première occurrence.
fn ini_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == key).then(|| v.trim().to_string())
    })
}

/// Premier couple (noyau, initrd) d'un `grub.cfg`.
pub fn grub_cfg_pair(text: &str) -> Option<(String, String)> {
    let mut kernel = None;
    let mut initrd = None;
    for l in text.lines() {
        let mut w = l.split_whitespace();
        match w.next() {
            Some("linux" | "linuxefi") if kernel.is_none() => {
                kernel = w.next().map(strip_root);
            }
            Some("initrd" | "initrdefi") if kernel.is_some() && initrd.is_none() => {
                initrd = w.next().map(strip_root);
            }
            _ => {}
        }
    }
    Some((kernel?, initrd?)).filter(|(k, i)| k.starts_with('/') && i.starts_with('/'))
}

fn strip_root(p: &str) -> String {
    match p.strip_prefix('(') {
        Some(r) => r.split_once(')').map(|x| x.1).unwrap_or(r).to_string(),
        None => p.to_string(),
    }
}

fn candidates(i: Installer) -> &'static [(&'static str, &'static str)] {
    match i {
        Installer::Debian | Installer::Kali => &[
            ("/install.a64/vmlinuz", "/install.a64/initrd.gz"),
            ("/install/vmlinuz", "/install/initrd.gz"),
            ("/install.arm64/vmlinuz", "/install.arm64/initrd.gz"),
        ],
        Installer::Ubuntu => &[("/casper/vmlinuz", "/casper/initrd")],
        Installer::Fedora => &[("/images/pxeboot/vmlinuz", "/images/pxeboot/initrd.img")],
    }
}

/// Reconnaît l'ISO `path`.
pub fn inspect(path: &Path) -> Result<IsoInfo, ImageError> {
    let mut r = IsoReader::open(path)?;
    Ok(inspect_reader(&mut r))
}

pub fn inspect_reader<R: Read + Seek>(r: &mut IsoReader<R>) -> IsoInfo {
    let label = r.label().to_string();
    let disk_info = r.read_text("/.disk/info").unwrap_or_default();
    let treeinfo = r.read_text("/.treeinfo").unwrap_or_default();
    let first_line = disk_info.lines().next().unwrap_or("");
    let tree_name = ini_value(&treeinfo, "name").or_else(|| ini_value(&treeinfo, "family"));
    let description = if !first_line.trim().is_empty() {
        clean(first_line)
    } else if let Some(n) = &tree_name {
        let v = ini_value(&treeinfo, "version").unwrap_or_default();
        let a = ini_value(&treeinfo, "arch").unwrap_or_default();
        clean(&format!("{n} {v} {a}"))
    } else {
        clean(&label)
    };
    let lower_info = first_line.to_ascii_lowercase();
    let lower_label = label.to_ascii_lowercase();
    let tree_family = ini_value(&treeinfo, "family")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let installer = if tree_family.contains("fedora") || lower_label.starts_with("fedora") {
        Some(Installer::Fedora)
    } else if lower_info.starts_with("ubuntu") || lower_label.starts_with("ubuntu") {
        Some(Installer::Ubuntu)
    } else if lower_info.starts_with("kali") || lower_label.starts_with("kali") {
        Some(Installer::Kali)
    } else if lower_info.starts_with("debian") || lower_label.starts_with("debian") {
        Some(Installer::Debian)
    } else {
        None
    };
    // Architecture : fichiers EFI d'abord (le plus sûr), puis les textes.
    let has_a64 = r.exists("/EFI/BOOT/BOOTAA64.EFI");
    let has_x64 = r.exists("/EFI/BOOT/BOOTX64.EFI");
    let text_arch = [
        arch_of_text(&disk_info),
        arch_of_text(&ini_value(&treeinfo, "arch").unwrap_or_default()),
        arch_of_text(&label),
    ]
    .into_iter()
    .find(|a| *a != Arch::Unknown)
    .unwrap_or(Arch::Unknown);
    let arch = match (has_a64, has_x64) {
        (true, _) => Arch::Aarch64,
        (false, true) => Arch::X86_64,
        _ => text_arch,
    };

    let mut blockers = Vec::new();
    let mut kernel = None;
    let mut initrd = None;
    match installer {
        None => {
            blockers.push(
                "ni Debian, Kali, Ubuntu Server ni Fedora (pas de .disk/info ni de .treeinfo \
                 reconnaissable)"
                    .to_string(),
            );
        }
        Some(inst) => {
            if arch == Arch::X86_64 {
                blockers.push(
                    "ISO x86_64 : Ferrovisor ne virtualise que l'ARM64 (Apple Silicon), il faut \
                     l'ISO arm64/aarch64 de la distribution"
                        .to_string(),
                );
            }
            match inst {
                Installer::Ubuntu if !lower_info.contains("server") => blockers.push(
                    "seule l'ISO Ubuntu Server (Subiquity) est prise en charge, pas Ubuntu \
                     Desktop"
                        .to_string(),
                ),
                Installer::Debian | Installer::Kali
                    if lower_info.contains("live") || lower_label.contains("live") =>
                {
                    blockers.push(
                        "ISO « live » (installateur graphique Calamares) : prenez l'image \
                         netinst ou l'installateur"
                            .to_string(),
                    )
                }
                _ => {}
            }
            // Noyau et initrd de l'installateur : candidats connus, puis premier couple du
            // grub.cfg de l'ISO.
            for (k, i) in candidates(inst) {
                if r.exists(k) && r.exists(i) {
                    kernel = Some((*k).to_string());
                    initrd = Some((*i).to_string());
                    break;
                }
            }
            if kernel.is_none() && inst != Installer::Fedora {
                for cfg in ["/boot/grub/grub.cfg", "/EFI/BOOT/grub.cfg"] {
                    if let Some((k, i)) = r.read_text(cfg).as_deref().and_then(grub_cfg_pair) {
                        if r.exists(&k) && r.exists(&i) {
                            kernel = Some(k);
                            initrd = Some(i);
                            break;
                        }
                    }
                }
            }
            if kernel.is_none() {
                blockers.push(format!(
                    "noyau et initrd de l'installateur introuvables dans l'ISO (cherché : {})",
                    candidates(inst)
                        .iter()
                        .map(|c| c.0)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if arch != Arch::X86_64 && !has_a64 && !has_efi_image(r) {
                blockers.push("l'ISO n'a pas de démarrage UEFI arm64".to_string());
            }
        }
    }
    IsoInfo {
        label,
        description,
        installer,
        arch,
        kernel,
        initrd,
        blockers,
    }
}

fn has_efi_image<R: Read + Seek>(r: &mut IsoReader<R>) -> bool {
    r.boot_images().iter().any(|b| b.platform == 0xEF)
        || [
            "/boot/grub/efi.img",
            "/images/efiboot.img",
            "/images/efidisk.img",
        ]
        .iter()
        .any(|p| r.exists(p))
}

const MAX_EFI_FILE: u64 = 16 << 20;
const MAX_EFI_TOTAL: usize = 40 << 20;

/// Fichiers EFI (`EFI/BOOT/*.EFI`) de l'ISO : shim, GRUB signé, MokManager. Source : l'arbre de
/// l'ISO, sinon l'image FAT El Torito (ou `boot/grub/efi.img`, `images/efiboot.img`).
pub fn collect_efi<R: Read + Seek>(
    r: &mut IsoReader<R>,
) -> Result<Vec<(String, Vec<u8>)>, ImageError> {
    let ok_name = |n: &str| {
        let l = n.to_ascii_lowercase();
        l.ends_with(".efi") && l.len() <= 12 && l[..l.len() - 4].len() <= 8
    };
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    let mut total = 0usize;
    if let Ok(list) = r.list_dir("/EFI/BOOT") {
        for e in list.into_iter().filter(|e| !e.is_dir && ok_name(&e.name)) {
            if total > MAX_EFI_TOTAL || out.len() >= 8 {
                break;
            }
            let data = r.read_file(&format!("/EFI/BOOT/{}", e.name), MAX_EFI_FILE)?;
            total += data.len();
            out.push((e.name.to_ascii_uppercase(), data));
        }
    }
    if !out.iter().any(|(n, _)| n == "BOOTAA64.EFI") {
        out.clear();
        total = 0;
        // Une image à la fois : une ISO peut en annoncer des dizaines de 64 Mio.
        let boot: Vec<_> = r
            .boot_images()
            .into_iter()
            .filter(|b| b.platform == 0xEF)
            .take(8)
            .collect();
        let files = [
            "/boot/grub/efi.img",
            "/images/efiboot.img",
            "/images/efidisk.img",
        ];
        for i in 0..boot.len() + files.len() {
            let img = match boot.get(i) {
                Some(b) => r.read_boot_image(b, 64 << 20),
                None => r.read_file(files[i - boot.len()], 64 << 20),
            };
            let Ok(img) = img else { continue };
            let Ok(fat) = FatReader::new(&img) else {
                continue;
            };
            let Ok(list) = fat.list("EFI/BOOT") else {
                continue;
            };
            for e in list.into_iter().filter(|e| !e.is_dir && ok_name(&e.name)) {
                if total > MAX_EFI_TOTAL || out.len() >= 8 {
                    break;
                }
                if let Ok(Some(data)) = fat.read(&format!("EFI/BOOT/{}", e.name)) {
                    total += data.len();
                    out.push((e.name.to_ascii_uppercase(), data));
                }
            }
            if out.iter().any(|(n, _)| n == "BOOTAA64.EFI") {
                break;
            }
            out.clear();
            total = 0;
        }
    }
    if out.iter().any(|(n, _)| n == "BOOTAA64.EFI") {
        Ok(out)
    } else {
        Err(super::invalid(
            "BOOTAA64.EFI (shim ou GRUB signé) introuvable dans l'ISO : démarrage UEFI arm64 absent",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iso9660::{self, IsoFile};
    use std::io::Cursor;

    fn iso(label: &str, files: &[(&str, &[u8])]) -> IsoReader<Cursor<Vec<u8>>> {
        let f: Vec<IsoFile> = files
            .iter()
            .map(|(n, d)| IsoFile { name: n, data: d })
            .collect();
        IsoReader::new(Cursor::new(iso9660::build(label, &f).unwrap())).unwrap()
    }

    #[test]
    fn grub_cfg() {
        let t = "menuentry 'x' {\n linux /install.a64/vmlinuz --- quiet\n initrd /install.a64/initrd.gz\n}\n";
        assert_eq!(
            grub_cfg_pair(t),
            Some((
                "/install.a64/vmlinuz".into(),
                "/install.a64/initrd.gz".into()
            ))
        );
        assert_eq!(
            grub_cfg_pair("linux ($root)/casper/vmlinuz a\ninitrd ($root)/casper/initrd\n"),
            Some(("/casper/vmlinuz".into(), "/casper/initrd".into()))
        );
        assert_eq!(grub_cfg_pair("rien"), None);
    }

    #[test]
    fn iso_inconnue() {
        let mut r = iso("ALPINE", &[("a", b"x")]);
        let i = inspect_reader(&mut r);
        assert!(!i.supported() && i.installer.is_none());
        assert!(i.message().contains("manuelle"), "{}", i.message());
    }

    #[test]
    fn iso_x86_refusee() {
        let mut r = iso(
            "d",
            &[(".disk/info", b"Debian GNU/Linux 13 amd64 NETINST\n")],
        );
        let i = inspect_reader(&mut r);
        assert_eq!(i.installer, Some(Installer::Debian));
        assert_eq!(i.arch, Arch::X86_64);
        assert!(!i.supported());
        assert!(i.message().contains("x86_64"), "{}", i.message());
    }

    #[test]
    fn debian_arm64_reconnu() {
        let mut r = iso(
            "Debian 13.8.0 arm64 n",
            &[
                (
                    ".disk/info",
                    b"Debian GNU/Linux 13.8.0 \"Trixie\" - Official arm64 NETINST\n",
                ),
                ("install.a64/vmlinuz", b"k"),
                ("install.a64/initrd.gz", b"i"),
                ("EFI/boot/bootaa64.efi", b"shim"),
                ("EFI/boot/grubaa64.efi", b"grub"),
            ],
        );
        let i = inspect_reader(&mut r);
        assert!(i.supported(), "{:?}", i.blockers);
        assert_eq!(i.arch, Arch::Aarch64);
        assert_eq!(i.kernel.as_deref(), Some("/install.a64/vmlinuz"));
        let efi = collect_efi(&mut r).unwrap();
        let names: Vec<_> = efi.iter().map(|e| e.0.as_str()).collect();
        assert!(
            names.contains(&"BOOTAA64.EFI") && names.contains(&"GRUBAA64.EFI"),
            "{names:?}"
        );
    }

    #[test]
    fn ubuntu_desktop_refuse_serveur_accepte() {
        let files = |info: &'static [u8]| {
            iso(
                "Ubuntu-Server 26.04 LTS arm64",
                &[
                    (".disk/info", info),
                    ("casper/vmlinuz", b"k"),
                    ("casper/initrd", b"i"),
                    ("EFI/boot/bootaa64.efi", b"s"),
                ],
            )
        };
        let i = inspect_reader(&mut files(
            b"Ubuntu-Server 26.04 LTS \"R\" - Release arm64 (2026)\n",
        ));
        assert!(i.supported(), "{:?}", i.blockers);
        let i = inspect_reader(&mut files(b"Ubuntu 26.04 LTS \"R\" - Release arm64\n"));
        assert!(
            !i.supported() && i.message().contains("Server"),
            "{}",
            i.message()
        );
    }

    #[test]
    fn fedora_treeinfo() {
        let mut r = iso(
            "Fedora-E-dvd-aarch64-45",
            &[
                (".treeinfo", b"[general]\nfamily = Fedora\nname = Fedora-Everything 45\nversion = 45\narch = aarch64\n"),
                ("images/pxeboot/vmlinuz", b"k"),
                ("images/pxeboot/initrd.img", b"i"),
                ("EFI/BOOT/BOOTAA64.EFI", b"s"),
            ],
        );
        let i = inspect_reader(&mut r);
        assert_eq!(i.installer, Some(Installer::Fedora));
        assert!(i.supported(), "{:?}", i.blockers);
        assert_eq!(i.arch, Arch::Aarch64);
    }

    #[test]
    fn efi_dans_l_image_fat_de_l_iso() {
        use crate::fatimg::FatBuilder;
        let mut f = FatBuilder::new("efi");
        f.add_file("EFI/BOOT/BOOTAA64.EFI", b"shim".to_vec())
            .unwrap();
        f.add_file("EFI/BOOT/grubaa64.efi", b"grub".to_vec())
            .unwrap();
        let fat = f.build().unwrap();
        let mut r = iso(
            "DEBIAN",
            &[
                (".disk/info", b"Debian x arm64\n"),
                ("boot/grub/efi.img", &fat),
            ],
        );
        let efi = collect_efi(&mut r).unwrap();
        assert_eq!(efi.len(), 2);
        // Sans aucun démarrage UEFI : erreur claire.
        let mut r = iso("DEBIAN", &[(".disk/info", b"Debian x arm64\n")]);
        assert!(collect_efi(&mut r).is_err());
    }
}
