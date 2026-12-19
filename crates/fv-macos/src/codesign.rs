//! Lecture des entitlements d'un exécutable Mach-O signé, sans lancer `codesign`.
//!
//! La signature de code d'un Mach-O est un `SuperBlob` (magie `0xfade0cc0`, grand boutiste) pointé
//! par la commande de chargement `LC_CODE_SIGNATURE`. Il contient, entre autres, le blob des
//! entitlements en XML (emplacement 5, magie `0xfade7171`) et sa version DER (emplacement 7,
//! magie `0xfade7172`). On lit seulement l'en-tête, les commandes de chargement et la zone de
//! signature, chacune bornée ; aucun fichier n'est modifié ni exécuté, et tout champ incohérent
//! donne « pas d'entitlement » (jamais une panique).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const MH_MAGIC_64: u32 = 0xfeed_facf;
const FAT_MAGIC: u32 = 0xcafe_babe;
const FAT_MAGIC_64: u32 = 0xcafe_babf;
const CPU_TYPE_ARM64: u32 = 0x0100_000c;
const LC_CODE_SIGNATURE: u32 = 0x1d;
const CSMAGIC_EMBEDDED_SIGNATURE: u32 = 0xfade_0cc0;
const CSMAGIC_EMBEDDED_ENTITLEMENTS: u32 = 0xfade_7171;
const CSMAGIC_EMBEDDED_DER_ENTITLEMENTS: u32 = 0xfade_7172;
const CSSLOT_ENTITLEMENTS: u32 = 5;
const CSSLOT_DER_ENTITLEMENTS: u32 = 7;
/// Commandes de chargement lues au plus (un exécutable en a quelques dizaines).
const MAX_LOAD_COMMANDS: u32 = 4096;
const MAX_SIGNATURE: u64 = 16 << 20;

/// Entitlements d'un exécutable.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Entitlements {
    /// Plist XML (emplacement 5), si présent.
    pub xml: Option<String>,
    /// Version DER (emplacement 7), si présente.
    pub der: Option<Vec<u8>>,
}

impl Entitlements {
    /// L'entitlement booléen `key` est-il à vrai ? Lu dans le XML s'il existe, sinon dans le DER.
    pub fn is_true(&self, key: &str) -> bool {
        if let Some(xml) = &self.xml {
            return xml_key_is_true(xml, key);
        }
        self.der.as_deref().is_some_and(|d| der_key_is_true(d, key))
    }
}

fn be32(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        b.get(o..o.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn le32(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        b.get(o..o.checked_add(4)?)?.try_into().ok()?,
    ))
}

/// Dans la plist XML, la clé est suivie de `<true/>` (espaces et sauts de ligne tolérés).
fn xml_key_is_true(xml: &str, key: &str) -> bool {
    let needle = format!("<key>{key}</key>");
    let mut from = 0;
    while let Some(i) = xml[from..].find(&needle) {
        let after = xml[from + i + needle.len()..].trim_start();
        if after.starts_with("<true/>") || after.starts_with("<true />") {
            return true;
        }
        from += i + needle.len();
    }
    false
}

/// Dans le DER, un dictionnaire est une suite de `SEQUENCE { UTF8String clé, valeur }` : la clé
/// est suivie du booléen vrai `01 01 ff`.
fn der_key_is_true(der: &[u8], key: &str) -> bool {
    let k = key.as_bytes();
    if k.is_empty() || k.len() > 127 {
        return false;
    }
    let mut pat = vec![0x0c, k.len() as u8];
    pat.extend_from_slice(k);
    pat.extend_from_slice(&[0x01, 0x01, 0xff]);
    der.windows(pat.len()).any(|w| w == pat.as_slice())
}

/// Extrait les entitlements du bloc de signature (`SuperBlob`) ; `None` si ce n'en est pas un.
pub fn parse_superblob(sig: &[u8]) -> Option<Entitlements> {
    if be32(sig, 0)? != CSMAGIC_EMBEDDED_SIGNATURE {
        return None;
    }
    let total = be32(sig, 4)? as usize;
    let count = be32(sig, 8)? as usize;
    if total > sig.len() || count > 256 {
        return None;
    }
    let sig = &sig[..total];
    let mut ent = Entitlements::default();
    for i in 0..count {
        let e = 12 + i * 8;
        let (slot, off) = (be32(sig, e)?, be32(sig, e + 4)? as usize);
        let magic = be32(sig, off)?;
        let len = be32(sig, off + 4)? as usize;
        if len < 8 {
            continue;
        }
        let body = sig.get(off + 8..off.checked_add(len)?)?;
        match (slot, magic) {
            (CSSLOT_ENTITLEMENTS, CSMAGIC_EMBEDDED_ENTITLEMENTS) => {
                ent.xml = Some(String::from_utf8_lossy(body).into_owned());
            }
            (CSSLOT_DER_ENTITLEMENTS, CSMAGIC_EMBEDDED_DER_ENTITLEMENTS) => {
                ent.der = Some(body.to_vec());
            }
            _ => {}
        }
    }
    Some(ent)
}

