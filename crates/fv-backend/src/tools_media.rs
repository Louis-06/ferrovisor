//! Média « Outils Ferrovisor » : pilotes virtio-win (Windows 11 ARM64) et script d'installation.
//!
//! Le média est une ISO (`FV_TOOLS`) construite côté Mac à partir de l'ISO officielle
//! virtio-win, mise en cache dans `<FV_HOME>/cache`. Elle est ensuite attachée à la VM
//! (à froid ou à chaud) comme lecteur USB amovible.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::BackendError;

/// Version de virtio-win embarquée.
pub const VIRTIO_WIN_VERSION: &str = "0.1.302";
/// Source officielle de l'ISO virtio-win.
pub const VIRTIO_WIN_URL: &str = "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/archive-virtio/virtio-win-0.1.302-1/virtio-win-0.1.302.iso";
/// Empreinte SHA-256 attendue de l'ISO virtio-win.
pub const VIRTIO_WIN_SHA256: &str =
    "303f7ae40dad495d6ae474fdc571df58958a4dbc5c37a522d80f9a203867949d";
/// Taille attendue de l'ISO virtio-win, en octets.
pub const VIRTIO_WIN_SIZE: u64 = 877_373_440;
/// Version du générateur du média : à incrémenter quand le contenu produit change.
pub const GENERATOR_VERSION: &str = "1";

const HDIUTIL: &str = "/usr/bin/hdiutil";
const PLUTIL: &str = "/usr/bin/plutil";

/// Source d'une ISO à récupérer (paramétrable pour les tests).
#[derive(Debug, Clone)]
pub struct IsoSource<'a> {
    pub url: &'a str,
    pub sha256: &'a str,
    pub size: Option<u64>,
}

impl IsoSource<'static> {
    /// L'ISO virtio-win officielle.
    pub const VIRTIO_WIN: IsoSource<'static> = IsoSource {
        url: VIRTIO_WIN_URL,
        sha256: VIRTIO_WIN_SHA256,
        size: Some(VIRTIO_WIN_SIZE),
    };
}

/// Chemin de l'ISO virtio-win en cache.
pub fn virtio_win_iso(cache_dir: &Path) -> PathBuf {
    cache_dir.join(format!("virtio-win-{VIRTIO_WIN_VERSION}.iso"))
}

/// Chemin de l'ISO « Outils Ferrovisor » générée.
pub fn tools_iso_path(tools_dir: &Path) -> PathBuf {
    tools_dir.join(format!("ferrovisor-tools-{VIRTIO_WIN_VERSION}.iso"))
}

fn generator_marker(tools_dir: &Path) -> PathBuf {
    tools_dir.join("generator.txt")
}

