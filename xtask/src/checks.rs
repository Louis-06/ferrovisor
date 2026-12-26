//! Contrôles des binaires produits, par la crate `object` (plus de `od`, `grep -a`, `objdump`,
//! `file`, `otool`, `nm`). Fonctions pures sur des octets : testées avec de faux binaires.

use object::elf;
use object::pe;
use object::read::elf::{ElfFile64, FileHeader, ProgramHeader};
use object::read::macho::{LoadCommandVariant, MachOFile64};
use object::read::pe::{ImageNtHeaders, PeFile64};
use object::{Endian, Endianness, LittleEndian as LE, Object, ObjectSymbol};

/// DLL système que l'agent Windows peut importer (en minuscules ; `api-ms-win-*.dll` en plus).
pub const ALLOWED_DLLS: &[&str] = &[
    "kernel32.dll",
    "user32.dll",
    "gdi32.dll",
    "advapi32.dll",
    "ntdll.dll",
    "mpr.dll",
    "userenv.dll",
    "wtsapi32.dll",
    "netapi32.dll",
    "ole32.dll",
    "oleaut32.dll",
    "setupapi.dll",
    "shell32.dll",
    "combase.dll",
    "dwmapi.dll",
    "version.dll",
];

pub fn dll_allowed(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ALLOWED_DLLS.contains(&n.as_str()) || (n.starts_with("api-ms-win-") && n.ends_with(".dll"))
}

/// Exécutable ELF 64 bits little-endian AArch64, **statique** (aucun segment `PT_INTERP`).
pub fn check_elf_static_aarch64(data: &[u8]) -> Result<(), String> {
    let elf = ElfFile64::<Endianness>::parse(data)
        .map_err(|_| "n'est pas un exécutable ELF 64 bits".to_string())?;
    let e = elf.endian();
    if e.is_big_endian() {
        return Err("n'est pas un ELF 64 bits little-endian".into());
    }
    let h = elf.elf_header();
    if h.e_machine(e) != elf::EM_AARCH64 {
        return Err(format!(
            "n'est pas pour AArch64 (machine ELF {})",
            h.e_machine(e)
        ));
    }
    if !matches!(h.e_type(e), elf::ET_EXEC | elf::ET_DYN) {
        return Err("n'est pas un exécutable (type ELF)".into());
    }
    for ph in elf.elf_program_headers() {
        if ph.p_type(e) == elf::PT_INTERP {
            return Err("réclame un chargeur dynamique (PT_INTERP) : il doit être statique".into());
        }
        if ph.p_type(e) == elf::PT_DYNAMIC {
            return Err(
                "contient un segment dynamique (PT_DYNAMIC) : il doit être statique".into(),
            );
        }
    }
    Ok(())
}

/// DLL importées d'un exécutable PE (ARM64), en comptant les importations différées.
pub fn pe_imported_dlls(data: &[u8]) -> Result<Vec<String>, String> {
    let pe = PeFile64::parse(data).map_err(|e| format!("n'est pas un exécutable PE32+ : {e}"))?;
    let machine = pe.nt_headers().file_header().machine.get(LE);
    if machine != pe::IMAGE_FILE_MACHINE_ARM64 {
        return Err(format!(
            "n'est pas pour ARM64 Windows (machine PE {machine:#x})"
        ));
    }
    let mut dlls: Vec<String> = Vec::new();
    if let Some(table) = pe
        .import_table()
        .map_err(|e| format!("table d'importation illisible : {e}"))?
    {
        let mut it = table
            .descriptors()
            .map_err(|e| format!("descripteurs d'importation illisibles : {e}"))?;
        while let Some(d) = it
            .next()
            .map_err(|e| format!("descripteur illisible : {e}"))?
        {
            let name = table
                .name(d.name.get(LE))
                .map_err(|e| format!("nom de DLL illisible : {e}"))?;
            dlls.push(String::from_utf8_lossy(name).into_owned());
        }
    }
    if let Some(table) = pe
        .data_directories()
        .delay_load_import_table(data, &pe.section_table())
        .map_err(|e| format!("importations différées illisibles : {e}"))?
    {
        let mut it = table
            .descriptors()
            .map_err(|e| format!("descripteurs différés illisibles : {e}"))?;
        while let Some(d) = it
            .next()
            .map_err(|e| format!("descripteur différé illisible : {e}"))?
        {
            let name = table
                .name(d.dll_name_rva.get(LE))
                .map_err(|e| format!("nom de DLL différée illisible : {e}"))?;
            dlls.push(String::from_utf8_lossy(name).into_owned());
        }
    }
    dlls.sort();
    dlls.dedup();
    Ok(dlls)
}

