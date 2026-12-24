//! Média « Outils Ferrovisor » : pilotes virtio-win (Windows 11 ARM64) et script d'installation.
//!
//! Le média est une ISO (`FV_TOOLS`) construite côté Mac à partir de l'ISO officielle
//! virtio-win, mise en cache dans `<FV_HOME>/cache`. Elle est ensuite attachée à la VM
//! (à froid ou à chaud) comme lecteur USB amovible.

use std::fs::{self, File};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

use fv_image::isoread::IsoReader;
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
pub const GENERATOR_VERSION: &str = "8";
/// Nom de l'agent invité (compilé par `scripts/build-guest.sh`).
pub const AGENT_EXE_NAME: &str = "fv-agent.exe";

/// Service de redimensionnement de virtio-win (viogpudo) et son application de session.
pub const VGPU_SERVICE_EXE: &str = "vgpusrv.exe";
pub const VGPU_APP_EXE: &str = "viogpuap.exe";

/// Source d'une ISO à récupérer (paramétrable pour les tests).
#[derive(Debug, Clone)]
pub struct IsoSource<'a> {
    pub url: &'a str,
    pub sha256: &'a str,
    pub size: u64,
}

impl IsoSource<'static> {
    /// L'ISO virtio-win officielle.
    pub const VIRTIO_WIN: IsoSource<'static> = IsoSource {
        url: VIRTIO_WIN_URL,
        sha256: VIRTIO_WIN_SHA256,
        size: VIRTIO_WIN_SIZE,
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
/// Étiquette de volume du média des outils Windows (`FV_TOOLS`).
pub const TOOLS_LABEL: &str = "FV_TOOLS";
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
    publish_iso(&iso, &bytes)?;
    fs::write(&marker, expected)
        .map_err(|e| BackendError::io(format!("écriture de {}", marker.display()), e))?;
    Ok(iso)
}

/// Écrit l'ISO sous un nom temporaire propre à cet appel (l'app et `fvctl` peuvent la fabriquer en
/// même temps), puis la met en place d'un coup.
fn publish_iso(iso: &Path, bytes: &[u8]) -> Result<(), BackendError> {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let building = iso.with_extension(format!("{}-{n}.part", std::process::id()));
    let r = fs::write(&building, bytes)
        .map_err(|e| BackendError::io(format!("écriture de {}", building.display()), e))
        .and_then(|()| {
            fs::rename(&building, iso)
                .map_err(|e| BackendError::io(format!("création de {}", iso.display()), e))
        });
    if r.is_err() {
        let _ = fs::remove_file(&building);
    }
    r
}

/// Nom du dossier du paquet du pilote 3D (`target/guest/viogpu3d-arm64`, `Resources/…` dans l'app).
pub const GPU_DRIVER_DIR_NAME: &str = "viogpu3d-arm64";
/// Fichiers du paquet envoyés à l'agent (`scripts/build-viogpu3d.sh`) ; les quatre premiers
/// sont indispensables, les autres complètent le pilote en mode utilisateur (UMD, service).
pub const GPU_DRIVER_FILES: [&str; 14] = [
    "viogpu3d.sys",
    "viogpu3d.inf",
    "viogpu3d.cat",
    "fv-test-signing.cer",
    "neptune_umd.dll",
    "vulkan_virtio.dll",
    "virtio_icd.json",
    "vgpusrv.exe",
    "viogpuap.exe",
    "neptune_umd_arm64.dll",
    "neptune_umd_ec.dll",
    "neptune_umd_x86.dll",
    "vulkan_virtio_arm64.dll",
    "vulkan_virtio_ec.dll",
];

/// Certificat de test joint au paquet construit par `scripts/build-viogpu3d.sh`. **Absent** : le
/// paquet est signé par Microsoft (ni mode test ni certificat à ajouter). Un paquet non signé dont
/// le certificat manquerait est simplement refusé par Windows.
pub const GPU_DRIVER_TEST_CERT: &str = "fv-test-signing.cer";

