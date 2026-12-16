//! Conversion explicite du moteur d'une VM (phase 11) : `fvctl convert-backend <vm> --to
//! native|qemu`, `--revert`, `--discard-backup`.
//!
//! Principes (voir `docs/phase-11.md`) :
//! - **jamais automatique** : une VM ne change de moteur que sur ordre explicite ;
//! - **VM arrêtée, une seule opération à la fois** (même verrou que les instantanés et le clonage) ;
//! - **aucune perte possible** : le nouveau disque est écrit dans `<disque>.partial` puis renommé
//!   (atomique) ; l'ancien disque n'est jamais modifié ni supprimé, il est *déplacé* dans
//!   `conversion-backup/` avec la configuration, les variables UEFI et l'état du TPM d'avant
//!   (clones APFS : instantanés et sans place). `--revert` remet tout en l'état d'avant ;
//! - le moteur d'une VM ne change qu'à la toute fin (écriture atomique de `config.json`) ;
//! - la conversion des disques est faite par `qemu-img` (celui de Homebrew, exécuté sans être
//!   modifié) : voir la justification dans `docs/phase-11.md`.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use chrono::{DateTime, Utc};
use fv_backend::{Progress, ProgressFn, VmState};
use fv_config::{BackendKind, GuestOs, VmBundle, VmConfig};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::fsutil::{clone_file, clone_tree, remove_any};
use crate::snapshot::OpLock;
use crate::{CoreError, Manager};

/// Outils et vérifications de la conversion (injectables pour les tests).
#[derive(Debug, Clone)]
pub struct ConvertEnv {
    /// `qemu-img` ; `None` : découvert (PATH, Homebrew).
    pub qemu_img: Option<PathBuf>,
    /// Vérifie que le moteur cible peut démarrer sur cette machine (binaire, firmware, swtpm…).
    pub preflight: bool,
}

impl Default for ConvertEnv {
    fn default() -> Self {
        Self {
            qemu_img: None,
            preflight: true,
        }
    }
}

impl ConvertEnv {
    fn qemu_img(&self) -> Option<PathBuf> {
        self.qemu_img
            .clone()
            .or_else(|| fv_backend::Tools::discover().qemu_img)
    }
}

/// Options d'une conversion.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConvertOptions {
    /// Compare le nouveau disque à l'ancien secteur par secteur (`qemu-img compare`) avant de
    /// basculer : relit les deux disques en entier (plusieurs minutes pour un gros disque).
    pub verify: bool,
}

/// Ce que ferait une conversion (affiché avant confirmation) ; rien n'est modifié pour l'obtenir.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConvertPlan {
    pub from: BackendKind,
    pub to: BackendKind,
    /// Raisons de refus : la conversion est impossible tant qu'il en reste.
    pub blockers: Vec<String>,
    /// À lire avant de confirmer (la conversion reste possible).
    pub warnings: Vec<String>,
    /// Matériel que Windows retrouve à l'identique.
    pub unchanged: Vec<String>,
    /// Matériel qui change (sans effet bloquant d'après les essais).
    pub changed: Vec<String>,
    pub source_disk: PathBuf,
    pub target_disk: PathBuf,
    /// Place réellement occupée par le disque actuel.
    pub source_bytes: u64,
    /// Place libre sur le volume de la VM.
    pub free_bytes: u64,
}

impl ConvertPlan {
    pub fn possible(&self) -> bool {
        self.blockers.is_empty()
    }
}

/// Résultat d'une conversion réussie.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConversionOutcome {
    pub from: BackendKind,
    pub to: BackendKind,
    pub warnings: Vec<String>,
    /// Dossier de la sauvegarde (ancien disque compris).
    pub backup: PathBuf,
    /// Place occupée par l'ancien disque conservé.
    pub backup_bytes: u64,
    /// Place occupée par le nouveau disque.
    pub new_disk_bytes: u64,
    pub seconds: f64,
}

/// Sauvegarde laissée par une conversion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConversionBackup {
    /// Moteur d'avant la conversion.
    pub from: BackendKind,
    /// Moteur d'après.
    pub to: BackendKind,
    pub created_at: DateTime<Utc>,
    /// La conversion est allée jusqu'au bout (sinon : interrompue, `--revert` la nettoie).
    pub complete: bool,
    pub dir: PathBuf,
    /// Place occupée par l'ancien disque conservé.
    pub old_disk_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Meta {
    from: BackendKind,
    to: BackendKind,
    created_at: DateTime<Utc>,
    /// « converting » puis « complete ».
    state: String,
}

const META: &str = "meta.json";
const STATE_DONE: &str = "complete";
const STATE_RUNNING: &str = "converting";

fn io_err(context: impl Into<String>, source: std::io::Error) -> CoreError {
    CoreError::Io {
        context: context.into(),
        source,
    }
}

fn refuse(msg: impl Into<String>) -> CoreError {
    CoreError::Convert(msg.into())
}

/// Format d'un fichier disque.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiskFormat {
    Qcow2,
    Raw,
}

impl DiskFormat {
    fn of(kind: BackendKind) -> Self {
        match kind {
            BackendKind::Qemu => Self::Qcow2,
            BackendKind::Native => Self::Raw,
        }
    }
    fn arg(self) -> &'static str {
        match self {
            Self::Qcow2 => "qcow2",
            Self::Raw => "raw",
        }
    }
}

