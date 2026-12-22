//! Dossiers privés sous `%ProgramData%\Ferrovisor`, dont SYSTEM exécute ou importe le contenu.
//! Un utilisateur standard peut créer des dossiers dans `%ProgramData%` avant l'agent : un dossier
//! qui n'est pas sûr (propriétaire, ACL, jonction) n'est jamais utilisé. Il est renommé de côté
//! (le renommage ne suit pas les jonctions) et un neuf est créé.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::mem::{size_of, zeroed};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{GetLastError, LocalFree, ERROR_ALREADY_EXISTS, HANDLE};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_FILE_OBJECT, SE_OBJECT_TYPE,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, SECURITY_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
};

use crate::logic::{sddl_sur, Regle, DOSSIER_PRIVE_SDDL, DOSSIER_RACINE_SDDL};
use crate::win::{log, wide};

/// Exécutables de la sauvegarde du service de résolution 2D.
pub const FICHIERS_2D: [&str; 2] = ["vgpusrv.exe", "viogpuap.exe"];
pub const DOSSIER_2D: &str = "viogpu2d";

const READ_CONTROL: u32 = 0x0002_0000;
const FILE_READ_ATTRIBUTES: u32 = 0x80;
const FILE_GENERIC_READ: u32 = 0x0012_0089;
const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_ALL: u32 = 7;
const ATTRIBUTE_DIRECTORY: u32 = 0x10;
const ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// `%ProgramData%\Ferrovisor` (chemin seul, sans création ni vérification).
pub fn racine() -> PathBuf {
    std::env::var_os("ProgramData")
        .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from)
        .join("Ferrovisor")
}

/// Descripteur de sécurité (SDDL) d'un objet ouvert. Erreur : code Windows.
pub fn sddl_de(h: HANDLE, genre: SE_OBJECT_TYPE, info: u32) -> Result<String, u32> {
    let mut sd: *mut c_void = null_mut();
    // SAFETY: handle valide ; seul le descripteur complet est demandé, libéré par LocalFree.
    let rc = unsafe {
        GetSecurityInfo(
            h,
            genre,
            info,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        )
    };
    if rc != 0 {
        return Err(rc);
    }
    let mut texte: *mut u16 = null_mut();
    // SAFETY: descripteur valide ; `texte` reçoit une chaîne à libérer par LocalFree.
    let ok = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            info,
            &mut texte,
            null_mut(),
        )
    };
    // SAFETY: lecture du dernier code d'erreur, puis de la chaîne terminée par NUL.
    let res = unsafe {
        if ok == 0 {
            Err(GetLastError())
        } else {
            let n = (0..).take_while(|&i| *texte.add(i) != 0).count();
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(texte, n));
            LocalFree(texte.cast());
            Ok(s)
        }
    };
    // SAFETY: descripteur alloué par GetSecurityInfo.
    unsafe { LocalFree(sd) };
    res
}

/// Ouvre `path` sans suivre les liens et ne le rend que s'il respecte `regle`. Un fichier reste
/// fermé à l'écriture et à la suppression tant que le handle est ouvert.
fn ouvrir_sur(path: &Path, regle: Regle) -> Option<File> {
    let dossier = regle != Regle::Fichier;
    let (acces, partage) = if dossier {
        (READ_CONTROL | FILE_READ_ATTRIBUTES, FILE_SHARE_ALL)
    } else {
        (FILE_GENERIC_READ, FILE_SHARE_READ)
    };
    let f = OpenOptions::new()
        .access_mode(acces)
        .share_mode(partage)
        .custom_flags(FLAG_BACKUP_SEMANTICS | FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let h = f.as_raw_handle() as HANDLE;
    // SAFETY: structure de données brutes remplie par l'appel.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
    // SAFETY: handle valide tant que `f` vit.
    if unsafe { GetFileInformationByHandle(h, &mut info) } == 0
        || info.dwFileAttributes & ATTRIBUTE_REPARSE_POINT != 0
        || (info.dwFileAttributes & ATTRIBUTE_DIRECTORY != 0) != dossier
        || (!dossier && info.nNumberOfLinks != 1)
    {
        return None;
    }
    let sddl = sddl_de(
        h,
        SE_FILE_OBJECT,
        OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
    )
    .ok()?;
    sddl_sur(&sddl, regle).then_some(f)
}

/// Fichier ordinaire, de SYSTEM ou des Administrateurs, que personne d'autre ne peut modifier.
pub fn fichier_sur(path: &Path) -> Option<File> {
    ouvrir_sur(path, Regle::Fichier)
}

/// Crée le dossier avec son descripteur de sécurité. `Ok(false)` : le nom est déjà pris.
fn creer(path: &Path, sddl: &str) -> Result<bool, String> {
    let (texte, nom) = (wide(sddl), wide(&path.to_string_lossy()));
    let mut sd: *mut c_void = null_mut();
    // SAFETY: chaîne terminée par NUL ; `sd` reçoit un descripteur à libérer par LocalFree.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            texte.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        )
    } == 0
    {
        return Err("descripteur de sécurité refusé".into());
    }
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    // SAFETY: chemin terminé par NUL ; attributs valides pendant l'appel.
    let ok = unsafe { CreateDirectoryW(nom.as_ptr(), &sa) };
    // SAFETY: lecture du dernier code d'erreur, puis libération du descripteur.
    let err = unsafe {
        let e = GetLastError();
        LocalFree(sd);
        e
    };
    match (ok != 0, err) {
        (true, _) => Ok(true),
        (false, ERROR_ALREADY_EXISTS) => Ok(false),
        (false, e) => Err(format!("création de {} : code {e}", path.display())),
    }
}