/// Le paquet du pilote 3D trouvé sur cet hôte est-il signé par Microsoft ?
pub fn gpu_driver_package_signed() -> bool {
    find_gpu_driver_dir().is_some_and(|d| !d.join(GPU_DRIVER_TEST_CERT).exists())
}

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
    let complete = |d: &Path| {
        GPU_DRIVER_FILES[..5]
            .iter()
            .all(|f| *f == GPU_DRIVER_TEST_CERT || d.join(f).is_file())
    };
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
/// * sinon : téléchargement HTTPS par `fv-catalog` (`ureq` + `rustls`, aucun `curl`) vers un
///   `.part`, avec reprise après coupure, vérification de la taille et de la SHA-256, puis
///   renommage. Un fichier dont l'empreinte diffère n'est jamais conservé.
///
/// Un fichier déjà en cache n'est pas re-vérifié (il n'est écrit qu'après vérification) : sa
/// taille doit seulement correspondre.
pub fn fetch_virtio_win(cache_dir: &Path, from: Option<&Path>) -> Result<PathBuf, BackendError> {
    fetch_iso(
        cache_dir,
        &virtio_win_iso(cache_dir),
        from,
        &IsoSource::VIRTIO_WIN,
    )
}

/// Cœur de [`fetch_virtio_win`], paramétrable (source, destination).
pub fn fetch_iso(
    cache_dir: &Path,
    dest: &Path,
    from: Option<&Path>,
    source: &IsoSource<'_>,
) -> Result<PathBuf, BackendError> {
    fetch_iso_with(cache_dir, dest, from, source, None)
}

/// [`fetch_iso`] avec une base d'URL de test (`http://127.0.0.1:port/`, serveur local seulement)
/// qui remplace l'URL de la source par `<base><nom du fichier>`.
pub fn fetch_iso_with(
    cache_dir: &Path,
    dest: &Path,
    from: Option<&Path>,
    source: &IsoSource<'_>,
    test_base: Option<&str>,
) -> Result<PathBuf, BackendError> {
    if let (Ok(m), None) = (fs::metadata(dest), from) {
        if m.is_file() && m.len() == source.size {
            return Ok(dest.to_path_buf());
        }
    }
    fs::create_dir_all(cache_dir)
        .map_err(|e| BackendError::io(format!("création de {}", cache_dir.display()), e))?;
    let part = dest.with_extension("iso.part");

    match from {
        Some(src) => {
            let _ = fs::remove_file(&part);
            verify_sha256(src, source.sha256)?;
            // Le fichier du cache donné comme source : ne pas l'effacer avant de le « copier ».
            if let (Ok(a), Ok(b)) = (fs::canonicalize(src), fs::canonicalize(dest)) {
                if a == b {
                    return Ok(dest.to_path_buf());
                }
            }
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
            // Un fichier de mauvaise taille est inutilisable : il ne doit pas être pris pour une
            // copie valide par le moteur de téléchargement.
            let _ = fs::remove_file(dest);
            let file_name = dest
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|_| dest.parent() == Some(cache_dir))
                .ok_or_else(|| {
                    BackendError::ToolsMedia(format!(
                        "{} n'est pas dans le cache {}",
                        dest.display(),
                        cache_dir.display()
                    ))
                })?;
            let target = fv_catalog::Target {
                file_name,
                size: source.size,
                checksum: fv_catalog::Checksum::Sha256(source.sha256),
                hint: "",
            };
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let last = std::cell::Cell::new(0u64);
            let progress = |p: &fv_catalog::Progress| {
                if p.phase == fv_catalog::Phase::Downloading && p.total > 0 {
                    let pct = p.done * 10 / p.total;
                    if pct > last.get() {
                        last.set(pct);
                        info!(pct = pct * 10, "téléchargement de l'ISO virtio-win");
                    }
                }
            };
            let opts = fv_catalog::FetchOptions {
                progress: &progress,
                cancel: &cancel,
                test_base: test_base.map(str::to_string),
            };
            let cache = fv_catalog::Cache::new(cache_dir);
            fv_catalog::fetch_file(&target, &cache, &opts, &[source.url.to_string()])
                .map_err(|e| catalog_error(e, dest))?;
        }
    }
    Ok(dest.to_path_buf())
}