fn disk_of(bundle: &VmBundle, kind: BackendKind) -> PathBuf {
    match kind {
        BackendKind::Qemu => bundle.disk_path(),
        BackendKind::Native => bundle.raw_disk_path(),
    }
}

fn partial_of(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".partial");
    PathBuf::from(s)
}

/// Octets réellement alloués par un fichier (fichier creux : bien moins que sa taille).
fn allocated_bytes(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).map_or(0, |m| m.blocks() * 512)
}

/// Place libre pour l'utilisateur sur le volume de `path`.
fn free_bytes(path: &Path) -> u64 {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return u64::MAX;
    };
    // SAFETY: structure initialisée à zéro, chaîne C valide ; statvfs ne conserve ni l'une ni l'autre.
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut st) == 0 {
            (st.f_bavail as u64).saturating_mul(st.f_frsize as u64)
        } else {
            u64::MAX
        }
    }
}

/// Informations de `qemu-img info` utiles à la conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DiskInfo {
    virtual_size: u64,
    backing: bool,
    internal_snapshots: usize,
    encrypted: bool,
}

fn qemu_img_info(qemu_img: &Path, path: &Path, fmt: DiskFormat) -> Result<DiskInfo, CoreError> {
    // `-U` : lecture seule sans verrou ; `-f` explicite : on ne laisse jamais qemu-img deviner le
    // format (un disque brut dont le contenu ressemble à un qcow2 serait mal interprété).
    let out = Command::new(qemu_img)
        .args(["info", "-U", "--output=json", "-f", fmt.arg()])
        .arg(path)
        .output()
        .map_err(|e| io_err("lancement de qemu-img", e))?;
    if !out.status.success() {
        return Err(refuse(format!(
            "qemu-img ne sait pas lire {} comme un disque {} : {}",
            path.display(),
            fmt.arg(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| refuse(format!("sortie de qemu-img illisible : {e}")))?;
    let virtual_size = v["virtual-size"]
        .as_u64()
        .ok_or_else(|| refuse("qemu-img n'indique pas la taille du disque"))?;
    Ok(DiskInfo {
        virtual_size,
        backing: v.get("backing-filename").is_some(),
        internal_snapshots: v["snapshots"].as_array().map_or(0, Vec::len),
        encrypted: v["encrypted"].as_bool().unwrap_or(false)
            || v["format-specific"]["data"]["encrypt"].is_object(),
    })
}

/// Extrait le pourcentage d'une sortie `qemu-img -p` : `    (12.34/100%)`.
fn parse_progress(chunk: &str) -> Option<f64> {
    let end = chunk.rfind("/100%)")?;
    let start = chunk[..end].rfind('(')?;
    chunk[start + 1..end].trim().parse::<f64>().ok()
}

fn run_qemu_img_convert(
    qemu_img: &Path,
    from: DiskFormat,
    to: DiskFormat,
    src: &Path,
    dst: &Path,
    log: &Path,
    progress: ProgressFn<'_>,
) -> Result<(), CoreError> {
    let log_file = fs::File::create(log).map_err(|e| io_err("création du journal", e))?;
    let mut child = Command::new(qemu_img)
        .args(["convert", "-p", "-f", from.arg(), "-O", to.arg()])
        .arg(src)
        .arg(dst)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(log_file)
        .spawn()
        .map_err(|e| io_err("lancement de qemu-img convert", e))?;
    let mut out = child.stdout.take().expect("stdout redirigé");
    let mut buf = [0u8; 256];
    let phase = "Conversion du disque";
    progress(Progress::new(phase, Some(0.0)));
    loop {
        match out.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if let Some(p) = parse_progress(&String::from_utf8_lossy(&buf[..n])) {
                    progress(Progress::new(phase, Some((p / 100.0).clamp(0.0, 1.0))));
                }
            }
        }
    }
    let status = child
        .wait()
        .map_err(|e| io_err("attente de qemu-img convert", e))?;
    if status.success() {
        Ok(())
    } else {
        let tail = fs::read_to_string(log).unwrap_or_default();
        Err(refuse(format!(
            "qemu-img convert a échoué ({status}) : {}",
            tail.lines().last().unwrap_or("sans message").trim()
        )))
    }
}

/// Options QEMU ou natives que l'autre moteur ne gère pas (refus de conversion vers le natif).
/// Liste vérifiée dans le code des deux moteurs (voir `docs/phase-11.md`, inventaire).
pub fn native_blockers_for_config(config: &VmConfig) -> Vec<String> {
    let mut v = Vec::new();
    if config.os != GuestOs::Windows11Arm {
        v.push(
            "invité Linux : le moteur natif ne sait démarrer que Windows 11 ARM (pas d'agent, \
             pas de pilote d'écran pour un autre système)"
                .to_string(),
        );
    }
    if config.usb.redir || !config.usb.rules.is_empty() {
        v.push(
            "USB : cette VM a des règles « toujours connecter » ou la capture d'appareils \
             (assistant) ; le moteur natif n'a pas de contrôleur USB. Retirez-les d'abord \
             (fvctl usb)"
                .to_string(),
        );
    }
    v
}

/// Matériel identique et matériel qui change entre les deux moteurs (information pour la
/// confirmation) : `(identique, change)`.
pub fn shared_hardware_summary(to: BackendKind) -> (Vec<String>, Vec<String>) {
    let unchanged = vec![
        "Disque : contrôleur NVMe dans les deux moteurs (Windows ne voit pas de changement du \
         contrôleur de démarrage : pas d'écran bleu INACCESSIBLE_BOOT_DEVICE)"
            .to_string(),
        "Firmware UEFI : mêmes variables (efi-vars.fd : entrées de démarrage, clés)".to_string(),
        "TPM 2.0 : même état swtpm (dossier tpm/)".to_string(),
        "Dossier partagé SMB, presse-papiers : même configuration, même canal d'agent".to_string(),
        "Réseau virtio-net (NAT utilisateur), écran virtio-gpu".to_string(),
    ];
    let mut changed = vec![
        "Interface du TPM : TIS (QEMU) ↔ CRB (natif), même TPM logiciel".to_string(),
        "Windows redétecte brièvement le matériel au premier démarrage".to_string(),
    ];
    if to == BackendKind::Native {
        changed.push(
            "Absents du moteur natif : contrôleur USB xHCI, ballon mémoire, outils USB".to_string(),
        );
        changed.push("Le firmware devient celui de Ferrovisor (EDK2 compilé par le projet)".into());
    } else {
        changed.push("Le firmware devient celui de Ferrovisor (comme sous le natif)".into());
    }
    (unchanged, changed)
}

/// Contenu d'un dossier d'instantanés hors verrou.
fn snapshot_entries(bundle: &VmBundle) -> usize {
    fs::read_dir(bundle.snapshots_dir())
        .map(|d| d.flatten().filter(|e| e.file_name() != ".lock").count())
        .unwrap_or(0)
}

impl Manager {
    /// Remplace les outils de la conversion (tests).
    pub fn with_convert_env(mut self, env: ConvertEnv) -> Self {
        self.convert_env = env;
        self
    }

    /// Ce que ferait la conversion de `name` vers `to` : refus éventuels, avertissements, matériel
    /// identique ou changé. Ne modifie rien (peut être appelé VM en marche : elle sera refusée).
    pub fn convert_plan(&self, name: &str, to: BackendKind) -> Result<ConvertPlan, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let config = bundle.load()?;
        let from = config.backend;
        let source_disk = disk_of(&bundle, from);
        let target_disk = disk_of(&bundle, to);
        let mut blockers = Vec::new();
        let mut warnings = Vec::new();

        if from == to {
            blockers.push(format!("« {name} » utilise déjà le moteur {}", to.label()));
        }
        if self.backend.status(&bundle) != VmState::Stopped {
            blockers.push("la VM doit être arrêtée".to_string());
        }
        if bundle.conversion_backup_dir().exists() {
            blockers.push(
                "une sauvegarde de conversion précédente existe : validez-la \
                 (--discard-backup) ou annulez-la (--revert) avant de convertir de nouveau"
                    .to_string(),
            );
        }
        let n = snapshot_entries(&bundle);
        if n > 0 {
            blockers.push(format!(
                "{n} instantané(s) Ferrovisor existent : leur disque est au format de l'ancien \
                 moteur et ne pourrait plus être restauré. Supprimez-les (fvctl snapshot … \
                 delete) ou convertissez un clone sans instantanés (fvctl clone ne les copie \
                 pas)"
            ));
        }
        if from == BackendKind::Qemu {
            match self.backend.list_disk_snapshots(&bundle) {
                Ok(v) if !v.is_empty() => blockers.push(format!(
                    "{} instantané(s) interne(s) qcow2 dans le disque : un disque brut n'en a pas, \
                     ils seraient perdus. Supprimez-les d'abord",
                    v.len()
                )),
                Ok(_) => {}
                Err(e) => warnings.push(format!(
                    "instantanés internes qcow2 non vérifiés ({e}) ; la conversion ne copie que \
                     l'état actuel du disque"
                )),
            }
        }
        if !source_disk.is_file() {
            blockers.push(format!("disque introuvable : {}", source_disk.display()));
        }
        if target_disk.exists() {
            blockers.push(format!(
                "{} existe déjà (reste d'une conversion interrompue ?) : par prudence il n'est \
                 jamais écrasé ; supprimez-le s'il est inutile",
                target_disk.display()
            ));
        }
        let qemu_img = self.convert_env.qemu_img();
        if qemu_img.is_none() {
            blockers.push(
                "qemu-img introuvable (brew install qemu) : il convertit le format du disque"
                    .to_string(),
            );
        }
        if to == BackendKind::Native {
            blockers.extend(native_blockers_for_config(&config));
            if config.display.frontend == fv_config::DisplayFrontend::QemuWindow {
                warnings.push(
                    "l'écran « fenêtre QEMU » n'existe pas sous le moteur natif : l'écran sera \
                     celui de l'app"
                        .to_string(),
                );
            }
            if config.tools_media {
                warnings.push(
                    "le média « Outils Ferrovisor » n'est pas branché par le moteur natif (les \
                     pilotes déjà installés dans Windows continuent de servir)"
                        .to_string(),
                );
            }
            if config.install_iso.is_some() {
                warnings.push(
                    "une image ISO d'installation est encore associée à la VM ; elle sera \
                     présentée en lecteur NVMe en lecture seule : éjectez-la (fvctl eject) si \
                     Windows est installé"
                        .to_string(),
                );
            }
        }
        if self.convert_env.preflight {
            let missing = match to {
                BackendKind::Native => fv_backend::native::missing_for_native(&config),
                BackendKind::Qemu => fv_backend::missing_for_qemu(&config),
            };
            if !missing.is_empty() {
                blockers.push(format!(
                    "le moteur {} ne pourrait pas démarrer sur ce Mac, il manque : {}",
                    to.label(),
                    missing.join(", ")
                ));
            }
        }
        // Place : le nouveau disque occupe à peu près autant que l'ancien.
        let source_bytes = allocated_bytes(&source_disk);
        let free = free_bytes(bundle.root());
        if from != to && free < source_bytes.saturating_add(1 << 30) {
            blockers.push(format!(
                "place insuffisante : le nouveau disque occupera environ {} Gio, {} Gio libres",
                source_bytes.div_ceil(1 << 30),
                free / (1 << 30)
            ));
        }
        let (unchanged, changed) = shared_hardware_summary(to);
        Ok(ConvertPlan {
            from,
            to,
            blockers,
            warnings,
            unchanged,
            changed,
            source_disk,
            target_disk,
            source_bytes,
            free_bytes: free,
        })
    }

    /// Convertit la VM `name` (arrêtée) vers le moteur `to`. En cas d'échec la VM est restée (ou
    /// a été remise) exactement dans son état d'avant. L'ancien disque est conservé dans
    /// `conversion-backup/` jusqu'à `discard_conversion_backup` ou `revert_conversion`.
    pub fn convert_backend(
        &self,
        name: &str,
        to: BackendKind,
        opts: ConvertOptions,
        progress: ProgressFn<'_>,
    ) -> Result<ConversionOutcome, CoreError> {
        let started = Instant::now();
        let bundle = self.existing_bundle(name)?;
        let _lock = OpLock::acquire(&bundle, name)?;
        if self.backend.status(&bundle) != VmState::Stopped {
            return Err(CoreError::Running(name.to_string()));
        }
        let plan = self.convert_plan(name, to)?;
        if !plan.possible() {
            return Err(refuse(format!(
                "conversion de « {name} » vers {} refusée :\n  - {}",
                to.label(),
                plan.blockers.join("\n  - ")
            )));
        }
        let qemu_img = self
            .convert_env
            .qemu_img()
            .ok_or_else(|| refuse("qemu-img introuvable"))?;
        let config = bundle.load()?;
        let from = config.backend;
        let (from_fmt, to_fmt) = (DiskFormat::of(from), DiskFormat::of(to));
        let (src, dst) = (plan.source_disk.clone(), plan.target_disk.clone());
        let partial = partial_of(&dst);
        let log = bundle.logs_dir().join("convert.log");
        fs::create_dir_all(bundle.logs_dir()).map_err(|e| io_err("création de logs/", e))?;

        progress(Progress::new("Vérification du disque", None));
        let src_info = qemu_img_info(&qemu_img, &src, from_fmt)?;
        if src_info.backing {
            return Err(refuse(
                "le disque dépend d'un fichier de base (backing file) : conversion refusée",
            ));
        }
        if src_info.encrypted {
            return Err(refuse(
                "le disque est chiffré au niveau du format : conversion refusée",
            ));
        }
        if src_info.internal_snapshots > 0 {
            return Err(refuse(
                "le disque contient des instantanés internes : conversion refusée",
            ));
        }

        // 1. Le nouveau disque, dans un fichier temporaire. Un reste d'essai précédent n'a aucune
        // valeur (jamais promu) : on le remplace.
        remove_any(&partial).map_err(|e| io_err("nettoyage d'une conversion interrompue", e))?;
        if let Err(e) =
            run_qemu_img_convert(&qemu_img, from_fmt, to_fmt, &src, &partial, &log, progress)
        {
            let _ = remove_any(&partial);
            return Err(e);
        }
        let verified = (|| -> Result<(), CoreError> {
            let dst_info = qemu_img_info(&qemu_img, &partial, to_fmt)?;
            if dst_info.virtual_size != src_info.virtual_size {
                return Err(refuse(format!(
                    "le nouveau disque a une taille différente ({} octets au lieu de {})",
                    dst_info.virtual_size, src_info.virtual_size
                )));
            }
            if opts.verify {
                progress(Progress::new("Comparaison des deux disques", None));
                let out = Command::new(&qemu_img)
                    .args(["compare", "-f", from_fmt.arg(), "-F", to_fmt.arg()])
                    .arg(&src)
                    .arg(&partial)
                    .output()
                    .map_err(|e| io_err("lancement de qemu-img compare", e))?;
                if !out.status.success() {
                    return Err(refuse(format!(
                        "le nouveau disque diffère de l'ancien : {}",
                        String::from_utf8_lossy(&out.stdout).trim()
                    )));
                }
            }
            // Données sur le disque avant de s'y fier.
            fs::File::open(&partial)
                .and_then(|f| f.sync_all())
                .map_err(|e| io_err("écriture du nouveau disque sur le disque dur", e))
        })();
        if let Err(e) = verified {
            let _ = remove_any(&partial);
            return Err(e);
        }

        // 2. Sauvegarde de l'état d'avant (clones APFS) : configuration, variables UEFI, TPM.
        progress(Progress::new("Sauvegarde de l'état d'avant", None));
        let backup = bundle.conversion_backup_dir();
        let saved = (|| -> Result<(), CoreError> {
            fs::create_dir(&backup).map_err(|e| io_err("création de conversion-backup/", e))?;
            clone_file(&bundle.config_path(), &backup.join("config.json"))
                .map_err(|e| io_err("sauvegarde de config.json", e))?;
            if bundle.efi_vars_path().is_file() {
                clone_file(&bundle.efi_vars_path(), &backup.join("efi-vars.fd"))
                    .map_err(|e| io_err("sauvegarde des variables UEFI", e))?;
            }
            if bundle.tpm_dir().is_dir() {
                clone_tree(&bundle.tpm_dir(), &backup.join("tpm"))
                    .map_err(|e| io_err("sauvegarde de l'état du TPM", e))?;
            }
            write_meta(
                &backup,
                &Meta {
                    from,
                    to,
                    created_at: Utc::now(),
                    state: STATE_RUNNING.into(),
                },
            )
        })();
        if let Err(e) = saved {
            let _ = remove_any(&partial);
            let _ = remove_any(&backup);
            return Err(e);
        }

        // 3. Promotion : renommage atomique du nouveau disque, puis bascule de la configuration
        // (atomique elle aussi), puis mise de côté de l'ancien disque. Le moteur ne change qu'à
        // l'étape de la configuration ; avant elle, `--revert` ou une nouvelle tentative suffisent.
        progress(Progress::new("Bascule du moteur", None));
        let promoted = (|| -> Result<(), CoreError> {
            fs::rename(&partial, &dst).map_err(|e| io_err("mise en place du nouveau disque", e))?;
            let mut new_cfg = config.clone();
            new_cfg.backend = to;
            if to == BackendKind::Qemu {
                // Le moteur natif a toujours démarré le firmware Ferrovisor : QEMU doit utiliser
                // le même (sinon « autre firmware » pour Windows).
                new_cfg.firmware.ferrovisor = true;
            }
            bundle.save(&new_cfg)?;
            let old = backup.join(src.file_name().expect("nom du disque"));
            fs::rename(&src, &old).map_err(|e| io_err("mise de côté de l'ancien disque", e))?;
            Ok(())
        })();
        if let Err(e) = promoted {
            // Retour à l'état d'avant : le disque d'origine n'a pas bougé tant que le renommage
            // final n'a pas réussi.
            warn!(vm = name, %e, "conversion échouée : retour à l'état d'avant");
            let _ = revert_inner(&bundle, true);
            let _ = remove_any(&partial);
            return Err(refuse(format!(
                "conversion échouée, la VM est restée sur le moteur {} : {e}",
                from.label()
            )));
        }
        let mut meta = read_meta(&backup).expect("méta écrite plus haut");
        meta.state = STATE_DONE.into();
        write_meta(&backup, &meta)?;

        let outcome = ConversionOutcome {
            from,
            to,
            warnings: plan.warnings,
            backup_bytes: allocated_bytes(&backup.join(src.file_name().expect("nom"))),
            new_disk_bytes: allocated_bytes(&dst),
            backup,
            seconds: started.elapsed().as_secs_f64(),
        };
        info!(
            vm = name,
            from = from.as_str(),
            to = to.as_str(),
            "moteur converti"
        );
        progress(Progress::new("Terminé", Some(1.0)));
        Ok(outcome)
    }

    /// Sauvegarde laissée par la dernière conversion, s'il y en a une.
    pub fn conversion_backup(&self, name: &str) -> Result<Option<ConversionBackup>, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let dir = bundle.conversion_backup_dir();
        if !dir.is_dir() {
            return Ok(None);
        }
        let Some(meta) = read_meta(&dir) else {
            return Ok(None);
        };
        let old = dir.join(disk_name(meta.from));
        let old = if old.exists() {
            old
        } else {
            disk_of(&bundle, meta.from)
        };
        Ok(Some(ConversionBackup {
            from: meta.from,
            to: meta.to,
            created_at: meta.created_at,
            complete: meta.state == STATE_DONE,
            dir,
            old_disk_bytes: allocated_bytes(&old),
        }))
    }

    /// Annule la dernière conversion : remet l'ancien moteur, l'ancien disque, la configuration,
    /// les variables UEFI et l'état du TPM d'avant. **Tout ce qui a été fait dans Windows depuis
    /// la conversion est perdu** (le nouveau disque est supprimé).
    pub fn revert_conversion(
        &self,
        name: &str,
        progress: ProgressFn<'_>,
    ) -> Result<ConversionBackup, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _lock = OpLock::acquire(&bundle, name)?;
        if self.backend.status(&bundle) != VmState::Stopped {
            return Err(CoreError::Running(name.to_string()));
        }
        let info = self
            .conversion_backup(name)?
            .ok_or_else(|| refuse(format!("« {name} » n'a pas de conversion à annuler")))?;
        progress(Progress::new("Retour à l'état d'avant la conversion", None));
        revert_inner(&bundle, false)?;
        info!(vm = name, "conversion annulée");
        progress(Progress::new("Terminé", Some(1.0)));
        Ok(info)
    }

    /// Supprime la sauvegarde (l'ancien disque) : la conversion devient définitive. Renvoie la
    /// place libérée.
    pub fn discard_conversion_backup(&self, name: &str) -> Result<u64, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _lock = OpLock::acquire(&bundle, name)?;
        let info = self
            .conversion_backup(name)?
            .ok_or_else(|| refuse(format!("« {name} » n'a pas de sauvegarde de conversion")))?;
        if !info.complete {
            return Err(refuse(
                "la conversion n'est pas allée jusqu'au bout : utilisez --revert pour revenir à \
                 l'état d'avant",
            ));
        }
        let freed = info.old_disk_bytes;
        remove_any(&info.dir).map_err(|e| io_err("suppression de la sauvegarde", e))?;
        Ok(freed)
    }
}

