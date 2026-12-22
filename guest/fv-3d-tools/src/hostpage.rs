//! Correctif Apple Silicon du pilote viogpu3d : blobs et offsets alignés sur la page hôte de
//! 16 Kio (voir `docs/phase-7a.md`). Même effet que l'ancien `guest-patch-viogpu3d-hostpage.ps1` :
//! mêmes trois remplacements dans `viogpu_adapter.cpp`, même remplacement dans
//! `viogpu_allocation.cpp`, même marqueur `FV_HOSTPAGE` pour ne pas corriger deux fois, mêmes
//! erreurs (`old1`, `old2`, `old3`, `oldb`) quand le texte attendu a changé, et les fins de ligne
//! (CRLF ou LF) du fichier sont conservées.

use std::fs;
use std::path::Path;

/// Marqueur ajouté par le correctif (recherché sans tenir compte de la casse, comme `-match`).
const MARQUEUR: &str = "FV_HOSTPAGE";

const OLD1: &str = "ULONGLONG VioGpuAdapter::ShmemAlloc(SIZE_T size)
{
    ULONG pages = (ULONG)((size + PAGE_SIZE - 1) >> PAGE_SHIFT);
    if (pages == 0)
    {
        pages = 1;
    }";
const NEW1: &str = "ULONGLONG VioGpuAdapter::ShmemAlloc(SIZE_T size)
{
    ULONG pages = (ULONG)((size + PAGE_SIZE - 1) >> PAGE_SHIFT);
    if (pages == 0)
    {
        pages = 1;
    }
    pages = (pages + 3) & ~3u; // FV_HOSTPAGE : pages hôte de 16 Kio (Apple Silicon), offsets et tailles alignés";
const OLD2: &str =
    "    ULONG index = RtlFindClearBitsAndSet(&m_ShmemBitmap, pages, m_ShmemSearchBase);
    if (index == 0xFFFFFFFF)
    {
        index = RtlFindClearBitsAndSet(&m_ShmemBitmap, pages, 0);
    }";
const NEW2: &str = "    ULONG index = 0xFFFFFFFF;
    for (ULONG pass = 0; pass < 2 && index == 0xFFFFFFFF; pass++)
    {
        ULONG from = pass == 0 ? m_ShmemSearchBase : 0;
        for (;;)
        {
            from = (from + 3) & ~3u;
            ULONG r = RtlFindClearBits(&m_ShmemBitmap, pages, from);
            if (r == 0xFFFFFFFF)
            {
                break;
            }
            if ((r & 3) == 0)
            {
                RtlSetBits(&m_ShmemBitmap, r, pages);
                index = r;
                break;
            }
            from = r + 1;
        }
    }";
const OLD3: &str = "VOID VioGpuAdapter::ShmemFree(ULONGLONG offset, SIZE_T size)
{
    ULONG pages = (ULONG)((size + PAGE_SIZE - 1) >> PAGE_SHIFT);
    if (pages == 0)
    {
        pages = 1;
    }";
const NEW3: &str = "VOID VioGpuAdapter::ShmemFree(ULONGLONG offset, SIZE_T size)
{
    ULONG pages = (ULONG)((size + PAGE_SIZE - 1) >> PAGE_SHIFT);
    if (pages == 0)
    {
        pages = 1;
    }
    pages = (pages + 3) & ~3u; // FV_HOSTPAGE";
const OLD_BLOB: &str = "    m_Blob.Created = residencyOnly ? TRUE : FALSE;\r\n    m_Size = size;";
const NEW_SIZE: &str = "m_Size = (size + 0x3fffull) & ~0x3fffull; // FV_HOSTPAGE : taille de blob multiple de la page hôte (16 Kio)";

/// Résultat pour un fichier.
#[derive(Debug, PartialEq, Eq)]
pub enum Etat {
    /// Le correctif vient d'être appliqué.
    Corrige,
    /// Le marqueur était déjà là : fichier laissé tel quel.
    DejaFait,
}

fn contient_marqueur(t: &str) -> bool {
    t.to_ascii_uppercase().contains(MARQUEUR)
}

/// Met un extrait aux fins de ligne du fichier (`N` de l'ancien script).
fn fins_de_ligne(x: &str, crlf: bool) -> String {
    let lf = x.replace("\r\n", "\n");
    if crlf {
        lf.replace('\n', "\r\n")
    } else {
        lf
    }
}

/// Corrige le texte de `viogpu_adapter.cpp` ; `Err` porte le nom de l'extrait introuvable.
pub fn corriger_adapter(texte: &str) -> Result<(Etat, String), &'static str> {
    if contient_marqueur(texte) {
        return Ok((Etat::DejaFait, texte.to_string()));
    }
    let crlf = texte.contains("\r\n");
    let mut t = texte.to_string();
    for (nom, ancien, nouveau) in [
        ("old1", OLD1, NEW1),
        ("old2", OLD2, NEW2),
        ("old3", OLD3, NEW3),
    ] {
        let ancien = fins_de_ligne(ancien, crlf);
        if !t.contains(&ancien) {
            return Err(nom);
        }
        t = t.replace(&ancien, &fins_de_ligne(nouveau, crlf));
    }
    Ok((Etat::Corrige, t))
}

/// Corrige le texte de `viogpu_allocation.cpp` ; `Err("oldb")` si l'extrait n'est pas là.
pub fn corriger_allocation(texte: &str) -> Result<(Etat, String), &'static str> {
    if contient_marqueur(texte) {
        return Ok((Etat::DejaFait, texte.to_string()));
    }
    let mut ancien = OLD_BLOB.to_string();
    if !texte.contains(&ancien) {
        ancien = ancien.replace("\r\n", "\n");
    }
    if !texte.contains(&ancien) {
        return Err("oldb");
    }
    let nouveau = ancien.replace("m_Size = size;", NEW_SIZE);
    Ok((Etat::Corrige, texte.replace(&ancien, &nouveau)))
}

fn lire(chemin: &Path) -> Result<String, String> {
    let octets = fs::read(chemin).map_err(|e| format!("{} illisible : {e}", chemin.display()))?;
    // Comme ReadAllText : un éventuel BOM UTF-8 n'est pas du texte.
    let octets = octets.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&octets);
    String::from_utf8(octets.to_vec())
        .map_err(|_| format!("{} n'est pas de l'UTF-8", chemin.display()))
}

/// Applique le correctif aux deux fichiers du pilote noyau (`<racine>\viogpu3d\…`).
/// `racine` : dossier des sources, `C:\fvsrc\viogpu-wddm` dans l'invité.
pub fn corriger_sources(racine: &Path) -> Result<(), String> {
    let dossier = racine.join("viogpu3d");
    let adapter = dossier.join("viogpu_adapter.cpp");
    let t = lire(&adapter)?;
    let (etat, nouveau) = corriger_adapter(&t).map_err(str::to_string)?;
    if etat == Etat::Corrige {
        fs::write(&adapter, nouveau)
            .map_err(|e| format!("{} non écrit : {e}", adapter.display()))?;
    }
    let allocation = dossier.join("viogpu_allocation.cpp");
    let t = lire(&allocation)?;
    let (etat, nouveau) = corriger_allocation(&t).map_err(str::to_string)?;
    if etat == Etat::Corrige {
        fs::write(&allocation, nouveau)
            .map_err(|e| format!("{} non écrit : {e}", allocation.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter_lf() -> String {
        format!("// début\n{OLD1}\n    // milieu\n{OLD2}\n// fin\n{OLD3}\nreste\n")
    }

    #[test]
    fn adapter_corrige_les_trois_endroits() {
        let (etat, t) = corriger_adapter(&adapter_lf()).unwrap();
        assert_eq!(etat, Etat::Corrige);
        assert!(t.contains(NEW1) && t.contains(NEW2) && t.contains(NEW3));
        assert!(!t.contains("RtlFindClearBitsAndSet"));
        assert_eq!(t.matches("FV_HOSTPAGE").count(), 2);
    }

    #[test]
    fn adapter_garde_les_fins_de_ligne_crlf() {
        let crlf = adapter_lf().replace('\n', "\r\n");
        let (_, t) = corriger_adapter(&crlf).unwrap();
        // Aucun saut de ligne seul : tout le texte reste en CRLF.
        assert_eq!(t.matches('\n').count(), t.matches("\r\n").count());
        assert!(t.contains(&NEW2.replace('\n', "\r\n")));
    }

    #[test]
    fn adapter_deja_corrige_et_idempotent() {
        let (_, une) = corriger_adapter(&adapter_lf()).unwrap();
        let (etat, deux) = corriger_adapter(&une).unwrap();
        assert_eq!(etat, Etat::DejaFait);
        assert_eq!(une, deux);
        // Le marqueur est cherché sans tenir compte de la casse (comme -match).
        assert_eq!(
            corriger_adapter("x fv_hostpage y").unwrap().0,
            Etat::DejaFait
        );
    }

    #[test]
    fn adapter_signale_l_extrait_manquant() {
        assert_eq!(corriger_adapter("rien").unwrap_err(), "old1");
        let sans2 = adapter_lf().replace(OLD2, "");
        assert_eq!(corriger_adapter(&sans2).unwrap_err(), "old2");
        let sans3 = adapter_lf().replace(OLD3, "");
        assert_eq!(corriger_adapter(&sans3).unwrap_err(), "old3");
    }

    #[test]
    fn allocation_crlf_et_lf() {
        let crlf = format!("a\r\n{OLD_BLOB}\r\nb\r\n");
        let (etat, t) = corriger_allocation(&crlf).unwrap();
        assert_eq!(etat, Etat::Corrige);
        assert!(t.contains("m_Size = (size + 0x3fffull) & ~0x3fffull;"));
        assert!(t.contains("m_Blob.Created = residencyOnly ? TRUE : FALSE;\r\n    m_Size = ("));
        let lf = format!("a\n{}\nb\n", OLD_BLOB.replace("\r\n", "\n"));
        let (_, t) = corriger_allocation(&lf).unwrap();
        assert!(t.contains("FALSE;\n    m_Size = ("));
        assert_eq!(corriger_allocation(&t).unwrap().0, Etat::DejaFait);
        assert_eq!(corriger_allocation("rien").unwrap_err(), "oldb");
    }

    #[test]
    fn sources_sur_disque() {
        let d = tempfile::tempdir().unwrap();
        let v = d.path().join("viogpu3d");
        fs::create_dir(&v).unwrap();
        fs::write(v.join("viogpu_adapter.cpp"), adapter_lf()).unwrap();
        fs::write(v.join("viogpu_allocation.cpp"), format!("{OLD_BLOB}\n")).unwrap();
        corriger_sources(d.path()).unwrap();
        corriger_sources(d.path()).unwrap();
        let a = fs::read_to_string(v.join("viogpu_adapter.cpp")).unwrap();
        assert_eq!(a.matches("FV_HOSTPAGE").count(), 2);
        assert!(corriger_sources(&d.path().join("absent")).is_err());
    }
}