/// Traduit une erreur de téléchargement : une empreinte fausse garde son type dédié.
fn catalog_error(e: fv_catalog::CatalogError, dest: &Path) -> BackendError {
    match e {
        fv_catalog::CatalogError::Checksum {
            expected, actual, ..
        } => BackendError::ChecksumMismatch {
            path: dest.to_path_buf(),
            expected: expected.to_lowercase(),
            actual,
        },
        other => BackendError::ToolsMedia(other.to_string()),
    }
}

/// Octets lus au plus pour un fichier de pilote (le plus gros d'ARM64 pèse quelques Mio).
const MAX_DRIVER_FILE: u64 = 128 << 20;
/// Octets lus au plus pour tout le média (virtio-win ARM64 : une dizaine de Mio).
const MAX_MEDIA_BYTES: u64 = 512 << 20;

/// Fichiers du média : chemin dans l'ISO (`drivers/NetKVM/netkvm.sys`) et contenu.
pub type MediaFiles = Vec<(String, Vec<u8>)>;

fn media_err(e: fv_image::ImageError) -> BackendError {
    BackendError::ToolsMedia(format!("ISO virtio-win : {e}"))
}

/// Entrées d'un dossier de l'ISO virtio-win telles que les voit Windows : l'arbre Joliet s'il
/// existe (casse et noms longs d'origine), sinon l'arbre de base (Rock Ridge).
fn list_iso<R: Read + Seek>(
    iso: &mut IsoReader<R>,
    path: &str,
) -> Result<Vec<fv_image::isoread::Entry>, BackendError> {
    let mut v = if iso.has_joliet() {
        iso.list_dir_joliet(path)
    } else {
        iso.list_dir(path)
    }
    .map_err(media_err)?;
    v.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(v)
}

/// Dossiers de pilotes `<pilote>/w11/ARM64` présents à la racine de l'ISO : noms des pilotes,
/// triés.
pub fn select_driver_dirs<R: Read + Seek>(
    iso: &mut IsoReader<R>,
) -> Result<Vec<String>, BackendError> {
    let mut out = Vec::new();
    for e in list_iso(iso, "/")? {
        if e.is_dir
            && !e.name.starts_with('.')
            && iso
                .lookup(&format!("/{}/w11/ARM64", e.name))
                .map_err(media_err)?
                .is_some_and(|d| d.is_dir)
        {
            out.push(e.name);
        }
    }
    out.sort();
    Ok(out)
}

/// Fichiers de licence ou de notice à la racine de l'ISO virtio-win (noms, triés).
pub fn select_license_files<R: Read + Seek>(
    iso: &mut IsoReader<R>,
) -> Result<Vec<String>, BackendError> {
    let mut out: Vec<String> = list_iso(iso, "/")?
        .into_iter()
        .filter(|e| !e.is_dir)
        .map(|e| e.name)
        .filter(|n| {
            let n = n.to_lowercase();
            n.contains("license") || n.contains("licence") || n.contains("notice")
        })
        .collect();
    out.sort();
    Ok(out)
}

/// Lit récursivement un dossier de pilote, sans les `.pdb` (symboles de débogage). `budget` :
/// octets encore autorisés (garde-fou mémoire).
fn read_driver_tree<R: Read + Seek>(
    iso: &mut IsoReader<R>,
    src: &str,
    dst: &str,
    budget: &mut u64,
    out: &mut MediaFiles,
) -> Result<(), BackendError> {
    for e in list_iso(iso, src)? {
        let from = format!("{}/{}", src.trim_end_matches('/'), e.name);
        let to = format!("{dst}/{}", e.name);
        if e.is_dir {
            read_driver_tree(iso, &from, &to, budget, out)?;
        } else if !Path::new(&e.name)
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("pdb"))
        {
            *budget = budget.checked_sub(e.size as u64).ok_or_else(|| {
                BackendError::ToolsMedia("pilotes virtio-win anormalement volumineux".into())
            })?;
            let data = iso.read_file(&from, MAX_DRIVER_FILE).map_err(media_err)?;
            out.push((to, data));
        }
    }
    Ok(())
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

