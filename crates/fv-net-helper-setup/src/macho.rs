//! Lecture minimale d'un exécutable Mach-O 64 bits, pour remplacer `file`, `otool -L` et `nm`
//! du script d'installation. Du Rust pur, sur un tampon en mémoire (jamais de lecture hors borne).

const MH_MAGIC_64: u32 = 0xfeed_facf;
const CPU_TYPE_ARM64: u32 = 0x0100_000c;
const MH_EXECUTE: u32 = 2;
const LC_SYMTAB: u32 = 0x2;
const LC_LOAD_DYLIB: u32 = 0xc;
const LC_LAZY_LOAD_DYLIB: u32 = 0x20;
const LC_LOAD_WEAK_DYLIB: u32 = 0x8000_0018;
const LC_REEXPORT_DYLIB: u32 = 0x8000_001f;
const LC_LOAD_UPWARD_DYLIB: u32 = 0x8000_0023;
const HEADER_SIZE: usize = 32;
const MAX_CMDS: u32 = 4096;

fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        b.get(off..off.checked_add(4)?)?.try_into().ok()?,
    ))
}

/// Ce que l'installateur contrôle d'un Mach-O.
#[derive(Debug, PartialEq, Eq)]
pub struct MachInfo {
    /// Chemins des bibliothèques liées (`otool -L`).
    pub dylibs: Vec<String>,
    /// Noms des symboles de la table (`nm`), tels quels (`_vmnet_start_interface`).
    pub symbols: Vec<String>,
}

/// Analyse un exécutable Mach-O arm64 mince. Refuse tout le reste (autre architecture, binaire
/// universel, bibliothèque, fichier tronqué ou incohérent).
pub fn parse_arm64_executable(b: &[u8]) -> Result<MachInfo, String> {
    let magic = u32_at(b, 0).ok_or("fichier trop court")?;
    if magic != MH_MAGIC_64 {
        return Err("pas un exécutable Mach-O 64 bits (little-endian) : ni binaire universel ni autre format accepté".into());
    }
    if u32_at(b, 4) != Some(CPU_TYPE_ARM64) {
        return Err("pas un exécutable arm64".into());
    }
    if u32_at(b, 12) != Some(MH_EXECUTE) {
        return Err("pas un exécutable (type de fichier Mach-O différent de EXECUTE)".into());
    }
    let ncmds = u32_at(b, 16).ok_or("en-tête tronqué")?;
    let sizeofcmds = u32_at(b, 20).ok_or("en-tête tronqué")? as usize;
    if ncmds == 0 || ncmds > MAX_CMDS {
        return Err("nombre de commandes de chargement incohérent".into());
    }
    let end = HEADER_SIZE
        .checked_add(sizeofcmds)
        .filter(|&e| e <= b.len())
        .ok_or("commandes de chargement hors du fichier")?;
    let mut info = MachInfo {
        dylibs: Vec::new(),
        symbols: Vec::new(),
    };
    let mut off = HEADER_SIZE;
    for _ in 0..ncmds {
        let cmd = u32_at(b, off).ok_or("commande tronquée")?;
        let size = u32_at(b, off + 4).ok_or("commande tronquée")? as usize;
        if size < 8 || size % 4 != 0 || off + size > end {
            return Err("taille de commande de chargement incohérente".into());
        }
        let body = &b[off..off + size];
        match cmd {
            LC_LOAD_DYLIB | LC_LAZY_LOAD_DYLIB | LC_LOAD_WEAK_DYLIB | LC_REEXPORT_DYLIB
            | LC_LOAD_UPWARD_DYLIB => {
                let name_off = u32_at(body, 8).ok_or("bibliothèque tronquée")? as usize;
                let name = body
                    .get(name_off..)
                    .ok_or("nom de bibliothèque hors borne")?;
                let n = name
                    .iter()
                    .position(|&c| c == 0)
                    .ok_or("nom de bibliothèque non terminé")?;
                info.dylibs
                    .push(String::from_utf8_lossy(&name[..n]).into_owned());
            }
            LC_SYMTAB => {
                let symoff = u32_at(body, 8).ok_or("table des symboles tronquée")? as usize;
                let nsyms = u32_at(body, 12).ok_or("table des symboles tronquée")? as usize;
                let stroff = u32_at(body, 16).ok_or("table des symboles tronquée")? as usize;
                let strsize = u32_at(body, 20).ok_or("table des symboles tronquée")? as usize;
                let strtab = stroff
                    .checked_add(strsize)
                    .and_then(|e| b.get(stroff..e))
                    .ok_or("table de chaînes hors du fichier")?;
                let symtab_len = nsyms
                    .checked_mul(16)
                    .ok_or("table des symboles trop grande")?;
                let syms = symoff
                    .checked_add(symtab_len)
                    .and_then(|e| b.get(symoff..e))
                    .ok_or("table des symboles hors du fichier")?;
                for s in syms.chunks_exact(16) {
                    let strx = u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize;
                    if let Some(name) = strtab.get(strx..) {
                        if let Some(n) = name.iter().position(|&c| c == 0) {
                            info.symbols
                                .push(String::from_utf8_lossy(&name[..n]).into_owned());
                        }
                    }
                }
            }
            _ => {}
        }
        off += size;
    }
    Ok(info)
}

