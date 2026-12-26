//! Instantanés d'une VM : à froid (VM arrêtée) et à chaud (VM en marche, avec la mémoire).
//!
//! Un instantané capture **ensemble** le disque (`<id>.disk.raw`, id = étiquette),
//! les variables UEFI, l'état du TPM et `config.json` (voir docs/phase-5a.md). Les trois états
//! sont toujours restaurés ensemble : un disque restauré sans son TPM peut rendre un Windows
//! chiffré (BitLocker) inutilisable.
//!
//! `snapshots/<id>/` : `meta.json`, `efi-vars.fd`, `tpm/`, `config.json`.

use std::fs::{self, File};
use std::os::fd::AsRawFd;
use std::path::Path;

use chrono::{DateTime, Utc};
use fv_backend::{BackendError, VmState};
use fv_config::{VmBundle, VmConfig};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::fsutil::{clone_file, clone_tree, remove_any};
use crate::{CoreError, Manager, Progress, ProgressFn, StartOptions};

pub(crate) const META: &str = "meta.json";
const BACKUP_DIR: &str = ".restore-backup";
const COMMITTED: &str = "committed";
/// Posé dans `.restore-backup/` quand les médias (`cidata`, demande d'identité) ont été mis de côté.
const MEDIA_TOUCHED: &str = "media-touched";
/// Dans `.restore-backup/` : éléments qui n'existaient pas avant la restauration, un par ligne. Écrit
/// en premier : ce qui n'est ni dans la sauvegarde ni dans cette liste n'a pas encore été déplacé.
const ABSENT: &str = "absent";
const CURRENT: &str = "current";
const MAX_NAME_CHARS: usize = 100;
const MAX_DESCRIPTION_CHARS: usize = 1000;

/// Nature d'un instantané.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotKind {
    /// VM arrêtée : disque, UEFI et TPM.
    Cold,
    /// VM en marche : en plus, la mémoire et l'état des appareils (retour sans redémarrer).
    Live,
}

/// Matériel de la VM à l'instant de l'instantané : un instantané à chaud ne se recharge que
/// sur une machine aux appareils identiques.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotHardware {
    pub cpus: u32,
    pub memory_mib: u64,
    /// Un ISO d'installation était branché.
    pub install_iso: bool,
    /// Le média des outils était branché (appareil USB présent dans l'état sauvegardé).
    pub tools_media: bool,
    /// La carte son était présente (absente des instantanés d'avant son arrivée).
    #[serde(default)]
    pub audio: bool,
    #[serde(default)]
    pub mic: bool,
    #[serde(default)]
    pub usb_ports: bool,
    #[serde(default)]
    pub extra_screens: u32,
}

/// Médias et fichiers de la VM capturés avec l'instantané, hors disque, UEFI, TPM et configuration
/// (étape 16h). Absent des instantanés plus anciens : leur restauration ne touche pas à ces fichiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotMedia {
    /// Un média `cidata` (première configuration d'une VM Linux cloud) était branché : le disque
    /// de l'instantané en a encore besoin, il revient avec lui.
    #[serde(default)]
    pub cidata: bool,
    /// Une demande d'identité de clone (`clone-identity.json`) n'était pas encore appliquée.
    #[serde(default)]
    pub clone_identity: bool,
}

/// Provenance d'un instantané converti depuis un autre moteur (étape 17e). Absent des instantanés
/// pris par Ferrovisor : un `meta.json` plus ancien reste lisible tel quel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotOrigin {
    /// Origine : `qemu-qcow2` (instantané repris par la conversion d'une VM de l'ancien moteur,
    /// faite avec la version 1.0.0-alpha.1 ; lu et affiché, plus jamais écrit).
    pub from: String,
    /// L'instantané d'origine était à chaud : son état mémoire est perdu, seul le disque est
    /// gardé (retour comme après une coupure de courant).
    pub memory_lost: bool,
    pub converted_at: DateTime<Utc>,
}

impl SnapshotOrigin {
    /// Phrase pour `fvctl snapshot list` et l'interface.
    pub fn describe(&self) -> String {
        if self.memory_lost {
            "converti depuis un instantané QEMU ; état mémoire perdu (il était à chaud)".to_string()
        } else {
            "converti depuis un instantané QEMU (à froid)".to_string()
        }
    }
}

/// Métadonnées d'un instantané (`meta.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Identifiant court aléatoire (8 caractères hexadécimaux) ; aussi l'étiquette qcow2.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub created_at: DateTime<Utc>,
    pub kind: SnapshotKind,
    /// Instantané dont l'état courant dérivait quand celui-ci a été pris.
    #[serde(default)]
    pub parent: Option<String>,
    /// Étiquette de l'instantané du disque.
    pub disk_snapshot: String,
    /// La mémoire est incluse (`kind == Live`).
    pub vm_state: bool,
    pub ferrovisor_version: String,
    #[serde(default)]
    pub hardware: Option<SnapshotHardware>,
    /// Médias capturés (voir [`SnapshotMedia`]) ; `None` : instantané d'avant l'étape 16h.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<SnapshotMedia>,
    /// Instantané converti depuis un autre moteur (étape 17e) ; `None` : pris par Ferrovisor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converted_from: Option<SnapshotOrigin>,
    /// Disque copié sans arrêter la VM (3D active) : le système démarrera comme après une coupure
    /// de courant.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub while_running: bool,
    /// Pris sans demander ; effacé quand il y en a trop.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
}

/// Un instantané tel que présenté à l'utilisateur.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SnapshotEntry {
    #[serde(flatten)]
    pub meta: Snapshot,
    /// Taille de la mémoire enregistrée (0 à froid).
    pub vm_state_bytes: u64,
    /// L'instantané interne existe encore dans le disque (faux = bundle abîmé).
    pub disk_present: bool,
    /// État courant de la VM : c'est le dernier instantané pris ou restauré.
    pub current: bool,
}

/// Options de restauration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestoreOptions {
    /// Restaure aussi `config.json` (mémoire, vCPU, etc.) ; le nom et l'identité sont gardés.
    pub restore_config: bool,
    /// VM arrêtée + instantané à chaud : démarre la VM et recharge la mémoire (sinon : retour
    /// du disque seulement, l'invité démarre à froid comme après une coupure de courant).
    pub resume_memory: bool,
}

impl Default for RestoreOptions {
    fn default() -> Self {
        Self {
            restore_config: false,
            resume_memory: true,
        }
    }
}

/// Résultat d'une restauration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    pub snapshot: Snapshot,
    /// La mémoire a été rechargée : la VM tourne dans l'état exact de l'instantané.
    pub resumed_memory: bool,
    /// Restauration réussie, mais avec une réserve à montrer (ex. mémoire non rechargée).
    pub warning: Option<String>,
}

/// Étapes de la transaction de restauration à froid (pour les tests d'échec).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestoreStep {
    Backup,
    Efi,
    Tpm,
    Media,
    Config,
    Disk,
}

// ---------------------------------------------------------------------------------------------
// Verrou, nommage, lecture des métadonnées
// ---------------------------------------------------------------------------------------------

/// Verrou d'opération par VM (flock sur `snapshots/.lock`) : un seul instantané, restauration
/// ou clone à la fois, y compris entre l'app et `fvctl`. Relâché à la fermeture du fichier.
pub(crate) struct OpLock {
    _file: File,
}

impl OpLock {
    /// Refusé sur une VM suspendue : sa mémoire décrit le disque tel qu'il est.
    pub(crate) fn acquire(bundle: &VmBundle, name: &str) -> Result<Self, CoreError> {
        let lock = Self::acquire_suspended(bundle, name)?;
        if crate::suspend::suspended_id(bundle).is_some() {
            return Err(CoreError::Suspend(format!(
                "« {name} » est suspendue : reprenez-la, ou abandonnez son état suspendu, avant \
                 cette opération"
            )));
        }
        Ok(lock)
    }

    /// Verrou seul, pour la reprise d'une VM suspendue et ce qui ne touche pas à son disque.
    pub(crate) fn acquire_suspended(bundle: &VmBundle, name: &str) -> Result<Self, CoreError> {
        let dir = bundle.snapshots_dir();
        fs::create_dir_all(&dir)
            .map_err(|e| io_err(format!("création de {}", dir.display()), e))?;
        let path = dir.join(".lock");
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| io_err(format!("ouverture de {}", path.display()), e))?;
        // Un processus fils lancé au même instant par un autre fil (fork avant exec) peut garder
        // quelques millisecondes une copie d'un descripteur déjà fermé, donc le verrou : on réessaie
        // brièvement avant de déclarer l'opération « en cours ».
        let mut rc = -1;
        for essai in 0..8 {
            // SAFETY: descripteur valide pour la durée de l'appel ; flock n'a pas d'autre effet.
            rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EWOULDBLOCK)
            {
                break;
            }
            if essai < 7 {
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        }
        if rc != 0 {
            let e = std::io::Error::last_os_error();
            return Err(if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
                CoreError::Busy(name.to_string())
            } else {
                io_err("verrou des instantanés".into(), e)
            });
        }
        Ok(Self { _file: file })
    }
}

fn io_err(context: String, source: std::io::Error) -> CoreError {
    CoreError::Io { context, source }
}

fn validate_snapshot_name(name: &str) -> Result<String, CoreError> {
    let n = name.trim();
    if n.is_empty() {
        return Err(CoreError::InvalidSnapshotName("le nom est vide".into()));
    }
    if n.chars().count() > MAX_NAME_CHARS {
        return Err(CoreError::InvalidSnapshotName(format!(
            "plus de {MAX_NAME_CHARS} caractères"
        )));
    }
    if n.chars().any(char::is_control) {
        return Err(CoreError::InvalidSnapshotName(
            "caractères de contrôle interdits".into(),
        ));
    }
    Ok(n.to_string())
}

fn new_id(bundle: &VmBundle) -> String {
    loop {
        let id: String = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        if !bundle.snapshot_dir(&id).exists()
            && !bundle
                .snapshots_dir()
                .join(format!("{id}.partial"))
                .exists()
        {
            return id;
        }
    }
}

pub(crate) fn read_current(bundle: &VmBundle) -> Option<String> {
    let s = fs::read_to_string(bundle.snapshots_dir().join(CURRENT)).ok()?;
    Some(s.trim().to_string()).filter(|s| !s.is_empty())
}

pub(crate) fn write_current(bundle: &VmBundle, id: Option<&str>) {
    let path = bundle.snapshots_dir().join(CURRENT);
    let r = match id {
        Some(id) => fs::write(&path, id),
        None => remove_any(&path),
    };
    if let Err(e) = r {
        warn!(%e, "instantané courant non enregistré");
    }
}

pub(crate) fn write_meta(dir: &Path, meta: &Snapshot) -> Result<(), CoreError> {
    let path = dir.join(META);
    let json = serde_json::to_vec_pretty(meta).map_err(|e| {
        io_err(
            format!("sérialisation de {}", path.display()),
            std::io::Error::other(e),
        )
    })?;
    let tmp = dir.join("meta.json.tmp");
    fs::write(&tmp, json).map_err(|e| io_err(format!("écriture de {}", tmp.display()), e))?;
    fs::rename(&tmp, &path).map_err(|e| io_err(format!("écriture de {}", path.display()), e))
}