/// L'agent Windows n'importe que des DLL système de la liste. Renvoie les DLL importées.
pub fn check_pe_allowed_dlls(data: &[u8]) -> Result<Vec<String>, String> {
    check_pe_allowed_dlls_plus(data, &[])
}

/// Comme [`check_pe_allowed_dlls`], avec des DLL système supplémentaires permises (en minuscules) :
/// les sondes 3D importent `d3d11.dll` et `dxgi.dll`.
pub fn check_pe_allowed_dlls_plus(data: &[u8], plus: &[&str]) -> Result<Vec<String>, String> {
    let dlls = pe_imported_dlls(data)?;
    let bad: Vec<&str> = dlls
        .iter()
        .map(String::as_str)
        .filter(|d| !dll_allowed(d) && !plus.contains(&d.to_ascii_lowercase().as_str()))
        .collect();
    if bad.is_empty() {
        Ok(dlls)
    } else {
        Err(format!("DLL non système importées : {}", bad.join(" ")))
    }
}

/// Mach-O arm64 de l'assistant réseau : aucune bibliothèque hors de `/usr/lib/` et `/System/`,
/// appel à vmnet (`_vmnet_start_interface` importé), `vmnet.framework` lié, et plus aucun symbole de
/// l'ancien shim C (`_fvv_*`, supprimé à l'étape 19i).
pub fn check_net_helper_macho(data: &[u8]) -> Result<(), String> {
    let m = MachOFile64::<Endianness>::parse(data)
        .map_err(|e| format!("pas un exécutable Mach-O 64 bits : {e}"))?;
    if m.architecture() != object::Architecture::Aarch64 {
        return Err("pas un exécutable arm64".into());
    }
    let e = m.endian();
    let mut libs: Vec<String> = Vec::new();
    let mut cmds = m
        .macho_load_commands()
        .map_err(|e| format!("commandes de chargement illisibles : {e}"))?;
    while let Some(c) = cmds
        .next()
        .map_err(|e| format!("commande illisible : {e}"))?
    {
        if let Ok(LoadCommandVariant::Dylib(d) | LoadCommandVariant::IdDylib(d)) = c.variant() {
            if let Ok(name) = c.string(e, d.dylib.name) {
                libs.push(String::from_utf8_lossy(name).into_owned());
            }
        }
    }
    let bad: Vec<&str> = libs
        .iter()
        .map(String::as_str)
        .filter(|l| !(l.starts_with("/usr/lib/") || l.starts_with("/System/")))
        .collect();
    if !bad.is_empty() {
        return Err(format!(
            "dépendances dynamiques inattendues : {}",
            bad.join(" ")
        ));
    }
    if m.symbols()
        .any(|s| s.name().is_ok_and(|n| n.starts_with("_fvv_")))
    {
        return Err("symbole de l'ancien shim C (_fvv_*) encore présent".into());
    }
    if !has_vmnet_symbol(data) {
        return Err("vmnet non appelé (_vmnet_start_interface absent)".into());
    }
    if !libs.iter().any(|l| l.contains("vmnet.framework")) {
        return Err("vmnet.framework non lié".into());
    }
    Ok(())
}