/// Position et taille (dans le fichier) de la signature d'une tranche Mach-O 64 bits à `base`.
fn signature_range<R: Read + Seek>(r: &mut R, base: u64, file_len: u64) -> Option<(u64, u64)> {
    let mut hdr = [0u8; 32];
    r.seek(SeekFrom::Start(base)).ok()?;
    r.read_exact(&mut hdr).ok()?;
    if le32(&hdr, 0)? != MH_MAGIC_64 {
        return None;
    }
    let (ncmds, sizeofcmds) = (le32(&hdr, 16)?, u64::from(le32(&hdr, 20)?));
    if ncmds > MAX_LOAD_COMMANDS || sizeofcmds > (1 << 20) {
        return None;
    }
    let mut cmds = vec![0u8; sizeofcmds as usize];
    r.read_exact(&mut cmds).ok()?;
    let mut o = 0usize;
    for _ in 0..ncmds {
        let (cmd, size) = (le32(&cmds, o)?, le32(&cmds, o + 4)? as usize);
        if size < 8 || o + size > cmds.len() {
            return None;
        }
        if cmd == LC_CODE_SIGNATURE && size >= 16 {
            let (off, len) = (
                u64::from(le32(&cmds, o + 8)?),
                u64::from(le32(&cmds, o + 12)?),
            );
            let start = base.checked_add(off)?;
            return (len <= MAX_SIGNATURE && start.checked_add(len)? <= file_len)
                .then_some((start, len));
        }
        o += size;
    }
    None
}

/// Base de la tranche arm64 d'un binaire universel (`fat`), ou 0 pour un Mach-O simple.
fn slice_base<R: Read + Seek>(r: &mut R) -> Option<u64> {
    let mut magic = [0u8; 4];
    r.seek(SeekFrom::Start(0)).ok()?;
    r.read_exact(&mut magic).ok()?;
    let m = u32::from_be_bytes(magic);
    if m != FAT_MAGIC && m != FAT_MAGIC_64 {
        return Some(0);
    }
    let mut n = [0u8; 4];
    r.read_exact(&mut n).ok()?;
    let n = u32::from_be_bytes(n).min(16);
    let entry = if m == FAT_MAGIC_64 { 32 } else { 20 };
    let mut best = None;
    for i in 0..n {
        let mut e = vec![0u8; entry];
        r.seek(SeekFrom::Start(8 + u64::from(i) * entry as u64))
            .ok()?;
        r.read_exact(&mut e).ok()?;
        let cpu = be32(&e, 0)?;
        let off = if m == FAT_MAGIC_64 {
            u64::from_be_bytes(e.get(8..16)?.try_into().ok()?)
        } else {
            u64::from(be32(&e, 8)?)
        };
        // arm64 (et arm64e, même type de processeur) ; à défaut, la première tranche.
        if cpu & 0x00ff_ffff == CPU_TYPE_ARM64 & 0x00ff_ffff && cpu & 0x0100_0000 != 0 {
            return Some(off);
        }
        best.get_or_insert(off);
    }
    best
}

/// Entitlements du binaire `path` ; `None` si ce n'est pas un Mach-O 64 bits signé.
pub fn entitlements(path: &Path) -> Option<Entitlements> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let base = slice_base(&mut f)?;
    let (start, size) = signature_range(&mut f, base, len)?;
    let mut sig = vec![0u8; size as usize];
    f.seek(SeekFrom::Start(start)).ok()?;
    f.read_exact(&mut sig).ok()?;
    parse_superblob(&sig)
}

