//! Applications des fenêtres (phase 6b) : chemin de l'exécutable, nom affiché (FileDescription)
//! et AppUserModelID, avec des caches (une fenêtre est interrogée à chaque passage de la
//! Cohérence, jusqu'à 30 fois par seconde). Les règles de regroupement et de nommage sont pures
//! (`logic::app_identity`) ; ce module ne fait que lire Windows.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::GUID;
use windows::core::PCWSTR;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{
    FOLDERID_AppsFolder, IShellItem, SHCreateItemInKnownFolder, KF_FLAG_DEFAULT,
    SIGDN_NORMALDISPLAY,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;
use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoExW, GetFileVersionInfoSizeExW, VerQueryValueW, FILE_VER_GET_LOCALISED,
};
use windows_sys::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::logic::translation_order;
use crate::win::wide;

/// Ce que l'on sait d'un processus (lu une fois, tant qu'il a des fenêtres).
#[derive(Debug, Clone, Default)]
pub struct ProcInfo {
    pub exe_path: String,
    /// FileDescription de l'exécutable, dans la langue de l'utilisateur si le fichier la fournit
    /// (vide : absente ou illisible).
    pub description: String,
    /// AppUserModelID du paquet (application empaquetée), sinon vide.
    pub package_aumid: String,
}

static PROCS: Mutex<BTreeMap<u32, ProcInfo>> = Mutex::new(BTreeMap::new());
/// AppUserModelID par fenêtre : (valeur, instant de la lecture).
static AUMIDS: Mutex<BTreeMap<u64, (String, Instant)>> = Mutex::new(BTreeMap::new());
/// Une fenêtre sans AppUserModelID est réinterrogée après ce délai (certaines applications le
/// posent après la création de la fenêtre).
const AUMID_RETRY: Duration = Duration::from_secs(2);

/// Informations du processus `pid` (en cache).
pub fn proc_info(pid: u32) -> ProcInfo {
    if let Some(p) = PROCS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&pid)
        .cloned()
    {
        return p;
    }
    let p = read_proc(pid);
    PROCS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(pid, p.clone());
    p
}

/// Oublie les processus et fenêtres disparus (un pid peut être réutilisé).
pub fn prune(pids: &BTreeSet<u32>, windows: &BTreeSet<u64>) {
    PROCS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|p, _| pids.contains(p));
    AUMIDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|w, _| windows.contains(w));
}

fn read_proc(pid: u32) -> ProcInfo {
    // SAFETY: OpenProcess / QueryFullProcessImageNameW / GetApplicationUserModelId avec tampons
    // valides ; le handle est refermé.
    unsafe {
        let p: HANDLE = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if p.is_null() {
            return ProcInfo::default();
        }
        let mut buf = [0u16; 1040];
        let mut n = buf.len() as u32;
        let exe_path = if QueryFullProcessImageNameW(p, 0, buf.as_mut_ptr(), &mut n) != 0 {
            String::from_utf16_lossy(&buf[..n as usize])
        } else {
            String::new()
        };
        let mut aumid = [0u16; 256];
        let mut len = aumid.len() as u32;
        let package_aumid =
            if GetApplicationUserModelId(p, &mut len, aumid.as_mut_ptr()) == 0 && len > 1 {
                String::from_utf16_lossy(&aumid[..(len - 1) as usize])
            } else {
                String::new()
            };
        CloseHandle(p);
        let description = if exe_path.is_empty() {
            String::new()
        } else {
            file_description(&exe_path)
        };
        ProcInfo {
            exe_path,
            description,
            package_aumid,
        }
    }
}