/// Empreinte SHA-256 (hexadécimal minuscule) d'un fichier, lu par blocs.
pub fn sha256_file(path: &Path) -> Result<String, BackendError> {
    let mut f = File::open(path)
        .map_err(|e| BackendError::io(format!("ouverture de {}", path.display()), e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| BackendError::io(format!("lecture de {}", path.display()), e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Vérifie l'empreinte d'un fichier ; erreur [`BackendError::ChecksumMismatch`] sinon.
pub fn verify_sha256(path: &Path, expected: &str) -> Result<(), BackendError> {
    let actual = sha256_file(path)?;
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(BackendError::ChecksumMismatch {
            path: path.to_path_buf(),
            expected: expected.to_lowercase(),
            actual,
        })
    }
}

/// Garantit la présence de l'ISO virtio-win dans `cache_dir` et renvoie son chemin.
///
/// * `from` fourni : copie (lien dur si même volume) après vérification de l'empreinte ;
/// * sinon : téléchargement par `curl` vers un `.part`, vérification, puis renommage.
///
/// Un fichier déjà en cache n'est pas re-vérifié (il n'est écrit qu'après vérification) : sa
/// taille doit seulement correspondre.
pub fn fetch_virtio_win(cache_dir: &Path, from: Option<&Path>) -> Result<PathBuf, BackendError> {
    fetch_iso(
        cache_dir,
        &virtio_win_iso(cache_dir),
        from,
        &IsoSource::VIRTIO_WIN,
        "curl",
    )
}

/// Cœur de [`fetch_virtio_win`], paramétrable (source, destination, programme `curl`).
pub fn fetch_iso(
    cache_dir: &Path,
    dest: &Path,
    from: Option<&Path>,
    source: &IsoSource<'_>,
    curl: &str,
) -> Result<PathBuf, BackendError> {
    if let (Ok(m), None) = (fs::metadata(dest), from) {
        if m.is_file() && source.size.map_or(true, |s| s == m.len()) {
            return Ok(dest.to_path_buf());
        }
    }
    fs::create_dir_all(cache_dir)
        .map_err(|e| BackendError::io(format!("création de {}", cache_dir.display()), e))?;
    let part = dest.with_extension("iso.part");
    let _ = fs::remove_file(&part);

    match from {
        Some(src) => {
            verify_sha256(src, source.sha256)?;
            // Écriture atomique : lien dur si possible (même volume), sinon copie vers .part.
            let _ = fs::remove_file(dest);
            if fs::hard_link(src, dest).is_err() {
                info!(src = %src.display(), "copie de l'ISO virtio-win dans le cache");
                if let Err(e) = fs::copy(src, &part) {
                    let _ = fs::remove_file(&part);
                    return Err(BackendError::io(format!("copie de {}", src.display()), e));
                }
                fs::rename(&part, dest)
                    .map_err(|e| BackendError::io(format!("création de {}", dest.display()), e))?;
            }
        }
        None => {
            info!(url = source.url, "téléchargement de l'ISO virtio-win");
            let out = Command::new(curl)
                .args(["-fL", "--retry", "3", "-sS", "-o"])
                .arg(&part)
                .arg(source.url)
                .output()
                .map_err(|e| BackendError::io("lancement de curl", e))?;
            if !out.status.success() {
                let _ = fs::remove_file(&part);
                return Err(BackendError::CommandFailed {
                    program: "curl".into(),
                    status: out.status.to_string(),
                    stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                });
            }
            if let Err(e) = verify_sha256(&part, source.sha256) {
                // Ne jamais conserver un téléchargement dont l'empreinte diffère.
                let _ = fs::remove_file(&part);
                return Err(e);
            }
            fs::rename(&part, dest)
                .map_err(|e| BackendError::io(format!("création de {}", dest.display()), e))?;
        }
    }
    Ok(dest.to_path_buf())
}

/// Dossiers de pilotes `<pilote>/w11/ARM64` présents sous `root` : (nom du pilote, chemin).
pub fn select_driver_dirs(root: &Path) -> Result<Vec<(String, PathBuf)>, BackendError> {
    let rd = fs::read_dir(root)
        .map_err(|e| BackendError::io(format!("lecture de {}", root.display()), e))?;
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let arm = entry.path().join("w11").join("ARM64");
        if !name.starts_with('.') && arm.is_dir() {
            out.push((name, arm));
        }
    }
    out.sort();
    Ok(out)
}

/// Fichiers de licence ou de notice à la racine de l'ISO virtio-win.
pub fn select_license_files(root: &Path) -> Result<Vec<PathBuf>, BackendError> {
    let rd = fs::read_dir(root)
        .map_err(|e| BackendError::io(format!("lecture de {}", root.display()), e))?;
    let mut out: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.path().is_file())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_lowercase();
            n.contains("license") || n.contains("licence") || n.contains("notice")
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    Ok(out)
}

/// Copie récursive d'un dossier de pilote, sans les `.pdb` (symboles de débogage).
fn copy_driver_tree(src: &Path, dst: &Path) -> Result<(), BackendError> {
    fs::create_dir_all(dst)
        .map_err(|e| BackendError::io(format!("création de {}", dst.display()), e))?;
    let rd = fs::read_dir(src)
        .map_err(|e| BackendError::io(format!("lecture de {}", src.display()), e))?;
    for entry in rd.flatten() {
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_driver_tree(&path, &target)?;
        } else if !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("pdb"))
        {
            fs::copy(&path, &target)
                .map_err(|e| BackendError::io(format!("copie de {}", path.display()), e))?;
            // Les fichiers viennent d'un média en lecture seule : les rendre supprimables.
            let _ = set_writable(&target);
        }
    }
    Ok(())
}

fn set_writable(p: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(0o644))
}