/// La signature du binaire porte-t-elle l'entitlement booléen `key` à vrai ?
pub fn has_entitlement(path: &Path, key: &str) -> bool {
    entitlements(path).is_some_and(|e| e.is_true(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "com.apple.security.hypervisor";

    fn plist(inner: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n{inner}</dict>\n</plist>\n"
        )
    }

    fn der_dict(entries: &[(&str, bool)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (k, v) in entries {
            let mut e = vec![0x0c, k.len() as u8];
            e.extend(k.as_bytes());
            e.extend([0x01, 0x01, if *v { 0xff } else { 0x00 }]);
            body.push(0x30);
            body.push(e.len() as u8);
            body.extend(e);
        }
        let mut out = vec![0x70, body.len() as u8];
        out.extend(body);
        out
    }

    fn blob(magic: u32, body: &[u8]) -> Vec<u8> {
        let mut b = magic.to_be_bytes().to_vec();
        b.extend(((body.len() + 8) as u32).to_be_bytes());
        b.extend(body);
        b
    }

    /// SuperBlob avec un répertoire de code factice, puis les blobs d'entitlements demandés.
    fn superblob(xml: Option<&str>, der: Option<&[u8]>) -> Vec<u8> {
        let mut blobs: Vec<(u32, Vec<u8>)> = vec![(0, blob(0xfade_0c02, b"codedirectory"))];
        if let Some(x) = xml {
            blobs.push((
                CSSLOT_ENTITLEMENTS,
                blob(CSMAGIC_EMBEDDED_ENTITLEMENTS, x.as_bytes()),
            ));
        }
        if let Some(d) = der {
            blobs.push((
                CSSLOT_DER_ENTITLEMENTS,
                blob(CSMAGIC_EMBEDDED_DER_ENTITLEMENTS, d),
            ));
        }
        let mut off = 12 + blobs.len() * 8;
        let mut index: Vec<u8> = Vec::new();
        let mut data: Vec<u8> = Vec::new();
        for (slot, b) in &blobs {
            index.extend(slot.to_be_bytes());
            index.extend((off as u32).to_be_bytes());
            data.extend(b);
            off += b.len();
        }
        let mut sb = CSMAGIC_EMBEDDED_SIGNATURE.to_be_bytes().to_vec();
        sb.extend(((12 + index.len() + data.len()) as u32).to_be_bytes());
        sb.extend((blobs.len() as u32).to_be_bytes());
        sb.extend(index);
        sb.extend(data);
        sb
    }

    /// Mach-O 64 bits arm64 minimal : en-tête, `LC_SEGMENT_64` factice, `LC_CODE_SIGNATURE`.
    fn macho(sig: &[u8]) -> Vec<u8> {
        let seg = {
            let mut s = 0x19u32.to_le_bytes().to_vec();
            s.extend(72u32.to_le_bytes());
            s.resize(72, 0);
            s
        };
        let sigoff = 32 + seg.len() + 16 + 64;
        let mut lc = 0x1du32.to_le_bytes().to_vec();
        lc.extend(16u32.to_le_bytes());
        lc.extend((sigoff as u32).to_le_bytes());
        lc.extend((sig.len() as u32).to_le_bytes());
        let mut h = MH_MAGIC_64.to_le_bytes().to_vec();
        h.extend(CPU_TYPE_ARM64.to_le_bytes());
        h.extend([0u8; 8]); // cpusubtype, filetype
        h.extend(2u32.to_le_bytes()); // ncmds
        h.extend(((seg.len() + lc.len()) as u32).to_le_bytes());
        h.extend([0u8; 8]); // flags, reserved
        h.extend(seg);
        h.extend(lc);
        h.resize(sigoff, 0);
        h.extend(sig);
        h
    }

    fn write(dir: &tempfile::TempDir, name: &str, b: &[u8]) -> std::path::PathBuf {
        let p = dir.path().join(name);
        std::fs::write(&p, b).unwrap();
        p
    }

    #[test]
    fn xml_vrai_faux_et_absent() {
        let d = tempfile::tempdir().unwrap();
        let yes = plist(&format!("\t<key>{KEY}</key>\n\t<true/>\n"));
        let no = plist(&format!("\t<key>{KEY}</key>\n\t<false/>\n"));
        let other = plist("\t<key>com.apple.security.cs.allow-jit</key>\n\t<true/>\n");
        let p = write(&d, "oui", &macho(&superblob(Some(&yes), None)));
        assert!(has_entitlement(&p, KEY));
        assert!(!has_entitlement(
            &p,
            "com.apple.security.device.audio-input"
        ));
        let p = write(&d, "faux", &macho(&superblob(Some(&no), None)));
        assert!(!has_entitlement(&p, KEY), "valeur à false : refusée");
        let p = write(&d, "autre", &macho(&superblob(Some(&other), None)));
        assert!(!has_entitlement(&p, KEY));
        // Clé qui n'est qu'un préfixe d'une autre : pas de faux positif.
        let long = plist(&format!("\t<key>{KEY}.extra</key>\n\t<true/>\n"));
        let p = write(&d, "long", &macho(&superblob(Some(&long), None)));
        assert!(!has_entitlement(&p, KEY));
    }

    #[test]
    fn der_seul_et_priorite_au_xml() {
        let d = tempfile::tempdir().unwrap();
        let p = write(
            &d,
            "der",
            &macho(&superblob(None, Some(&der_dict(&[(KEY, true)])))),
        );
        assert!(has_entitlement(&p, KEY));
        let p = write(
            &d,
            "derfaux",
            &macho(&superblob(None, Some(&der_dict(&[(KEY, false)])))),
        );
        assert!(!has_entitlement(&p, KEY));
        // Les deux présents : le XML fait foi.
        let xml = plist("\t<key>autre</key>\n\t<true/>\n");
        let p = write(
            &d,
            "les-deux",
            &macho(&superblob(Some(&xml), Some(&der_dict(&[(KEY, true)])))),
        );
        assert!(!has_entitlement(&p, KEY));
    }

    #[test]
    fn non_signe_ou_pas_un_macho() {
        let d = tempfile::tempdir().unwrap();
        // Signature ad hoc sans entitlements (le cas d'un `cargo build` sans `codesign`).
        let p = write(&d, "adhoc", &macho(&superblob(None, None)));
        assert!(!has_entitlement(&p, KEY));
        assert_eq!(entitlements(&p).unwrap(), Entitlements::default());
        // Script, fichier vide, fichier inexistant.
        assert!(!has_entitlement(
            &write(&d, "sh", b"#!/bin/sh\necho\n"),
            KEY
        ));
        assert!(!has_entitlement(&write(&d, "vide", b""), KEY));
        assert!(!has_entitlement(&d.path().join("absent"), KEY));
        // Mach-O sans LC_CODE_SIGNATURE.
        let mut m = macho(&superblob(None, None));
        m[32 + 72..32 + 76].copy_from_slice(&0x19u32.to_le_bytes());
        assert!(!has_entitlement(&write(&d, "sans", &m), KEY));
    }

    #[test]
    fn binaire_universel_prend_la_tranche_arm64() {
        let d = tempfile::tempdir().unwrap();
        let yes = plist(&format!("\t<key>{KEY}</key>\n\t<true/>\n"));
        let arm = macho(&superblob(Some(&yes), None));
        let x86 = macho(&superblob(None, None));
        let off_x86 = 4096u32;
        let off_arm = 4096 + 8192u32;
        let mut fat = FAT_MAGIC.to_be_bytes().to_vec();
        fat.extend(2u32.to_be_bytes());
        for (cpu, off, len) in [
            (0x0100_0007u32, off_x86, x86.len() as u32),
            (CPU_TYPE_ARM64, off_arm, arm.len() as u32),
        ] {
            fat.extend(cpu.to_be_bytes());
            fat.extend(0u32.to_be_bytes());
            fat.extend(off.to_be_bytes());
            fat.extend(len.to_be_bytes());
            fat.extend(14u32.to_be_bytes());
        }
        fat.resize(off_x86 as usize, 0);
        fat.extend(&x86);
        fat.resize(off_arm as usize, 0);
        fat.extend(&arm);
        // Le contenu x86_64 est sans entitlement : seul arm64 compte.
        assert!(has_entitlement(&write(&d, "fat", &fat), KEY));
    }

    #[test]
    fn fichiers_hostiles_sans_panique() {
        let d = tempfile::tempdir().unwrap();
        let yes = plist(&format!("\t<key>{KEY}</key>\n\t<true/>\n"));
        let good = macho(&superblob(Some(&yes), Some(&der_dict(&[(KEY, true)]))));
        let p = d.path().join("h");
        // Toute troncature et toute altération d'octet de l'en-tête et de la signature.
        for cut in (0..good.len()).step_by(7) {
            std::fs::write(&p, &good[..cut]).unwrap();
            let _ = has_entitlement(&p, KEY);
        }
        for pos in (0..good.len()).step_by(3) {
            for v in [0u8, 0xff, 0x80] {
                let mut m = good.clone();
                m[pos] = v;
                std::fs::write(&p, &m).unwrap();
                let _ = has_entitlement(&p, KEY);
            }
        }
        assert!(has_entitlement(&write(&d, "ok", &good), KEY));
        // Taille de signature énorme annoncée.
        let mut m = good.clone();
        let sz = 32 + 72 + 12;
        m[sz..sz + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(!has_entitlement(&write(&d, "enorme", &m), KEY));
        // SuperBlob dont le nombre d'entrées ou les décalages mentent.
        let mut sb = superblob(Some(&yes), None);
        sb[8..12].copy_from_slice(&1000u32.to_be_bytes());
        assert_eq!(parse_superblob(&sb), None);
        let mut sb = superblob(Some(&yes), None);
        sb[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(parse_superblob(&sb), None);
    }
}