/// Prépare le contenu du média : fichiers (chemin, contenu) lus directement dans l'ISO virtio-win
/// par [`IsoReader`] (aucun montage), plus les scripts et l'agent. Renvoie aussi les noms des
/// pilotes retenus.
pub fn stage_tools_files<R: Read + Seek>(
    virtio: &mut IsoReader<R>,
    agent_exe: Option<&Path>,
) -> Result<(Vec<String>, MediaFiles), BackendError> {
    let drivers = select_driver_dirs(virtio)?;
    if drivers.is_empty() {
        return Err(BackendError::ToolsMedia(
            "aucun pilote w11/ARM64 dans l'ISO virtio-win".into(),
        ));
    }
    let mut files: MediaFiles = Vec::new();
    let mut budget = MAX_MEDIA_BYTES;
    for name in &drivers {
        read_driver_tree(
            virtio,
            &format!("/{name}/w11/ARM64"),
            &format!("drivers/{name}"),
            &mut budget,
            &mut files,
        )?;
    }
    for lic in select_license_files(virtio)? {
        let data = virtio
            .read_file(&format!("/{lic}"), MAX_DRIVER_FILE)
            .map_err(media_err)?;
        files.push((lic, data));
    }
    files.push(("Installer.cmd".into(), installer_cmd().into_bytes()));
    files.push((
        "Desinstaller-agent.cmd".into(),
        uninstaller_cmd().into_bytes(),
    ));
    if let Some(exe) = agent_exe {
        let data = fs::read(exe)
            .map_err(|e| BackendError::io(format!("lecture de {}", exe.display()), e))?;
        files.push((format!("agent/{AGENT_EXE_NAME}"), data));
    }
    // Service de résolution : fichiers de viogpudo/w11/ARM64 (déjà sous drivers/, dupliqués dans
    // viogpu/ pour que Installer.cmd les trouve sans fouiller l'arborescence des pilotes).
    let mut has_viogpu = false;
    if drivers.iter().any(|n| n == "viogpudo") {
        let find = |name: &str| {
            files.iter().find_map(|(p, d)| {
                let leaf = p.strip_prefix("drivers/viogpudo/")?;
                leaf.eq_ignore_ascii_case(name).then(|| d.clone())
            })
        };
        if let (Some(srv), Some(app)) = (find(VGPU_SERVICE_EXE), find(VGPU_APP_EXE)) {
            files.push((format!("viogpu/{VGPU_SERVICE_EXE}"), srv));
            files.push((format!("viogpu/{VGPU_APP_EXE}"), app));
            has_viogpu = true;
        } else {
            warn!("viogpudo sans vgpusrv.exe / viogpuap.exe : pas de service de résolution");
        }
    }
    files.push(("LISEZMOI.txt".into(), readme_txt().into_bytes()));
    files.push((
        "version.txt".into(),
        crlf(&format!(
            "generator={GENERATOR_VERSION}\nvirtio-win={VIRTIO_WIN_VERSION}\nagent={}\nviogpu={}\n",
            if agent_exe.is_some() { "oui" } else { "non" },
            if has_viogpu { "oui" } else { "non" }
        ))
        .into_bytes(),
    ));
    Ok((drivers, files))
}