fn disk_name(kind: BackendKind) -> &'static str {
    match kind {
        BackendKind::Qemu => "disk.qcow2",
        BackendKind::Native => "disk.raw",
    }
}

fn write_meta(dir: &Path, meta: &Meta) -> Result<(), CoreError> {
    let tmp = dir.join(format!("{META}.tmp"));
    let json = serde_json::to_vec_pretty(meta).map_err(|e| refuse(e.to_string()))?;
    fs::write(&tmp, json).map_err(|e| io_err("écriture de meta.json", e))?;
    fs::rename(&tmp, dir.join(META)).map_err(|e| io_err("écriture de meta.json", e))
}

fn read_meta(dir: &Path) -> Option<Meta> {
    serde_json::from_slice(&fs::read(dir.join(META)).ok()?).ok()
}

/// Remet l'état sauvegardé. Ordre pensé pour qu'une interruption ne détruise jamais l'unique
/// exemplaire d'un disque : l'ancien disque revient d'abord ; le disque converti n'est supprimé
/// qu'à la fin, quand l'ancien est en place. `quiet` : sans erreur si la sauvegarde est vide.
fn revert_inner(bundle: &VmBundle, quiet: bool) -> Result<(), CoreError> {
    let dir = bundle.conversion_backup_dir();
    let Some(meta) = read_meta(&dir) else {
        return if quiet {
            Ok(())
        } else {
            Err(refuse("sauvegarde de conversion illisible (meta.json)"))
        };
    };
    let old_name = disk_name(meta.from);
    let new_name = disk_name(meta.to);
    let root = bundle.root();
    // 1. L'ancien disque revient (s'il n'a pas encore quitté le bundle, il y est déjà).
    let saved_disk = dir.join(old_name);
    if saved_disk.exists() {
        fs::rename(&saved_disk, root.join(old_name))
            .map_err(|e| io_err("restitution de l'ancien disque", e))?;
    }
    if !root.join(old_name).is_file() {
        return Err(refuse(format!(
            "l'ancien disque ({old_name}) est introuvable : rien n'est supprimé, restauration \
             arrêtée"
        )));
    }
    // 2. Configuration, variables UEFI, TPM d'avant (renommages atomiques).
    if dir.join("config.json").exists() {
        fs::rename(dir.join("config.json"), bundle.config_path())
            .map_err(|e| io_err("restitution de config.json", e))?;
    }
    if dir.join("efi-vars.fd").exists() {
        fs::rename(dir.join("efi-vars.fd"), bundle.efi_vars_path())
            .map_err(|e| io_err("restitution des variables UEFI", e))?;
    }
    if dir.join("tpm").is_dir() {
        let old = root.join("tpm.avant-retour");
        remove_any(&old).map_err(|e| io_err("nettoyage", e))?;
        if bundle.tpm_dir().exists() {
            fs::rename(bundle.tpm_dir(), &old).map_err(|e| io_err("mise de côté du TPM", e))?;
        }
        fs::rename(dir.join("tpm"), bundle.tpm_dir())
            .map_err(|e| io_err("restitution de l'état du TPM", e))?;
        let _ = remove_any(&old);
    }
    // 3. Le disque converti et la sauvegarde.
    let converted = root.join(new_name);
    let _ = remove_any(&converted);
    let _ = remove_any(&partial_of(&converted));
    remove_any(&dir).map_err(|e| io_err("suppression de la sauvegarde", e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{manager, req};
    use fv_config::{BackendKind::*, UsbRule};
    use std::os::unix::fs::PermissionsExt;

    fn noop(_: Progress) {}

    /// Faux `qemu-img` : `info` décrit le fichier, `convert` le copie (échec si `FAKE_FAIL` existe
    /// à côté du script), `compare` réussit.
    fn fake_qemu_img(dir: &Path) -> PathBuf {
        let p = dir.join("qemu-img");
        let script = format!(
            r#"#!/bin/sh
here="{}"
cmd="$1"; shift
case "$cmd" in
  info)
    for a in "$@"; do f="$a"; done
    sz=$(wc -c < "$f" | tr -d ' ')
    echo "{{\"virtual-size\": $sz, \"actual-size\": $sz, \"format\": \"x\"}}"
    ;;
  convert)
    n=$#
    eval "src=\${{$((n-1))}}"; eval "dst=\${{$n}}"
    if [ -e "$here/FAKE_FAIL" ]; then echo "partial" > "$dst"; echo "disque plein" >&2; exit 1; fi
    cp "$src" "$dst"
    echo "    (100.00/100%)"
    ;;
  compare) echo "Images are identical." ;;
  *) exit 2 ;;
esac
"#,
            dir.display()
        );
        fs::write(&p, script).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn env(dir: &Path) -> ConvertEnv {
        ConvertEnv {
            qemu_img: Some(fake_qemu_img(dir)),
            preflight: false,
        }
    }

    /// VM QEMU factice avec un état reconnaissable (disque, UEFI, TPM).
    fn qemu_vm(dir: &Path, name: &str) -> (Manager, crate::testutil::FakeBackend, VmBundle) {
        let (m, fake) = manager(dir);
        let m = m.with_convert_env(env(dir));
        let mut r = req(name);
        r.backend = Some(Qemu);
        let info = m.create(r).unwrap();
        let b = VmBundle::at(&info.path);
        fake.set_state(&b, "windows-v1");
        (m, fake, b)
    }

    #[test]
    fn qemu_vers_natif_puis_retour_conserve_disque_uefi_et_tpm() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b) = qemu_vm(d.path(), "conv");
        let out = m
            .convert_backend("conv", Native, ConvertOptions::default(), &noop)
            .unwrap();
        assert_eq!((out.from, out.to), (Qemu, Native));
        let cfg = b.load().unwrap();
        assert_eq!(cfg.backend, Native);
        // Disque brut en place, ancien disque mis de côté (jamais perdu), UEFI et TPM intacts.
        assert_eq!(fs::read_to_string(b.raw_disk_path()).unwrap(), "windows-v1");
        assert!(!b.disk_path().exists());
        assert_eq!(
            fs::read_to_string(b.conversion_backup_dir().join("disk.qcow2")).unwrap(),
            "windows-v1"
        );
        assert_eq!(fs::read_to_string(b.efi_vars_path()).unwrap(), "windows-v1");
        assert_eq!(
            fs::read_to_string(b.tpm_dir().join("state")).unwrap(),
            "windows-v1"
        );
        assert!(!partial_of(&b.raw_disk_path()).exists());
        let bk = m.conversion_backup("conv").unwrap().unwrap();
        assert!(bk.complete && bk.from == Qemu && bk.to == Native);

        // Validation : l'ancien disque disparaît ; reconversion possible vers QEMU ensuite.
        let freed = m.discard_conversion_backup("conv").unwrap();
        let _ = freed;
        assert!(m.conversion_backup("conv").unwrap().is_none());
        // L'invité a écrit dans le disque brut : le retour doit le reprendre.
        fs::write(b.raw_disk_path(), "windows-v2").unwrap();
        let back = m
            .convert_backend("conv", Qemu, ConvertOptions { verify: true }, &noop)
            .unwrap();
        assert_eq!(back.to, Qemu);
        let cfg = b.load().unwrap();
        assert_eq!(cfg.backend, Qemu);
        assert!(cfg.firmware.ferrovisor, "QEMU reprend le firmware du natif");
        assert_eq!(fs::read_to_string(b.disk_path()).unwrap(), "windows-v2");
        assert!(!b.raw_disk_path().exists());
    }

    #[test]
    fn secure_boot_se_conserve_dans_les_deux_sens() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake) = manager(d.path());
        let m = m
            .with_convert_env(env(d.path()))
            .with_secure_boot_env(crate::secureboot::tests::env(d.path()));
        let mut r = req("sb");
        r.backend = Some(Qemu);
        r.secure_boot = crate::SecureBootChoice::On;
        let info = m.create(r).unwrap();
        let b = VmBundle::at(&info.path);
        let vars = fs::read(b.efi_vars_path()).unwrap();
        for to in [Native, Qemu] {
            let plan = m.convert_plan("sb", to).unwrap();
            assert!(
                !plan.warnings.iter().any(|w| w.contains("Secure Boot")),
                "{plan:?}"
            );
            m.convert_backend("sb", to, ConvertOptions::default(), &noop)
                .unwrap();
            let cfg = b.load().unwrap();
            assert_eq!(cfg.backend, to);
            assert!(cfg.firmware.ferrovisor && cfg.firmware.secure_boot);
            assert_eq!(fs::read(b.efi_vars_path()).unwrap(), vars);
            m.discard_conversion_backup("sb").unwrap();
        }
    }

    #[test]
    fn revert_remet_tout_dans_l_etat_d_avant() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b) = qemu_vm(d.path(), "rev");
        let config_avant = fs::read(b.config_path()).unwrap();
        m.convert_backend("rev", Native, ConvertOptions::default(), &noop)
            .unwrap();
        // L'invité modifie tout après la conversion.
        fs::write(b.raw_disk_path(), "apres").unwrap();
        fs::write(b.efi_vars_path(), "apres").unwrap();
        fs::write(b.tpm_dir().join("state"), "apres").unwrap();
        m.revert_conversion("rev", &noop).unwrap();
        assert_eq!(fs::read(b.config_path()).unwrap(), config_avant);
        assert_eq!(b.load().unwrap().backend, Qemu);
        assert_eq!(fs::read_to_string(b.disk_path()).unwrap(), "windows-v1");
        assert_eq!(fs::read_to_string(b.efi_vars_path()).unwrap(), "windows-v1");
        assert_eq!(
            fs::read_to_string(b.tpm_dir().join("state")).unwrap(),
            "windows-v1"
        );
        assert!(!b.raw_disk_path().exists());
        assert!(!b.conversion_backup_dir().exists());
        // Rien à annuler une seconde fois.
        assert!(m.revert_conversion("rev", &noop).is_err());
    }

    #[test]
    fn echec_de_qemu_img_ne_change_rien() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b) = qemu_vm(d.path(), "echec");
        fs::write(d.path().join("FAKE_FAIL"), "").unwrap();
        let config_avant = fs::read(b.config_path()).unwrap();
        let e = m
            .convert_backend("echec", Native, ConvertOptions::default(), &noop)
            .unwrap_err();
        assert!(e.to_string().contains("qemu-img convert a échoué"), "{e}");
        assert!(e.to_string().contains("disque plein"), "{e}");
        assert_eq!(fs::read(b.config_path()).unwrap(), config_avant);
        assert_eq!(fs::read_to_string(b.disk_path()).unwrap(), "windows-v1");
        assert!(!b.raw_disk_path().exists());
        assert!(
            !partial_of(&b.raw_disk_path()).exists(),
            "fichier temporaire nettoyé"
        );
        assert!(!b.conversion_backup_dir().exists());
    }

    #[test]
    fn refus_vm_en_marche_deja_converti_et_double_conversion() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, _b) = qemu_vm(d.path(), "run");
        m.start("run").unwrap();
        assert!(matches!(
            m.convert_backend("run", Native, ConvertOptions::default(), &noop),
            Err(CoreError::Running(_))
        ));
        m.stop("run", false).unwrap();
        // Même moteur.
        let e = m
            .convert_backend("run", Qemu, ConvertOptions::default(), &noop)
            .unwrap_err();
        assert!(e.to_string().contains("utilise déjà"), "{e}");
        // Une sauvegarde existante bloque une nouvelle conversion.
        m.convert_backend("run", Native, ConvertOptions::default(), &noop)
            .unwrap();
        let e = m
            .convert_backend("run", Qemu, ConvertOptions::default(), &noop)
            .unwrap_err();
        assert!(e.to_string().contains("sauvegarde de conversion"), "{e}");
    }

    #[test]
    fn instantanes_usb_et_linux_bloquent_la_conversion_vers_le_natif() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b) = qemu_vm(d.path(), "bloc");
        // Instantané Ferrovisor existant.
        m.take_snapshot("bloc", "s1", "", &noop).unwrap();
        let plan = m.convert_plan("bloc", Native).unwrap();
        assert!(!plan.possible());
        assert!(
            plan.blockers.iter().any(|x| x.contains("instantané")),
            "{:?}",
            plan.blockers
        );
        let snap = m.snapshots("bloc").unwrap();
        m.delete_snapshot("bloc", &snap[0].meta.id).unwrap();
        // Règle USB.
        let mut c = b.load().unwrap();
        c.usb.rules.push(UsbRule {
            vendor_id: 1,
            product_id: 2,
            name: "clé".into(),
        });
        b.save(&c).unwrap();
        let plan = m.convert_plan("bloc", Native).unwrap();
        assert!(plan.blockers.iter().any(|x| x.contains("USB")));
        // Retirée, plus de blocage ; la conversion vers QEMU d'une VM QEMU reste refusée.
        c.usb.rules.clear();
        b.save(&c).unwrap();
        assert!(m.convert_plan("bloc", Native).unwrap().possible());
        // Invité Linux.
        c.os = GuestOs::Linux;
        b.save(&c).unwrap();
        let plan = m.convert_plan("bloc", Native).unwrap();
        assert!(plan.blockers.iter().any(|x| x.contains("Linux")));
    }

    #[test]
    fn instantanes_internes_qcow2_bloquent() {
        let d = tempfile::tempdir().unwrap();
        let (m, fake, b) = qemu_vm(d.path(), "qcow");
        fake.create_tag(&b, "interne");
        let plan = m.convert_plan("qcow", Native).unwrap();
        assert!(
            plan.blockers.iter().any(|x| x.contains("qcow2")),
            "{:?}",
            plan.blockers
        );
    }

    #[test]
    fn le_nouveau_disque_n_ecrase_jamais_un_fichier_existant() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b) = qemu_vm(d.path(), "ecr");
        fs::write(b.raw_disk_path(), "precieux").unwrap();
        let e = m
            .convert_backend("ecr", Native, ConvertOptions::default(), &noop)
            .unwrap_err();
        assert!(e.to_string().contains("existe déjà"), "{e}");
        assert_eq!(fs::read_to_string(b.raw_disk_path()).unwrap(), "precieux");
        assert_eq!(fs::read_to_string(b.disk_path()).unwrap(), "windows-v1");
    }

    #[test]
    fn les_deux_moteurs_exposent_le_disque_en_nvme() {
        // Garde-fou du point le plus dangereux de la conversion : un changement de contrôleur de
        // démarrage donnerait INACCESSIBLE_BOOT_DEVICE.
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("x.fvm"));
        let cfg = VmConfig::new("x");
        let q = fv_backend::build_qemu_args(&cfg, &b, Path::new("/c"), None).join(" ");
        assert!(q.contains("nvme,drive=disk0"), "{q}");
        assert!(!q.contains("virtio-blk"), "{q}");
        fs::create_dir_all(b.root()).unwrap();
        fs::write(b.raw_disk_path(), b"x").unwrap();
        let n =
            fv_backend::native::build_vmm_args(&cfg, &b, Path::new("/c"), Path::new("/v"), None);
        assert!(n.contains(&"--nvme".to_string()), "{n:?}");
        assert!(
            !n.iter().any(|a| a.contains("virtio-blk") || a == "--disk"),
            "{n:?}"
        );
    }

    #[test]
    fn progression_de_qemu_img() {
        assert_eq!(parse_progress("\r    (12.34/100%)"), Some(12.34));
        assert_eq!(parse_progress("(1.00/100%)\r    (55.50/100%)"), Some(55.5));
        assert_eq!(parse_progress("rien"), None);
    }

    #[test]
    fn clone_d_une_vm_convertie_n_emporte_pas_la_sauvegarde() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b) = qemu_vm(d.path(), "src");
        m.convert_backend("src", Native, ConvertOptions::default(), &noop)
            .unwrap();
        assert!(b.conversion_backup_dir().exists());
        let c = m
            .clone_vm("src", "copie", crate::CloneOptions::default(), &noop)
            .unwrap();
        assert!(!VmBundle::at(&c.path).conversion_backup_dir().exists());
        assert!(VmBundle::at(&c.path).raw_disk_path().is_file());
    }
}