/// Convertit en CRLF (texte ASCII).
fn crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// Contenu de `Installer.cmd` (CRLF, ASCII pur).
pub fn installer_cmd() -> String {
    crlf(
        r#"@echo off
rem Ferrovisor - installation des pilotes invite (virtio) pour Windows 11 ARM64.
setlocal
set "LOG=%TEMP%\ferrovisor-tools.log"

rem --- Auto-elevation : pnputil exige les droits administrateur.
net session >nul 2>&1
if %errorlevel% neq 0 (
    echo Demande des droits administrateur...
    powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -Verb RunAs"
    exit /b
)

echo Ferrovisor - installation des pilotes invite
echo Journal : %LOG%
echo. > "%LOG%"
echo === Ferrovisor Tools - %DATE% %TIME% === >> "%LOG%"
pnputil /add-driver "%~dp0drivers\*.inf" /subdirs /install >> "%LOG%" 2>&1
set "RC=%errorlevel%"
rem 3010 = succes, redemarrage requis.
if "%RC%"=="3010" set "RC=0"
type "%LOG%"
echo.
if "%RC%"=="0" (
    echo Pilotes installes. Redemarrez Windows pour terminer l'installation.
) else (
    echo pnputil a retourne le code %RC%. Consultez le journal : %LOG%
)
pause
exit /b %RC%
"#,
    )
}

/// Contenu de `LISEZMOI.txt` (CRLF, ASCII pur).
pub fn readme_txt() -> String {
    crlf(&format!(
        r#"Outils Ferrovisor
=================

Ce media (lecteur FV_TOOLS) contient les pilotes invite pour Windows 11 ARM64 :
reseau (NetKVM), memoire ballon (Balloon), generateur aleatoire (viorng),
stockage (viostor, vioscsi), entrees (vioinput), serie virtio (vioserial),
systeme de fichiers partages (viofs), affichage (viogpudo), pvpanic, viomem, viosock.

Installation
------------
1. Ouvrez le lecteur FV_TOOLS dans l'Explorateur de fichiers.
2. Double-cliquez sur Installer.cmd et acceptez la demande d'elevation.
3. Attendez le message final, puis redemarrez Windows.

Le journal de l'installation est ecrit dans %TEMP%\ferrovisor-tools.log.

Origine et licence
------------------
Les pilotes proviennent du projet virtio-win (Fedora / Red Hat), version {VIRTIO_WIN_VERSION},
https://github.com/virtio-win/virtio-win-pkg-scripts . Leurs catalogues sont signes par
Microsoft Windows Hardware Compatibility Publisher. Les fichiers de licence d'origine se
trouvent a la racine de ce media. Ferrovisor n'a modifie aucun pilote.
"#
    ))
}

/// Garde RAII : détache l'image montée (et supprime le point de montage temporaire).
struct MountGuard {
    mount_point: PathBuf,
}