/// Écrit l'ISO du média (ISO 9660 + Joliet, étiquette `FV_TOOLS`) en Rust (`fv-image`).
pub fn build_tools_iso_bytes(files: &MediaFiles) -> Result<Vec<u8>, BackendError> {
    let entries: Vec<fv_image::iso9660::IsoFile<'_>> = files
        .iter()
        .map(|(name, data)| fv_image::iso9660::IsoFile { name, data })
        .collect();
    fv_image::iso9660::build(TOOLS_LABEL, &entries)
        .map_err(|e| BackendError::ToolsMedia(e.to_string()))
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
    let mut reader = IsoReader::open(virtio_iso).map_err(media_err)?;
    let (names, files) = stage_tools_files(&mut reader, agent)?;
    info!(drivers = ?names, "pilotes lus dans l'ISO virtio-win");
    let bytes = build_tools_iso_bytes(&files)?;

    publish_iso(&iso, &bytes)?;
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

    fn has_part(dir: &Path) -> bool {
        fs::read_dir(dir).is_ok_and(|d| {
            d.flatten()
                .any(|e| e.path().extension().is_some_and(|x| x == "part"))
        })
    }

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
        assert!(!has_part(&tools));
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
    fn le_marqueur_change_avec_l_agent() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("fv-agent.exe");
        fs::write(&exe, b"MZ-agent").unwrap();
        let a = marker_content(Some(&exe));
        assert!(
            a.starts_with(&format!("{GENERATOR_VERSION}\nagent=")) && !a.contains("none"),
            "{a}"
        );
        assert_eq!(
            marker_content(None),
            format!("{GENERATOR_VERSION}\nagent=none\n")
        );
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

    /// ISO virtio-win factice (Joliet, noms longs et casse mixte) lisible par `IsoReader`.
    fn fake_virtio(files: &[(&str, &[u8])]) -> IsoReader<std::io::Cursor<Vec<u8>>> {
        let entries: Vec<fv_image::iso9660::IsoFile<'_>> = files
            .iter()
            .map(|(name, data)| fv_image::iso9660::IsoFile { name, data })
            .collect();
        let iso = fv_image::iso9660::build("virtio-win", &entries).unwrap();
        IsoReader::new(std::io::Cursor::new(iso)).unwrap()
    }

    #[test]
    fn selection_des_dossiers_w11_arm64() {
        let mut r = fake_virtio(&[
            ("NetKVM/w11/ARM64/netkvm.sys", b"x"),
            ("Balloon/w11/ARM64/balloon.sys", b"x"),
            ("viostor/w11/ARM64/viostor.sys", b"x"),
            ("viostor/w11/amd64/viostor.sys", b"x"),
            ("qxl/w10/amd64/qxl.sys", b"x"), // pas de w11/ARM64
            ("NetKVM/w10/ARM64/netkvm.sys", b"x"),
            ("fwcfg/w11/x.sys", b"x"),
            ("virtio-win_license.txt", b"x"),
            ("NOTICE.md", b"x"),
            ("virtio-win-guest-tools.exe", b"x"),
        ]);
        assert_eq!(
            select_driver_dirs(&mut r).unwrap(),
            ["Balloon", "NetKVM", "viostor"]
        );
        assert_eq!(
            select_license_files(&mut r).unwrap(),
            ["NOTICE.md", "virtio-win_license.txt"]
        );
    }

    #[test]
    fn staging_sans_pdb_avec_scripts() {
        let mut r = fake_virtio(&[
            ("NetKVM/w11/ARM64/netkvm.inf", b"inf"),
            ("NetKVM/w11/ARM64/netkvm.sys", b"sys"),
            ("NetKVM/w11/ARM64/netkvm.cat", b"cat"),
            ("NetKVM/w11/ARM64/netkvm.pdb", b"pdb"),
            ("NetKVM/w11/ARM64/X.PDB", b"pdb"),
            ("NetKVM/w11/ARM64/sous/dossier/profond.dll", b"deep"),
            ("virtio-win_license.txt", b"lic"),
        ]);
        let (names, files) = stage_tools_files(&mut r, None).unwrap();
        assert_eq!(names, ["NetKVM"]);
        let get = |p: &str| files.iter().find(|(n, _)| n == p).map(|(_, d)| d.clone());
        assert_eq!(get("drivers/NetKVM/netkvm.inf").unwrap(), b"inf");
        assert_eq!(get("drivers/NetKVM/netkvm.sys").unwrap(), b"sys");
        assert_eq!(
            get("drivers/NetKVM/sous/dossier/profond.dll").unwrap(),
            b"deep"
        );
        assert!(files
            .iter()
            .all(|(n, _)| !n.to_lowercase().ends_with(".pdb")));
        assert_eq!(get("virtio-win_license.txt").unwrap(), b"lic");
        for f in [
            "Installer.cmd",
            "Desinstaller-agent.cmd",
            "LISEZMOI.txt",
            "version.txt",
        ] {
            assert!(get(f).is_some(), "{f}");
        }
        assert!(String::from_utf8(get("version.txt").unwrap())
            .unwrap()
            .contains("agent=non"));
        // Sans pilote : erreur explicite.
        let mut empty = fake_virtio(&[("autre.txt", b"x")]);
        assert!(stage_tools_files(&mut empty, None).is_err());
    }

    #[test]
    fn staging_avec_agent_et_service_de_resolution() {
        let d = tempfile::tempdir().unwrap();
        let agent = d.path().join("fv-agent.exe");
        fs::write(&agent, b"MZ-agent").unwrap();
        let mut r = fake_virtio(&[
            ("viogpudo/w11/ARM64/viogpudo.sys", b"gpu"),
            ("viogpudo/w11/ARM64/Vgpusrv.exe", b"srv"),
            ("viogpudo/w11/ARM64/viogpuap.exe", b"app"),
        ]);
        let (_, files) = stage_tools_files(&mut r, Some(&agent)).unwrap();
        let get = |p: &str| files.iter().find(|(n, _)| n == p).map(|(_, d)| d.clone());
        assert_eq!(get("agent/fv-agent.exe").unwrap(), b"MZ-agent");
        assert_eq!(get("viogpu/vgpusrv.exe").unwrap(), b"srv");
        assert_eq!(get("viogpu/viogpuap.exe").unwrap(), b"app");
        let v = String::from_utf8(get("version.txt").unwrap()).unwrap();
        assert!(v.contains("agent=oui") && v.contains("viogpu=oui"), "{v}");
        // Sans l'un des deux exécutables, pas de service de résolution (l'ISO reste valide).
        let mut r = fake_virtio(&[
            ("viogpudo/w11/ARM64/viogpudo.sys", b"gpu"),
            ("viogpudo/w11/ARM64/vgpusrv.exe", b"srv"),
        ]);
        let (_, files) = stage_tools_files(&mut r, None).unwrap();
        assert!(files.iter().all(|(n, _)| !n.starts_with("viogpu/")));
    }

    /// Le média complet est relu par Joliet (ce que voit Windows) : mêmes chemins, même casse,
    /// mêmes octets, étiquette `FV_TOOLS`.
    #[test]
    fn media_des_outils_ecrit_en_rust_et_relu_par_joliet() {
        let d = tempfile::tempdir().unwrap();
        let virtio = d.path().join("virtio.iso");
        let long = "Un-nom-de-pilote-assez-long.inf";
        let entries = [
            ("NetKVM/w11/ARM64/netkvm.sys", vec![1u8; 5000]),
            ("NetKVM/w11/ARM64/netkvm.inf", b"inf".to_vec()),
            ("NetKVM/w11/ARM64/netkvm.pdb", b"pdb".to_vec()),
            ("viostor/w11/ARM64/viostor.sys", vec![2u8; 3000]),
            ("viostor/w11/ARM64/viostor.inf", b"inf2".to_vec()),
            ("virtio-win_license.txt", b"lic".to_vec()),
        ];
        let mut all: Vec<(String, Vec<u8>)> = entries
            .iter()
            .map(|(n, c)| (n.to_string(), c.clone()))
            .collect();
        all.push((format!("viostor/w11/ARM64/{long}"), b"long".to_vec()));
        let iso_entries: Vec<_> = all
            .iter()
            .map(|(name, data)| fv_image::iso9660::IsoFile { name, data })
            .collect();
        fs::write(
            &virtio,
            fv_image::iso9660::build("virtio-win", &iso_entries).unwrap(),
        )
        .unwrap();
        let agent = d.path().join("agent.exe");
        fs::write(&agent, b"MZ").unwrap();
        let tools = d.path().join("tools");
        let out = build_tools_iso_with(&tools, &virtio, Some(&agent)).unwrap();
        assert_eq!(out, tools_iso_path(&tools));
        assert!(!has_part(&tools));

        let mut r = IsoReader::open(&out).unwrap();
        assert_eq!(r.label(), "FV_TOOLS");
        assert!(r.has_joliet());
        let mut names = Vec::new();
        fn walk(r: &mut IsoReader<File>, dir: &str, out: &mut Vec<(String, Vec<u8>)>) {
            for e in r.list_dir_joliet(dir).unwrap() {
                let p = format!("{}/{}", dir.trim_end_matches('/'), e.name);
                if e.is_dir {
                    walk(r, &p, out);
                } else {
                    let data = r.read_file(&p, 1 << 20).unwrap();
                    out.push((p[1..].to_string(), data));
                }
            }
        }
        walk(&mut r, "/", &mut names);
        names.sort();
        let paths: Vec<&str> = names.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            [
                "Desinstaller-agent.cmd",
                "Installer.cmd",
                "LISEZMOI.txt",
                "agent/fv-agent.exe",
                "drivers/NetKVM/netkvm.inf",
                "drivers/NetKVM/netkvm.sys",
                "drivers/viostor/Un-nom-de-pilote-assez-long.inf",
                "drivers/viostor/viostor.inf",
                "drivers/viostor/viostor.sys",
                "version.txt",
                "virtio-win_license.txt",
            ]
        );
        let get = |p: &str| names.iter().find(|(n, _)| n == p).unwrap().1.clone();
        assert_eq!(get("drivers/NetKVM/netkvm.sys"), vec![1u8; 5000]);
        assert_eq!(get("drivers/viostor/viostor.sys"), vec![2u8; 3000]);
        assert_eq!(get("agent/fv-agent.exe"), b"MZ");
        assert_eq!(get("Installer.cmd"), installer_cmd().into_bytes());

        // Idempotent tant que rien ne change.
        let t0 = fs::metadata(&out).unwrap().modified().unwrap();
        build_tools_iso_with(&tools, &virtio, Some(&agent)).unwrap();
        assert_eq!(fs::metadata(&out).unwrap().modified().unwrap(), t0);
    }

    #[test]
    fn media_des_outils_refuse_une_iso_illisible() {
        let d = tempfile::tempdir().unwrap();
        let bad = d.path().join("bad.iso");
        fs::write(&bad, vec![0u8; 100_000]).unwrap();
        let e = build_tools_iso_with(&d.path().join("t"), &bad, None).unwrap_err();
        assert!(matches!(e, BackendError::ToolsMedia(_)), "{e:?}");
        assert!(!has_part(&d.path().join("t")));
        // ISO tronquée : erreur, pas de panique.
        let full = fv_image::iso9660::build(
            "virtio-win",
            &[fv_image::iso9660::IsoFile {
                name: "NetKVM/w11/ARM64/netkvm.sys",
                data: &[7u8; 9000],
            }],
        )
        .unwrap();
        let cut = d.path().join("cut.iso");
        fs::write(&cut, &full[..full.len() - 4096]).unwrap();
        assert!(build_tools_iso_with(&d.path().join("t2"), &cut, None).is_err());
    }

    fn src(url: &str) -> IsoSource<'_> {
        IsoSource {
            url,
            sha256: ABC_SHA,
            size: 3,
        }
    }

    #[test]
    fn fetch_depuis_un_fichier_local() {
        let d = tempfile::tempdir().unwrap();
        let from = d.path().join("v.iso");
        fs::write(&from, b"abc").unwrap();
        let cache = d.path().join("cache");
        let dest = cache.join("virtio.iso");
        let out = fetch_iso(&cache, &dest, Some(&from), &src("unused")).unwrap();
        assert_eq!(out, dest);
        assert_eq!(fs::read(&dest).unwrap(), b"abc");
        assert!(from.exists(), "la source n'est pas supprimée");
        // En cache : pas de nouvelle vérification ni de réseau (URL inutilisable).
        fetch_iso(&cache, &dest, None, &src("unused")).unwrap();
    }

    #[test]
    fn fetch_refuse_une_empreinte_differente() {
        let d = tempfile::tempdir().unwrap();
        let from = d.path().join("bad.iso");
        fs::write(&from, b"abd").unwrap();
        let cache = d.path().join("cache");
        let dest = cache.join("virtio.iso");
        let e = fetch_iso(&cache, &dest, Some(&from), &src("unused")).unwrap_err();
        assert!(matches!(e, BackendError::ChecksumMismatch { .. }));
        assert!(!dest.exists());
    }

    /// Contenu de 3 Mio dont la somme est calculée : exerce reprise et vérification.
    fn big_payload() -> (Vec<u8>, String) {
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i * 31 % 251) as u8).collect();
        (data.clone(), sha256_bytes(&data))
    }

    #[test]
    fn telechargement_http_local_avec_reprise_et_verification() {
        use fv_catalog::testserver::{Fault, TestServer};
        let d = tempfile::tempdir().unwrap();
        let served = d.path().join("served");
        fs::create_dir_all(&served).unwrap();
        let (data, sha) = big_payload();
        fs::write(served.join("virtio.iso"), &data).unwrap();
        let srv = TestServer::start(&served);
        let source = IsoSource {
            url: "https://exemple.invalid/virtio.iso",
            sha256: &sha,
            size: data.len() as u64,
        };
        let cache = d.path().join("cache");
        let dest = cache.join("virtio.iso");

        // Coupure au milieu : la reprise (Range) termine le fichier, qui est vérifié.
        srv.set_fault("virtio.iso", Fault::CutOnce(1_000_000));
        let base = srv.base_url();
        fetch_iso_with(&cache, &dest, None, &source, Some(&base)).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), data);
        assert!(!dest.with_extension("iso.part").exists());
        let reqs = srv.requests();
        assert!(reqs.len() >= 2, "{reqs:?}");
        assert!(
            reqs.iter().any(|(_, r)| r.is_some_and(|s| s > 0)),
            "reprise attendue : {reqs:?}"
        );

        // Un `.part` laissé par un lancement précédent est repris, pas recommencé.
        fs::remove_file(&dest).unwrap();
        srv.clear_faults();
        let before = srv.requests().len();
        fs::write(dest.with_extension("iso.part"), &data[..2_000_000]).unwrap();
        fetch_iso_with(&cache, &dest, None, &source, Some(&base)).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), data);
        assert_eq!(srv.requests()[before].1, Some(2_000_000));
    }

    #[test]
    fn telechargement_refuse_un_fichier_corrompu() {
        use fv_catalog::testserver::{Fault, TestServer};
        let d = tempfile::tempdir().unwrap();
        let served = d.path().join("served");
        fs::create_dir_all(&served).unwrap();
        let (data, sha) = big_payload();
        // Même taille, un octet différent : seule la somme peut le détecter.
        let mut bad = data.clone();
        bad[1_234_567] ^= 0xFF;
        fs::write(served.join("virtio.iso"), &bad).unwrap();
        let srv = TestServer::start(&served);
        let source = IsoSource {
            url: "https://exemple.invalid/virtio.iso",
            sha256: &sha,
            size: data.len() as u64,
        };
        let cache = d.path().join("cache");
        let dest = cache.join("virtio.iso");
        let base = srv.base_url();
        let e = fetch_iso_with(&cache, &dest, None, &source, Some(&base)).unwrap_err();
        assert!(matches!(e, BackendError::ChecksumMismatch { .. }), "{e:?}");
        assert!(!dest.exists() && !dest.with_extension("iso.part").exists());

        // Page de blocage (HTML) ou 404 : refusés, rien n'est conservé.
        for fault in [Fault::Html, Fault::Status(404)] {
            fs::write(served.join("virtio.iso"), &data).unwrap();
            srv.set_fault("virtio.iso", fault);
            assert!(fetch_iso_with(&cache, &dest, None, &source, Some(&base)).is_err());
            assert!(!dest.exists());
        }
        // Un fichier de mauvaise taille déjà en cache n'est pas pris pour une copie valide.
        srv.clear_faults();
        fs::create_dir_all(&cache).unwrap();
        fs::write(&dest, b"tronque").unwrap();
        fetch_iso_with(&cache, &dest, None, &source, Some(&base)).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), data);
    }

    #[test]
    fn la_base_de_test_doit_etre_locale() {
        let d = tempfile::tempdir().unwrap();
        let cache = d.path().join("cache");
        let dest = cache.join("virtio.iso");
        let e = fetch_iso_with(&cache, &dest, None, &src("x"), Some("http://exemple.org/"))
            .unwrap_err();
        assert!(e.to_string().contains("serveur local"), "{e}");
        assert!(!dest.exists());
    }

    #[test]
    fn telechargement_https_seulement_hors_test() {
        // Sans base de test, une URL en clair est refusée (https_only) sans rien écrire.
        let d = tempfile::tempdir().unwrap();
        let cache = d.path().join("cache");
        let dest = cache.join("virtio.iso");
        let e = fetch_iso(&cache, &dest, None, &src("http://127.0.0.1:9/virtio.iso")).unwrap_err();
        assert!(matches!(e, BackendError::ToolsMedia(_)), "{e:?}");
        assert!(!dest.exists());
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