/// Garantit un dossier sûr en `path`. Renvoie le nom sous lequel l'ancien a été écarté.
fn dossier(path: &Path, sddl: &str, regle: Regle) -> Result<Option<PathBuf>, String> {
    let mut ecarte = None;
    for essai in 0..3 {
        if creer(path, sddl)? || ouvrir_sur(path, regle).is_some() {
            return Ok(ecarte);
        }
        let t = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let mut nom = path.as_os_str().to_owned();
        nom.push(format!(".ecarte-{t}-{essai}"));
        std::fs::rename(path, &nom)
            .map_err(|e| format!("{} n'est pas sûr et reste en place : {e}", path.display()))?;
        ecarte = Some(PathBuf::from(nom));
    }
    Err(format!(
        "{} : recréé sans cesse par un tiers",
        path.display()
    ))
}

/// Reprend la sauvegarde 2D d'une ancienne racine écartée : uniquement les fichiers sûrs, recopiés
/// (donc avec les droits du dossier neuf).
fn reprendre_2d(ancienne: &Path, notes: &mut Vec<String>) {
    let source = ancienne.join(DOSSIER_2D);
    let reel = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    if !reel(ancienne) || !reel(&source) {
        return;
    }
    let dest = racine().join(DOSSIER_2D);
    if let Err(e) = dossier(&dest, DOSSIER_PRIVE_SDDL, Regle::DossierPrive) {
        notes.push(format!("sauvegarde 2D non reprise : {e}"));
        return;
    }
    for nom in FICHIERS_2D {
        let Some(mut de) = fichier_sur(&source.join(nom)) else {
            notes.push(format!(
                "sauvegarde 2D : {nom} absent ou non sûr, non repris"
            ));
            continue;
        };
        let copie = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dest.join(nom))
            .and_then(|mut vers| std::io::copy(&mut de, &mut vers));
        notes.push(match copie {
            Ok(_) => format!("sauvegarde 2D : {nom} repris"),
            Err(e) => format!("sauvegarde 2D : {nom} non repris : {e}"),
        });
    }
}

/// Prépare la racine (une fois par processus, service seulement). Ne journalise rien (le journal
/// est dans ce dossier) : renvoie les remarques.
pub fn preparer_racine() -> Result<Vec<String>, String> {
    static PRETE: Mutex<bool> = Mutex::new(false);
    let mut prete = PRETE.lock().unwrap_or_else(|e| e.into_inner());
    let mut notes = Vec::new();
    if !*prete {
        if let Some(ancienne) = dossier(&racine(), DOSSIER_RACINE_SDDL, Regle::Racine)? {
            notes.push(format!(
                "dossier de données non sûr écarté : {}",
                ancienne.display()
            ));
            reprendre_2d(&ancienne, &mut notes);
        }
        *prete = true;
    }
    Ok(notes)
}

/// Sous-dossier réservé à SYSTEM et aux Administrateurs, vérifié à chaque appel.
pub fn sous_dossier(nom: &str) -> Result<PathBuf, String> {
    for note in preparer_racine()? {
        log("WARN", &note);
    }
    let path = racine().join(nom);
    if let Some(ancien) = dossier(&path, DOSSIER_PRIVE_SDDL, Regle::DossierPrive)? {
        log(
            "WARN",
            &format!("dossier non sûr écarté : {}", ancien.display()),
        );
    }
    Ok(path)
}
