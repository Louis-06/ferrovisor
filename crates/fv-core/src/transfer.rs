//! Export et import d'une VM en un seul fichier `.ferrovisor`.
//!
//! En-tête `MAGIC`, taille et texte JSON du [`Manifest`], puis des blocs : numéro de fichier (u32), position (u64), taille (u32),
//! taille écrite (u32, égale à la précédente si le bloc n'est pas compressé), données. Les blocs entièrement à zéro sont omis. Un bloc
//! de numéro `END` puis une empreinte terminent le fichier : SHA-256 de tout ce qui précède, les données de chaque bloc étant remplacées
//! par leur propre SHA-256 (calculé sur plusieurs cœurs). Nombres petit-boutistes.
//!
//! Le fichier importé n'est pas fiable : noms des fichiers dans une liste fermée, tailles bornées, réglages qui touchent au Mac effacés.

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use fv_backend::VmState;
use fv_config::{NetAdapter, VmBundle, VmConfig, DEFAULT_NETWORK};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::info;
use uuid::Uuid;

use crate::clone::Building;
use crate::snapshot::OpLock;
use crate::{CoreError, InstallPhase, Manager, Progress, ProgressFn, VmInfo};

pub const EXPORT_EXTENSION: &str = "ferrovisor";
const MAGIC: &[u8; 16] = b"FERROVISOR-VM\0\0\x01";
const BLOCK: usize = 1 << 20;
const BATCH: usize = 64;
const END: u32 = u32::MAX;
const MAX_MANIFEST: usize = 1 << 20;
const MAX_FILES: usize = 256;
const MAX_DISK: u64 = 16 << 40;

#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    name: String,
    ferrovisor_version: String,
    files: Vec<FileEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
struct FileEntry {
    path: String,
    size: u64,
}

/// Ce qu'annonce un fichier exporté (rien n'est encore vérifié).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExportSummary {
    pub name: String,
    pub disk_bytes: u64,
}

fn bad(what: &str) -> CoreError {
    CoreError::Transfer(format!(
        "ce fichier n'est pas une VM exportée valide : {what}"
    ))
}

fn io_err(what: &str) -> impl Fn(io::Error) -> CoreError + '_ {
    move |e| match e.kind() {
        io::ErrorKind::UnexpectedEof => bad("il est incomplet"),
        io::ErrorKind::StorageFull => {
            CoreError::Transfer("il n'y a plus de place sur le disque".into())
        }
        _ => CoreError::Transfer(format!("{what} : {e}")),
    }
}