/// Lit les instantanés du bundle, du plus ancien au plus récent. Les dossiers temporaires
/// (`*.partial`, `.restore-backup`) et les métadonnées illisibles sont ignorés.
pub(crate) fn read_metas(bundle: &VmBundle) -> Vec<Snapshot> {
    let Ok(entries) = fs::read_dir(bundle.snapshots_dir()) else {
        return Vec::new();
    };
    let mut v: Vec<Snapshot> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            !n.starts_with('.') && !n.ends_with(".partial")
        })
        .filter_map(|e| {
            let p = e.path().join(META);
            match fs::read(&p)
                .map_err(|e| e.to_string())
                .and_then(|d| serde_json::from_slice::<Snapshot>(&d).map_err(|e| e.to_string()))
            {
                // L'identifiant désigne le dossier que la suppression efface : il doit être celui
                // du dossier lu, jamais un chemin écrit dans les métadonnées.
                Ok(m) if e.file_name() == m.id.as_str() => Some(m),
                Ok(m) => {
                    warn!(path = %p.display(), id = ?m.id, "instantané ignoré : identifiant différent du dossier");
                    None
                }
                Err(err) => {
                    warn!(path = %p.display(), %err, "instantané ignoré");
                    None
                }
            }
        })
        .collect();
    v.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
    v
}

pub(crate) fn find<'a>(metas: &'a [Snapshot], key: &str) -> Result<&'a Snapshot, CoreError> {
    metas
        .iter()
        .find(|m| m.id == key)
        .or_else(|| metas.iter().find(|m| m.name == key))
        .ok_or_else(|| CoreError::SnapshotNotFound(key.to_string()))
}

/// Dossiers virtio-fs branchés pendant un instantané à chaud (vide : aucun).
const SHARES_FILE: &str = "virtiofs";

fn hardware_of(config: &VmConfig, tools_attached: bool) -> SnapshotHardware {
    SnapshotHardware {
        cpus: config.cpus,
        memory_mib: config.memory_mib,
        install_iso: config.install_iso.is_some(),
        tools_media: tools_attached,
        audio: config.audio,
        mic: config.audio && config.mic,
        usb_ports: config.usb_ports,
        extra_screens: config.extra_screens,
    }
}

/// Le matériel actuel permet-il de recharger la mémoire de l'instantané ?
fn hardware_mismatch(snap: &Snapshot, config: &VmConfig) -> Option<String> {
    let hw = snap.hardware.as_ref()?;
    let mut diffs = Vec::new();
    if hw.cpus != config.cpus {
        diffs.push(format!("vCPU : {} → {}", hw.cpus, config.cpus));
    }
    if hw.memory_mib != config.memory_mib {
        diffs.push(format!(
            "mémoire : {} → {} Mio",
            hw.memory_mib, config.memory_mib
        ));
    }
    if hw.install_iso != config.install_iso.is_some() {
        diffs.push("ISO d'installation branché ou retiré".into());
    }
    // Les autres périphériques reviennent avec la mémoire, mais jamais un micro que l'utilisateur a coupé depuis.
    if hw.mic && !(config.audio && config.mic) {
        diffs.push("micro coupé depuis : réactivez-le pour reprendre cette séance".into());
    }
    (!diffs.is_empty()).then(|| {
        format!(
            "le matériel de la VM a changé depuis l'instantané ({})",
            diffs.join(", ")
        )
    })
}

/// Copie l'état persistant hors disque (UEFI, TPM, configuration) dans `dir`.
fn copy_state_files(bundle: &VmBundle, dir: &Path) -> Result<(), CoreError> {
    fs::create_dir_all(dir).map_err(|e| io_err(format!("création de {}", dir.display()), e))?;
    let efi = bundle.efi_vars_path();
    if efi.exists() {
        clone_file(&efi, &dir.join("efi-vars.fd"))
            .map_err(|e| io_err(format!("copie de {}", efi.display()), e))?;
    }
    let tpm = bundle.tpm_dir();
    let dst_tpm = dir.join("tpm");
    if tpm.is_dir() {
        clone_tree(&tpm, &dst_tpm).map_err(|e| io_err(format!("copie de {}", tpm.display()), e))?;
    } else {
        fs::create_dir(&dst_tpm)
            .map_err(|e| io_err(format!("création de {}", dst_tpm.display()), e))?;
    }
    fs::copy(bundle.config_path(), dir.join("config.json"))
        .map_err(|e| io_err("copie de config.json".into(), e))?;
    // Médias de première configuration d'une VM Linux (étape 16h) : le disque d'un instantané
    // pris avant la fin du premier démarrage a encore besoin de son média `cidata` (sinon
    // cloud-init ne trouverait plus de source de données et le compte ne serait jamais créé), et
    // celui d'un clone d'une demande d'identité pas encore appliquée.
    for (src, name) in MEDIA_FILES.map(|(f, n)| (f(bundle), n)) {
        if src.is_file() {
            clone_file(&src, &dir.join(name))
                .map_err(|e| io_err(format!("copie de {}", src.display()), e))?;
        }
    }
    Ok(())
}

/// Fichiers de média capturés par les instantanés : (chemin dans le bundle, nom dans l'instantané).
type MediaFile = (fn(&VmBundle) -> std::path::PathBuf, &'static str);
const MEDIA_FILES: [MediaFile; 2] = [
    (VmBundle::cidata_iso, "cidata.iso"),
    (VmBundle::clone_identity_request, "clone-identity.json"),
];

/// Ce que le dossier `dir` d'un instantané contient comme médias.
fn media_of(dir: &Path) -> SnapshotMedia {
    SnapshotMedia {
        cidata: dir.join("cidata.iso").is_file(),
        clone_identity: dir.join("clone-identity.json").is_file(),
    }
}

/// Une installation automatique d'une VM Linux est-elle en cours ? Son média de réponses
/// (`answers.iso`, qui contient le hachage du mot de passe et qui est effacé à la fin) ne peut pas
/// entrer dans un instantané : un retour en arrière ne pourrait plus la poursuivre.
pub(crate) fn unattended_install_running(config: &VmConfig) -> bool {
    config.is_linux() && config.unattended && config.install_iso.is_some()
}

// ---------------------------------------------------------------------------------------------
// Transaction de restauration (VM arrêtée)
// ---------------------------------------------------------------------------------------------

/// Remet un élément mis de côté. Peut être rejoué après une interruption, à n'importe quel moment.
fn move_back(backup: &Path, name: &str, to: &Path, absent: &str) -> std::io::Result<()> {
    let from = backup.join(name);
    if from.exists() {
        remove_any(to)?;
        fs::rename(from, to)
    } else if absent.lines().any(|l| l == name) {
        remove_any(to)
    } else {
        // L'original n'avait pas encore été déplacé (ou l'a déjà été en retour) : il est en place.
        Ok(())
    }
}

/// Remet l'état d'origine à partir de la sauvegarde `backup` (disque, EFI, TPM, configuration).
fn rollback(bundle: &VmBundle, backup: &Path) -> Result<(), CoreError> {
    let mut first_err = None;
    let mut keep = |r: std::io::Result<()>, what: &str| {
        if let Err(e) = r {
            warn!(%e, what, "retour arrière incomplet");
            first_err.get_or_insert(io_err(format!("retour arrière ({what})"), e));
        }
    };
    let absent = fs::read_to_string(backup.join(ABSENT)).unwrap_or_default();
    let back = |name: &str, to: &Path| move_back(backup, name, to, &absent);
    keep(back(DISK_BACKUP, &active_disk_path(bundle)), "disque");
    keep(
        back("efi-vars.fd", &bundle.efi_vars_path()),
        "variables UEFI",
    );
    keep(back("tpm", &bundle.tpm_dir()), "TPM");
    if backup.join(MEDIA_TOUCHED).exists() {
        for (path, name) in MEDIA_FILES.map(|(f, n)| (f(bundle), n)) {
            keep(back(name, &path), name);
        }
    }
    keep(back("config.json", &bundle.config_path()), "configuration");
    match first_err {
        None => {
            let _ = fs::remove_dir_all(backup);
            Ok(())
        }
        Some(e) => Err(CoreError::Unstable(format!(
            "{e} : la sauvegarde de l'état d'origine est conservée dans {}",
            backup.display()
        ))),
    }
}

/// Termine une restauration interrompue (arrêt brutal pendant la transaction) et nettoie les
/// dossiers temporaires d'un instantané interrompu. À appeler VM arrêtée, verrou tenu.
pub(crate) fn recover_interrupted(bundle: &VmBundle) -> Result<(), CoreError> {
    let backup = bundle.snapshots_dir().join(BACKUP_DIR);
    if backup.exists() {
        if backup.join(COMMITTED).exists() {
            // Le disque était déjà restauré : on garde le nouvel état.
            let _ = fs::remove_dir_all(&backup);
        } else {
            warn!("restauration interrompue : retour à l'état d'origine");
            rollback(bundle, &backup)?;
        }
    }
    crate::suspend::recover_session_config(bundle);
    if let Ok(entries) = fs::read_dir(bundle.snapshots_dir()) {
        for e in entries.flatten() {
            if e.file_name().to_string_lossy().ends_with(".partial") {
                let _ = remove_any(&e.path());
            }
        }
    }
    Ok(())
}

/// Restauration à froid transactionnelle : l'état actuel (UEFI, TPM, config) est mis de côté
/// dans `snapshots/.restore-backup/` ; le disque est restauré en **dernier** ; tout échec
/// remet l'état d'origine. `hook` est appelé avant chaque étape (tests d'échec simulé).
#[cfg(test)]
pub(crate) fn restore_cold_with(
    manager: &Manager,
    bundle: &VmBundle,
    meta: &Snapshot,
    restore_config: bool,
    hook: &dyn Fn(RestoreStep) -> Result<(), CoreError>,
) -> Result<(), CoreError> {
    restore_cold_inner(manager, bundle, meta, restore_config, hook, false)
}

/// Disque que la VM utilise : le disque brut du moteur natif, ou le qcow2 d'une VM de l'ancien
/// moteur (une restauration interrompue d'une telle VM doit encore pouvoir être annulée).
pub(crate) fn active_disk_path(bundle: &VmBundle) -> std::path::PathBuf {
    let native = bundle
        .load()
        .is_ok_and(|c| c.backend == fv_config::BackendKind::Native);
    if native {
        bundle.raw_disk_path()
    } else {
        bundle.disk_path()
    }
}

/// Fichier de sauvegarde du disque dans `.restore-backup/` (restauration avec la mémoire).
const DISK_BACKUP: &str = "disk.qcow2";

/// Cœur de [`restore_cold_with`]. `keep_backup` : la restauration sera suivie du rechargement de
/// la mémoire, qui peut échouer ; le disque d'origine est alors cloné (APFS : instantané et sans
/// place) dans `.restore-backup/` qui est **conservé** après succès, pour un retour arrière
/// complet par [`undo_kept_restore`] ; l'appelant le supprime une fois la mémoire rechargée.
pub(crate) fn restore_cold_inner(
    manager: &Manager,
    bundle: &VmBundle,
    meta: &Snapshot,
    restore_config: bool,
    hook: &dyn Fn(RestoreStep) -> Result<(), CoreError>,
    keep_backup: bool,
) -> Result<(), CoreError> {
    let dir = bundle.snapshot_dir(&meta.id);
    let snap_efi = dir.join("efi-vars.fd");
    let snap_tpm = dir.join("tpm");
    for (p, what) in [
        (&snap_efi, "variables UEFI"),
        (&snap_tpm, "état du TPM"),
        (&dir.join("config.json"), "configuration"),
    ] {
        if !p.exists() {
            return Err(CoreError::Snapshot(format!(
                "l'instantané « {} » est incomplet ({what} manquant) : rien n'a été modifié",
                meta.name
            )));
        }
    }
    let _edit = bundle.edit_lock()?;
    let new_config = if restore_config {
        let mut c = VmBundle::at(&dir).load()?;
        let cur = bundle.load()?;
        c.id = cur.id;
        c.name = cur.name;
        c.created_at = cur.created_at;
        c.template = cur.template;
        c.auto_snapshots = cur.auto_snapshots;
        Some(c)
    } else {
        // Le firmware est lié aux variables UEFI restaurées (format, clés) : il revient toujours
        // avec elles, même sans restauration de la configuration.
        let snap = VmBundle::at(&dir).load()?;
        let mut cur = bundle.load()?;
        // La taille du disque revient avec lui (il a pu être agrandi depuis).
        (cur.firmware != snap.firmware || cur.disk_gib != snap.disk_gib).then(|| {
            cur.firmware = snap.firmware;
            cur.disk_gib = snap.disk_gib;
            cur
        })
    };

    hook(RestoreStep::Backup)?;
    let backup = bundle.snapshots_dir().join(BACKUP_DIR);
    fs::create_dir(&backup).map_err(|e| io_err(format!("création de {}", backup.display()), e))?;
    let disk = active_disk_path(bundle);
    let saved = (|| -> std::io::Result<()> {
        // D'abord ce qui n'existe pas, puis les copies (faites sous un autre nom) : interrompue ici, la
        // sauvegarde ne fait jamais prendre un fichier incomplet pour l'original.
        let mut absent = String::new();
        let mut note = |p: &Path, name: &str| {
            if !p.exists() {
                absent.push_str(name);
                absent.push('\n');
            }
        };
        note(&bundle.efi_vars_path(), "efi-vars.fd");
        note(&bundle.tpm_dir(), "tpm");
        if meta.media.is_some() {
            for (f, name) in MEDIA_FILES {
                note(&f(bundle), name);
            }
        }
        fs::write(backup.join(ABSENT), absent)?;
        let aside = |src: &Path, name: &str| -> std::io::Result<()> {
            let tmp = backup.join(format!("{name}.partial"));
            clone_file(src, &tmp)?;
            fs::rename(&tmp, backup.join(name))
        };
        aside(&bundle.config_path(), "config.json")?;
        if disk.is_file() {
            aside(&disk, DISK_BACKUP)?;
        }
        if bundle.efi_vars_path().exists() {
            fs::rename(bundle.efi_vars_path(), backup.join("efi-vars.fd"))?;
        }
        if bundle.tpm_dir().exists() {
            fs::rename(bundle.tpm_dir(), backup.join("tpm"))?;
        }
        // Médias (instantané récent) : mis de côté, puis remplacés par ceux de l'instantané.
        if meta.media.is_some() {
            fs::write(backup.join(MEDIA_TOUCHED), "")?;
            for (path, name) in MEDIA_FILES.map(|(f, n)| (f(bundle), n)) {
                if path.exists() {
                    fs::rename(&path, backup.join(name))?;
                }
            }
        }
        Ok(())
    })();
    if let Err(e) = saved {
        rollback(bundle, &backup)?;
        return Err(io_err("sauvegarde de l'état actuel".into(), e));
    }

    let result = (|| -> Result<(), CoreError> {
        hook(RestoreStep::Efi)?;
        clone_file(&snap_efi, &bundle.efi_vars_path())
            .map_err(|e| io_err("restauration des variables UEFI".into(), e))?;
        hook(RestoreStep::Tpm)?;
        clone_tree(&snap_tpm, &bundle.tpm_dir())
            .map_err(|e| io_err("restauration de l'état du TPM".into(), e))?;
        hook(RestoreStep::Media)?;
        if meta.media.is_some() {
            for (path, name) in MEDIA_FILES.map(|(f, n)| (f(bundle), n)) {
                let snap = dir.join(name);
                if snap.is_file() {
                    clone_file(&snap, &path)
                        .map_err(|e| io_err(format!("restauration de {name}"), e))?;
                }
            }
        }
        hook(RestoreStep::Config)?;
        if let Some(c) = &new_config {
            bundle.save(c)?;
        }
        // Dernière étape faillible : si elle réussit, le reste ne peut plus échouer.
        hook(RestoreStep::Disk)?;
        manager
            .backend
            .apply_disk_snapshot(bundle, &meta.disk_snapshot)?;
        Ok(())
    })();
    match result {
        Ok(()) => {
            let _ = fs::write(backup.join(COMMITTED), "");
            // Le disque restauré refera sa première configuration si le média est revenu : la preuve que
            // l'invité l'avait terminée ne vaut plus.
            if meta.media.is_some() && dir.join("cidata.iso").is_file() {
                let _ = fs::remove_file(bundle.provisioned_marker());
            }
            if !keep_backup {
                let _ = fs::remove_dir_all(&backup);
            }
            Ok(())
        }
        Err(e) => {
            // Le disque d'origine n'a pas été touché : seul le disque sauvegardé est inutile.
            let _ = fs::remove_file(backup.join(DISK_BACKUP));
            rollback(bundle, &backup)?;
            Err(e)
        }
    }
}

/// Défait une restauration terminée dont la sauvegarde a été conservée (`keep_backup`) : remet le
/// disque, l'UEFI, le TPM et la configuration d'origine. VM arrêtée, verrou tenu.
fn undo_kept_restore(bundle: &VmBundle) -> Result<(), CoreError> {
    let backup = bundle.snapshots_dir().join(BACKUP_DIR);
    // D'abord : interrompu ensuite, le retour reprendra au lieu d'être pris pour une réussite.
    remove_any(&backup.join(COMMITTED)).map_err(|e| io_err("retour arrière".into(), e))?;
    rollback(bundle, &backup)
}

// ---------------------------------------------------------------------------------------------
// API du gestionnaire
// ---------------------------------------------------------------------------------------------

/// Reprend la VM à la sortie, même en cas d'erreur, si c'est nous qui l'avons mise en pause.
struct PauseGuard<'a> {
    manager: &'a Manager,
    bundle: &'a VmBundle,
    paused_by_us: bool,
}