/// Le binaire de l'assistant appelle-t-il vmnet (`_vmnet_start_interface`) ? (Test de présence de
/// `build-app.sh`, qui lisait `nm`.)
pub fn has_vmnet_symbol(data: &[u8]) -> bool {
    MachOFile64::<Endianness>::parse(data).is_ok_and(|m| {
        m.symbols()
            .any(|s| s.name().is_ok_and(|n| n == "_vmnet_start_interface"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fv_net_helper_setup::macho::forge as macho_forge;

    // ---- Faux ELF ----
    /// ELF64 little-endian minimal : en-tête (64 octets) + `phdrs` en-têtes de programme (56 octets).
    fn forge_elf(machine: u16, etype: u16, phdr_types: &[u32], class: u8, data: u8) -> Vec<u8> {
        let mut b = vec![0u8; 64];
        b[0..4].copy_from_slice(b"\x7fELF");
        b[4] = class;
        b[5] = data;
        b[6] = 1; // version
        b[16..18].copy_from_slice(&etype.to_le_bytes());
        b[18..20].copy_from_slice(&machine.to_le_bytes());
        b[20..24].copy_from_slice(&1u32.to_le_bytes());
        b[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
        b[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
        b[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
        b[56..58].copy_from_slice(&(phdr_types.len() as u16).to_le_bytes());
        for t in phdr_types {
            let mut ph = vec![0u8; 56];
            ph[0..4].copy_from_slice(&t.to_le_bytes());
            b.extend(ph);
        }
        b
    }

    #[test]
    fn elf_statique_aarch64_accepte() {
        let b = forge_elf(183, elf::ET_EXEC, &[elf::PT_LOAD], 2, 1);
        check_elf_static_aarch64(&b).unwrap();
        // Exécutable statique indépendant de la position (ET_DYN sans PT_INTERP) : accepté.
        let b = forge_elf(183, elf::ET_DYN, &[elf::PT_LOAD], 2, 1);
        check_elf_static_aarch64(&b).unwrap();
    }

    #[test]
    fn elf_dynamique_refuse() {
        let b = forge_elf(183, elf::ET_DYN, &[elf::PT_INTERP, elf::PT_LOAD], 2, 1);
        assert!(check_elf_static_aarch64(&b)
            .unwrap_err()
            .contains("PT_INTERP"));
        let b = forge_elf(183, elf::ET_DYN, &[elf::PT_LOAD, elf::PT_DYNAMIC], 2, 1);
        assert!(check_elf_static_aarch64(&b)
            .unwrap_err()
            .contains("statique"));
    }

    #[test]
    fn elf_mauvaise_architecture_ou_format_refuse() {
        // x86_64 (62) et ARM 32 bits (40).
        let x86 = forge_elf(62, elf::ET_EXEC, &[elf::PT_LOAD], 2, 1);
        assert!(check_elf_static_aarch64(&x86)
            .unwrap_err()
            .contains("AArch64"));
        let arm = forge_elf(40, elf::ET_EXEC, &[elf::PT_LOAD], 2, 1);
        assert!(check_elf_static_aarch64(&arm).is_err());
        // 32 bits, big-endian, fichier objet, texte, vide.
        assert!(check_elf_static_aarch64(&forge_elf(183, elf::ET_EXEC, &[], 1, 1)).is_err());
        assert!(check_elf_static_aarch64(&forge_elf(183, elf::ET_EXEC, &[], 2, 2)).is_err());
        assert!(check_elf_static_aarch64(&forge_elf(183, elf::ET_REL, &[], 2, 1)).is_err());
        assert!(check_elf_static_aarch64(b"#!/bin/sh\n").is_err());
        assert!(check_elf_static_aarch64(&[]).is_err());
        // Tronqué : jamais de panique.
        let good = forge_elf(183, elf::ET_EXEC, &[elf::PT_LOAD], 2, 1);
        for n in 0..good.len() {
            let _ = check_elf_static_aarch64(&good[..n]);
        }
    }

    // ---- Faux PE ----
    /// PE32+ minimal avec une table d'importation : DOS (64) + signature + COFF (20) + en-tête
    /// optionnel PE32+ (240, 16 répertoires) + une section `.idata` à l'adresse virtuelle 0x1000.
    fn forge_pe(machine: u16, dlls: &[&str]) -> Vec<u8> {
        const E_LFANEW: usize = 0x40;
        let opt_size = 240usize;
        let headers = E_LFANEW + 4 + 20 + opt_size + 40; // jusqu'à la fin de la table des sections
        let raw_off = (headers + 0x1ff) & !0x1ff;
        // Données de la section : descripteurs (20 octets chacun + terminateur) puis les noms.
        let n = dlls.len();
        let desc_len = 20 * (n + 1);
        let mut names = Vec::new();
        let mut name_rvas = Vec::new();
        for d in dlls {
            name_rvas.push(0x1000 + desc_len as u32 + names.len() as u32);
            names.extend(d.as_bytes());
            names.push(0);
        }
        let mut sect = vec![0u8; desc_len];
        for (i, rva) in name_rvas.iter().enumerate() {
            sect[i * 20 + 12..i * 20 + 16].copy_from_slice(&rva.to_le_bytes()); // Name
            sect[i * 20 + 16..i * 20 + 20].copy_from_slice(&0x1000u32.to_le_bytes());
            // FirstThunk (inutilisé)
        }
        sect.extend(&names);
        let sect_len = sect.len();
        let mut b = vec![0u8; raw_off];
        b[0..2].copy_from_slice(b"MZ");
        b[0x3c..0x40].copy_from_slice(&(E_LFANEW as u32).to_le_bytes());
        b[E_LFANEW..E_LFANEW + 4].copy_from_slice(b"PE\0\0");
        let c = E_LFANEW + 4;
        b[c..c + 2].copy_from_slice(&machine.to_le_bytes());
        b[c + 2..c + 4].copy_from_slice(&1u16.to_le_bytes()); // sections
        b[c + 16..c + 18].copy_from_slice(&(opt_size as u16).to_le_bytes());
        let o = c + 20;
        b[o..o + 2].copy_from_slice(&0x20bu16.to_le_bytes()); // PE32+
        b[o + 32..o + 36].copy_from_slice(&0x1000u32.to_le_bytes()); // SectionAlignment
        b[o + 36..o + 40].copy_from_slice(&0x200u32.to_le_bytes()); // FileAlignment
        b[o + 56..o + 60].copy_from_slice(&0x3000u32.to_le_bytes()); // SizeOfImage
        b[o + 60..o + 64].copy_from_slice(&(raw_off as u32).to_le_bytes()); // SizeOfHeaders
        b[o + 108..o + 112].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes
                                                                   // Répertoire 1 : importations.
        b[o + 112 + 8..o + 112 + 12].copy_from_slice(&0x1000u32.to_le_bytes());
        b[o + 112 + 12..o + 112 + 16].copy_from_slice(&(desc_len as u32).to_le_bytes());
        // Table des sections.
        let s = o + opt_size;
        b[s..s + 6].copy_from_slice(b".idata");
        b[s + 8..s + 12].copy_from_slice(&(sect_len as u32).to_le_bytes()); // VirtualSize
        b[s + 12..s + 16].copy_from_slice(&0x1000u32.to_le_bytes()); // VirtualAddress
        b[s + 16..s + 20].copy_from_slice(&(sect_len as u32).to_le_bytes()); // SizeOfRawData
        b[s + 20..s + 24].copy_from_slice(&(raw_off as u32).to_le_bytes()); // PointerToRawData
        b.extend(sect);
        b
    }

    #[test]
    fn pe_dll_systeme_acceptees() {
        let b = forge_pe(
            pe::IMAGE_FILE_MACHINE_ARM64,
            &[
                "KERNEL32.dll",
                "api-ms-win-core-synch-l1-2-0.dll",
                "ntdll.dll",
            ],
        );
        let dlls = check_pe_allowed_dlls(&b).unwrap();
        assert_eq!(dlls.len(), 3);
        assert!(dlls.contains(&"KERNEL32.dll".to_string()));
    }

    #[test]
    fn pe_dll_supplementaires_des_sondes_3d() {
        let b = forge_pe(
            pe::IMAGE_FILE_MACHINE_ARM64,
            &["KERNEL32.dll", "D3D11.dll", "dxgi.dll"],
        );
        // Refusées par défaut, permises seulement quand la liste d'ajouts les nomme.
        assert!(check_pe_allowed_dlls(&b).is_err());
        let ok = check_pe_allowed_dlls_plus(&b, &["d3d11.dll", "dxgi.dll"]).unwrap();
        assert_eq!(ok.len(), 3);
        let e = check_pe_allowed_dlls_plus(&b, &["d3d11.dll"]).unwrap_err();
        assert!(e.contains("dxgi.dll") && !e.contains("D3D11"), "{e}");
    }

    #[test]
    fn pe_dll_non_autorisee_refusee() {
        let b = forge_pe(
            pe::IMAGE_FILE_MACHINE_ARM64,
            &["kernel32.dll", "libgcc_s_seh-1.dll", "libwinpthread-1.dll"],
        );
        let e = check_pe_allowed_dlls(&b).unwrap_err();
        assert!(e.contains("DLL non système importées"), "{e}");
        assert!(e.contains("libgcc_s_seh-1.dll") && e.contains("libwinpthread-1.dll"));
        assert!(!e.contains("kernel32"));
        // Une DLL qui ressemble à une DLL système mais n'en est pas une.
        let b = forge_pe(
            pe::IMAGE_FILE_MACHINE_ARM64,
            &["kernel32.dll.evil", "xapi-ms-win-core.dll", "api-ms-win-x"],
        );
        assert!(check_pe_allowed_dlls(&b).is_err());
    }

    #[test]
    fn pe_mauvaise_architecture_ou_format_refuse() {
        let x64 = forge_pe(pe::IMAGE_FILE_MACHINE_AMD64, &["kernel32.dll"]);
        assert!(check_pe_allowed_dlls(&x64).unwrap_err().contains("ARM64"));
        assert!(check_pe_allowed_dlls(b"MZ").is_err());
        assert!(check_pe_allowed_dlls(b"\x7fELF").is_err());
        assert!(check_pe_allowed_dlls(&[]).is_err());
        let good = forge_pe(pe::IMAGE_FILE_MACHINE_ARM64, &["kernel32.dll"]);
        for n in 0..good.len() {
            let _ = check_pe_allowed_dlls(&good[..n]);
        }
    }

    #[test]
    fn liste_blanche_des_dll() {
        for ok in [
            "kernel32.dll",
            "KERNEL32.DLL",
            "Ole32.dll",
            "api-ms-win-core-file-l1-1-0.dll",
        ] {
            assert!(dll_allowed(ok), "{ok}");
        }
        for bad in [
            "msvcrt.dll",
            "libstdc++-6.dll",
            "api-ms-win-core",
            "kernel32",
            "ws2_32.dll",
        ] {
            assert!(!dll_allowed(bad), "{bad}");
        }
    }

    // ---- Faux Mach-O (assistant réseau) ----
    #[test]
    fn macho_assistant_correct_et_fautes() {
        let good = macho_forge::good_helper();
        check_net_helper_macho(&good).unwrap();
        assert!(has_vmnet_symbol(&good));
        let tierce = macho_forge::macho(
            0x0100_000c,
            2,
            &[
                "/usr/lib/libSystem.B.dylib",
                "/opt/homebrew/lib/libx.dylib",
                "/System/Library/Frameworks/vmnet.framework/vmnet",
            ],
            &["_vmnet_start_interface"],
        );
        assert!(check_net_helper_macho(&tierce)
            .unwrap_err()
            .contains("dépendances dynamiques"));
        // Un binaire qui porte encore le shim C est refusé.
        let ancien = macho_forge::macho(
            0x0100_000c,
            2,
            &["/System/Library/Frameworks/vmnet.framework/vmnet"],
            &["_main", "_vmnet_start_interface", "_fvv_open"],
        );
        assert!(check_net_helper_macho(&ancien)
            .unwrap_err()
            .contains("ancien shim"));
        let sans_shim = macho_forge::macho(
            0x0100_000c,
            2,
            &["/System/Library/Frameworks/vmnet.framework/vmnet"],
            &["_main"],
        );
        assert!(check_net_helper_macho(&sans_shim)
            .unwrap_err()
            .contains("vmnet non appelé"));
        assert!(!has_vmnet_symbol(&sans_shim));
        let x86 = macho_forge::macho(
            0x0100_0007,
            2,
            &["/usr/lib/libSystem.B.dylib"],
            &["_vmnet_start_interface"],
        );
        assert!(check_net_helper_macho(&x86).is_err());
        assert!(check_net_helper_macho(b"texte").is_err());
    }
}