/// Taille maximale d'un fichier de VM, ou `None` si ce nom n'a rien à faire dans un export.
fn max_size(path: &str) -> Option<u64> {
    let mut parts = Path::new(path).components();
    let (Some(Component::Normal(first)), second, None) = (parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    match (first.to_str()?, second) {
        ("config.json" | "clone-identity.json" | "linux-virtiofs", None) => Some(1 << 20),
        ("disk.raw", None) => Some(MAX_DISK),
        ("efi-vars.fd" | "cidata.iso", None) => Some(256 << 20),
        ("tpm", Some(Component::Normal(_))) => Some(16 << 20),
        _ => None,
    }
    // `a//b`, `a/./b`… : une seule écriture admise par fichier.
    .filter(|_| {
        let clean: PathBuf = Path::new(path).components().collect();
        clean.as_os_str() == path
    })
}

fn collect(b: &VmBundle) -> io::Result<Vec<FileEntry>> {
    let mut v = Vec::new();
    for dir in ["", "tpm"] {
        for e in fs::read_dir(b.root().join(dir))? {
            let e = e?;
            let path = Path::new(dir).join(e.file_name());
            let Some(path) = path.to_str().filter(|p| max_size(p).is_some()) else {
                continue;
            };
            let meta = e.metadata()?;
            if meta.is_file() {
                v.push(FileEntry {
                    path: path.to_string(),
                    size: meta.len(),
                });
            }
        }
    }
    v.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(v)
}

/// Prochaine position qui contient des données : saute les trous d'un disque de plusieurs dizaines de Gio.
fn next_data(f: &File, at: u64, size: u64) -> u64 {
    // SAFETY: descripteur valide.
    let r = unsafe { libc::lseek(f.as_raw_fd(), at as libc::off_t, libc::SEEK_DATA) };
    match u64::try_from(r) {
        Ok(p) => p / BLOCK as u64 * BLOCK as u64,
        Err(_) if io::Error::last_os_error().raw_os_error() == Some(libc::ENXIO) => size,
        Err(_) => at,
    }
    .max(at)
}

fn compress(raw: &[u8]) -> Option<Vec<u8>> {
    let mut e = flate2::write::DeflateEncoder::new(
        Vec::with_capacity(raw.len() / 2),
        flate2::Compression::fast(),
    );
    e.write_all(raw).ok()?;
    e.finish().ok().filter(|c| c.len() < raw.len())
}

/// Applique `f` à chaque élément, réparti sur les cœurs du Mac.
fn parallel<T: Send, R: Send>(items: &mut [T], f: impl Fn(&mut T) -> R + Sync) -> Vec<R> {
    let cores = std::thread::available_parallelism().map_or(4, usize::from);
    let share = items.len().div_ceil(cores.saturating_sub(2).max(1)).max(1);
    std::thread::scope(|s| {
        let f = &f;
        let threads: Vec<_> = items
            .chunks_mut(share)
            .map(|c| s.spawn(move || c.iter_mut().map(f).collect::<Vec<R>>()))
            .collect();
        threads
            .into_iter()
            .flat_map(|t| t.join().expect("fil de compression"))
            .collect()
    })
}

struct Hashing<T> {
    inner: T,
    hash: Sha256,
    bytes: u64,
}

impl<T> Hashing<T> {
    fn new(inner: T) -> Self {
        Self {
            inner,
            hash: Sha256::new(),
            bytes: 0,
        }
    }
}

impl<T: Write> Hashing<T> {
    fn put(&mut self, data: &[u8]) -> io::Result<()> {
        self.put_hashed(data, data)
    }

    /// Écrit `data`, représenté par `hashed` dans l'empreinte.
    fn put_hashed(&mut self, data: &[u8], hashed: &[u8]) -> io::Result<()> {
        self.hash.update(hashed);
        self.bytes += data.len() as u64;
        self.inner.write_all(data)
    }
}

impl<T: Read> Hashing<T> {
    fn take(&mut self, data: &mut [u8]) -> io::Result<()> {
        self.inner.read_exact(data)?;
        self.hash.update(&*data);
        self.bytes += data.len() as u64;
        Ok(())
    }

    fn u32(&mut self) -> io::Result<u32> {
        let mut b = [0; 4];
        self.take(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn manifest(&mut self) -> Result<Manifest, CoreError> {
        let read = io_err("lecture du fichier");
        let mut magic = [0; 16];
        self.take(&mut magic).map_err(&read)?;
        if &magic != MAGIC {
            return Err(bad("en-tête inconnu"));
        }
        let len = self.u32().map_err(&read)? as usize;
        if len > MAX_MANIFEST {
            return Err(bad("description trop longue"));
        }
        let mut json = vec![0; len];
        self.take(&mut json).map_err(&read)?;
        let m: Manifest =
            serde_json::from_slice(&json).map_err(|_| bad("description illisible"))?;
        let mut seen = std::collections::HashSet::new();
        let ok = m.files.len() <= MAX_FILES
            && m.files.iter().all(|f| {
                max_size(&f.path).is_some_and(|max| f.size <= max)
                    // Le disque du Mac ne distingue pas forcément les majuscules.
                    && seen.insert(f.path.to_lowercase())
            })
            && ["config.json", "disk.raw", "efi-vars.fd"]
                .iter()
                .all(|n| m.files.iter().any(|f| f.path == *n));
        if !ok {
            return Err(bad("liste de fichiers refusée"));
        }
        Ok(m)
    }
}

struct Block {
    file: u32,
    offset: u64,
    len: usize,
    data: Vec<u8>,
}

impl Block {
    fn header(&self) -> [u8; 20] {
        let mut h = [0; 20];
        h[..4].copy_from_slice(&self.file.to_le_bytes());
        h[4..12].copy_from_slice(&self.offset.to_le_bytes());
        h[12..16].copy_from_slice(&(self.len as u32).to_le_bytes());
        h[16..].copy_from_slice(&(self.data.len() as u32).to_le_bytes());
        h
    }
}

fn write_export(
    b: &VmBundle,
    name: &str,
    out: impl Write,
    progress: ProgressFn<'_>,
) -> Result<u64, CoreError> {
    let read = io_err("lecture de la VM");
    let write = io_err("écriture de l'export");
    let manifest = Manifest {
        name: name.to_string(),
        ferrovisor_version: env!("CARGO_PKG_VERSION").to_string(),
        files: collect(b).map_err(&read)?,
    };
    let json = serde_json::to_vec(&manifest).map_err(|e| bad(&e.to_string()))?;
    let mut out = Hashing::new(out);
    out.put(MAGIC).map_err(&write)?;
    out.put(&(json.len() as u32).to_le_bytes())
        .map_err(&write)?;
    out.put(&json).map_err(&write)?;
    let total: u64 = manifest.files.iter().map(|f| f.size).sum();
    let mut done = 0;
    for (i, entry) in manifest.files.iter().enumerate() {
        let f = File::open(b.root().join(&entry.path)).map_err(&read)?;
        let mut at = 0;
        while at < entry.size {
            let mut batch = Vec::with_capacity(BATCH);
            while batch.len() < BATCH {
                at = next_data(&f, at, entry.size);
                if at >= entry.size {
                    break;
                }
                let len = (entry.size - at).min(BLOCK as u64) as usize;
                batch.push(at..at + len as u64);
                at += len as u64;
            }
            let packed = parallel(&mut batch, |r| -> io::Result<Option<_>> {
                let mut raw = vec![0; (r.end - r.start) as usize];
                f.read_exact_at(&mut raw, r.start)?;
                if raw.iter().all(|&x| x == 0) {
                    return Ok(None);
                }
                let k = Block {
                    file: i as u32,
                    offset: r.start,
                    len: raw.len(),
                    data: compress(&raw).unwrap_or(raw),
                };
                let digest = Sha256::digest(&k.data);
                Ok(Some((k, digest)))
            });
            for block in packed {
                let Some((k, digest)) = block.map_err(&read)? else {
                    continue;
                };
                out.put(&k.header()).map_err(&write)?;
                out.put_hashed(&k.data, &digest).map_err(&write)?;
            }
            let fraction = (done + at.min(entry.size)) as f64 / total.max(1) as f64;
            progress(Progress::new("Export de la VM", Some(fraction)));
        }
        done += entry.size;
    }
    out.put(&END.to_le_bytes()).map_err(&write)?;
    let digest = out.hash.finalize();
    out.inner.write_all(&digest).map_err(&write)?;
    out.inner.flush().map_err(&write)?;
    Ok(out.bytes + digest.len() as u64)
}

/// Recrée les fichiers de la VM dans `dir`, un dossier neuf. Rien n'est à utiliser avant le retour : l'empreinte est à la fin.
fn read_export(
    input: impl Read,
    size: u64,
    dir: &Path,
    progress: ProgressFn<'_>,
) -> Result<(), CoreError> {
    let read = io_err("lecture du fichier");
    let write = io_err("écriture de la VM");
    let mut input = Hashing::new(input);
    let manifest = input.manifest()?;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(dir.join("tpm"))
        .map_err(&write)?;
    let mut files = Vec::new();
    for e in &manifest.files {
        let f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join(&e.path))
            .map_err(&write)?;
        f.set_len(e.size).map_err(&write)?;
        files.push(f);
    }
    let mut end = false;
    while !end {
        let mut batch: Vec<Block> = Vec::with_capacity(BATCH);
        while batch.len() < BATCH {
            let mut head = [0; 20];
            input.inner.read_exact(&mut head[..4]).map_err(&read)?;
            let word =
                |h: &[u8; 20], i: usize| u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
            let file = word(&head, 0);
            if file == END {
                end = true;
                break;
            }
            input.inner.read_exact(&mut head[4..]).map_err(&read)?;
            let offset = u64::from(word(&head, 4)) | u64::from(word(&head, 8)) << 32;
            let len = word(&head, 12) as usize;
            let packed = word(&head, 16) as usize;
            let entry = manifest.files.get(file as usize);
            let inside = entry.is_some_and(|e| {
                offset
                    .checked_add(len as u64)
                    .is_some_and(|end| end <= e.size)
            });
            if !inside || len == 0 || len > BLOCK || packed > len {
                return Err(bad("bloc refusé"));
            }
            let mut data = vec![0; packed];
            input.inner.read_exact(&mut data).map_err(&read)?;
            input.bytes += (head.len() + packed) as u64;
            batch.push(Block {
                file,
                offset,
                len,
                data,
            });
        }
        let digests = parallel(&mut batch, |k| -> Result<_, CoreError> {
            let file = &files[k.file as usize];
            let digest = Sha256::digest(&k.data);
            if k.data.len() == k.len {
                file.write_all_at(&k.data, k.offset).map_err(&write)?;
                return Ok(digest);
            }
            let mut raw = vec![0; k.len];
            let mut d = flate2::read::DeflateDecoder::new(&k.data[..]);
            d.read_exact(&mut raw).map_err(|_| bad("données abîmées"))?;
            file.write_all_at(&raw, k.offset).map_err(&write)?;
            Ok(digest)
        });
        for (k, digest) in batch.iter().zip(digests) {
            input.hash.update(k.header());
            input.hash.update(digest?);
        }
        progress(Progress::new(
            "Import de la VM",
            Some(input.bytes as f64 / size.max(1) as f64),
        ));
    }
    input.hash.update(END.to_le_bytes());
    let digest = input.hash.finalize();
    let mut wanted = [0; 32];
    input.inner.read_exact(&mut wanted).map_err(&read)?;
    if digest[..] != wanted {
        return Err(bad("il est abîmé (empreinte différente)"));
    }
    for f in files {
        f.sync_all().map_err(&write)?;
    }
    Ok(())
}

/// Réglages d'une VM venue d'ailleurs : garde le matériel, efface ce qui désigne quelque chose du Mac d'origine ou donne accès à
/// celui-ci (dossiers partagés, médias, règles USB, réseaux, micro).
fn adopt(config: &mut VmConfig, name: &str, disk: u64, known: &[VmConfig]) {
    let mut fresh = VmConfig::new(name);
    let copy = known.iter().any(|k| k.id == config.id);
    // Même identité que l'original pour Windows (activation), sauf si l'original est sur ce Mac.
    fresh.id = if copy { Uuid::new_v4() } else { config.id };
    fresh.os = config.os;
    let host = fv_config::HostInfo::detect();
    fresh.cpus = config.cpus.clamp(1, host.cpus);
    let max = host.memory_mib.map_or(u64::MAX, |m| m / 4 * 3);
    fresh.memory_mib = config.memory_mib.clamp(1, max.max(1));
    fresh.disk_gib = disk.div_ceil(1 << 30).max(1);
    fresh.display = config.display.clone();
    fresh.keyboard = config.keyboard;
    fresh.audio = config.audio;
    fresh.usb_ports = config.usb_ports;
    fresh.extra_screens = config.extra_screens.min(fv_config::MAX_EXTRA_SCREENS);
    fresh.nested = config.nested;
    fresh.template = config.template;
    fresh.firmware = config.firmware;
    fresh.backend = config.backend;
    fresh.unattended = config.unattended;
    fresh.linux = config.linux.clone();
    fresh.sharing.clipboard = config.sharing.clipboard;
    fresh.sharing.linux_backend = config.sharing.linux_backend;
    fresh.network = Default::default();
    let used = |mac: &str| {
        let mut cards = known.iter().flat_map(|k| &k.network.adapters);
        cards.any(|a| a.mac.eq_ignore_ascii_case(mac))
    };
    for a in config.network.adapters.iter().take(8) {
        let mut card = NetAdapter::new(DEFAULT_NETWORK);
        let hex = a.mac.strip_prefix("52:54:00:").unwrap_or_default();
        let valid = hex.len() == 8
            && hex.split(':').count() == 3
            && hex
                .split(':')
                .all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()));
        if valid && !used(&a.mac) {
            card.mac.clone_from(&a.mac);
        }
        card.link_down = a.link_down;
        fresh.network.adapters.push(card);
    }
    *config = fresh;
}