impl PauseGuard<'_> {
    fn resume(&mut self) {
        if std::mem::take(&mut self.paused_by_us) {
            if let Err(e) = self.manager.backend.vm_resume(self.bundle) {
                warn!(%e, "reprise de la VM impossible");
            }
        }
    }
}

impl Drop for PauseGuard<'_> {
    fn drop(&mut self) {
        self.resume();
    }
}

impl Manager {
    /// Instantanés d'une VM, du plus ancien au plus récent.
    pub fn snapshots(&self, name: &str) -> Result<Vec<crate::SnapshotEntry>, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let mut metas = read_metas(&bundle);
        if let Some(id) = crate::suspend::suspended_id(&bundle) {
            metas.retain(|m| m.id != id);
        }
        let current = read_current(&bundle);
        let disk = self.backend.list_disk_snapshots(&bundle);
        if let Err(e) = &disk {
            warn!(%e, "liste des instantanés du disque indisponible");
        }
        Ok(metas
            .into_iter()
            .map(|meta| {
                let found = disk
                    .as_ref()
                    .ok()
                    .map(|l| l.iter().find(|s| s.tag == meta.disk_snapshot));
                crate::SnapshotEntry {
                    // Liste du disque indisponible : on ne prétend pas qu'il manque.
                    disk_present: found.map_or(true, |f| f.is_some()),
                    vm_state_bytes: found.flatten().map_or(0, |s| s.vm_state_size),
                    current: current.as_deref() == Some(meta.id.as_str()),
                    meta,
                }
            })
            .collect())
    }

    /// Prend un instantané : à froid si la VM est arrêtée, à chaud (avec la mémoire) si elle
    /// tourne. [`CoreError::LiveUnsupported`] si un appareil empêche le chaud : voir
    /// [`Manager::take_snapshot_after_shutdown`].
    pub fn take_snapshot(
        &self,
        name: &str,
        snap_name: &str,
        description: &str,
        progress: ProgressFn<'_>,
    ) -> Result<Snapshot, CoreError> {
        self.take_snapshot_with(name, snap_name, description, false, progress)
    }

    /// `disk_only` : sur une VM en marche, le disque seul (sans la mémoire).
    fn take_snapshot_with(
        &self,
        name: &str,
        snap_name: &str,
        description: &str,
        disk_only: bool,
        progress: ProgressFn<'_>,
    ) -> Result<Snapshot, CoreError> {
        let bundle = self.existing_bundle(name)?;
        self.refuse_legacy(&bundle)?;
        let snap_name = validate_snapshot_name(snap_name)?;
        if description.chars().count() > MAX_DESCRIPTION_CHARS {
            return Err(CoreError::Snapshot(format!(
                "description trop longue (plus de {MAX_DESCRIPTION_CHARS} caractères)"
            )));
        }
        let _lock = OpLock::acquire(&bundle, name)?;
        if read_metas(&bundle).iter().any(|m| m.name == snap_name) {
            return Err(CoreError::SnapshotExists(snap_name));
        }
        let config = bundle.load()?;
        if unattended_install_running(&config) {
            return Err(CoreError::Snapshot(
                "l'installation automatique de Linux est en cours : attendez qu'elle soit \
                 terminée (ou annulez-la) avant de prendre un instantané"
                    .into(),
            ));
        }
        let meta = match self.backend.status(&bundle) {
            VmState::Stopped => {
                self.take_cold(&bundle, &config, &snap_name, description, progress)?
            }
            VmState::Running if disk_only => {
                self.take_running_disk(&bundle, &config, &snap_name, description, progress)?
            }
            VmState::Running => {
                self.take_live(&bundle, &config, &snap_name, description, progress)?
            }
            other => {
                return Err(CoreError::Snapshot(format!(
                    "la VM est dans l'état « {other} » : réessayez dans un instant"
                )))
            }
        };
        write_current(&bundle, Some(&meta.id));
        info!(vm = name, id = %meta.id, kind = ?meta.kind, "instantané pris");
        progress(Progress::new("Terminé", Some(1.0)));
        Ok(meta)
    }

    #[allow(clippy::too_many_arguments)]
    fn new_meta(
        &self,
        bundle: &VmBundle,
        id: String,
        name: &str,
        description: &str,
        kind: SnapshotKind,
        hardware: SnapshotHardware,
        media: SnapshotMedia,
    ) -> Snapshot {
        Snapshot {
            disk_snapshot: id.clone(),
            id,
            name: name.to_string(),
            description: description.trim().to_string(),
            created_at: Utc::now(),
            kind,
            parent: read_current(bundle).filter(|p| bundle.snapshot_dir(p).exists()),
            vm_state: kind == SnapshotKind::Live,
            ferrovisor_version: env!("CARGO_PKG_VERSION").to_string(),
            hardware: Some(hardware),
            media: Some(media),
            converted_from: None,
            while_running: false,
            auto: false,
        }
    }

    /// Instantané du disque seul, VM en marche : pour les VM dont la mémoire ne se sauvegarde pas
    /// (3D active). L'invité écrit d'abord ce qu'il garde en mémoire, puis la VM est figée le temps
    /// de copier le disque, l'UEFI et le TPM. Au retour, le système démarre comme après une coupure
    /// de courant : ce qui n'était pas enregistré dans les programmes n'y est pas.
    pub fn take_snapshot_disk_only(
        &self,
        name: &str,
        snap_name: &str,
        description: &str,
        progress: ProgressFn<'_>,
    ) -> Result<Snapshot, CoreError> {
        self.take_snapshot_with(name, snap_name, description, true, progress)
    }

    fn take_running_disk(
        &self,
        bundle: &VmBundle,
        config: &VmConfig,
        name: &str,
        description: &str,
        progress: ProgressFn<'_>,
    ) -> Result<Snapshot, CoreError> {
        let state = self.backend.vm_run_state(bundle)?;
        if !matches!(state.status.as_str(), "running" | "paused") {
            return Err(CoreError::Snapshot(format!(
                "la VM n'est pas dans un état permettant l'instantané (« {} »)",
                state.status
            )));
        }
        let id = new_id(bundle);
        let tmp = bundle.snapshots_dir().join(format!("{id}.partial"));
        if state.running {
            progress(Progress::new(
                "Écriture des données en attente dans la VM",
                None,
            ));
            self.flush_guest_disk(bundle, config);
        }
        progress(Progress::new("Mise en pause de la VM", None));
        let mut guard = PauseGuard {
            manager: self,
            bundle,
            paused_by_us: state.running,
        };
        if state.running {
            self.backend.vm_pause(bundle)?;
        }
        let copied = copy_state_files(bundle, &tmp)
            .and_then(|()| Ok(self.backend.create_disk_snapshot_paused(bundle, &id)?));
        guard.resume();
        if let Err(e) = copied {
            let _ = remove_any(&tmp);
            return Err(e);
        }
        let mut meta = self.new_meta(
            bundle,
            id,
            name,
            description,
            SnapshotKind::Cold,
            hardware_of(config, config.tools_media),
            media_of(&tmp),
        );
        meta.while_running = true;
        self.finish_snapshot_dir(bundle, &tmp, &meta)?;
        Ok(meta)
    }

    /// Demande au système invité d'écrire sur le disque ce qu'il garde en mémoire. Au mieux : sans
    /// agent, la copie reste valable, mais les dernières secondes de travail peuvent y manquer.
    fn flush_guest_disk(&self, bundle: &VmBundle, config: &VmConfig) {
        if !bundle.agent_socket().exists() {
            return;
        }
        let link = crate::agent::AgentLink::connect(bundle, |_| {});
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while link.agent_info().is_none() && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let command = if config.is_linux() {
            "sync"
        } else {
            // Pas PowerShell (`Write-VolumeCache`) : 40 à 45 s juste après le démarrage de Windows, donc
            // au-delà du délai ; `fsutil` fait la même écriture en 3,5 s au même moment.
            "fsutil volume flush %SystemDrive%"
        };
        match link.exec_sync(command, std::time::Duration::from_secs(30)) {
            Ok(out) if out.trim().is_empty() => {}
            Ok(out) => warn!(sortie = out.trim(), "écriture des données de l'invité"),
            Err(e) => warn!(%e, "écriture des données de l'invité non faite"),
        }
        link.close();
    }

    /// Instantané à froid : copie UEFI/TPM/config, puis instantané du disque, puis métadonnées.
    fn take_cold(
        &self,
        bundle: &VmBundle,
        config: &VmConfig,
        name: &str,
        description: &str,
        progress: ProgressFn<'_>,
    ) -> Result<Snapshot, CoreError> {
        recover_interrupted(bundle)?;
        let id = new_id(bundle);
        let tmp = bundle.snapshots_dir().join(format!("{id}.partial"));
        progress(Progress::new("Copie des variables UEFI et du TPM", None));
        if let Err(e) = copy_state_files(bundle, &tmp) {
            let _ = remove_any(&tmp);
            return Err(e);
        }
        progress(Progress::new("Instantané du disque", None));
        if let Err(e) = self.backend.create_disk_snapshot(bundle, &id) {
            let _ = remove_any(&tmp);
            return Err(e.into());
        }
        let meta = self.new_meta(
            bundle,
            id,
            name,
            description,
            SnapshotKind::Cold,
            hardware_of(config, config.tools_media),
            media_of(&tmp),
        );
        self.finish_snapshot_dir(bundle, &tmp, &meta)?;
        Ok(meta)
    }

    /// Écrit les métadonnées et publie le dossier ; sinon supprime aussi l'instantané du disque.
    fn finish_snapshot_dir(
        &self,
        bundle: &VmBundle,
        tmp: &Path,
        meta: &Snapshot,
    ) -> Result<(), CoreError> {
        let r = write_meta(tmp, meta).and_then(|()| {
            fs::rename(tmp, bundle.snapshot_dir(&meta.id))
                .map_err(|e| io_err("publication de l'instantané".into(), e))
        });
        if let Err(e) = r {
            let _ = remove_any(tmp);
            self.drop_disk_snapshot(bundle, &meta.disk_snapshot);
            return Err(e);
        }
        Ok(())
    }

    /// Supprime l'instantané interne du disque, à froid ou à chaud selon l'état de la VM.
    pub(crate) fn drop_disk_snapshot(&self, bundle: &VmBundle, tag: &str) {
        let r = if self.backend.status(bundle) == VmState::Stopped {
            self.backend.delete_disk_snapshot(bundle, tag)
        } else {
            self.backend.live_snapshot_delete(bundle, tag)
        };
        if let Err(e) = r {
            warn!(%e, tag, "instantané du disque non supprimé");
        }
    }

    /// Instantané à chaud : pause, copie UEFI/TPM/config, `snapshot-save`, reprise.
    pub(crate) fn take_live(
        &self,
        bundle: &VmBundle,
        config: &VmConfig,
        name: &str,
        description: &str,
        progress: ProgressFn<'_>,
    ) -> Result<Snapshot, CoreError> {
        if let Err(why) = self.backend.live_snapshot_support(bundle) {
            return Err(CoreError::LiveUnsupported(format!(
                "l'instantané avec la mémoire est impossible sur cette VM : {why}. \
                 Arrêtez la VM puis prenez un instantané à froid"
            )));
        }
        let state = self.backend.vm_run_state(bundle)?;
        if !matches!(state.status.as_str(), "running" | "paused") {
            return Err(CoreError::Snapshot(format!(
                "la VM n'est pas dans un état permettant l'instantané (« {} »)",
                state.status
            )));
        }
        let tools_attached = self.backend.tools_media_attached(bundle)?;
        let id = new_id(bundle);
        let tmp = bundle.snapshots_dir().join(format!("{id}.partial"));
        progress(Progress::new("Mise en pause de la VM", None));
        let mut guard = PauseGuard {
            manager: self,
            bundle,
            paused_by_us: state.running,
        };
        if state.running {
            self.backend.vm_pause(bundle)?;
        }
        // Les copies se font VM en pause : UEFI et TPM sont cohérents avec la mémoire.
        progress(Progress::new("Copie des variables UEFI et du TPM", None));
        if let Err(e) = copy_state_files(bundle, &tmp) {
            let _ = remove_any(&tmp);
            return Err(e);
        }
        // Le matériel décrit par la mémoire est celui du démarrage, pas les réglages modifiés
        // depuis ; de même pour les dossiers virtio-fs réellement branchés.
        let session = fs::read_to_string(bundle.session_config())
            .ok()
            .and_then(|t| serde_json::from_str::<VmConfig>(&t).ok());
        let config = session.as_ref().unwrap_or(config);
        let shares = fs::read(bundle.virtiofs_active_marker()).unwrap_or_default();
        if let Err(e) = fs::write(tmp.join(SHARES_FILE), shares) {
            let _ = remove_any(&tmp);
            return Err(io_err("enregistrement des dossiers partagés".into(), e));
        }
        let saved = self.backend.live_snapshot_save(bundle, &id, progress);
        guard.resume();
        match saved {
            Ok(_) => {}
            Err(e) => {
                let _ = remove_any(&tmp);
                return Err(match e {
                    BackendError::LiveSnapshotBlocked(m) => CoreError::LiveUnsupported(format!(
                        "l'instantané avec la mémoire est impossible sur cette VM : {m}. \
                 Arrêtez la VM puis prenez un instantané à froid"
                    )),
                    other => other.into(),
                });
            }
        }
        let meta = self.new_meta(
            bundle,
            id,
            name,
            description,
            SnapshotKind::Live,
            hardware_of(config, tools_attached),
            media_of(&tmp),
        );
        self.finish_snapshot_dir(bundle, &tmp, &meta)?;
        Ok(meta)
    }

    /// Repli quand le chaud est impossible : arrêt propre de l'invité, instantané à froid, puis
    /// redémarrage si `restart`.
    pub fn take_snapshot_after_shutdown(
        &self,
        name: &str,
        snap_name: &str,
        description: &str,
        restart: bool,
        progress: ProgressFn<'_>,
    ) -> Result<Snapshot, CoreError> {
        let bundle = self.existing_bundle(name)?;
        self.refuse_legacy(&bundle)?;
        validate_snapshot_name(snap_name)?;
        if self.backend.status(&bundle) != VmState::Stopped {
            progress(Progress::new("Arrêt de la VM", None));
            self.stop(name, true)?;
        }
        let meta = self.take_snapshot(name, snap_name, description, progress)?;
        if restart {
            progress(Progress::new("Redémarrage de la VM", None));
            self.start(name)?;
        }
        Ok(meta)
    }

    /// Revient à un instantané (par id ou nom). VM arrêtée : restauration transactionnelle du
    /// disque, de l'UEFI et du TPM ; pour un instantané à chaud, la mémoire est ensuite
    /// rechargée (VM démarrée en pause puis `snapshot-load`). VM en marche : seuls les
    /// instantanés à chaud sont possibles (retour sans redémarrer Windows).
    pub fn restore_snapshot(
        &self,
        name: &str,
        key: &str,
        opts: RestoreOptions,
        progress: ProgressFn<'_>,
    ) -> Result<RestoreOutcome, CoreError> {
        let bundle = self.existing_bundle(name)?;
        self.refuse_legacy(&bundle)?;
        let _lock = OpLock::acquire(&bundle, name)?;
        let metas = read_metas(&bundle);
        let meta = find(&metas, key)?.clone();
        match self.backend.status(&bundle) {
            VmState::Stopped => {
                recover_interrupted(&bundle)?;
                self.restore_stopped(&bundle, &meta, opts, progress)
            }
            VmState::Running => {
                if meta.kind != SnapshotKind::Live {
                    return Err(CoreError::Snapshot(format!(
                        "« {} » est un instantané à froid : arrêtez la VM avant de le restaurer",
                        meta.name
                    )));
                }
                if !opts.resume_memory {
                    return Err(CoreError::Snapshot(
                        "la restauration « disque seul » demande une VM arrêtée".into(),
                    ));
                }
                // La mémoire ne se charge que dans un processus neuf : le contrôleur NVMe d'une
                // VM qui a tourné refuse de recevoir un état (voir docs/phase-5a.md). Tout est
                // vérifié AVANT d'arrêter la VM.
                self.check_disk_snapshot(&bundle, &meta)?;
                self.preflight_memory(&bundle, &meta, opts.restore_config)?;
                progress(Progress::new(
                    "Arrêt de la VM avant le retour en arrière",
                    None,
                ));
                self.backend.stop(&bundle, false)?;
                recover_interrupted(&bundle)?;
                self.restore_stopped(&bundle, &meta, opts, progress)
            }
            other => Err(CoreError::Snapshot(format!(
                "la VM est dans l'état « {other} » : réessayez dans un instant"
            ))),
        }
    }

    fn check_disk_snapshot(&self, bundle: &VmBundle, meta: &Snapshot) -> Result<(), CoreError> {
        let present = self
            .backend
            .list_disk_snapshots(bundle)?
            .iter()
            .any(|s| s.tag == meta.disk_snapshot);
        if present {
            Ok(())
        } else {
            Err(CoreError::Snapshot(format!(
                "l'instantané « {} » n'existe plus dans le disque : supprimez-le de la liste",
                meta.name
            )))
        }
    }

    /// Vérifie, sans rien modifier, que la mémoire de l'instantané pourra être rechargée.
    fn preflight_memory(
        &self,
        bundle: &VmBundle,
        meta: &Snapshot,
        restore_config: bool,
    ) -> Result<(), CoreError> {
        let config = if restore_config {
            VmBundle::at(bundle.snapshot_dir(&meta.id)).load()?
        } else {
            bundle.load()?
        };
        let refuse = |why: String| {
            CoreError::MemoryNotRestorable(format!(
                "{why} : impossible de recharger la mémoire de l'instantané « {} ». Rien n'a été \
                 modifié. Pour ne restaurer que le disque (l'invité redémarrera comme après une \
                 coupure de courant), demandez explicitement la restauration « disque seul »",
                meta.name
            ))
        };
        if let Some(why) = hardware_mismatch(meta, &config) {
            return Err(refuse(why));
        }
        let want_tools = meta.hardware.as_ref().is_some_and(|h| h.tools_media);
        // Même critère que le démarrage (native.rs) : le fichier ISO existe. (`tools_iso_built`
        // exige en plus que l'ISO ait été générée par CET exécutable : faux dès que l'app et
        // fvctl diffèrent, alors que la VM démarre très bien avec cette ISO.)
        if want_tools && !self.tools_status().tools_iso.is_file() {
            return Err(refuse(
                "le média des outils de l'instantané est introuvable (réattachez les outils)"
                    .into(),
            ));
        }
        Ok(())
    }

    /// Linux, après le rechargement de la mémoire : l'horloge monotone de l'invité reprend à la
    /// valeur sauvegardée (elle ne rattrape pas le temps écoulé : voir `--restore-clock-frozen`),
    /// donc l'heure murale retarde de la durée de l'absence. L'agent la remet à l'heure de l'hôte.
    /// Au mieux : sans agent (ou agent ancien, qui ignore le message), chrony / timesyncd
    /// corrigent plus tard. Attend l'agent au plus 15 s (il se ré-annonce juste après la reprise).
    pub(crate) fn sync_guest_clock(&self, bundle: &VmBundle) {
        if !bundle.agent_socket().exists() {
            return;
        }
        let link = crate::agent::AgentLink::connect(bundle, |_| {});
        let end = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while link.agent_info().is_none() && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if link.agent_info().is_some() {
            let unix_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64);
            if let Err(e) = link.sync_clock(unix_ms) {
                tracing::warn!(%e, "horloge de l'invité non remise à l'heure");
            }
            // Laisse partir le message avant de fermer le lien.
            std::thread::sleep(std::time::Duration::from_millis(300));
        } else {
            tracing::warn!("agent absent après la restauration : horloge de l'invité non remise");
        }
        link.close();
    }

    /// Démarre la VM en pause avec le matériel de l'instantané puis charge la mémoire (processus
    /// neuf : seul cas où le chargement de la mémoire est fiable). Sur échec, la VM est coupée.
    pub(crate) fn reload_memory(
        &self,
        bundle: &VmBundle,
        meta: &Snapshot,
        current: &VmConfig,
        progress: ProgressFn<'_>,
    ) -> Result<fv_backend::RunningVm, String> {
        let want_tools = meta.hardware.as_ref().is_some_and(|h| h.tools_media);
        let mut config = bundle.load().map_err(|e| e.to_string())?;
        // Un instantané sans carte son se recharge sans elle (à réactiver ensuite, VM arrêtée).
        let want_audio = meta.hardware.as_ref().is_some_and(|h| h.audio);
        let want_mic = meta.hardware.as_ref().is_some_and(|h| h.mic);
        let want_usb = meta.hardware.as_ref().is_some_and(|h| h.usb_ports);
        let want_screens = meta.hardware.as_ref().map_or(0, |h| h.extra_screens);
        if (config.tools_media, config.audio, config.mic) != (want_tools, want_audio, want_mic)
            || (config.usb_ports, config.extra_screens) != (want_usb, want_screens)
        {
            config.usb_ports = want_usb;
            config.extra_screens = want_screens;
            config.tools_media = want_tools;
            config.audio = want_audio;
            config.mic = want_mic;
            bundle.save(&config).map_err(|e| e.to_string())?;
        }
        progress(Progress::new("Démarrage de la VM en pause", None));
        // Dossiers virtio-fs de l'époque : ils font partie du matériel, mais `current` (réglages
        // d'avant la restauration) dit ce qui est encore partagé. Absent d'un instantané ancien :
        // les réglages actuels décident, comme avant.
        let shares = bundle.snapshot_dir(&meta.id).join(SHARES_FILE);
        if shares.is_file() {
            fv_backend::sharing::write_virtiofs_resume(bundle, &shares, current)
                .map_err(|e| e.to_string())?;
        }
        let opts_start = StartOptions { paused: true };
        let started = self.backend.start(bundle, &opts_start);
        let _ = fs::remove_file(bundle.virtiofs_resume());
        let vm = started.map_err(|e| format!("la VM n'a pas pu démarrer : {e}"))?;
        let r = self
            .backend
            .live_snapshot_load(bundle, &meta.disk_snapshot, progress);
        if let Err(e) = r {
            let _ = self.backend.stop(bundle, false);
            return Err(format!("chargement de la mémoire en échec : {e}"));
        }
        Ok(vm)
    }

    /// VM arrêtée. Instantané à froid : disque, UEFI, TPM. Instantané à chaud : par défaut la
    /// mémoire est rechargée (VM démarrée en pause dans un processus neuf) ; **jamais** de retour
    /// du disque seul sans `resume_memory = false` explicite, et si le rechargement échoue tout
    /// est remis dans l'état d'origine (disque cloné au préalable).
    fn restore_stopped(
        &self,
        bundle: &VmBundle,
        meta: &Snapshot,
        opts: RestoreOptions,
        progress: ProgressFn<'_>,
    ) -> Result<RestoreOutcome, CoreError> {
        self.check_disk_snapshot(bundle, meta)?;
        let with_memory = meta.kind == SnapshotKind::Live && opts.resume_memory;
        let current = bundle.load()?;
        if with_memory {
            self.preflight_memory(bundle, meta, opts.restore_config)?;
        }
        progress(Progress::new(
            "Restauration du disque, de l'UEFI et du TPM",
            None,
        ));
        restore_cold_inner(
            self,
            bundle,
            meta,
            opts.restore_config,
            &|_| Ok(()),
            with_memory,
        )?;
        let mut out = RestoreOutcome {
            snapshot: meta.clone(),
            resumed_memory: false,
            warning: None,
        };
        if !with_memory {
            write_current(bundle, Some(&meta.id));
            if meta.kind == SnapshotKind::Live {
                out.warning = Some(
                    "disque seul : la mémoire de l'instantané n'a pas été rechargée, l'invité \
                     démarrera comme après une coupure de courant"
                        .into(),
                );
            }
            return Ok(out);
        }
        match self.reload_memory(bundle, meta, &current, progress) {
            Ok(_) => {
                self.sync_guest_clock(bundle);
                let _ = remove_any(&bundle.snapshots_dir().join(BACKUP_DIR));
                write_current(bundle, Some(&meta.id));
                out.resumed_memory = true;
                Ok(out)
            }
            Err(why) => {
                undo_kept_restore(bundle).map_err(|e| {
                    CoreError::Unstable(format!(
                        "{why} ; le retour à l'état d'origine a échoué aussi ({e})"
                    ))
                })?;
                Err(CoreError::MemoryNotRestorable(format!(
                    "{why}. La VM est arrêtée et son disque, son UEFI, son TPM et sa \
                     configuration sont revenus à l'état d'avant la restauration. Pour ne \
                     restaurer que le disque (l'invité redémarrera comme après une coupure de \
                     courant), demandez explicitement la restauration « disque seul »"
                )))
            }
        }
    }

    /// Supprime un instantané (à froid ou à chaud). Place disque : qcow2 ne la rend pas
    /// forcément tout de suite (elle est réutilisée par le disque).
    /// Vérifie que l'instantané existe, avant de demander une confirmation. Sans effet.
    pub fn find_snapshot(&self, name: &str, key: &str) -> Result<(), CoreError> {
        let bundle = self.existing_bundle(name)?;
        let mut metas = read_metas(&bundle);
        if let Some(id) = crate::suspend::suspended_id(&bundle) {
            metas.retain(|m| m.id != id);
        }
        find(&metas, key).map(|_| ())
    }

    pub fn delete_snapshot(&self, name: &str, key: &str) -> Result<(), CoreError> {
        let bundle = self.existing_bundle(name)?;
        self.refuse_legacy(&bundle)?;
        let _lock = OpLock::acquire_suspended(&bundle, name)?;
        let mut metas = read_metas(&bundle);
        // La mémoire d'une VM suspendue n'est pas un instantané de l'utilisateur.
        if let Some(id) = crate::suspend::suspended_id(&bundle) {
            metas.retain(|m| m.id != id);
        }
        let meta = find(&metas, key)?.clone();
        let stopped = match self.backend.status(&bundle) {
            VmState::Stopped => {
                recover_interrupted(&bundle)?;
                true
            }
            VmState::Running => false,
            other => {
                return Err(CoreError::Snapshot(format!(
                    "la VM est dans l'état « {other} » : réessayez dans un instant"
                )))
            }
        };
        // Étiquette déjà absente du disque : on ne bloque pas le nettoyage de la liste.
        let present = self
            .backend
            .list_disk_snapshots(&bundle)?
            .iter()
            .any(|s| s.tag == meta.disk_snapshot);
        if present {
            if stopped {
                self.backend
                    .delete_disk_snapshot(&bundle, &meta.disk_snapshot)?;
            } else {
                self.backend
                    .live_snapshot_delete(&bundle, &meta.disk_snapshot)?;
            }
        }
        // Le média `cidata` copié contient un hachage salé : écrasé comme à son détachement.
        crate::wipe_and_remove(&bundle.snapshot_dir(&meta.id).join("cidata.iso"));
        fs::remove_dir_all(bundle.snapshot_dir(&meta.id))
            .map_err(|e| io_err("suppression du dossier de l'instantané".into(), e))?;
        // Les enfants héritent du parent de l'instantané supprimé.
        for mut child in metas
            .into_iter()
            .filter(|m| m.parent.as_deref() == Some(meta.id.as_str()))
        {
            child.parent = meta.parent.clone();
            if let Err(e) = write_meta(&bundle.snapshot_dir(&child.id), &child) {
                warn!(%e, "parent non mis à jour");
            }
        }
        if read_current(&bundle).as_deref() == Some(meta.id.as_str()) {
            write_current(&bundle, meta.parent.as_deref());
        }
        info!(vm = name, id = %meta.id, "instantané supprimé");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{manager, req, FakeBackend};
    use std::path::PathBuf;
    use std::sync::Mutex;

    fn noop(_: Progress) {}

    fn setup() -> (tempfile::TempDir, Manager, FakeBackend, VmBundle) {
        let d = tempfile::tempdir().unwrap();
        let (m, fake) = manager(d.path());
        let info = m.create(req("w")).unwrap();
        let b = VmBundle::at(&info.path);
        (d, m, fake, b)
    }

    fn read(p: PathBuf) -> String {
        fs::read_to_string(p).unwrap()
    }

    /// Instantané à froid d'une VM dont l'état est « v1 », puis état modifié en « v2 ».
    fn cold_v1_then_v2(m: &Manager, fake: &FakeBackend, b: &VmBundle) -> Snapshot {
        fake.set_state(b, "v1");
        let s = m.take_snapshot("w", "avant", "d", &noop).unwrap();
        fake.set_state(b, "v2");
        s
    }

    fn state(b: &VmBundle) -> [String; 3] {
        [
            read(b.raw_disk_path()),
            read(b.efi_vars_path()),
            read(b.tpm_dir().join("state")),
        ]
    }

    #[test]
    fn la_fiche_d_un_instantane_converti_reste_lisible() {
        // Écrite par la conversion de la version 1.0.0-alpha.1 : lue et affichée. Un instantané
        // pris par Ferrovisor n'écrit pas le champ.
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        m.create(req("v")).unwrap();
        let s = m.take_snapshot("v", "s", "", &|_| {}).unwrap();
        let b = m.existing_bundle("v").unwrap();
        let path = b.snapshot_dir(&s.id).join("meta.json");
        let mut json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(json.get("converted_from").is_none());
        json["converted_from"] = serde_json::json!({
            "from": "qemu-qcow2", "memory_lost": true, "converted_at": "2026-01-01T00:00:00Z"
        });
        let back: Snapshot = serde_json::from_value(json).unwrap();
        assert!(back.converted_from.unwrap().describe().contains("à chaud"));
    }

    #[test]
    fn metadonnees_et_nommage() {
        let (_d, m, fake, b) = setup();
        fake.set_state(&b, "v1");
        let s = m
            .take_snapshot("w", "  Avant mise à jour  ", "essai", &noop)
            .unwrap();
        assert_eq!(s.name, "Avant mise à jour");
        assert_eq!((s.kind, s.vm_state), (SnapshotKind::Cold, false));
        assert_eq!(s.id.len(), 8);
        assert!(s.id.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(s.disk_snapshot, s.id);
        assert_eq!(s.parent, None);
        assert_eq!(s.hardware.as_ref().unwrap().memory_mib, 512);
        // Contenu du dossier.
        let dir = b.snapshot_dir(&s.id);
        assert_eq!(read(dir.join("efi-vars.fd")), "v1");
        assert_eq!(read(dir.join("tpm/state")), "v1");
        assert!(dir.join("config.json").is_file() && dir.join("meta.json").is_file());
        // JSON : champs attendus.
        let j: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("meta.json")).unwrap()).unwrap();
        for k in [
            "id",
            "name",
            "description",
            "created_at",
            "kind",
            "parent",
            "disk_snapshot",
            "vm_state",
            "ferrovisor_version",
        ] {
            assert!(j.get(k).is_some(), "champ {k}");
        }
        assert_eq!(j["kind"], "cold");

        // Le second instantané descend du premier ; noms uniques.
        let s2 = m.take_snapshot("w", "deuxième", "", &noop).unwrap();
        assert_eq!(s2.parent.as_deref(), Some(s.id.as_str()));
        assert!(matches!(
            m.take_snapshot("w", "Avant mise à jour", "", &noop),
            Err(CoreError::SnapshotExists(_))
        ));
        for bad in ["", "   ", "a\nb"] {
            assert!(matches!(
                m.take_snapshot("w", bad, "", &noop),
                Err(CoreError::InvalidSnapshotName(_))
            ));
        }
        assert!(matches!(
            m.take_snapshot("w", &"x".repeat(101), "", &noop),
            Err(CoreError::InvalidSnapshotName(_))
        ));
        let l = m.snapshots("w").unwrap();
        assert_eq!(l.len(), 2);
        assert!(l.iter().all(|e| e.disk_present));
        assert_eq!(l.iter().filter(|e| e.current).count(), 1);
        assert!(l[1].current);
        // Un échec de nommage n'a rien laissé (ni dossier, ni instantané disque).
        assert_eq!(fake.disk_tags(&b).len(), 2);
        assert!(m.snapshots("zz").is_err());
        // Un méta illisible est ignoré.
        fs::create_dir_all(b.snapshot_dir("zzzzzzzz")).unwrap();
        fs::write(b.snapshot_dir("zzzzzzzz").join("meta.json"), "{").unwrap();
        assert_eq!(m.snapshots("w").unwrap().len(), 2);
    }

    #[test]
    fn choix_froid_ou_chaud_selon_l_etat() {
        let (_d, m, fake, b) = setup();
        let cold = m.take_snapshot("w", "froid", "", &noop).unwrap();
        assert_eq!(cold.kind, SnapshotKind::Cold);
        assert!(!fake.log().iter().any(|l| l == "live_save"));

        m.start("w").unwrap();
        let hot = m.take_snapshot("w", "chaud", "", &noop).unwrap();
        assert_eq!((hot.kind, hot.vm_state), (SnapshotKind::Live, true));
        // pause → sauvegarde → reprise ; la VM tourne toujours.
        let log = fake.log();
        let pos = |s: &str| log.iter().position(|l| l == s).unwrap();
        assert!(pos("pause") < pos("live_save") && pos("live_save") < pos("resume"));
        assert!(!fake.is_paused());
        assert!(m
            .snapshots("w")
            .unwrap()
            .iter()
            .any(|e| e.meta.id == hot.id && e.vm_state_bytes > 0));
        // Les fichiers d'état ont été copiés.
        assert!(b.snapshot_dir(&hot.id).join("tpm/state").is_file());
        // Un instantané à chaud sur une VM déjà en pause la laisse en pause.
        fake.set_paused(true);
        m.take_snapshot("w", "chaud2", "", &noop).unwrap();
        assert!(fake.is_paused());
    }

    #[test]
    fn chaud_impossible_laisse_la_vm_intacte_et_propose_le_repli() {
        let (_d, m, fake, b) = setup();
        m.start("w").unwrap();
        fake.fail("live_save_blocked");
        let e = m.take_snapshot("w", "x", "", &noop).unwrap_err();
        assert!(
            matches!(e, CoreError::LiveUnsupported(ref s) if s.contains("Arrêtez la VM")),
            "{e}"
        );
        assert!(!fake.is_paused(), "VM reprise");
        assert!(fs::read_dir(b.snapshots_dir())
            .unwrap()
            .flatten()
            .all(|e| e.file_name().to_string_lossy().starts_with('.')));
        // Échec ordinaire de l'enregistrement : même nettoyage.
        fake.clear_failures();
        fake.fail("live_save");
        assert!(matches!(
            m.take_snapshot("w", "x", "", &noop),
            Err(CoreError::Backend(_))
        ));
        assert!(!fake.is_paused());
        assert!(m.snapshots("w").unwrap().is_empty());

        // Repli : arrêt propre, instantané à froid, redémarrage.
        fake.clear_failures();
        let s = m
            .take_snapshot_after_shutdown("w", "repli", "", true, &noop)
            .unwrap();
        assert_eq!(s.kind, SnapshotKind::Cold);
        assert_eq!(m.status("w").unwrap(), VmState::Running, "redémarrée");
        let log = fake.log();
        let pos = |s: &str| log.iter().rposition(|l| l == s).unwrap();
        assert!(pos("stop") < pos("create_disk") && pos("create_disk") < pos("start"));
        m.take_snapshot_after_shutdown("w", "repli2", "", false, &noop)
            .unwrap();
        assert_eq!(m.status("w").unwrap(), VmState::Stopped);
    }

    #[test]
    fn disque_seul_vm_en_marche() {
        let (_d, m, fake, b) = setup();
        m.start("w").unwrap();
        // La mémoire ne se sauvegarde pas (3D) : le disque seul reste possible, VM figée puis reprise.
        fake.fail("live_save_blocked");
        let s = m.take_snapshot_disk_only("w", "disque", "", &noop).unwrap();
        assert!(s.while_running && s.kind == SnapshotKind::Cold && !s.vm_state);
        assert!(!fake.is_paused(), "VM reprise");
        let log = fake.log();
        let pos = |s: &str| log.iter().rposition(|l| l == s).unwrap();
        assert!(pos("pause") < pos("create_disk_paused"));
        assert!(pos("create_disk_paused") < pos("resume"));
        assert!(b.snapshot_dir(&s.id).join("tpm/state").is_file());
        // Échec de la copie : VM reprise, rien ne reste.
        fake.fail("create");
        assert!(m.take_snapshot_disk_only("w", "raté", "", &noop).is_err());
        assert!(!fake.is_paused());
        assert_eq!(m.snapshots("w").unwrap().len(), 1);
        // Une VM déjà en pause le reste.
        fake.clear_failures();
        fake.set_paused(true);
        m.take_snapshot_disk_only("w", "pause", "", &noop).unwrap();
        assert!(fake.is_paused());
        // VM arrêtée : un instantané à froid ordinaire.
        m.stop("w", true).unwrap();
        let froid = m.take_snapshot_disk_only("w", "froid", "", &noop).unwrap();
        assert!(!froid.while_running);
    }

    #[test]
    fn restauration_a_froid_rend_disque_uefi_et_tpm() {
        let (_d, m, fake, b) = setup();
        let s = cold_v1_then_v2(&m, &fake, &b);
        assert_eq!(state(&b), ["v2", "v2", "v2"]);
        let out = m
            .restore_snapshot("w", &s.name, RestoreOptions::default(), &noop)
            .unwrap();
        assert!(!out.resumed_memory && out.warning.is_none());
        assert_eq!(state(&b), ["v1", "v1", "v1"]);
        assert!(!b.snapshots_dir().join(BACKUP_DIR).exists());
        assert!(m.snapshots("w").unwrap()[0].current);
        // Par identifiant aussi.
        fake.set_state(&b, "v3");
        m.restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap();
        assert_eq!(state(&b), ["v1", "v1", "v1"]);
        assert!(matches!(
            m.restore_snapshot("w", "inconnu", RestoreOptions::default(), &noop),
            Err(CoreError::SnapshotNotFound(_))
        ));
    }

    #[test]
    fn restauration_rend_aussi_le_firmware_lie_aux_variables_uefi() {
        let (_d, m, fake, b) = setup();
        // Instantané pris avec le firmware de Homebrew ; la VM passe ensuite à Secure Boot.
        let s = cold_v1_then_v2(&m, &fake, &b);
        let mut c = b.load().unwrap();
        c.cpus = 1;
        c.firmware = fv_config::FirmwareConfig {
            ferrovisor: true,
            secure_boot: true,
        };
        b.save(&c).unwrap();
        m.restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap();
        let after = b.load().unwrap();
        assert_eq!(after.firmware, fv_config::FirmwareConfig::default());
        assert_eq!(after.cpus, 1, "le reste de la configuration est gardé");
    }

    #[test]
    fn restauration_de_la_configuration_garde_nom_et_identite() {
        let (_d, m, fake, b) = setup();
        let s = cold_v1_then_v2(&m, &fake, &b);
        let before = b.load().unwrap();
        let mut c = before.clone();
        c.cpus = 1;
        c.memory_mib = 256;
        b.save(&c).unwrap();
        m.restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap();
        assert_eq!(
            b.load().unwrap().memory_mib,
            256,
            "config gardée par défaut"
        );
        m.restore_snapshot(
            "w",
            &s.id,
            RestoreOptions {
                restore_config: true,
                resume_memory: true,
            },
            &noop,
        )
        .unwrap();
        let after = b.load().unwrap();
        assert_eq!(after.memory_mib, 512);
        assert_eq!((after.id, after.name), (before.id, before.name));
    }

    #[test]
    fn identifiant_piege_ne_supprime_rien_hors_des_instantanes() {
        let (d, m, fake, b) = setup();
        let s = cold_v1_then_v2(&m, &fake, &b);
        let precieux = d.path().join("precieux");
        fs::create_dir_all(&precieux).unwrap();
        fs::write(precieux.join("f"), "x").unwrap();
        let dir = b.snapshot_dir(&s.id);
        for id in [precieux.display().to_string(), "../../../precieux".into()] {
            let mut faux = s.clone();
            faux.id = id;
            write_meta(&dir, &faux).unwrap();
            assert!(read_metas(&b).is_empty());
            assert!(m.delete_snapshot("w", "avant").is_err());
            assert!(m.delete_snapshot("w", &faux.id).is_err());
        }
        assert!(precieux.join("f").exists() && dir.exists());
        write_meta(&dir, &s).unwrap();
        m.delete_snapshot("w", "avant").unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn echec_simule_a_chaque_etape_laisse_l_etat_d_origine() {
        for step in [
            RestoreStep::Backup,
            RestoreStep::Efi,
            RestoreStep::Tpm,
            RestoreStep::Media,
            RestoreStep::Config,
            RestoreStep::Disk,
        ] {
            let (_d, m, fake, b) = setup();
            let s = cold_v1_then_v2(&m, &fake, &b);
            let mut c = b.load().unwrap();
            c.cpus = 1;
            b.save(&c).unwrap();
            let config_before = fs::read(b.config_path()).unwrap();
            let meta = read_metas(&b).remove(0);
            let r = restore_cold_with(&m, &b, &meta, true, &|st| {
                if st == step {
                    Err(CoreError::Snapshot(format!("échec simulé à {st:?}")))
                } else {
                    Ok(())
                }
            });
            assert!(r.is_err(), "{step:?}");
            assert_eq!(
                state(&b),
                ["v2", "v2", "v2"],
                "état intact après échec à {step:?}"
            );
            assert_eq!(
                fs::read(b.config_path()).unwrap(),
                config_before,
                "{step:?}"
            );
            assert!(!b.snapshots_dir().join(BACKUP_DIR).exists(), "{step:?}");
            assert!(!b.efi_vars_path().with_extension("fd.tmp").exists());
            // L'instantané reste utilisable après l'échec.
            m.restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
                .unwrap();
            assert_eq!(state(&b), ["v1", "v1", "v1"]);
        }
    }

    /// Fait de la VM `b` une VM Linux d'image cloud.
    fn en_linux(b: &VmBundle) {
        let mut c = b.load().unwrap();
        c.os = fv_config::GuestOs::Linux;
        c.linux = Some(fv_config::LinuxConfig {
            distro: fv_config::LinuxDistro::Ubuntu,
            source: fv_config::LinuxSource::CloudImage,
            username: Some("louis".into()),
            desktop: fv_config::LinuxDesktop::None,
        });
        b.save(&c).unwrap();
    }

    #[test]
    fn instantane_a_froid_linux_garde_le_media_cidata_et_la_demande_d_identite() {
        let (_d, m, fake, b) = setup();
        en_linux(&b);
        fake.set_state(&b, "v1");
        fs::write(b.cidata_iso(), "cidata-v1").unwrap();
        fs::create_dir_all(b.run_dir()).unwrap();
        let ident = fv_config::CloneIdentityRequest {
            hostname: "copie".into(),
            machine_id: true,
            ssh_keys: false,
        };
        ident.write(&b.clone_identity_request()).unwrap();
        let avant = m.take_snapshot("w", "avant-config", "", &noop).unwrap();
        assert_eq!(
            avant.media,
            Some(SnapshotMedia {
                cidata: true,
                clone_identity: true
            })
        );
        let dir = b.snapshot_dir(&avant.id);
        assert_eq!(read(dir.join("cidata.iso")), "cidata-v1");
        // Première configuration terminée : média détaché, demande appliquée, disque modifié.
        fake.set_state(&b, "v2");
        fs::remove_file(b.cidata_iso()).unwrap();
        fs::remove_file(b.clone_identity_request()).unwrap();
        fs::write(b.provisioned_marker(), "").unwrap();
        let apres = m.take_snapshot("w", "apres-config", "", &noop).unwrap();
        assert_eq!(
            apres.media,
            Some(SnapshotMedia {
                cidata: false,
                clone_identity: false
            })
        );
        assert!(!b.snapshot_dir(&apres.id).join("cidata.iso").exists());
        // Retour avant la configuration : le média, la demande d'identité reviennent, et la
        // preuve de fin de configuration est retirée (cloud-init va tout refaire).
        m.restore_snapshot("w", &avant.id, RestoreOptions::default(), &noop)
            .unwrap();
        assert_eq!(state(&b), ["v1", "v1", "v1"]);
        assert_eq!(read(b.cidata_iso()), "cidata-v1");
        assert_eq!(
            fv_config::CloneIdentityRequest::read(&b.clone_identity_request()),
            Some(ident)
        );
        assert!(!b.provisioned_marker().exists());
        // Retour après la configuration : plus de média (l'invité n'en a plus besoin) ni de demande.
        m.restore_snapshot("w", &apres.id, RestoreOptions::default(), &noop)
            .unwrap();
        assert_eq!(state(&b), ["v2", "v2", "v2"]);
        assert!(!b.cidata_iso().exists() && !b.clone_identity_request().exists());
        // Suppression : le dossier de l'instantané et sa copie du média disparaissent.
        m.delete_snapshot("w", &avant.id).unwrap();
        assert!(!dir.exists());
        // Les instantanés pris sont toujours la liste attendue.
        assert_eq!(m.snapshots("w").unwrap().len(), 1);
    }

    #[test]
    fn instantane_ancien_sans_information_de_media_ne_touche_pas_aux_medias() {
        let (_d, m, fake, b) = setup();
        en_linux(&b);
        fake.set_state(&b, "v1");
        let s = m.take_snapshot("w", "ancien", "", &noop).unwrap();
        // Simule un instantané d'avant l'étape 16h : pas de champ `media`.
        let mut meta = s.clone();
        meta.media = None;
        write_meta(&b.snapshot_dir(&s.id), &meta).unwrap();
        let raw = fs::read_to_string(b.snapshot_dir(&s.id).join(META)).unwrap();
        assert!(!raw.contains("\"media\""), "champ absent du JSON");
        fake.set_state(&b, "v2");
        fs::write(b.cidata_iso(), "courant").unwrap();
        m.restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap();
        assert_eq!(state(&b), ["v1", "v1", "v1"]);
        assert_eq!(read(b.cidata_iso()), "courant", "média courant conservé");
    }

    #[test]
    fn pas_d_instantane_pendant_l_installation_automatique_de_linux() {
        let (_d, m, fake, b) = setup();
        en_linux(&b);
        fake.set_state(&b, "v1");
        let mut c = b.load().unwrap();
        c.unattended = true;
        c.install_iso = Some(PathBuf::from("/tmp/debian.iso"));
        b.save(&c).unwrap();
        let e = m.take_snapshot("w", "trop-tot", "", &noop).unwrap_err();
        assert!(e.to_string().contains("installation automatique"), "{e}");
        assert!(m.snapshots("w").unwrap().is_empty());
        // Installation terminée (ISO éjectée) : possible.
        c.install_iso = None;
        b.save(&c).unwrap();
        m.take_snapshot("w", "apres", "", &noop).unwrap();
    }

    #[test]
    fn echec_reel_du_disque_et_instantane_incomplet() {
        let (_d, m, fake, b) = setup();
        let s = cold_v1_then_v2(&m, &fake, &b);
        fake.fail("apply");
        let e = m
            .restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap_err();
        assert!(matches!(e, CoreError::Backend(_)));
        assert_eq!(state(&b), ["v2", "v2", "v2"]);
        assert!(!b.snapshots_dir().join(BACKUP_DIR).exists());
        fake.clear_failures();
        // Dossier d'instantané abîmé : refus avant toute modification.
        fs::remove_dir_all(b.snapshot_dir(&s.id).join("tpm")).unwrap();
        let e = m
            .restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap_err();
        assert!(
            matches!(e, CoreError::Snapshot(ref t) if t.contains("incomplet")),
            "{e}"
        );
        assert_eq!(state(&b), ["v2", "v2", "v2"]);
        // Instantané disque disparu : refus clair, la liste le signale.
        fake.forget_disk_tags(&b);
        assert!(matches!(
            m.restore_snapshot("w", &s.id, RestoreOptions::default(), &noop),
            Err(CoreError::Snapshot(ref t)) if t.contains("n'existe plus")
        ));
        assert!(!m.snapshots("w").unwrap()[0].disk_present);
        // … mais on peut toujours le retirer de la liste.
        m.delete_snapshot("w", &s.id).unwrap();
        assert!(m.snapshots("w").unwrap().is_empty());
    }

    #[test]
    fn restauration_interrompue_reprise_au_prochain_appel() {
        let (_d, m, fake, b) = setup();
        let s = cold_v1_then_v2(&m, &fake, &b);
        // Arrêt brutal après la mise de côté et la pose de l'UEFI : pas de marqueur « committed ».
        let backup = b.snapshots_dir().join(BACKUP_DIR);
        fs::create_dir_all(&backup).unwrap();
        fs::rename(b.efi_vars_path(), backup.join("efi-vars.fd")).unwrap();
        fs::rename(b.tpm_dir(), backup.join("tpm")).unwrap();
        fs::copy(b.config_path(), backup.join("config.json")).unwrap();
        fs::write(b.efi_vars_path(), "à moitié restauré").unwrap();
        fs::create_dir_all(b.snapshots_dir().join("abc.partial")).unwrap();
        m.delete_snapshot("w", "inexistant").unwrap_err();
        // L'appel précédent échoue sur le nom mais la récupération n'a lieu que pour une vraie opération.
        m.take_snapshot("w", "suite", "", &noop).unwrap();
        assert_eq!(state(&b), ["v2", "v2", "v2"]);
        assert!(!backup.exists() && !b.snapshots_dir().join("abc.partial").exists());
        // Avec le marqueur, le nouvel état est gardé.
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join(COMMITTED), "").unwrap();
        fs::write(backup.join("efi-vars.fd"), "vieux").unwrap();
        m.restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap();
        assert_eq!(state(&b), ["v1", "v1", "v1"]);
    }

    #[test]
    fn restauration_refusee_vm_en_marche_pour_un_instantane_a_froid() {
        let (_d, m, fake, b) = setup();
        let s = cold_v1_then_v2(&m, &fake, &b);
        m.start("w").unwrap();
        let e = m
            .restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap_err();
        assert!(
            matches!(e, CoreError::Snapshot(ref t) if t.contains("arrêtez la VM")),
            "{e}"
        );
        assert_eq!(state(&b), ["v2", "v2", "v2"]);
    }

    /// Pose un fichier ISO des outils (contenu quelconque, sans marqueur de génération).
    fn put_tools_iso(d: &Path) {
        let iso = fv_backend::tools_media::tools_iso_path(&d.join("tools"));
        fs::create_dir_all(iso.parent().unwrap()).unwrap();
        fs::write(iso, b"iso").unwrap();
    }

    #[test]
    fn restauration_a_chaud_vm_en_marche_passe_par_un_processus_neuf() {
        let (_d, m, fake, b) = setup();
        m.start("w").unwrap();
        fake.set_state(&b, "v1");
        let s = m.take_snapshot("w", "chaud", "", &noop).unwrap();
        fake.set_state(&b, "v2");
        fake.clear_log();
        let out = m
            .restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap();
        assert!(out.resumed_memory && out.warning.is_none());
        // Jamais de chargement de la mémoire dans le processus en marche (NVMe) : arrêt,
        // démarrage en pause d'un processus neuf, puis chargement.
        let log = fake.log();
        let pos = |s: &str| log.iter().position(|l| l == s).unwrap();
        assert!(pos("stop") < pos("start") && pos("start") < pos("live_load"));
        assert!(!log.iter().any(|l| l == "pause"));
        assert_eq!(fake.last_start_paused(), Some(true));
        assert_eq!(state(&b), ["v1", "v1", "v1"]);
        assert_eq!(m.status("w").unwrap(), VmState::Running);
        assert!(!b.snapshots_dir().join(BACKUP_DIR).exists());
        assert!(m.snapshots("w").unwrap()[0].current);
        assert!(b.load().unwrap().audio);
        // Instantané d'avant la carte son : la VM est relancée sans elle.
        let meta = b.snapshot_dir(&s.id).join("meta.json");
        let mut j: serde_json::Value = serde_json::from_slice(&fs::read(&meta).unwrap()).unwrap();
        j["hardware"].as_object_mut().unwrap().remove("audio");
        fs::write(&meta, j.to_string()).unwrap();
        m.restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap();
        assert!(!b.load().unwrap().audio);
        // La configuration peut être restaurée aussi (VM de toute façon relancée).
        m.restore_snapshot(
            "w",
            &s.id,
            RestoreOptions {
                restore_config: true,
                resume_memory: true,
            },
            &noop,
        )
        .unwrap();
        // « Disque seul » demande une VM arrêtée.
        let e = m
            .restore_snapshot(
                "w",
                &s.id,
                RestoreOptions {
                    restore_config: false,
                    resume_memory: false,
                },
                &noop,
            )
            .unwrap_err();
        assert!(
            matches!(e, CoreError::Snapshot(ref t) if t.contains("arrêtée")),
            "{e}"
        );
    }

    #[test]
    fn echec_du_chargement_remet_tout_dans_l_etat_d_origine() {
        let (_d, m, fake, b) = setup();
        m.start("w").unwrap();
        fake.set_state(&b, "v1");
        let s = m.take_snapshot("w", "chaud", "", &noop).unwrap();
        m.stop("w", true).unwrap();
        fake.set_state(&b, "v2");
        fake.fail("live_load");
        let e = m
            .restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap_err();
        assert!(
            matches!(e, CoreError::MemoryNotRestorable(ref t)
                if t.contains("disque seul") && t.contains("état d'avant")),
            "{e}"
        );
        // Disque, UEFI, TPM d'origine ; VM arrêtée ; aucune sauvegarde qui traîne.
        assert_eq!(state(&b), ["v2", "v2", "v2"]);
        assert_eq!(m.status("w").unwrap(), VmState::Stopped);
        assert!(!b.snapshots_dir().join(BACKUP_DIR).exists());
        // Même échec VM en marche : la VM est arrêtée (processus neuf coupé) et l'état d'origine
        // (celui de la VM avant le retour) est remis.
        m.start("w").unwrap();
        fake.set_state(&b, "v3");
        let e = m
            .restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap_err();
        assert!(matches!(e, CoreError::MemoryNotRestorable(_)), "{e}");
        assert_eq!(state(&b), ["v3", "v3", "v3"]);
        assert_eq!(m.status("w").unwrap(), VmState::Stopped);
    }

    #[test]
    fn media_des_outils_et_materiel_verifies_avant_toute_modification() {
        let (d, m, fake, b) = setup();
        m.start("w").unwrap();
        fake.set_tools_attached(true);
        let s = m.take_snapshot("w", "avec outils", "", &noop).unwrap();
        assert!(s.hardware.as_ref().unwrap().tools_media);
        fake.set_state(&b, "v2");
        fake.clear_log();
        // Aucune ISO des outils : refus avant d'arrêter la VM ou de toucher au disque.
        let e = m
            .restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap_err();
        assert!(
            matches!(e, CoreError::MemoryNotRestorable(ref t) if t.contains("média des outils")),
            "{e}"
        );
        assert!(!fake.log().iter().any(|l| l == "stop" || l == "live_load"));
        assert_eq!(m.status("w").unwrap(), VmState::Running);
        assert_eq!(read(b.raw_disk_path()), "v2");
        // Une ISO présente mais NON générée par cet exécutable (marqueur absent : cas de fvctl
        // face à une ISO de l'app) suffit : c'est le critère du démarrage de la VM.
        put_tools_iso(d.path());
        assert!(!m.tools_status().tools_iso_built);
        let out = m
            .restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap();
        assert!(out.resumed_memory);
        assert!(
            b.load().unwrap().tools_media,
            "matériel de l'instantané remis"
        );
        // Matériel différent (mémoire) : refus clair, avant tout changement.
        let mut c = b.load().unwrap();
        c.memory_mib = 1024;
        b.save(&c).unwrap();
        fake.clear_log();
        let e = m
            .restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap_err();
        assert!(
            matches!(e, CoreError::MemoryNotRestorable(ref t) if t.contains("matériel")),
            "{e}"
        );
        assert!(!fake.log().iter().any(|l| l == "stop" || l == "live_load"));
    }

    #[test]
    fn instantane_a_chaud_vm_arretee_jamais_le_disque_seul_par_defaut() {
        let (_d, m, fake, b) = setup();
        m.start("w").unwrap();
        fake.set_state(&b, "v1");
        let s = m.take_snapshot("w", "chaud", "", &noop).unwrap();
        m.stop("w", true).unwrap();
        fake.set_state(&b, "v2");
        fake.clear_log();
        let out = m
            .restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap();
        assert!(out.resumed_memory && out.warning.is_none());
        assert_eq!(state(&b), ["v1", "v1", "v1"]);
        assert_eq!(fake.last_start_paused(), Some(true));
        assert_eq!(m.status("w").unwrap(), VmState::Running);
        // Matériel différent : REFUS par défaut, rien n'est touché (ni disque, ni UEFI).
        m.stop("w", true).unwrap();
        fake.set_state(&b, "v2");
        let mut c = b.load().unwrap();
        c.cpus = 1;
        b.save(&c).unwrap();
        let e = m
            .restore_snapshot("w", &s.id, RestoreOptions::default(), &noop)
            .unwrap_err();
        assert!(matches!(e, CoreError::MemoryNotRestorable(_)), "{e}");
        assert_eq!(state(&b), ["v2", "v2", "v2"]);
        assert_eq!(m.status("w").unwrap(), VmState::Stopped);
        // Option explicite « disque seul » : disque restauré, VM arrêtée, avertissement clair.
        let out = m
            .restore_snapshot(
                "w",
                &s.id,
                RestoreOptions {
                    restore_config: false,
                    resume_memory: false,
                },
                &noop,
            )
            .unwrap();
        assert!(!out.resumed_memory);
        assert!(out
            .warning
            .as_deref()
            .is_some_and(|w| w.contains("coupure de courant")));
        assert_eq!(state(&b), ["v1", "v1", "v1"]);
        assert_eq!(m.status("w").unwrap(), VmState::Stopped);
    }

    #[test]
    fn suppression_a_froid_et_a_chaud_avec_reparentage() {
        let (_d, m, fake, b) = setup();
        let a = m.take_snapshot("w", "a", "", &noop).unwrap();
        let bb = m.take_snapshot("w", "b", "", &noop).unwrap();
        let c = m.take_snapshot("w", "c", "", &noop).unwrap();
        assert_eq!(c.parent.as_deref(), Some(bb.id.as_str()));
        m.delete_snapshot("w", "b").unwrap();
        assert!(!b.snapshot_dir(&bb.id).exists());
        assert!(!fake.disk_tags(&b).contains(&bb.id));
        let l = m.snapshots("w").unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!(
            l[1].meta.parent.as_deref(),
            Some(a.id.as_str()),
            "reparenté"
        );
        // Suppression de l'instantané courant : le courant devient son parent.
        m.delete_snapshot("w", &c.id).unwrap();
        assert!(m.snapshots("w").unwrap()[0].current);
        // VM en marche : suppression par QMP.
        m.start("w").unwrap();
        fake.clear_log();
        m.delete_snapshot("w", "a").unwrap();
        assert!(fake.log().iter().any(|l| l == "live_delete"));
        assert!(m.snapshots("w").unwrap().is_empty());
        assert!(matches!(
            m.delete_snapshot("w", "a"),
            Err(CoreError::SnapshotNotFound(_))
        ));
    }

    #[test]
    fn operations_exclusives_par_vm() {
        let (_d, m, _fake, b) = setup();
        let lock = OpLock::acquire(&b, "w").unwrap();
        assert!(matches!(
            m.take_snapshot("w", "x", "", &noop),
            Err(CoreError::Busy(_))
        ));
        assert!(matches!(
            m.delete_snapshot("w", "x"),
            Err(CoreError::Busy(_))
        ));
        drop(lock);
        m.take_snapshot("w", "x", "", &noop).unwrap();
    }

    #[test]
    fn progression_signalee() {
        let (_d, m, _fake, _b) = setup();
        let seen = Mutex::new(Vec::new());
        m.take_snapshot("w", "x", "", &|p| seen.lock().unwrap().push(p.phase))
            .unwrap();
        let v = seen.into_inner().unwrap();
        assert!(v.iter().any(|p| p.contains("disque")) && v.last().unwrap() == "Terminé");
    }

    /// Coupure nette pendant une restauration, à chaque étape : au prochain usage, tout est d'origine.
    #[test]
    fn coupure_pendant_une_restauration_puis_demarrage() {
        for step in [
            RestoreStep::Efi,
            RestoreStep::Tpm,
            RestoreStep::Media,
            RestoreStep::Config,
            RestoreStep::Disk,
        ] {
            let d = tempfile::tempdir().unwrap();
            let (m, fake) = crate::testutil::manager(d.path());
            let info = m.create(crate::testutil::req("v")).unwrap();
            let b = VmBundle::at(&info.path);
            fake.set_state(&b, "avant");
            let snap = m.take_snapshot("v", "s", "", &|_| {}).unwrap();
            fake.set_state(&b, "maintenant");
            // La panique saute le retour arrière, comme un arrêt brutal.
            let cut = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                restore_cold_with(&m, &b, &snap, false, &|s| {
                    assert!(s != step, "coupure");
                    Ok(())
                })
            }));
            assert!(cut.is_err(), "{step:?}");
            m.start("v").unwrap();
            assert_eq!(
                fs::read_to_string(b.efi_vars_path()).unwrap(),
                "maintenant",
                "{step:?}"
            );
            assert_eq!(
                fs::read_to_string(b.tpm_dir().join("state")).unwrap(),
                "maintenant",
                "{step:?}"
            );
            assert_eq!(
                fs::read_to_string(b.raw_disk_path()).unwrap(),
                "maintenant",
                "{step:?}"
            );
            assert!(!b.snapshots_dir().join(BACKUP_DIR).exists());
        }
    }

    /// Sauvegarde coupée avant d'avoir déplacé quoi que ce soit : les originaux ne sont pas effacés.
    #[test]
    fn sauvegarde_a_peine_commencee_n_efface_rien() {
        let d = tempfile::tempdir().unwrap();
        let (m, fake) = crate::testutil::manager(d.path());
        let info = m.create(crate::testutil::req("v")).unwrap();
        let b = VmBundle::at(&info.path);
        fake.set_state(&b, "v1");
        let backup = b.snapshots_dir().join(BACKUP_DIR);
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join("config.json.partial"), "coupé").unwrap();
        recover_interrupted(&b).unwrap();
        assert_eq!(fs::read_to_string(b.efi_vars_path()).unwrap(), "v1");
        assert_eq!(fs::read_to_string(b.tpm_dir().join("state")).unwrap(), "v1");
        assert_eq!(b.load().unwrap().name, "v");
        // Un élément noté absent, posé par la restauration, repart.
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join(ABSENT), "efi-vars.fd\n").unwrap();
        recover_interrupted(&b).unwrap();
        assert!(!b.efi_vars_path().exists());
        assert!(b.tpm_dir().exists());
    }

    #[test]
    fn demarrage_refuse_pendant_une_autre_operation() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake) = crate::testutil::manager(d.path());
        m.create(crate::testutil::req("v")).unwrap();
        let b = m.existing_bundle("v").unwrap();
        let lock = OpLock::acquire(&b, "v").unwrap();
        assert!(matches!(m.start("v"), Err(CoreError::Busy(_))));
        assert!(matches!(m.delete("v"), Err(CoreError::Busy(_))));
        drop(lock);
        m.start("v").unwrap();
    }
}