/// FileDescription du bloc de version d'un exécutable (vide si absent), dans la langue de
/// l'interface de l'utilisateur : version localisée (fichiers MUI : `FILE_VER_GET_LOCALISED`),
/// puis traduction préférée du bloc (`logic::translation_order`).
fn file_description(path: &str) -> String {
    let w = wide(path);
    // SAFETY: les API de version lisent `w` (terminé par un zéro) et écrivent dans `data`, dont la
    // taille vient de GetFileVersionInfoSizeW ; les pointeurs rendus par VerQueryValueW pointent
    // dans `data`, vivant pendant la lecture.
    unsafe {
        let mut handle = 0u32;
        let size = GetFileVersionInfoSizeExW(FILE_VER_GET_LOCALISED, w.as_ptr(), &mut handle);
        if size == 0 || size > 4 * 1024 * 1024 {
            return String::new();
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoExW(
            FILE_VER_GET_LOCALISED,
            w.as_ptr(),
            0,
            size,
            data.as_mut_ptr().cast(),
        ) == 0
        {
            return String::new();
        }
        // Langues du bloc (couples langue, page de codes), puis valeurs usuelles.
        let mut langs: Vec<(u16, u16)> = Vec::new();
        let mut p: *mut c_void = null_mut();
        let mut len = 0u32;
        let key = wide("\\VarFileInfo\\Translation");
        if VerQueryValueW(data.as_ptr().cast(), key.as_ptr(), &mut p, &mut len) != 0 && !p.is_null()
        {
            let pairs = p as *const u16;
            for i in 0..(len / 4) as usize {
                langs.push((*pairs.add(i * 2), *pairs.add(i * 2 + 1)));
            }
        }
        let langs = translation_order(&langs, GetUserDefaultUILanguage());
        for (lang, cp) in langs {
            let sub = wide(&format!(
                "\\StringFileInfo\\{lang:04X}{cp:04X}\\FileDescription"
            ));
            let mut s: *mut c_void = null_mut();
            let mut n = 0u32;
            if VerQueryValueW(data.as_ptr().cast(), sub.as_ptr(), &mut s, &mut n) != 0
                && !s.is_null()
                && n > 1
            {
                let chars = std::slice::from_raw_parts(s as *const u16, n as usize);
                let end = chars.iter().position(|&c| c == 0).unwrap_or(chars.len());
                let text = String::from_utf16_lossy(&chars[..end]).trim().to_string();
                if !text.is_empty() {
                    return text;
                }
            }
        }
        String::new()
    }
}

/// `PKEY_AppUserModel_ID` : {9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, 5.
const PKEY_APPUSERMODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
    pid: 5,
};

/// AppUserModelID posé sur la fenêtre `id` (vide s'il n'y en a pas). Mis en cache.
pub fn window_aumid(id: u64) -> String {
    {
        let g = AUMIDS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((v, at)) = g.get(&id) {
            if !v.is_empty() || at.elapsed() < AUMID_RETRY {
                return v.clone();
            }
        }
    }
    let v = read_window_aumid(id);
    AUMIDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, (v.clone(), Instant::now()));
    v
}

fn read_window_aumid(id: u64) -> String {
    let h = windows::Win32::Foundation::HWND(id as usize as *mut c_void);
    // SAFETY: COM est initialisé sur ce fil (fil de la Cohérence) ; le magasin de propriétés
    // d'une fenêtre périmée fait simplement échouer l'appel.
    unsafe {
        let Ok(store) = SHGetPropertyStoreForWindow::<IPropertyStore>(h) else {
            return String::new();
        };
        let Ok(v) = store.GetValue(&PKEY_APPUSERMODEL_ID) else {
            return String::new();
        };
        // Lecture directe d'une chaîne (VT_LPWSTR) : `Display` passerait par propsys.dll, que
        // l'agent n'importe pas par ailleurs. Le PROPVARIANT se libère seul (ole32).
        if v.vt() != VT_LPWSTR {
            return String::new();
        }
        let p = v.Anonymous.Anonymous.Anonymous.pwszVal;
        if p.is_null() {
            return String::new();
        }
        p.to_string().unwrap_or_default().trim().to_string()
    }
}

/// Noms d'affichage du shell par AppUserModelID (les absences aussi : une recherche par
/// application, pas par passage).
static SHELL_NAMES: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// Nom d'affichage du shell pour un AppUserModelID, dans la langue de l'utilisateur (« Bloc-notes »,
/// « Microsoft Edge »), comme la barre des tâches : l'élément `shell:AppsFolder\<AUMID>`. Vide si
/// le shell ne connaît pas cet identifiant (application Win32 sans raccourci, PWA…). En cache.
pub fn shell_name(aumid: &str) -> String {
    if aumid.is_empty() {
        return String::new();
    }
    if let Some(v) = SHELL_NAMES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(aumid)
    {
        return v.clone();
    }
    let v = read_shell_name(aumid);
    SHELL_NAMES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(aumid.to_string(), v.clone());
    v
}

fn read_shell_name(aumid: &str) -> String {
    let w = wide(aumid);
    // SAFETY: COM est initialisé sur ce fil (fil de la Cohérence) ; `w` se termine par un zéro ;
    // la chaîne rendue par GetDisplayName appartient à l'appelant (CoTaskMemFree).
    unsafe {
        let Ok(item) = SHCreateItemInKnownFolder::<_, IShellItem>(
            &FOLDERID_AppsFolder,
            KF_FLAG_DEFAULT,
            PCWSTR(w.as_ptr()),
        ) else {
            return String::new();
        };
        let Ok(name) = item.GetDisplayName(SIGDN_NORMALDISPLAY) else {
            return String::new();
        };
        let text = name.to_string().unwrap_or_default().trim().to_string();
        CoTaskMemFree(Some(name.0 as *const c_void));
        text
    }
}