/// Lit le nom et la taille annoncés par un fichier exporté.
pub fn inspect_export(path: &Path) -> Result<ExportSummary, CoreError> {
    let f = File::open(path).map_err(io_err("lecture du fichier"))?;
    let m = Hashing::new(BufReader::new(f)).manifest()?;
    let disk = m.files.iter().find(|f| f.path == "disk.raw");
    Ok(ExportSummary {
        disk_bytes: disk.map_or(0, |f| f.size),
        name: m.name,
    })
}

impl Manager {
    /// Écrit la VM (son état actuel, sans ses instantanés) dans `dest`, remplacé s'il existe. Renvoie la taille du fichier.
    pub fn export_vm(
        &self,
        name: &str,
        dest: &Path,
        progress: ProgressFn<'_>,
    ) -> Result<u64, CoreError> {
        let bundle = self.existing_bundle(name)?;
        self.refuse_legacy(&bundle)?;
        let _lock = OpLock::acquire(&bundle, name)?;
        if self.backend.status(&bundle) != VmState::Stopped {
            return Err(CoreError::Running(name.to_string()));
        }
        if self.install_phase(name)? != InstallPhase::None {
            return Err(CoreError::Transfer(
                "l'installation de cette VM n'est pas terminée".into(),
            ));
        }
        crate::snapshot::recover_interrupted(&bundle)?;
        let mut tmp = dest.as_os_str().to_owned();
        tmp.push(".partial");
        let tmp = PathBuf::from(tmp);
        let result: Result<u64, CoreError> = (|| {
            let write = io_err("écriture de l'export");
            // Contient tout le disque de la VM : illisible pour les autres comptes du Mac.
            let f = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(&write)?;
            let size = write_export(&bundle, name, BufWriter::new(&f), progress)?;
            f.sync_all().map_err(&write)?;
            fs::rename(&tmp, dest).map_err(&write)?;
            Ok(size)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        let size = result?;
        info!(vm = name, size, "VM exportée");
        progress(Progress::new("Terminé", Some(1.0)));
        Ok(size)
    }

    /// Crée la VM `name` à partir d'un fichier exporté.
    pub fn import_vm(
        &self,
        path: &Path,
        name: &str,
        progress: ProgressFn<'_>,
    ) -> Result<VmInfo, CoreError> {
        fv_config::validate_new_name(name)?;
        let dest = self.bundle(name)?;
        if dest.root().exists() {
            return Err(CoreError::AlreadyExists(name.to_string()));
        }
        let f = File::open(path).map_err(io_err("lecture du fichier"))?;
        let size = f.metadata().map_or(0, |m| m.len());
        fs::create_dir_all(&self.root).map_err(io_err("écriture de la VM"))?;
        let building = Building::begin(&self.root, name)?;
        let b = building.bundle();
        let write = io_err("écriture de la VM");
        fs::create_dir(b.root()).map_err(&write)?;
        read_export(BufReader::new(f), size, b.root(), progress)?;
        for d in [b.run_dir(), b.logs_dir()] {
            fs::create_dir_all(&d).map_err(&write)?;
        }
        let mut config = b.load()?;
        let known: Vec<VmConfig> = self.list()?.into_iter().map(|v| v.config).collect();
        let disk = fs::metadata(b.raw_disk_path()).map_or(0, |m| m.len());
        adopt(&mut config, name, disk, &known);
        config.validate()?;
        b.save(&config)?;
        self.refuse_legacy(&b)?;
        building.publish(&dest)?;
        info!(vm = name, "VM importée");
        progress(Progress::new("Terminé", Some(1.0)));
        self.info(dest)
    }

    /// Premier nom libre tiré de `wanted` (« VM », « VM 2 »…), corrigé si une VM ne peut pas le porter.
    /// Place que le disque de la VM occupe sur le Mac.
    pub fn disk_usage(&self, name: &str) -> Result<u64, CoreError> {
        Ok(self.backend.disk_usage_bytes(&self.bundle(name)?)?)
    }

    pub fn free_name(&self, wanted: &str) -> String {
        let clean: String = wanted
            .chars()
            .map(|c| match c {
                'A'..='Z' | 'a'..='z' | '0'..='9' | ' ' | '_' | '-' => c,
                _ => '-',
            })
            .take(56)
            .collect();
        let base = match clean.trim() {
            n if fv_config::validate_new_name(n).is_ok() => n.to_string(),
            _ => "VM".into(),
        };
        std::iter::once(base.clone())
            .chain((2..1000).map(|n| format!("{base} {n}")))
            .find(|n| self.bundle(n).is_ok_and(|b| !b.root().exists()))
            .unwrap_or(base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{manager, req};

    fn noop(_: Progress) {}

    fn setup() -> (tempfile::TempDir, Manager, VmBundle, Vec<u8>) {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        let b = VmBundle::at(&m.create(req("vm")).unwrap().path);
        // Un trou, du compressible, de l'incompressible, une fin non alignée.
        let mut disk = vec![0u8; 5 * BLOCK + 4096];
        disk[2 * BLOCK..3 * BLOCK].fill(b'a');
        let mut x = 1u64;
        for v in &mut disk[4 * BLOCK..5 * BLOCK] {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            *v = (x >> 40) as u8;
        }
        disk[5 * BLOCK + 4095] = 7;
        fs::write(b.raw_disk_path(), &disk).unwrap();
        fs::write(b.efi_vars_path(), b"uefi").unwrap();
        fs::create_dir_all(b.tpm_dir()).unwrap();
        fs::write(b.tpm_dir().join("etat"), b"tpm").unwrap();
        fs::create_dir_all(b.shares_dir()).unwrap();
        fs::write(b.shares_dir().join("password"), b"secret").unwrap();
        (d, m, b, disk)
    }

    #[test]
    fn aller_retour() {
        let (d, m, b, disk) = setup();
        let mut c = b.load().unwrap();
        c.sharing.add_folder("/Users/x/Documents".into(), false);
        c.start_at_login = true;
        c.mic = true;
        c.install_iso = Some("/x.iso".into());
        c.memory_mib = 1024;
        b.save(&c).unwrap();
        let out = d.path().join("vm.ferrovisor");
        let size = m.export_vm("vm", &out, &noop).unwrap();
        assert_eq!(size, fs::metadata(&out).unwrap().len());
        assert!((size as usize) < disk.len() / 2, "{size}");
        assert_eq!(inspect_export(&out).unwrap().disk_bytes, disk.len() as u64);
        assert!(m.import_vm(&out, "vm", &noop).is_err(), "nom pris");
        assert_eq!(m.free_name("vm"), "vm 2");
        assert_eq!(m.free_name("été/../x"), "-t-----x");

        // Même Mac : la copie a sa propre identité.
        let v = m.import_vm(&out, "vm 2", &noop).unwrap();
        let nb = VmBundle::at(&v.path);
        assert_eq!(fs::read(nb.raw_disk_path()).unwrap(), disk);
        assert_eq!(fs::read(nb.efi_vars_path()).unwrap(), b"uefi");
        assert_eq!(fs::read(nb.tpm_dir().join("etat")).unwrap(), b"tpm");
        assert!(!nb.shares_dir().exists());
        assert_ne!(v.config.id, c.id);
        assert_eq!(v.config.memory_mib, 1024);
        assert!(v.config.sharing.folders.is_empty() && v.config.install_iso.is_none());
        assert!(!v.config.start_at_login && !v.config.mic);

        // Autre Mac : elle garde celle de l'original.
        let other = tempfile::tempdir().unwrap();
        let (m2, _) = manager(other.path());
        assert_eq!(m2.import_vm(&out, "vm", &noop).unwrap().config.id, c.id);
    }

    #[test]
    fn fichier_abime_ou_piege_refuse_sans_rien_laisser() {
        let (d, m, _, _) = setup();
        let out = d.path().join("vm.ferrovisor");
        m.export_vm("vm", &out, &noop).unwrap();
        let good = fs::read(&out).unwrap();
        let before = fs::read_dir(&m.root).unwrap().count();
        let refused = |data: &[u8]| {
            let p = d.path().join("essai");
            fs::write(&p, data).unwrap();
            assert!(m.import_vm(&p, "neuve", &noop).is_err());
            assert_eq!(fs::read_dir(&m.root).unwrap().count(), before);
        };
        for cut in [0, 10, 40, good.len() / 2, good.len() - 1] {
            refused(&good[..cut]);
        }
        for at in [3, 18, good.len() / 2, good.len() - 40, good.len() - 1] {
            let mut x = good.clone();
            x[at] ^= 0x10;
            refused(&x);
        }
        // Noms, tailles et blocs choisis par un tiers, empreinte juste.
        let forge = |files: &[(&str, u64)], blocks: &[(u32, u64, u32, u32)]| {
            let mut all = vec![("config.json", 2), ("disk.raw", 4), ("efi-vars.fd", 4)];
            all.extend(files);
            let files = all.iter().map(|(p, size)| FileEntry {
                path: (*p).into(),
                size: *size,
            });
            let json = serde_json::to_vec(&Manifest {
                name: "x".into(),
                ferrovisor_version: String::new(),
                files: files.collect(),
            })
            .unwrap();
            let mut v = MAGIC.to_vec();
            v.extend((json.len() as u32).to_le_bytes());
            v.extend(json);
            let mut hash = Sha256::new_with_prefix(&v);
            for (file, at, len, packed) in blocks {
                let data = vec![b' '; *packed as usize];
                let mut head = file.to_le_bytes().to_vec();
                head.extend(at.to_le_bytes());
                head.extend(len.to_le_bytes());
                head.extend(packed.to_le_bytes());
                hash.update(&head);
                hash.update(Sha256::digest(&data));
                v.extend(head);
                v.extend(data);
            }
            v.extend(END.to_le_bytes());
            hash.update(END.to_le_bytes());
            v.extend(hash.finalize());
            v
        };
        for name in [
            "../evasion",
            "/tmp/x",
            "tpm/../../x",
            "tpm/a/b",
            "tpm",
            "./disk.raw",
            "tpm//a",
            "tpm/a/",
            "run/x",
            "shares/password",
            "DISK.RAW",
            "disk.raw",
            "autre",
        ] {
            refused(&forge(&[(name, 1)], &[]));
        }
        refused(&forge(&[("tpm/gros", 1 << 30)], &[]));
        for b in [
            (9, 0, 1, 1),
            (1, 4, 1, 1),
            (1, u64::MAX, 2, 2),
            (1, 0, 0, 0),
            (1, 0, 1, 2),
            (1, 0, 4, 2),
            (1, 0, u32::MAX, 1),
        ] {
            refused(&forge(&[], &[b]));
        }
        refused(&forge(&[], &[(0, 0, 2, 2)]));
        // La même forge avec de vrais réglages passe : les refus ci-dessus viennent bien des pièges.
        let p = d.path().join("temoin");
        fs::write(&p, forge(&[("tpm/a", 1)], &[(1, 0, 4, 4)])).unwrap();
        assert_eq!(inspect_export(&p).unwrap().name, "x");
        let t = tempfile::tempdir().unwrap();
        read_export(File::open(&p).unwrap(), 1, t.path(), &noop).unwrap();
        assert_eq!(fs::read(t.path().join("disk.raw")).unwrap(), b"    ");
    }
}