/// Contrôles de l'installateur sur le binaire à installer (équivalents de `file`, `otool -L`,
/// `nm` du script) : Mach-O arm64, aucune bibliothèque hors `/usr/lib/` et `/System/`, appel à vmnet
/// vmnet lié et appelé.
pub fn verify_helper_binary(b: &[u8]) -> Result<(), String> {
    let info = parse_arm64_executable(b)?;
    let bad: Vec<&str> = info
        .dylibs
        .iter()
        .map(String::as_str)
        .filter(|d| !(d.starts_with("/usr/lib/") || d.starts_with("/System/")) || d.contains(".."))
        .collect();
    if !bad.is_empty() {
        return Err(format!(
            "dépendances dynamiques refusées (le démon root ne charge rien hors du système) : {}",
            bad.join(" ")
        ));
    }
    if !info.symbols.iter().any(|s| s == "_vmnet_start_interface") {
        return Err(
            "binaire sans appel à vmnet (_vmnet_start_interface absent ; cargo xtask net-helper)"
                .into(),
        );
    }
    if !info.dylibs.iter().any(|d| d.contains("vmnet.framework")) {
        return Err("vmnet.framework n'est pas lié".into());
    }
    Ok(())
}

/// Fabrique de faux Mach-O pour les tests (ici et dans les tests d'intégration).
#[doc(hidden)]
pub mod forge {
    use super::*;

    pub fn macho(cputype: u32, filetype: u32, dylibs: &[&str], symbols: &[&str]) -> Vec<u8> {
        let mut cmds: Vec<u8> = Vec::new();
        let mut ncmds = 0u32;
        for d in dylibs {
            let mut name = d.as_bytes().to_vec();
            name.push(0);
            while name.len() % 8 != 0 {
                name.push(0);
            }
            let size = 24 + name.len();
            cmds.extend(LC_LOAD_DYLIB.to_le_bytes());
            cmds.extend((size as u32).to_le_bytes());
            cmds.extend(24u32.to_le_bytes());
            cmds.extend([0u8; 12]);
            cmds.extend(name);
            ncmds += 1;
        }
        // Table des symboles : après l'en-tête et toutes les commandes.
        let symtab_cmd_size = 24usize;
        let sym_off = HEADER_SIZE + cmds.len() + symtab_cmd_size;
        let mut strtab = vec![0u8];
        let mut nlist = Vec::new();
        for s in symbols {
            nlist.extend((strtab.len() as u32).to_le_bytes());
            nlist.extend([0u8; 12]);
            strtab.extend(s.as_bytes());
            strtab.push(0);
        }
        let str_off = sym_off + nlist.len();
        cmds.extend(LC_SYMTAB.to_le_bytes());
        cmds.extend((symtab_cmd_size as u32).to_le_bytes());
        cmds.extend((sym_off as u32).to_le_bytes());
        cmds.extend((symbols.len() as u32).to_le_bytes());
        cmds.extend((str_off as u32).to_le_bytes());
        cmds.extend((strtab.len() as u32).to_le_bytes());
        ncmds += 1;
        let mut b = Vec::new();
        b.extend(MH_MAGIC_64.to_le_bytes());
        b.extend(cputype.to_le_bytes());
        b.extend(0u32.to_le_bytes());
        b.extend(filetype.to_le_bytes());
        b.extend(ncmds.to_le_bytes());
        b.extend((cmds.len() as u32).to_le_bytes());
        b.extend([0u8; 8]);
        b.extend(cmds);
        b.extend(nlist);
        b.extend(strtab);
        b
    }