impl MountGuard {
    /// Monte l'ISO en lecture seule dans un sous-dossier de `parent`.
    fn attach(iso: &Path, parent: &Path) -> Result<Self, BackendError> {
        let out = Command::new(HDIUTIL)
            .args(["attach", "-readonly", "-nobrowse", "-mountrandom"])
            .arg(parent)
            .arg("-plist")
            .arg(iso)
            .output()
            .map_err(|e| BackendError::io("lancement de hdiutil", e))?;
        if !out.status.success() {
            return Err(BackendError::CommandFailed {
                program: "hdiutil attach".into(),
                status: out.status.to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
        // La sortie -plist est convertie en JSON par plutil (pas de parseur plist en dépendance).
        let mount_point = plist_mount_point(&out.stdout)?;
        Ok(Self { mount_point })
    }
}

impl Drop for MountGuard {
    fn drop(&mut self) {
        for force in [false, true] {
            let mut cmd = Command::new(HDIUTIL);
            cmd.arg("detach");
            if force {
                cmd.arg("-force");
            }
            cmd.arg(&self.mount_point);
            if cmd.output().is_ok_and(|o| o.status.success()) {
                return;
            }
        }
        warn!(mount = %self.mount_point.display(), "détachement de l'image impossible");
    }
}

/// Extrait le premier `mount-point` d'une sortie `hdiutil attach -plist`.
fn plist_mount_point(plist: &[u8]) -> Result<PathBuf, BackendError> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new(PLUTIL)
        .args(["-convert", "json", "-o", "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| BackendError::io("lancement de plutil", e))?;
    let mut stdin = child.stdin.take().expect("stdin demandé");
    let data = plist.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&data));
    let out = child
        .wait_with_output()
        .map_err(|e| BackendError::io("plutil", e))?;
    let _ = writer.join();
    if !out.status.success() {
        return Err(BackendError::ToolsMedia(format!(
            "sortie hdiutil illisible : {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| BackendError::ToolsMedia(format!("JSON plutil invalide : {e}")))?;
    v["system-entities"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|e| e["mount-point"].as_str())
        .map(PathBuf::from)
        .ok_or_else(|| BackendError::ToolsMedia("point de montage absent de hdiutil".into()))
}

/// Dossier temporaire supprimé à la fin (même en cas d'erreur).
struct TempDir(PathBuf);

impl TempDir {
    fn new(parent: &Path, prefix: &str) -> Result<Self, BackendError> {
        let p = parent.join(format!("{prefix}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p)
            .map_err(|e| BackendError::io(format!("création de {}", p.display()), e))?;
        Ok(Self(p))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Prépare le contenu du média dans `staging` à partir de la racine montée d'virtio-win.
pub fn stage_tools_tree(virtio_root: &Path, staging: &Path) -> Result<Vec<String>, BackendError> {
    let drivers = select_driver_dirs(virtio_root)?;
    if drivers.is_empty() {
        return Err(BackendError::ToolsMedia(
            "aucun pilote w11/ARM64 dans l'ISO virtio-win".into(),
        ));
    }
    let mut names = Vec::new();
    for (name, dir) in &drivers {
        copy_driver_tree(dir, &staging.join("drivers").join(name))?;
        names.push(name.clone());
    }
    for lic in select_license_files(virtio_root)? {
        let target = staging.join(lic.file_name().expect("fichier"));
        fs::copy(&lic, &target)
            .map_err(|e| BackendError::io(format!("copie de {}", lic.display()), e))?;
        let _ = set_writable(&target);
    }
    let write = |name: &str, content: String| {
        let p = staging.join(name);
        fs::write(&p, content)
            .map_err(|e| BackendError::io(format!("écriture de {}", p.display()), e))
    };
    write("Installer.cmd", installer_cmd())?;
    write("LISEZMOI.txt", readme_txt())?;
    write(
        "version.txt",
        crlf(&format!(
            "generator={GENERATOR_VERSION}\nvirtio-win={VIRTIO_WIN_VERSION}\n"
        )),
    )?;
    Ok(names)
}

/// Construit (si besoin) `<tools_dir>/ferrovisor-tools-<version>.iso` à partir de l'ISO virtio-win.
/// Régénérée seulement si absente ou si la version du générateur a changé.
pub fn build_tools_iso(tools_dir: &Path, virtio_iso: &Path) -> Result<PathBuf, BackendError> {
    let iso = tools_iso_path(tools_dir);
    let marker = generator_marker(tools_dir);
    if iso.is_file() && fs::read_to_string(&marker).is_ok_and(|v| v.trim() == GENERATOR_VERSION) {
        return Ok(iso);
    }
    fs::create_dir_all(tools_dir)
        .map_err(|e| BackendError::io(format!("création de {}", tools_dir.display()), e))?;
    let staging = TempDir::new(tools_dir, ".staging")?;
    let mnt_parent = TempDir::new(tools_dir, ".mnt")?;
    {
        let mount = MountGuard::attach(virtio_iso, &mnt_parent.0)?;
        let names = stage_tools_tree(&mount.mount_point, &staging.0)?;
        info!(drivers = ?names, "pilotes copiés");
    } // image détachée ici

    let building = tools_dir.join(".building.iso");
    let _ = fs::remove_file(&building);
    let out = Command::new(HDIUTIL)
        .args([
            "makehybrid",
            "-iso",
            "-joliet",
            "-default-volume-name",
            "FV_TOOLS",
            "-o",
        ])
        .arg(&building)
        .arg(&staging.0)
        .output()
        .map_err(|e| BackendError::io("lancement de hdiutil", e))?;
    if !out.status.success() {
        let _ = fs::remove_file(&building);
        return Err(BackendError::CommandFailed {
            program: "hdiutil makehybrid".into(),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    let _ = fs::remove_file(&iso);
    fs::rename(&building, &iso)
        .map_err(|e| BackendError::io(format!("création de {}", iso.display()), e))?;
    fs::write(&marker, GENERATOR_VERSION)
        .map_err(|e| BackendError::io(format!("écriture de {}", marker.display()), e))?;
    Ok(iso)
}

/// État du cache et du média généré.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ToolsMediaStatus {
    pub virtio_win_version: String,
    pub virtio_win_iso: PathBuf,
    pub virtio_win_cached: bool,
    pub tools_iso: PathBuf,
    pub tools_iso_built: bool,
    pub generator_version: String,
}

/// Décrit l'état du cache (`cache_dir`) et du média (`tools_dir`).
pub fn status(cache_dir: &Path, tools_dir: &Path) -> ToolsMediaStatus {
    let virtio = virtio_win_iso(cache_dir);
    let iso = tools_iso_path(tools_dir);
    ToolsMediaStatus {
        virtio_win_version: VIRTIO_WIN_VERSION.into(),
        virtio_win_cached: fs::metadata(&virtio).is_ok_and(|m| m.len() == VIRTIO_WIN_SIZE),
        virtio_win_iso: virtio,
        tools_iso_built: iso.is_file()
            && fs::read_to_string(generator_marker(tools_dir))
                .is_ok_and(|v| v.trim() == GENERATOR_VERSION),
        tools_iso: iso,
        generator_version: GENERATOR_VERSION.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC_SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn installer_crlf_ascii_pnputil_et_elevation() {
        let s = installer_cmd();
        assert!(s.is_ascii(), "ASCII pur (pas d'accents)");
        assert!(s.lines().count() > 10);
        assert!(!s.replace("\r\n", "").contains('\n'), "LF isolé");
        assert!(!s.replace("\r\n", "").contains('\r'), "CR isolé");
        assert!(s.ends_with("\r\n"));
        assert!(s.contains("net session"));
        assert!(s.contains("Start-Process"));
        assert!(s.contains("-Verb RunAs"));
        assert!(s.contains(r#"pnputil /add-driver "%~dp0drivers\*.inf" /subdirs /install"#));
        assert!(s.contains("%TEMP%\\ferrovisor-tools.log"));
        assert!(s.contains("pause"));
    }

    #[test]
    fn lisezmoi_crlf_ascii() {
        let s = readme_txt();
        assert!(s.is_ascii());
        assert!(s.contains("Installer.cmd") && s.contains("FV_TOOLS"));
        assert!(s.contains("virtio-win") && s.contains(VIRTIO_WIN_VERSION));
        assert!(s.contains("Redemarrez") || s.contains("redemarrez"));
        assert!(!s.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn sha256_fichier_factice() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("abc.bin");
        fs::write(&f, b"abc").unwrap();
        assert_eq!(sha256_file(&f).unwrap(), ABC_SHA);
        verify_sha256(&f, ABC_SHA).unwrap();
        verify_sha256(&f, &ABC_SHA.to_uppercase()).unwrap();
        assert!(matches!(
            verify_sha256(&f, &"0".repeat(64)),
            Err(BackendError::ChecksumMismatch { .. })
        ));
    }

    #[test]
    fn selection_des_dossiers_w11_arm64() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        for p in [
            "NetKVM/w11/ARM64",
            "Balloon/w11/ARM64",
            "viostor/w11/ARM64",
            "viostor/w11/amd64",
            "qxl/w10/amd64", // pas de w11/ARM64
            "NetKVM/w10/ARM64",
            ".hidden/w11/ARM64",
        ] {
            fs::create_dir_all(r.join(p)).unwrap();
        }
        fs::create_dir_all(r.join("fwcfg/w11")).unwrap();
        fs::write(r.join("virtio-win_license.txt"), "x").unwrap();
        fs::write(r.join("virtio-win-guest-tools.exe"), "x").unwrap();
        let names: Vec<_> = select_driver_dirs(r)
            .unwrap()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, ["Balloon", "NetKVM", "viostor"]);
        let lic = select_license_files(r).unwrap();
        assert_eq!(lic, [r.join("virtio-win_license.txt")]);
    }

    #[test]
    fn staging_sans_pdb_avec_scripts() {
        let d = tempfile::tempdir().unwrap();
        let virtio = d.path().join("virtio");
        let a = virtio.join("NetKVM/w11/ARM64");
        fs::create_dir_all(&a).unwrap();
        for f in [
            "netkvm.inf",
            "netkvm.sys",
            "netkvm.cat",
            "netkvm.pdb",
            "X.PDB",
        ] {
            fs::write(a.join(f), "x").unwrap();
        }
        fs::write(virtio.join("virtio-win_license.txt"), "lic").unwrap();
        let staging = d.path().join("stage");
        fs::create_dir_all(&staging).unwrap();
        let names = stage_tools_tree(&virtio, &staging).unwrap();
        assert_eq!(names, ["NetKVM"]);
        let dst = staging.join("drivers/NetKVM");
        assert!(dst.join("netkvm.inf").is_file() && dst.join("netkvm.sys").is_file());
        assert!(!dst.join("netkvm.pdb").exists() && !dst.join("X.PDB").exists());
        for f in [
            "Installer.cmd",
            "LISEZMOI.txt",
            "virtio-win_license.txt",
            "version.txt",
        ] {
            assert!(staging.join(f).is_file(), "{f}");
        }
        // Sans pilote : erreur explicite.
        let empty = d.path().join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert!(stage_tools_tree(&empty, &staging).is_err());
    }

    fn src(url: &str) -> IsoSource<'_> {
        IsoSource {
            url,
            sha256: ABC_SHA,
            size: Some(3),
        }
    }

    #[test]
    fn fetch_depuis_un_fichier_local() {
        let d = tempfile::tempdir().unwrap();
        let from = d.path().join("v.iso");
        fs::write(&from, b"abc").unwrap();
        let cache = d.path().join("cache");
        let dest = cache.join("virtio.iso");
        let out = fetch_iso(&cache, &dest, Some(&from), &src("unused"), "curl").unwrap();
        assert_eq!(out, dest);
        assert_eq!(fs::read(&dest).unwrap(), b"abc");
        assert!(from.exists(), "la source n'est pas supprimée");
        // En cache : pas de nouvelle vérification ni de réseau (curl inexistant).
        fetch_iso(&cache, &dest, None, &src("unused"), "/nonexistent/curl").unwrap();
    }

    #[test]
    fn fetch_refuse_une_empreinte_differente() {
        let d = tempfile::tempdir().unwrap();
        let from = d.path().join("bad.iso");
        fs::write(&from, b"abd").unwrap();
        let cache = d.path().join("cache");
        let dest = cache.join("virtio.iso");
        let e = fetch_iso(&cache, &dest, Some(&from), &src("unused"), "curl").unwrap_err();
        assert!(matches!(e, BackendError::ChecksumMismatch { .. }));
        assert!(!dest.exists());
    }

    #[test]
    fn telechargement_via_curl_sans_reseau() {
        // curl sait lire file:// : exerce le vrai chemin de téléchargement (.part, SHA, renommage).
        let d = tempfile::tempdir().unwrap();
        let served = d.path().join("served.iso");
        fs::write(&served, b"abc").unwrap();
        let url = format!("file://{}", served.display());
        let cache = d.path().join("cache");
        let dest = cache.join("virtio.iso");
        fetch_iso(&cache, &dest, None, &src(&url), "curl").unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"abc");
        assert!(!dest.with_extension("iso.part").exists());

        // Contenu altéré : refusé et .part supprimé.
        let bad_cache = d.path().join("cache2");
        let bad_dest = bad_cache.join("virtio.iso");
        fs::write(&served, b"xyz").unwrap();
        let e = fetch_iso(&bad_cache, &bad_dest, None, &src(&url), "curl").unwrap_err();
        assert!(matches!(e, BackendError::ChecksumMismatch { .. }));
        assert!(!bad_dest.exists() && !bad_dest.with_extension("iso.part").exists());

        // Échec de curl (fichier absent) : erreur propre.
        let miss = format!("file://{}/absent", d.path().display());
        let e = fetch_iso(&bad_cache, &bad_dest, None, &src(&miss), "curl").unwrap_err();
        assert!(matches!(e, BackendError::CommandFailed { .. }));
    }

    #[test]
    fn chemins_et_statut() {
        let d = tempfile::tempdir().unwrap();
        let (cache, tools) = (d.path().join("cache"), d.path().join("tools"));
        assert_eq!(virtio_win_iso(&cache), cache.join("virtio-win-0.1.302.iso"));
        assert_eq!(
            tools_iso_path(&tools),
            tools.join("ferrovisor-tools-0.1.302.iso")
        );
        let s = status(&cache, &tools);
        assert!(!s.virtio_win_cached && !s.tools_iso_built);
    }
}
