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
pub const GENERATOR_VERSION: &str = "7";
/// Nom de l'agent invité (compilé par `scripts/build-guest.sh`).
pub const AGENT_EXE_NAME: &str = "fv-agent.exe";

/// Service de redimensionnement de virtio-win (viogpudo) et son application de session.
pub const VGPU_SERVICE_EXE: &str = "vgpusrv.exe";
pub const VGPU_APP_EXE: &str = "viogpuap.exe";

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

/// Cherche `fv-agent.exe` : `FV_AGENT_EXE`, puis `<exécutable>/../Resources/fv-agent.exe`
/// (app), puis `<exécutable>/../guest/fv-agent.exe` (layout `target/release` → `target/guest`).
pub fn find_agent_exe() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    find_agent_exe_in(
        std::env::var_os("FV_AGENT_EXE").as_deref(),
        exe_dir.as_deref(),
    )
}

/// Cœur de [`find_agent_exe`], paramétrable pour les tests.
pub fn find_agent_exe_in(env: Option<&std::ffi::OsStr>, exe_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = env.filter(|p| !p.is_empty()) {
        // Une variable explicite qui ne désigne rien n'est pas contournée silencieusement.
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    let dir = exe_dir?;
    [
        dir.join("../Resources").join(AGENT_EXE_NAME),
        dir.join("../guest").join(AGENT_EXE_NAME),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

/// Nom de l'agent invité Linux (compilé par `scripts/build-guest-linux.sh`).
pub const LINUX_AGENT_NAME: &str = "fv-agent-linux";
/// Nom de l'agent sur le média et dans l'invité (`/usr/local/sbin/fv-agent`).
pub const LINUX_AGENT_MEDIA_NAME: &str = fv_agent_core::linux::BIN_NAME;
/// Étiquette de volume du média des outils Linux (`/dev/disk/by-label/FVTOOLS-LINUX`).
pub const LINUX_TOOLS_LABEL: &str = "FVTOOLS-LINUX";
/// Version du générateur du média Linux : à incrémenter quand son contenu change.
pub const LINUX_GENERATOR_VERSION: &str = "1";

/// Cherche l'agent Linux : `FV_AGENT_LINUX`, puis `<exécutable>/../Resources/fv-agent-linux`
/// (app), puis `<exécutable>/../guest/fv-agent-linux` (layout `target/release` → `target/guest`).
pub fn find_linux_agent() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    find_linux_agent_in(
        std::env::var_os("FV_AGENT_LINUX").as_deref(),
        exe_dir.as_deref(),
    )
}

/// Cœur de [`find_linux_agent`], paramétrable pour les tests.
pub fn find_linux_agent_in(
    env: Option<&std::ffi::OsStr>,
    exe_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(p) = env.filter(|p| !p.is_empty()) {
        // Une variable explicite qui ne désigne rien n'est pas contournée silencieusement.
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    let dir = exe_dir?;
    [
        dir.join("../Resources").join(LINUX_AGENT_NAME),
        dir.join("../guest").join(LINUX_AGENT_NAME),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

/// Chemin de l'ISO « Outils Ferrovisor » pour Linux (`FVTOOLS-LINUX`).
pub fn linux_tools_iso_path(tools_dir: &Path) -> PathBuf {
    tools_dir.join("ferrovisor-tools-linux.iso")
}

fn linux_marker(tools_dir: &Path) -> PathBuf {
    tools_dir.join("generator-linux.txt")
}

fn linux_marker_content(agent_sha: &str) -> String {
    format!("generator={LINUX_GENERATOR_VERSION}\nagent={agent_sha}\n")
}

fn linux_readme() -> String {
    format!(
        "Outils Ferrovisor pour Linux (agent invite)\n\
         ===========================================\n\
         \n\
         Installation (dans la VM, en root) :\n\
         \n\
         \x20   sudo mount -o ro /dev/disk/by-label/{LINUX_TOOLS_LABEL} /mnt\n\
         \x20   sudo /mnt/{LINUX_AGENT_MEDIA_NAME} install\n\
         \x20   sudo umount /mnt\n\
         \n\
         Si le media est monte sans droit d'execution (noexec) :\n\
         \n\
         \x20   sudo install -m755 /mnt/{LINUX_AGENT_MEDIA_NAME} /tmp/fv-agent && sudo /tmp/fv-agent install\n\
         \n\
         L'agent se copie dans {bin}/{LINUX_AGENT_MEDIA_NAME}, ecrit l'unite systemd {unit} (copie de\n\
         reference : {unit} sur ce media), la demarre et l'active au demarrage. SELinux reste\n\
         actif (contextes restaures). Une version plus recente deja installee est conservee.\n\
         \n\
         Commandes : {LINUX_AGENT_MEDIA_NAME} install | uninstall | status | version\n\
         Desinstallation : sudo {LINUX_AGENT_MEDIA_NAME} uninstall\n",
        bin = fv_agent_core::linux::BIN_DIR,
        unit = fv_agent_core::linux::UNIT_NAME,
    )
}

/// Contenu du média des outils Linux : (nom, octets).
pub fn linux_tools_files(agent: &[u8]) -> Vec<(String, Vec<u8>)> {
    vec![
        (LINUX_AGENT_MEDIA_NAME.to_string(), agent.to_vec()),
        (
            fv_agent_core::linux::UNIT_NAME.to_string(),
            fv_agent_core::linux::systemd_unit().into_bytes(),
        ),
        ("LISEZMOI.txt".to_string(), linux_readme().into_bytes()),
    ]
}

/// Construit (si besoin) `<tools_dir>/ferrovisor-tools-linux.iso` : agent, unité systemd de
/// référence et mode d'emploi, étiquette `FVTOOLS-LINUX`. ISO 9660 + Joliet écrite en Rust
/// (aucun `hdiutil`). Régénérée si elle est absente, si le générateur ou l'agent changent.
pub fn build_linux_tools_iso(tools_dir: &Path, agent: &Path) -> Result<PathBuf, BackendError> {
    let data = fs::read(agent)
        .map_err(|e| BackendError::io(format!("lecture de {}", agent.display()), e))?;
    let sha = sha256_bytes(&data);
    let iso = linux_tools_iso_path(tools_dir);
    let marker = linux_marker(tools_dir);
    let expected = linux_marker_content(&sha);
    if iso.is_file() && fs::read_to_string(&marker).is_ok_and(|v| v == expected) {
        return Ok(iso);
    }
    fs::create_dir_all(tools_dir)
        .map_err(|e| BackendError::io(format!("création de {}", tools_dir.display()), e))?;
    let files = linux_tools_files(&data);
    let entries: Vec<fv_image::iso9660::IsoFile<'_>> = files
        .iter()
        .map(|(name, data)| fv_image::iso9660::IsoFile { name, data })
        .collect();
    let bytes = fv_image::iso9660::build(LINUX_TOOLS_LABEL, &entries)
        .map_err(|e| BackendError::ToolsMedia(e.to_string()))?;
    let building = tools_dir.join(".building-linux.iso");
    fs::write(&building, bytes)
        .map_err(|e| BackendError::io(format!("écriture de {}", building.display()), e))?;
    fs::rename(&building, &iso)
        .map_err(|e| BackendError::io(format!("création de {}", iso.display()), e))?;
    fs::write(&marker, expected)
        .map_err(|e| BackendError::io(format!("écriture de {}", marker.display()), e))?;
    Ok(iso)
}

/// Nom du dossier du paquet du pilote 3D (`target/guest/viogpu3d-arm64`, `Resources/…` dans l'app).
pub const GPU_DRIVER_DIR_NAME: &str = "viogpu3d-arm64";
/// Fichiers du paquet envoyés à l'agent (`scripts/build-viogpu3d.sh`) ; les quatre premiers
/// sont indispensables, les autres complètent le pilote en mode utilisateur (UMD, service).
pub const GPU_DRIVER_FILES: [&str; 9] = [
    "viogpu3d.sys",
    "viogpu3d.inf",
    "viogpu3d.cat",
    "fv-test-signing.cer",
    "neptune_umd.dll",
    "vulkan_virtio.dll",
    "virtio_icd.json",
    "vgpusrv.exe",
    "viogpuap.exe",
];

/// Cherche le paquet du pilote 3D : `FV_GPU_DRIVER_DIR`, puis `<exécutable>/../Resources/viogpu3d-arm64`
/// (app), puis `<exécutable>/../guest/viogpu3d-arm64` (layout `target/release` → `target/guest`).
pub fn find_gpu_driver_dir() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    find_gpu_driver_dir_in(
        std::env::var_os("FV_GPU_DRIVER_DIR").as_deref(),
        exe_dir.as_deref(),
    )
}

/// Cœur de [`find_gpu_driver_dir`], paramétrable pour les tests.
pub fn find_gpu_driver_dir_in(
    env: Option<&std::ffi::OsStr>,
    exe_dir: Option<&Path>,
) -> Option<PathBuf> {
    let complete = |d: &Path| GPU_DRIVER_FILES[..5].iter().all(|f| d.join(f).is_file());
    if let Some(p) = env.filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        return complete(&p).then_some(p);
    }
    let dir = exe_dir?;
    [
        dir.join("../Resources").join(GPU_DRIVER_DIR_NAME),
        dir.join("../guest").join(GPU_DRIVER_DIR_NAME),
    ]
    .into_iter()
    .find(|d| complete(d))
}

/// Contenu attendu de `generator.txt` : version du générateur et empreinte de l'agent inclus.
fn marker_content(agent: Option<&Path>) -> String {
    let agent = agent
        .and_then(|p| sha256_file(p).ok())
        .map_or_else(|| "none".to_string(), |h| h[..16].to_string());
    format!("{GENERATOR_VERSION}\nagent={agent}\n")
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

/// Empreinte SHA-256 (hexadécimal minuscule) d'un tampon.
pub fn sha256_bytes(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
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
            // Le curl de macOS 27.3 (8.14.1) sort avec 0 sur une erreur `file://` quand `--retry`
            // est donné : un fichier absent est donc aussi un échec.
            if !out.status.success() || !part.is_file() {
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

/// Bloc d'auto-élévation commun aux scripts (droits administrateur requis).
const ELEVATE: &str = r#"net session >nul 2>&1
if %errorlevel% neq 0 (
    echo Demande des droits administrateur...
    powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -Verb RunAs"
    exit /b
)
"#;

/// Contenu de `Installer.cmd` (CRLF, ASCII pur).
pub fn installer_cmd() -> String {
    crlf(&format!(
        r#"@echo off
rem Ferrovisor - installation des pilotes invite (virtio) et de l'agent pour Windows 11 ARM64.
setlocal
set "LOG=%TEMP%\ferrovisor-tools.log"
rem /silent : installation automatique (autounattend de Ferrovisor), sans attente finale.
set "SILENT=0"
if /i "%~1"=="/silent" set "SILENT=1"

rem --- Auto-elevation : pnputil exige les droits administrateur.
{ELEVATE}
echo Ferrovisor - installation des pilotes invite
echo Journal : %LOG%
echo. > "%LOG%"
echo === Ferrovisor Tools - %DATE% %TIME% === >> "%LOG%"
pnputil /add-driver "%~dp0drivers\*.inf" /subdirs /install >> "%LOG%" 2>&1
set "RC=%errorlevel%"
rem 3010 = succes, redemarrage requis.
if "%RC%"=="3010" set "RC=0"

rem --- Agent Ferrovisor : service FerrovisorAgent (LocalSystem, demarrage automatique) qui possede
rem le port virtio-serie, plus un assistant dans la session de l'utilisateur (presse-papiers,
rem resolution, montage). Reinstallation idempotente : arret et suppression de l'ancien service
rem et des anciennes instances, copie, creation, redemarrage automatique en cas d'echec, demarrage.
if not exist "%~dp0agent\fv-agent.exe" goto :noagent
echo Installation de l'agent Ferrovisor (service + assistant de session)...
sc stop FerrovisorAgent >> "%LOG%" 2>&1
ping -n 4 127.0.0.1 >nul
taskkill /IM fv-agent.exe /F >> "%LOG%" 2>&1
sc delete FerrovisorAgent >> "%LOG%" 2>&1
ping -n 3 127.0.0.1 >nul
rem Restes d'une mise a jour de l'agent depuis l'hote (fv-agent.old / fv-agent.new).
del /F /Q "%ProgramFiles%\Ferrovisor\fv-agent.old" "%ProgramFiles%\Ferrovisor\fv-agent.new" >nul 2>&1
mkdir "%ProgramFiles%\Ferrovisor" >> "%LOG%" 2>&1
copy /Y "%~dp0agent\fv-agent.exe" "%ProgramFiles%\Ferrovisor\fv-agent.exe" >> "%LOG%" 2>&1
if errorlevel 1 goto :agentfail
rem Filet de securite : la cle Run lance l'assistant a l'ouverture de session (instance unique).
reg add HKLM\Software\Microsoft\Windows\CurrentVersion\Run /v FerrovisorAgent /t REG_SZ /d "\"%ProgramFiles%\Ferrovisor\fv-agent.exe\"" /f >> "%LOG%" 2>&1
sc create FerrovisorAgent binPath= "\"%ProgramFiles%\Ferrovisor\fv-agent.exe\" --service" start= auto obj= LocalSystem DisplayName= "Ferrovisor Agent" >> "%LOG%" 2>&1
if errorlevel 1 sc config FerrovisorAgent binPath= "\"%ProgramFiles%\Ferrovisor\fv-agent.exe\" --service" start= auto obj= LocalSystem >> "%LOG%" 2>&1
if errorlevel 1 goto :agentfail
sc description FerrovisorAgent "Canal entre Windows et Ferrovisor (presse-papiers, resolution, arret, dossier partage)" >> "%LOG%" 2>&1
sc failure FerrovisorAgent reset= 86400 actions= restart/5000/restart/5000/restart/30000 >> "%LOG%" 2>&1
sc start FerrovisorAgent >> "%LOG%" 2>&1
sc query FerrovisorAgent >> "%LOG%" 2>&1
set "AGENTMSG=Agent Ferrovisor installe (service FerrovisorAgent demarre)."
goto :agentdone
:agentfail
set "AGENTMSG=Echec de l'installation de l'agent. Consultez le journal : %LOG%"
goto :agentdone
:noagent
set "AGENTMSG=Pas d'agent sur ce media (agent\fv-agent.exe absent)."
:agentdone

rem --- Service de resolution virtio-win : vgpusrv.exe (service) lance viogpuap.exe dans la
rem session ; les deux fichiers doivent rester dans le meme dossier. Reinstallation propre :
rem arret, copie, desinstallation (-u) puis installation (-i, demarrage automatique + lancement).
if not exist "%~dp0viogpu\vgpusrv.exe" goto :novgpu
if not exist "%~dp0viogpu\viogpuap.exe" goto :novgpu
echo Installation du service de resolution (vgpusrv)...
sc stop vgpusrv >> "%LOG%" 2>&1
ping -n 4 127.0.0.1 >nul
taskkill /IM viogpuap.exe /F >> "%LOG%" 2>&1
if not exist "%ProgramFiles%\Ferrovisor" mkdir "%ProgramFiles%\Ferrovisor" >> "%LOG%" 2>&1
copy /Y "%~dp0viogpu\vgpusrv.exe" "%ProgramFiles%\Ferrovisor\vgpusrv.exe" >> "%LOG%" 2>&1
if errorlevel 1 goto :vgpufail
copy /Y "%~dp0viogpu\viogpuap.exe" "%ProgramFiles%\Ferrovisor\viogpuap.exe" >> "%LOG%" 2>&1
if errorlevel 1 goto :vgpufail
"%ProgramFiles%\Ferrovisor\vgpusrv.exe" -u >> "%LOG%" 2>&1
ping -n 4 127.0.0.1 >nul
"%ProgramFiles%\Ferrovisor\vgpusrv.exe" -i >> "%LOG%" 2>&1
sc start vgpusrv >> "%LOG%" 2>&1
sc query vgpusrv >> "%LOG%" 2>&1
set "VGPUMSG=Service de resolution (vgpusrv) installe."
goto :vgpudone
:vgpufail
set "VGPUMSG=Echec de la copie du service de resolution. Consultez le journal : %LOG%"
goto :vgpudone
:novgpu
set "VGPUMSG=Pas de service de resolution sur ce media (viogpu\ absent)."
:vgpudone

type "%LOG%"
echo.
echo %AGENTMSG%
echo %VGPUMSG%
if "%RC%"=="0" (
    echo Pilotes installes. Redemarrez Windows pour terminer l'installation.
) else (
    echo pnputil a retourne le code %RC%. Consultez le journal : %LOG%
)
if not "%SILENT%"=="1" pause
exit /b %RC%
"#
    ))
}

/// Contenu de `Desinstaller-agent.cmd` (CRLF, ASCII pur).
pub fn uninstaller_cmd() -> String {
    crlf(&format!(
        r#"@echo off
rem Ferrovisor - desinstallation de l'agent invite (service + assistant) et du service de resolution.
setlocal

{ELEVATE}
echo Arret de l'agent Ferrovisor...
sc stop FerrovisorAgent >nul 2>&1
ping -n 4 127.0.0.1 >nul
taskkill /IM fv-agent.exe /F >nul 2>&1
sc delete FerrovisorAgent >nul 2>&1
echo Arret du service de resolution (vgpusrv)...
sc stop vgpusrv >nul 2>&1
ping -n 4 127.0.0.1 >nul
taskkill /IM viogpuap.exe /F >nul 2>&1
if exist "%ProgramFiles%\Ferrovisor\vgpusrv.exe" "%ProgramFiles%\Ferrovisor\vgpusrv.exe" -u
sc delete vgpusrv >nul 2>&1
ping -n 2 127.0.0.1 >nul
reg delete HKLM\Software\Microsoft\Windows\CurrentVersion\Run /v FerrovisorAgent /f
rmdir /s /q "%ProgramFiles%\Ferrovisor"
echo.
echo Agent Ferrovisor et service de resolution desinstalles.
pause
"#
    ))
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

Installer.cmd installe aussi l'agent Ferrovisor (dossier agent\) : presse-papiers partage
avec le Mac, resolution, dossier partage, glisser-deposer de fichiers depuis le Finder et arret
propre de Windows. Il se compose d'un service
Windows (FerrovisorAgent, demarrage automatique, journal %ProgramData%\Ferrovisor\service.log) qui
possede le canal avec le Mac, et d'un assistant lance par le service dans votre session (journal
%LOCALAPPDATA%\Ferrovisor\agent.log). Pour le retirer, lancez Desinstaller-agent.cmd.

Il installe enfin le service de resolution de virtio-win (dossier viogpu\ : vgpusrv.exe et
viogpuap.exe, copies dans %ProgramFiles%\Ferrovisor) : la resolution de Windows suit alors la
taille de la fenetre Ecran de Ferrovisor. Le pilote d'affichage (viogpudo) doit etre installe ;
redemarrez Windows apres l'installation.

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
pub fn stage_tools_tree(
    virtio_root: &Path,
    staging: &Path,
    agent_exe: Option<&Path>,
) -> Result<Vec<String>, BackendError> {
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
    write("Desinstaller-agent.cmd", uninstaller_cmd())?;
    if let Some(exe) = agent_exe {
        let dir = staging.join("agent");
        fs::create_dir_all(&dir)
            .map_err(|e| BackendError::io(format!("création de {}", dir.display()), e))?;
        let target = dir.join(AGENT_EXE_NAME);
        fs::copy(exe, &target)
            .map_err(|e| BackendError::io(format!("copie de {}", exe.display()), e))?;
        let _ = set_writable(&target);
    }
    // Service de resolution : fichiers de viogpudo/w11/ARM64 (déjà copiés sous drivers/, dupliqués
    // ici pour que Installer.cmd les trouve sans fouiller l'arborescence des pilotes).
    let viogpu = drivers
        .iter()
        .find(|(n, _)| n == "viogpudo")
        .map(|(_, d)| d.as_path());
    let mut has_viogpu = false;
    if let Some(src) = viogpu {
        if src.join(VGPU_SERVICE_EXE).is_file() && src.join(VGPU_APP_EXE).is_file() {
            let dir = staging.join("viogpu");
            fs::create_dir_all(&dir)
                .map_err(|e| BackendError::io(format!("création de {}", dir.display()), e))?;
            for name in [VGPU_SERVICE_EXE, VGPU_APP_EXE] {
                let target = dir.join(name);
                fs::copy(src.join(name), &target)
                    .map_err(|e| BackendError::io(format!("copie de {name}"), e))?;
                let _ = set_writable(&target);
            }
            has_viogpu = true;
        } else {
            warn!("viogpudo sans vgpusrv.exe / viogpuap.exe : pas de service de résolution");
        }
    }
    write("LISEZMOI.txt", readme_txt())?;
    write(
        "version.txt",
        crlf(&format!(
            "generator={GENERATOR_VERSION}\nvirtio-win={VIRTIO_WIN_VERSION}\nagent={}\nviogpu={}\n",
            if agent_exe.is_some() { "oui" } else { "non" },
            if has_viogpu { "oui" } else { "non" }
        )),
    )?;
    Ok(names)
}

/// Construit (si besoin) `<tools_dir>/ferrovisor-tools-<version>.iso` à partir de l'ISO virtio-win.
/// Régénérée seulement si absente ou si la version du générateur a changé.
/// L'agent invité (`fv-agent.exe`) est inclus s'il est trouvé par [`find_agent_exe`] ; sinon le
/// média est produit sans agent, avec un avertissement.
pub fn build_tools_iso(tools_dir: &Path, virtio_iso: &Path) -> Result<PathBuf, BackendError> {
    let agent = find_agent_exe();
    if agent.is_none() {
        warn!("fv-agent.exe introuvable (FV_AGENT_EXE, Resources, guest) : média sans agent");
    }
    build_tools_iso_with(tools_dir, virtio_iso, agent.as_deref())
}

/// Cœur de [`build_tools_iso`] avec l'agent explicite. Régénéré si l'ISO est absente, si la
/// version du générateur change ou si l'agent inclus change.
pub fn build_tools_iso_with(
    tools_dir: &Path,
    virtio_iso: &Path,
    agent: Option<&Path>,
) -> Result<PathBuf, BackendError> {
    let iso = tools_iso_path(tools_dir);
    let marker = generator_marker(tools_dir);
    let expected = marker_content(agent);
    if iso.is_file() && fs::read_to_string(&marker).is_ok_and(|v| v == expected) {
        return Ok(iso);
    }
    fs::create_dir_all(tools_dir)
        .map_err(|e| BackendError::io(format!("création de {}", tools_dir.display()), e))?;
    let staging = TempDir::new(tools_dir, ".staging")?;
    let mnt_parent = TempDir::new(tools_dir, ".mnt")?;
    {
        let mount = MountGuard::attach(virtio_iso, &mnt_parent.0)?;
        let names = stage_tools_tree(&mount.mount_point, &staging.0, agent)?;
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
    fs::write(&marker, expected)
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
                .is_ok_and(|v| v == marker_content(find_agent_exe().as_deref())),
        tools_iso: iso,
        generator_version: GENERATOR_VERSION.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_linux_construit_en_rust_avec_son_etiquette() {
        let d = tempfile::tempdir().unwrap();
        let agent = d.path().join("agent");
        fs::write(&agent, b"\x7fELFpas-un-vrai-agent").unwrap();
        let tools = d.path().join("tools");
        let iso = build_linux_tools_iso(&tools, &agent).unwrap();
        let bytes = fs::read(&iso).unwrap();
        // Étiquette du volume (PVD, secteur 16, octets 40..72) et contenu.
        let label = String::from_utf8_lossy(&bytes[16 * 2048 + 40..16 * 2048 + 72]).to_string();
        assert!(
            label.trim().eq_ignore_ascii_case(LINUX_TOOLS_LABEL),
            "{label:?}"
        );
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("pas-un-vrai-agent") && text.contains("ExecStart="));
        assert!(text.contains("install"));
        // Idempotent tant que l'agent ne change pas ; régénéré quand il change.
        let t0 = fs::metadata(&iso).unwrap().modified().unwrap();
        build_linux_tools_iso(&tools, &agent).unwrap();
        assert_eq!(fs::metadata(&iso).unwrap().modified().unwrap(), t0);
        fs::write(&agent, b"\x7fELFautre-agent").unwrap();
        build_linux_tools_iso(&tools, &agent).unwrap();
        assert!(String::from_utf8_lossy(&fs::read(&iso).unwrap()).contains("autre-agent"));
        assert!(!tools.join(".building-linux.iso").exists());
    }

    #[test]
    fn recherche_de_l_agent_linux() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        fs::create_dir_all(bin.join("../guest")).unwrap();
        assert_eq!(find_linux_agent_in(None, Some(&bin)), None);
        fs::write(bin.join("../guest").join(LINUX_AGENT_NAME), b"x").unwrap();
        assert!(find_linux_agent_in(None, Some(&bin)).is_some());
        assert_eq!(
            find_linux_agent_in(Some(std::ffi::OsStr::new("/inexistant")), Some(&bin)),
            None
        );
    }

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
    fn installer_silencieux_pour_l_installation_automatique() {
        let s = installer_cmd();
        assert!(s.contains(r#"if /i "%~1"=="/silent" set "SILENT=1""#));
        // La pause finale est la seule, et elle est conditionnelle.
        assert!(s.contains(r#"if not "%SILENT%"=="1" pause"#));
        assert_eq!(s.matches("pause").count(), 1);
    }

    #[test]
    fn installer_installe_l_agent() {
        let s = installer_cmd();
        assert!(s.contains(r#"if not exist "%~dp0agent\fv-agent.exe" goto :noagent"#));
        assert!(s.contains("taskkill /IM fv-agent.exe /F"));
        assert!(s.contains(
            r#"copy /Y "%~dp0agent\fv-agent.exe" "%ProgramFiles%\Ferrovisor\fv-agent.exe""#
        ));
        // Filet de sécurité : la clé Run lance l'assistant (sans argument).
        assert!(s.contains(
            r#"reg add HKLM\Software\Microsoft\Windows\CurrentVersion\Run /v FerrovisorAgent /t REG_SZ /d "\"%ProgramFiles%\Ferrovisor\fv-agent.exe\"" /f"#
        ));
        // Le service : ligne sc exacte, redémarrage automatique, démarrage.
        assert!(s.contains(
            r#"sc create FerrovisorAgent binPath= "\"%ProgramFiles%\Ferrovisor\fv-agent.exe\" --service" start= auto obj= LocalSystem DisplayName= "Ferrovisor Agent""#
        ));
        assert!(s.contains(
            "sc failure FerrovisorAgent reset= 86400 actions= restart/5000/restart/5000/restart/30000"
        ));
        // Idempotence : arrêt, suppression de l'ancien service et des instances, copie, création.
        let pos = |needle: &str| s.find(needle).unwrap_or_else(|| panic!("{needle}"));
        let (stop, kill, del) = (
            pos("sc stop FerrovisorAgent"),
            pos("taskkill /IM fv-agent.exe /F"),
            pos("sc delete FerrovisorAgent"),
        );
        let copy = pos(r#"copy /Y "%~dp0agent\fv-agent.exe""#);
        let create = pos("sc create FerrovisorAgent");
        let failure = pos("sc failure FerrovisorAgent");
        let start = pos("sc start FerrovisorAgent");
        assert!(stop < kill && kill < del && del < copy && copy < create);
        // Restes d'une mise à jour par l'hôte nettoyés avant la copie.
        assert!(pos("fv-agent.old") > del && pos("fv-agent.old") < copy);
        assert!(create < failure && failure < start);
        // Plus de lancement par l'Explorateur (non élevé, mais hors service) : le service s'en charge.
        assert!(!s.contains("explorer.exe"));
        // L'agent est installé après les pilotes.
        assert!(pos("pnputil") < stop);
    }

    #[test]
    fn installer_installe_le_service_de_resolution() {
        let s = installer_cmd();
        assert!(s.contains(r#"if not exist "%~dp0viogpu\vgpusrv.exe" goto :novgpu"#));
        assert!(s.contains(
            r#"copy /Y "%~dp0viogpu\vgpusrv.exe" "%ProgramFiles%\Ferrovisor\vgpusrv.exe""#
        ));
        assert!(s.contains(
            r#"copy /Y "%~dp0viogpu\viogpuap.exe" "%ProgramFiles%\Ferrovisor\viogpuap.exe""#
        ));
        // Réinstallation idempotente : arrêt, -u (ignoré si absent), puis -i.
        let stop = s.find("sc stop vgpusrv").unwrap();
        let un = s.find(r#"vgpusrv.exe" -u"#).unwrap();
        let inst = s.find(r#"vgpusrv.exe" -i"#).unwrap();
        assert!(stop < un && un < inst);
        assert!(s.contains("taskkill /IM viogpuap.exe /F"));
        // Après les pilotes.
        assert!(s.find("pnputil").unwrap() < stop);
    }

    #[test]
    fn desinstalleur_agent() {
        let s = uninstaller_cmd();
        assert!(s.is_ascii() && s.ends_with("\r\n"));
        assert!(!s.replace("\r\n", "").contains('\n'));
        assert!(s.contains("net session") && s.contains("-Verb RunAs"));
        assert!(s.contains("taskkill /IM fv-agent.exe /F"));
        let (stop, del) = (
            s.find("sc stop FerrovisorAgent").unwrap(),
            s.find("sc delete FerrovisorAgent").unwrap(),
        );
        assert!(stop < s.find("taskkill /IM fv-agent.exe").unwrap());
        assert!(del < s.find("rmdir").unwrap());
        assert!(s.contains("reg delete HKLM\\Software\\Microsoft\\Windows\\CurrentVersion\\Run /v FerrovisorAgent /f"));
        assert!(s.contains(r#"rmdir /s /q "%ProgramFiles%\Ferrovisor""#));
        // Le service est retiré avant la suppression de son dossier.
        assert!(s.contains("sc stop vgpusrv"));
        assert!(s.contains(r#"vgpusrv.exe" -u"#));
        assert!(s.find("-u").unwrap() < s.find("rmdir").unwrap());
    }

    #[test]
    fn recherche_du_paquet_du_pilote_3d() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("MacOS");
        fs::create_dir_all(&bin).unwrap();
        assert_eq!(find_gpu_driver_dir_in(None, Some(&bin)), None);
        let pkg = d.path().join("guest").join(GPU_DRIVER_DIR_NAME);
        fs::create_dir_all(&pkg).unwrap();
        // Incomplet : refusé.
        fs::write(pkg.join("viogpu3d.sys"), "x").unwrap();
        assert_eq!(find_gpu_driver_dir_in(None, Some(&bin)), None);
        for f in &GPU_DRIVER_FILES[..5] {
            fs::write(pkg.join(f), "x").unwrap();
        }
        assert!(find_gpu_driver_dir_in(None, Some(&bin)).is_some());
        assert_eq!(
            find_gpu_driver_dir_in(Some(pkg.as_os_str()), None),
            Some(pkg)
        );
    }

    #[test]
    fn recherche_de_l_agent() {
        use std::ffi::OsStr;
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("MacOS");
        fs::create_dir_all(&bin).unwrap();
        assert_eq!(find_agent_exe_in(None, Some(&bin)), None);
        // Layout cargo : <bin>/../guest/fv-agent.exe
        let guest = d.path().join("guest");
        fs::create_dir_all(&guest).unwrap();
        fs::write(guest.join(AGENT_EXE_NAME), "g").unwrap();
        let found = find_agent_exe_in(None, Some(&bin)).unwrap();
        assert!(found.ends_with("guest/fv-agent.exe") || found.ends_with("../guest/fv-agent.exe"));
        // L'app (Resources) prime sur guest.
        let res = d.path().join("Resources");
        fs::create_dir_all(&res).unwrap();
        fs::write(res.join(AGENT_EXE_NAME), "r").unwrap();
        let found = find_agent_exe_in(None, Some(&bin)).unwrap();
        assert_eq!(fs::read(found).unwrap(), b"r");
        // La variable d'environnement prime, et ne retombe pas sur les autres si elle est fausse.
        let custom = d.path().join("custom.exe");
        fs::write(&custom, "c").unwrap();
        assert_eq!(
            find_agent_exe_in(Some(custom.as_os_str()), Some(&bin)),
            Some(custom)
        );
        assert_eq!(
            find_agent_exe_in(Some(OsStr::new("/inexistant.exe")), Some(&bin)),
            None
        );
        assert!(find_agent_exe_in(Some(OsStr::new("")), Some(&bin)).is_some());
    }

    #[test]
    fn staging_avec_agent_et_marqueur() {
        let d = tempfile::tempdir().unwrap();
        let virtio = d.path().join("virtio");
        fs::create_dir_all(virtio.join("NetKVM/w11/ARM64")).unwrap();
        fs::write(virtio.join("NetKVM/w11/ARM64/netkvm.inf"), "x").unwrap();
        let exe = d.path().join("fv-agent.exe");
        fs::write(&exe, b"MZ-agent").unwrap();
        let staging = d.path().join("stage");
        fs::create_dir_all(&staging).unwrap();
        stage_tools_tree(&virtio, &staging, Some(&exe)).unwrap();
        assert_eq!(
            fs::read(staging.join("agent/fv-agent.exe")).unwrap(),
            b"MZ-agent"
        );
        assert!(staging.join("Desinstaller-agent.cmd").is_file());
        let v = fs::read_to_string(staging.join("version.txt")).unwrap();
        assert!(v.contains("generator=7") && v.contains("agent=oui") && v.contains("viogpu=non"));
        // Sans agent : pas de dossier agent.
        let staging2 = d.path().join("stage2");
        fs::create_dir_all(&staging2).unwrap();
        stage_tools_tree(&virtio, &staging2, None).unwrap();
        assert!(!staging2.join("agent").exists());
        assert!(
            !staging2.join("viogpu").exists(),
            "pas de viogpudo : pas de service"
        );
        // Avec viogpudo complet : les deux exécutables sont dupliqués dans viogpu/.
        let g = virtio.join("viogpudo/w11/ARM64");
        fs::create_dir_all(&g).unwrap();
        for f in ["viogpudo.inf", "vgpusrv.exe", "viogpuap.exe", "vgpusrv.pdb"] {
            fs::write(g.join(f), f).unwrap();
        }
        let staging3 = d.path().join("stage3");
        fs::create_dir_all(&staging3).unwrap();
        stage_tools_tree(&virtio, &staging3, None).unwrap();
        assert_eq!(
            fs::read(staging3.join("viogpu/vgpusrv.exe")).unwrap(),
            b"vgpusrv.exe"
        );
        assert_eq!(
            fs::read(staging3.join("viogpu/viogpuap.exe")).unwrap(),
            b"viogpuap.exe"
        );
        assert!(!staging3.join("viogpu/vgpusrv.pdb").exists());
        assert!(fs::read_to_string(staging3.join("version.txt"))
            .unwrap()
            .contains("viogpu=oui"));
        // viogpudo sans les deux exécutables : pas de dossier viogpu.
        fs::remove_file(g.join("viogpuap.exe")).unwrap();
        let staging4 = d.path().join("stage4");
        fs::create_dir_all(&staging4).unwrap();
        stage_tools_tree(&virtio, &staging4, None).unwrap();
        assert!(!staging4.join("viogpu").exists());
        // Le marqueur change avec l'agent (régénération de l'ISO).
        let a = marker_content(Some(&exe));
        assert!(a.starts_with("7\nagent=") && !a.contains("none"));
        assert_eq!(marker_content(None), "7\nagent=none\n");
        fs::write(&exe, b"MZ-autre").unwrap();
        assert_ne!(marker_content(Some(&exe)), a);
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
        let names = stage_tools_tree(&virtio, &staging, None).unwrap();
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
        assert!(stage_tools_tree(&empty, &staging, None).is_err());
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
        assert!(matches!(e, BackendError::CommandFailed { .. }), "{e:?}");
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