    /// Un assistant correct : arm64, vmnet et libSystem, `_vmnet_start_interface` importé.
    pub fn good_helper() -> Vec<u8> {
        macho(
            CPU_TYPE_ARM64,
            MH_EXECUTE,
            &[
                "/usr/lib/libSystem.B.dylib",
                "/System/Library/Frameworks/vmnet.framework/Versions/A/vmnet",
            ],
            &["_main", "_vmnet_start_interface"],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::forge::*;
    use super::*;

    #[test]
    fn assistant_correct_accepte() {
        let b = good_helper();
        let i = parse_arm64_executable(&b).unwrap();
        assert_eq!(i.dylibs.len(), 2);
        assert!(i.symbols.contains(&"_vmnet_start_interface".to_string()));
        verify_helper_binary(&b).unwrap();
    }

    #[test]
    fn mauvaise_architecture_ou_format_refuse() {
        let x86 = macho(
            0x0100_0007,
            MH_EXECUTE,
            &["/usr/lib/libSystem.B.dylib"],
            &["_vmnet_start_interface"],
        );
        assert!(verify_helper_binary(&x86).unwrap_err().contains("arm64"));
        let lib = macho(
            CPU_TYPE_ARM64,
            6,
            &["/usr/lib/libSystem.B.dylib"],
            &["_vmnet_start_interface"],
        );
        assert!(verify_helper_binary(&lib).is_err());
        // Binaire universel, ELF, script, vide.
        assert!(verify_helper_binary(&[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 2]).is_err());
        assert!(verify_helper_binary(b"\x7fELF\x02\x01\x01\0").is_err());
        assert!(verify_helper_binary(b"#!/bin/sh\necho x\n").is_err());
        assert!(verify_helper_binary(&[]).is_err());
    }

    #[test]
    fn bibliotheque_hors_systeme_refusee() {
        for lib in [
            "/opt/homebrew/lib/libssl.dylib",
            "@rpath/libx.dylib",
            "/Users/x/lib.dylib",
            "/usr/lib/../../tmp/evil.dylib",
            "libfoo.dylib",
        ] {
            let b = macho(
                CPU_TYPE_ARM64,
                MH_EXECUTE,
                &[
                    "/usr/lib/libSystem.B.dylib",
                    lib,
                    "/System/Library/Frameworks/vmnet.framework/vmnet",
                ],
                &["_vmnet_start_interface"],
            );
            let e = verify_helper_binary(&b).unwrap_err();
            assert!(e.contains("dépendances dynamiques refusées"), "{lib} : {e}");
        }
    }

    #[test]
    fn appel_vmnet_obligatoire() {
        let b = macho(
            CPU_TYPE_ARM64,
            MH_EXECUTE,
            &[
                "/usr/lib/libSystem.B.dylib",
                "/System/Library/Frameworks/vmnet.framework/vmnet",
            ],
            &["_main"],
        );
        assert!(verify_helper_binary(&b)
            .unwrap_err()
            .contains("appel à vmnet"));
        let b = macho(
            CPU_TYPE_ARM64,
            MH_EXECUTE,
            &["/usr/lib/libSystem.B.dylib"],
            &["_vmnet_start_interface"],
        );
        assert!(verify_helper_binary(&b)
            .unwrap_err()
            .contains("vmnet.framework"));
    }

    #[test]
    fn fichiers_tronques_ou_hostiles_sans_panique() {
        let good = good_helper();
        for n in 0..good.len() {
            let _ = parse_arm64_executable(&good[..n]);
        }
        // Tailles et décalages absurdes.
        let mut b = good.clone();
        b[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_arm64_executable(&b).is_err());
        let mut b = good.clone();
        b[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_arm64_executable(&b).is_err());
        let mut b = good;
        b[36..40].copy_from_slice(&3u32.to_le_bytes()); // taille de commande non multiple de 4
        assert!(parse_arm64_executable(&b).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn executable_du_systeme_est_lu() {
        // Un exécutable système réel (peut être universel arm64e/x86_64 : refus propre, jamais de panique).
        let b = std::fs::read("/usr/bin/true").unwrap();
        let _ = parse_arm64_executable(&b);
    }
}
