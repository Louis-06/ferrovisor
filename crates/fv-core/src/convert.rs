//! Conversion explicite du moteur d'une VM (phase 11, refaite en 17e) : `fvctl convert-backend
//! <vm> --to native`, `--revert`, `--discard-backup`.
//!
//! Principes (voir `docs/phase-11.md` et `docs/plan-retrait-qemu.md`) :
//! - **jamais automatique** : une VM ne change de moteur que sur ordre explicite ;
//! - **VM arrêtée, une seule opération à la fois** (même verrou que les instantanés et le clonage) ;
//! - **aucune perte possible** : le nouveau disque est écrit dans `<disque>.partial` puis renommé
//!   (atomique) ; l'ancien disque n'est jamais modifié ni supprimé, il est *déplacé* dans
//!   `conversion-backup/` avec la configuration, les variables UEFI et l'état du TPM d'avant
//!   (clones APFS : instantanés et sans place). `--revert` remet tout en l'état d'avant ;
//! - le moteur d'une VM ne change qu'à la toute fin (écriture atomique de `config.json`) ;
//! - la conversion des disques est faite en Rust par `fv-image` (plus de `qemu-img`) : lecture
//!   seule du qcow2, écriture dans un fichier partiel, relecture de vérification, annulable ;
//! - **sens unique** : QEMU sera retiré, `--to qemu` est refusé ; `--revert` annule une conversion
//!   récente tant que `conversion-backup/` existe ;
//! - **instantanés internes qcow2** (étape 17f réduite, décision D2) : jamais perdus en silence.
//!   Sans option, la conversion refuse. `--drop-snapshots` les abandonne (le qcow2 d'origine reste
//!   dans `conversion-backup/`) ; `--keep-snapshot X` convertit le disque de X en instantané à froid
//!   natif (`snapshots/<étiquette>.disk.raw`), les autres exigeant alors `--drop-snapshots`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use fv_backend::{Progress, ProgressFn, VmState};
use fv_config::{BackendKind, GpuMode, VmBundle, VmConfig};
use fv_image::qcow2;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::fsutil::{clone_file, clone_tree, remove_any};
use crate::snapshot::{
    read_current, read_metas, write_current, write_meta as write_snapshot_meta, OpLock, Snapshot,
    SnapshotKind, SnapshotOrigin,
};
use crate::{CoreError, Manager};

/// Message du refus de `--to qemu`.
const QEMU_REFUSAL: &str =
    "le retour vers QEMU n'est pas proposé : QEMU sera retiré de Ferrovisor \
     et la conversion ne va que dans un sens (vers le moteur natif). Pour annuler une conversion \
     récente, utilisez --revert tant que la sauvegarde conversion-backup/ existe";

/// Vérifications de la conversion (injectables pour les tests).
#[derive(Debug, Clone)]
pub struct ConvertEnv {
    /// Vérifie que le moteur cible peut démarrer sur cette machine (binaire, firmware, swtpm…).
    pub preflight: bool,
}

impl Default for ConvertEnv {
    fn default() -> Self {
        Self { preflight: true }
    }
}

/// Options d'une conversion.
#[derive(Debug, Clone)]
pub struct ConvertOptions {
    /// Relit l'ancien et le nouveau disque (et chaque instantané gardé) pour les comparer avant de
    /// basculer (quelques dizaines de secondes pour 64 Gio). Activé par défaut.
    pub verify: bool,
    /// Abandonne les instantanés internes qcow2 (le qcow2 d'origine reste dans la sauvegarde).
    pub drop_snapshots: bool,
    /// Instantanés à garder, par identifiant ou par nom : leur disque devient un instantané à froid
    /// natif. Les autres exigent `drop_snapshots`.
    pub keep_snapshots: Vec<String>,
    /// Passe l'affichage en virtio-gpu 2D (VM en 3D `virgl` quand la pile 3D manque sur ce Mac).
    pub gpu_virtio: bool,
    /// Annulation : passer à `true` interrompt la copie du disque ; rien n'est alors modifié.
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        Self {
            verify: true,
            drop_snapshots: false,
            keep_snapshots: Vec::new(),
            gpu_virtio: false,
            cancel: None,
        }
    }
}

/// Un instantané interne qcow2 de la VM, tel que la conversion le traiterait.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedSnapshot {
    pub id: String,
    pub name: String,
    /// Étiquette de l'instantané dans le qcow2 (et nom du futur `snapshots/<étiquette>.disk.raw`).
    pub tag: String,
    pub kind: SnapshotKind,
    pub created_at: DateTime<Utc>,
    /// `true` : converti en instantané à froid natif ; `false` : abandonné.
    pub keep: bool,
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
    /// Instantanés Ferrovisor de la VM (internes qcow2) et leur sort.
    pub snapshots: Vec<PlannedSnapshot>,
    /// Instantanés du qcow2 sans fiche Ferrovisor (UEFI/TPM inconnus) : toujours perdus.
    pub untracked_snapshots: Vec<String>,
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
    /// Noms des instantanés convertis en instantanés à froid natifs.
    pub kept_snapshots: Vec<String>,
    /// Noms des instantanés abandonnés (récupérables par `--revert` tant que la sauvegarde existe).
    pub dropped_snapshots: Vec<String>,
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
    /// Étiquettes des instantanés gardés : `--revert` supprime leurs `snapshots/<étiquette>.disk.raw`.
    /// Absent des sauvegardes d'avant 17e.
    #[serde(default)]
    snapshot_tags: Vec<String>,
}

const META: &str = "meta.json";
const STATE_DONE: &str = "complete";
const STATE_RUNNING: &str = "converting";
/// Sous-dossier de la sauvegarde : fiches d'instantanés d'avant (gardées copiées, abandonnées déplacées).
const SNAP_BACKUP: &str = "snapshots";
/// Fichier de la sauvegarde : marqueur de l'instantané courant d'avant.
const CURRENT_BACKUP: &str = "snapshots-current";

fn io_err(context: impl Into<String>, source: std::io::Error) -> CoreError {
    CoreError::Io {
        context: context.into(),
        source,
    }
}

fn refuse(msg: impl Into<String>) -> CoreError {
    CoreError::Convert(msg.into())
}

/// Erreur de `fv-image` : l'annulation est un cas normal (la VM n'a pas bougé).
fn image_failure(context: &str, e: fv_image::ImageError) -> CoreError {
    match e {
        fv_image::ImageError::Cancelled => {
            refuse("conversion annulée : la VM n'a pas été modifiée")
        }
        e => refuse(format!("{context} : {e}")),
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

/// Supprime un fichier produit par `fv-image` et son fichier temporaire.
fn remove_with_partial(path: &Path) {
    let _ = remove_any(path);
    let _ = remove_any(&partial_of(path));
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

/// Exécute une opération de `fv-image` en relayant sa progression `(fait, total)` vers `progress`
/// (le rappel de `fv-image` est `'static`, pas le nôtre : un fil relit deux compteurs).
fn with_progress<T>(
    progress: ProgressFn<'_>,
    phase: &str,
    f: impl FnOnce(Arc<qcow2::ProgressFn>) -> T,
) -> T {
    let done = Arc::new(AtomicU64::new(0));
    let total = Arc::new(AtomicU64::new(0));
    let stop = AtomicBool::new(false);
    progress(Progress::new(phase, Some(0.0)));
    std::thread::scope(|s| {
        s.spawn(|| {
            let mut last = 0.0;
            while !stop.load(Ordering::Acquire) {
                let t = total.load(Ordering::Relaxed);
                if t > 0 {
                    let frac = (done.load(Ordering::Relaxed) as f64 / t as f64).clamp(0.0, 1.0);
                    if frac > last {
                        last = frac;
                        progress(Progress::new(phase, Some(frac)));
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let (d, t) = (done.clone(), total.clone());
        let cb: Arc<qcow2::ProgressFn> = Arc::new(move |a, b| {
            d.store(a, Ordering::Relaxed);
            t.store(b, Ordering::Relaxed);
        });
        let r = f(cb);
        stop.store(true, Ordering::Release);
        r
    })
}

/// Applique à une configuration ce que la conversion change : moteur, firmware Ferrovisor
/// (le natif a toujours démarré celui de Ferrovisor), affichage si demandé.
fn apply_target(config: &mut VmConfig, opts: &ConvertOptions) {
    config.backend = BackendKind::Native;
    config.firmware.ferrovisor = true;
    if opts.gpu_virtio {
        config.display.gpu = GpuMode::Virtio;
    }
}

/// Matériel identique et matériel qui change entre les deux moteurs (information pour la
/// confirmation) : `(identique, change)`.
pub fn shared_hardware_summary(_to: BackendKind) -> (Vec<String>, Vec<String>) {
    let unchanged = vec![
        "Disque : contrôleur NVMe dans les deux moteurs (Windows ne voit pas de changement du \
         contrôleur de démarrage : pas d'écran bleu INACCESSIBLE_BOOT_DEVICE)"
            .to_string(),
        "Firmware UEFI : mêmes variables (efi-vars.fd : entrées de démarrage, clés)".to_string(),
        "TPM 2.0 : même état swtpm (dossier tpm/)".to_string(),
        "Dossier partagé SMB, presse-papiers : même configuration, même canal d'agent".to_string(),
        "Réseau virtio-net (NAT utilisateur), écran virtio-gpu".to_string(),
    ];
    let changed = vec![
        "Interface du TPM : TIS (QEMU) ↔ CRB (natif), même TPM logiciel".to_string(),
        "Windows redétecte brièvement le matériel au premier démarrage".to_string(),
        "Absents du moteur natif : contrôleur USB xHCI, ballon mémoire, outils USB".to_string(),
        "Le firmware devient celui de Ferrovisor (EDK2 compilé par le projet)".to_string(),
    ];
    (unchanged, changed)
}

/// Une ligne par instantané pour les messages de refus et d'avertissement.
fn snapshot_line(s: &PlannedSnapshot) -> String {
    format!(
        "{} « {} » ({}, {})",
        s.id,
        s.name,
        match s.kind {
            SnapshotKind::Cold => "à froid",
            SnapshotKind::Live => "à chaud, état mémoire non récupérable",
        },
        s.created_at
            .with_timezone(&chrono::Local)
            .format("%d/%m/%Y %H:%M")
    )
}

/// Analyse des instantanés internes d'un disque qcow2 : ajoute refus et avertissements.
fn plan_snapshots(
    bundle: &VmBundle,
    source: &Path,
    opts: &ConvertOptions,
    blockers: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> (Vec<PlannedSnapshot>, Vec<String>) {
    let metas = read_metas(bundle);
    let qsnaps = match qcow2::snapshots(source) {
        Ok(v) => v,
        Err(e) => {
            blockers.push(format!(
                "la table des instantanés du disque est illisible : {e}"
            ));
            return (Vec::new(), Vec::new());
        }
    };
    // Dossier snapshots/ : tout ce qui n'est pas une fiche lisible (restauration interrompue,
    // fichier inconnu) est signalé plutôt que perdu ou écrasé sans le dire.
    if let Ok(rd) = fs::read_dir(bundle.snapshots_dir()) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n == ".lock" || n == "current" || metas.iter().any(|m| m.id == n) {
                continue;
            }
            blockers.push(format!(
                "snapshots/{n} n'est pas un instantané lisible (reste d'une restauration ou \
                 d'une opération interrompue ?) : traitez-le avant de convertir"
            ));
        }
    }
    let tag_count = |tag: &str| qsnaps.iter().filter(|q| q.name == tag).count();
    let mut planned: Vec<PlannedSnapshot> = metas
        .iter()
        .map(|m| PlannedSnapshot {
            id: m.id.clone(),
            name: m.name.clone(),
            tag: m.disk_snapshot.clone(),
            kind: m.kind,
            created_at: m.created_at,
            keep: false,
        })
        .collect();
    let untracked: Vec<String> = qsnaps
        .iter()
        .filter(|q| !metas.iter().any(|m| m.disk_snapshot == q.name))
        .map(|q| format!("{} « {} »", q.id, q.name))
        .collect();
    // Choix explicites de l'utilisateur.
    let mut keep_ids: Vec<String> = Vec::new();
    for key in &opts.keep_snapshots {
        let found = metas
            .iter()
            .find(|m| &m.id == key)
            .or_else(|| metas.iter().find(|m| &m.name == key));
        match found {
            None => blockers.push(format!(
                "--keep-snapshot « {key} » : aucun instantané de ce nom ou de cet identifiant \
                 (fvctl snapshot list)"
            )),
            Some(m) => match tag_count(&m.disk_snapshot) {
                1 => {
                    if !keep_ids.contains(&m.id) {
                        keep_ids.push(m.id.clone());
                    }
                }
                0 => blockers.push(format!(
                    "--keep-snapshot « {key} » : l'instantané « {} » n'existe plus dans le disque \
                     qcow2 (fiche orpheline), il ne peut pas être converti",
                    m.name
                )),
                _ => blockers.push(format!(
                    "--keep-snapshot « {key} » : plusieurs instantanés du disque portent \
                     l'étiquette {} : conversion refusée par prudence",
                    m.disk_snapshot
                )),
            },
        }
    }
    for p in &mut planned {
        p.keep = keep_ids.contains(&p.id);
    }
    let total = planned.len() + untracked.len();
    if total == 0 {
        return (planned, untracked);
    }
    let lost: Vec<String> = planned
        .iter()
        .filter(|p| !p.keep)
        .map(snapshot_line)
        .chain(
            untracked
                .iter()
                .map(|u| format!("{u} (sans fiche Ferrovisor)")),
        )
        .collect();
    let list_all: Vec<String> = planned
        .iter()
        .map(snapshot_line)
        .chain(
            untracked
                .iter()
                .map(|u| format!("{u} (sans fiche Ferrovisor)")),
        )
        .collect();
    if keep_ids.is_empty() && !opts.drop_snapshots {
        blockers.push(format!(
            "le disque contient {total} instantané(s) interne(s) qcow2 : un disque brut n'en a \
             pas, ils ne peuvent pas suivre sans que vous choisissiez :\n      \
             --drop-snapshots : les abandonner tous (le qcow2 d'origine reste dans \
             conversion-backup/ tant que vous ne validez pas avec --discard-backup ; --revert les \
             rend) ;\n      \
             --keep-snapshot ID_OU_NOM (répétable) : convertir le disque de cet instantané en \
             instantané à froid natif (état mémoire perdu s'il était à chaud) ; les autres \
             exigent alors aussi --drop-snapshots.\n      Instantanés :\n        - {}",
            list_all.join("\n        - ")
        ));
    } else if !keep_ids.is_empty() && !lost.is_empty() && !opts.drop_snapshots {
        blockers.push(format!(
            "{} instantané(s) ne seraient pas gardés et seraient abandonnés : ajoutez \
             --drop-snapshots pour le confirmer, ou gardez-les aussi avec --keep-snapshot :\n        - {}",
            lost.len(),
            lost.join("\n        - ")
        ));
    } else if !lost.is_empty() {
        warnings.push(format!(
            "{} instantané(s) interne(s) abandonné(s) (un disque brut n'en a pas) : \
             {} ; le qcow2 d'origine reste dans conversion-backup/ (--revert les rend, \
             --discard-backup les supprime pour de bon)",
            lost.len(),
            lost.join(" ; ")
        ));
    }
    let kept: Vec<&PlannedSnapshot> = planned.iter().filter(|p| p.keep).collect();
    if !kept.is_empty() {
        let live = kept.iter().filter(|p| p.kind == SnapshotKind::Live).count();
        warnings.push(format!(
            "{} instantané(s) gardé(s) comme instantané(s) à froid natif(s) : seul le disque est \
             repris (avec ses variables UEFI, son TPM et sa configuration) ; le retour à l'un d'eux \
             démarre Windows comme après une coupure de courant{}. Chacun occupe un disque complet \
             (pas de partage de place avec le disque courant dans cette version)",
            kept.len(),
            if live > 0 {
                format!(" ({live} était à chaud : état mémoire perdu)")
            } else {
                String::new()
            }
        ));
    }
    (planned, untracked)
}

impl Manager {
    /// Remplace les vérifications de la conversion (tests).
    pub fn with_convert_env(mut self, env: ConvertEnv) -> Self {
        self.convert_env = env;
        self
    }

    /// Ce que ferait la conversion de `name` vers `to` : refus éventuels, avertissements, matériel
    /// identique ou changé, sort de chaque instantané. Ne modifie rien (peut être appelé VM en
    /// marche : elle sera refusée).
    pub fn convert_plan(
        &self,
        name: &str,
        to: BackendKind,
        opts: &ConvertOptions,
    ) -> Result<ConvertPlan, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let config = bundle.load()?;
        let from = config.backend;
        let source_disk = disk_of(&bundle, from);
        let target_disk = disk_of(&bundle, to);
        let mut blockers = Vec::new();
        let mut warnings = Vec::new();
        let (unchanged, changed) = shared_hardware_summary(to);
        let mut plan = ConvertPlan {
            from,
            to,
            blockers: Vec::new(),
            warnings: Vec::new(),
            unchanged,
            changed,
            source_disk: source_disk.clone(),
            target_disk: target_disk.clone(),
            source_bytes: 0,
            free_bytes: free_bytes(bundle.root()),
            snapshots: Vec::new(),
            untracked_snapshots: Vec::new(),
        };

        if to != BackendKind::Native {
            plan.blockers.push(QEMU_REFUSAL.to_string());
            return Ok(plan);
        }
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
        if !source_disk.is_file() {
            blockers.push(format!("disque introuvable : {}", source_disk.display()));
        } else if from == BackendKind::Qemu {
            match qcow2::inspect(&source_disk) {
                Err(e) => blockers.push(format!(
                    "{} n'est pas lisible comme un disque qcow2 : {e}",
                    source_disk.display()
                )),
                Ok(i) => {
                    for r in &i.unsupported {
                        blockers.push(format!("disque qcow2 non pris en charge : {r}"));
                    }
                    if i.dirty {
                        warnings.push(
                            "le disque qcow2 porte le marqueur « non fermé proprement » (arrêt \
                             brutal de QEMU) : ses tables restent lisibles et Windows rejouera son \
                             journal au démarrage"
                                .to_string(),
                        );
                    }
                    if i.unsupported.is_empty() {
                        let (snaps, untracked) = plan_snapshots(
                            &bundle,
                            &source_disk,
                            opts,
                            &mut blockers,
                            &mut warnings,
                        );
                        plan.snapshots = snaps;
                        plan.untracked_snapshots = untracked;
                    }
                }
            }
        }
        if target_disk.exists() {
            blockers.push(format!(
                "{} existe déjà (reste d'une conversion interrompue ?) : par prudence il n'est \
                 jamais écrasé ; supprimez-le s'il est inutile",
                target_disk.display()
            ));
        }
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
        let mut target = config.clone();
        apply_target(&mut target, opts);
        if config.display.gpu == GpuMode::Virgl {
            warnings.push(if opts.gpu_virtio {
                "affichage 3D (virgl) remplacé par virtio-gpu 2D (--gpu virtio) : si le pilote 3D \
                 est installé dans Windows, il restera sans effet"
                    .to_string()
            } else {
                "affichage 3D (virgl, expérimental) conservé : il exige la pile 3D de Ferrovisor \
                 sur ce Mac (--gpu virtio pour repasser en 2D)"
                    .to_string()
            });
        }
        if self.convert_env.preflight {
            let missing = fv_backend::native::missing_for_native(&target);
            if !missing.is_empty() {
                let hint = if missing.iter().any(|m| m.contains("pile 3D")) {
                    " ; pour convertir sans la 3D, ajoutez --gpu virtio (affichage 2D)"
                } else {
                    ""
                };
                blockers.push(format!(
                    "le moteur {} ne pourrait pas démarrer sur ce Mac, il manque : {}{hint}",
                    to.label(),
                    missing.join(", ")
                ));
            }
        }
        // Place : le nouveau disque occupe à peu près autant que l'ancien, et chaque instantané
        // gardé est un disque complet de plus.
        let source_bytes = allocated_bytes(&source_disk);
        let kept = plan.snapshots.iter().filter(|s| s.keep).count() as u64;
        let needed = source_bytes
            .saturating_mul(1 + kept)
            .saturating_add(1 << 30);
        if from != to && plan.free_bytes < needed {
            blockers.push(format!(
                "place insuffisante : le nouveau disque{} occupera environ {} Gio, {} Gio libres",
                if kept > 0 {
                    format!(" et {kept} instantané(s) gardé(s)")
                } else {
                    String::new()
                },
                needed.div_ceil(1 << 30),
                plan.free_bytes / (1 << 30)
            ));
        }
        plan.blockers = blockers;
        plan.warnings = warnings;
        plan.source_bytes = source_bytes;
        Ok(plan)
    }

    /// Convertit la VM `name` (arrêtée) vers le moteur natif. En cas d'échec la VM est restée (ou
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
        let plan = self.convert_plan(name, to, &opts)?;
        if !plan.possible() {
            return Err(refuse(format!(
                "conversion de « {name} » vers {} refusée :\n  - {}",
                to.label(),
                plan.blockers.join("\n  - ")
            )));
        }
        let config = bundle.load()?;
        let from = config.backend;
        let (src, dst) = (plan.source_disk.clone(), plan.target_disk.clone());
        let partial = partial_of(&dst);
        let cancel = opts.cancel.clone();

        progress(Progress::new("Vérification du disque", None));
        // Les motifs de refus sont revérifiés ici (le plan et la conversion ne sont pas atomiques).
        let src_info = qcow2::info(&src).map_err(|e| image_failure("disque illisible", e))?;
        let metas = read_metas(&bundle);
        let qsnaps =
            qcow2::snapshots(&src).map_err(|e| image_failure("instantanés illisibles", e))?;
        // (fiche, identifiant qcow2, fichier de destination) de chaque instantané gardé.
        let mut kept: Vec<(Snapshot, String, PathBuf)> = Vec::new();
        for p in plan.snapshots.iter().filter(|p| p.keep) {
            let meta = metas
                .iter()
                .find(|m| m.id == p.id)
                .ok_or_else(|| refuse(format!("l'instantané « {} » a disparu", p.name)))?;
            let q = qsnaps
                .iter()
                .find(|q| q.name == meta.disk_snapshot)
                .ok_or_else(|| refuse(format!("« {} » absent du disque qcow2", p.name)))?;
            let file = fv_backend::native_disk_snapshot_path(&bundle, &meta.disk_snapshot)
                .map_err(|e| refuse(e.to_string()))?;
            kept.push((meta.clone(), q.id.clone(), file));
        }

        // 1. Les nouveaux disques. Un reste d'essai précédent n'a aucune valeur (jamais promu) :
        // on le remplace.
        remove_with_partial(&partial);
        for (_, _, f) in &kept {
            let _ = remove_any(&partial_of(f));
        }
        let mut created: Vec<PathBuf> = Vec::new();
        let abort = |created: &[PathBuf]| {
            remove_with_partial(&partial);
            for f in created {
                remove_with_partial(f);
            }
        };
        let copy = |what: &str, dest: &Path, snapshot: Option<&str>| -> Result<(), CoreError> {
            with_progress(progress, what, |cb| {
                qcow2::convert_to_raw_with(
                    &src,
                    dest,
                    &qcow2::ConvertOptions {
                        snapshot: snapshot.map(String::from),
                        cancel: cancel.clone(),
                        progress: Some(cb),
                        ..Default::default()
                    },
                )
            })
            .map(|_| ())
            .map_err(|e| image_failure("conversion du disque échouée", e))?;
            if opts.verify {
                with_progress(progress, &format!("{what} : vérification"), |cb| {
                    qcow2::verify_raw(
                        &src,
                        dest,
                        snapshot,
                        &qcow2::VerifyOptions {
                            threads: 0,
                            cancel: cancel.clone(),
                            progress: Some(cb),
                        },
                    )
                })
                .map(|_| ())
                .map_err(|e| image_failure("le nouveau disque diffère de l'ancien", e))?;
            }
            Ok(())
        };
        let result = (|| -> Result<(), CoreError> {
            copy("Conversion du disque", &partial, None)?;
            let len = fs::metadata(&partial)
                .map_err(|e| io_err("lecture du nouveau disque", e))?
                .len();
            if len != src_info.virtual_size {
                return Err(refuse(format!(
                    "le nouveau disque a une taille différente ({len} octets au lieu de {})",
                    src_info.virtual_size
                )));
            }
            for (meta, qid, file) in &kept {
                created.push(file.clone());
                copy(
                    &format!("Instantané « {} »", meta.name),
                    file,
                    Some(qid.as_str()),
                )?;
            }
            // Données sur le disque avant de s'y fier.
            fs::File::open(&partial)
                .and_then(|f| f.sync_all())
                .map_err(|e| io_err("écriture du nouveau disque sur le disque dur", e))
        })();
        if let Err(e) = result {
            abort(&created);
            return Err(e);
        }

        // 2. Sauvegarde de l'état d'avant (clones APFS) : configuration, variables UEFI, TPM,
        // fiches des instantanés gardés.
        progress(Progress::new("Sauvegarde de l'état d'avant", None));
        let backup = bundle.conversion_backup_dir();
        let snapshot_tags: Vec<String> = kept
            .iter()
            .map(|(m, _, _)| m.disk_snapshot.clone())
            .collect();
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
            if !metas.is_empty() {
                let sb = backup.join(SNAP_BACKUP);
                fs::create_dir(&sb)
                    .map_err(|e| io_err("création de la sauvegarde des instantanés", e))?;
                for (m, _, _) in &kept {
                    clone_tree(&bundle.snapshot_dir(&m.id), &sb.join(&m.id))
                        .map_err(|e| io_err(format!("sauvegarde de l'instantané {}", m.id), e))?;
                }
                let cur = bundle.snapshots_dir().join("current");
                if cur.is_file() {
                    clone_file(&cur, &backup.join(CURRENT_BACKUP))
                        .map_err(|e| io_err("sauvegarde de l'instantané courant", e))?;
                }
            }
            write_meta(
                &backup,
                &Meta {
                    from,
                    to,
                    created_at: Utc::now(),
                    state: STATE_RUNNING.into(),
                    snapshot_tags: snapshot_tags.clone(),
                },
            )
        })();
        if let Err(e) = saved {
            abort(&created);
            let _ = remove_any(&backup);
            return Err(e);
        }

        // 3. Promotion : renommage atomique du nouveau disque, bascule des fiches d'instantanés,
        // puis de la configuration (atomique elle aussi), puis mise de côté de l'ancien disque. Le
        // moteur ne change qu'à l'étape de la configuration ; avant elle, `--revert` ou une
        // nouvelle tentative suffisent.
        progress(Progress::new("Bascule du moteur", None));
        let promoted = (|| -> Result<(), CoreError> {
            fs::rename(&partial, &dst).map_err(|e| io_err("mise en place du nouveau disque", e))?;
            if !metas.is_empty() {
                apply_snapshots(&bundle, &backup, &metas, &kept, &opts)?;
            }
            let mut new_cfg = config.clone();
            apply_target(&mut new_cfg, &opts);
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
            abort(&created);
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
            kept_snapshots: kept.iter().map(|(m, _, _)| m.name.clone()).collect(),
            dropped_snapshots: metas
                .iter()
                .filter(|m| !kept.iter().any(|(k, _, _)| k.id == m.id))
                .map(|m| m.name.clone())
                .collect(),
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
    /// les variables UEFI, l'état du TPM et les instantanés d'avant. **Tout ce qui a été fait dans
    /// Windows depuis la conversion est perdu** (le nouveau disque est supprimé).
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

/// Bascule les fiches d'instantanés : les gardés deviennent des instantanés à froid natifs (fiche
/// et configuration réécrites, parent recalculé), les autres sont déplacés dans la sauvegarde (ils
/// disparaissent de `fvctl snapshot list`, `--revert` les rend). Aucune fiche orpheline ne reste.
fn apply_snapshots(
    bundle: &VmBundle,
    backup: &Path,
    metas: &[Snapshot],
    kept: &[(Snapshot, String, PathBuf)],
    opts: &ConvertOptions,
) -> Result<(), CoreError> {
    let is_kept = |id: &str| kept.iter().any(|(m, _, _)| m.id == id);
    let sb = backup.join(SNAP_BACKUP);
    for m in metas {
        let dir = bundle.snapshot_dir(&m.id);
        if !is_kept(&m.id) {
            fs::rename(&dir, sb.join(&m.id))
                .map_err(|e| io_err(format!("mise de côté de l'instantané {}", m.id), e))?;
            continue;
        }
        // La configuration de l'instantané (restaurée avec --restore-config) ne doit pas
        // ramener le moteur QEMU ni son firmware.
        let sbundle = VmBundle::at(&dir);
        let mut cfg = sbundle.load()?;
        apply_target(&mut cfg, opts);
        sbundle.save(&cfg)?;
        let mut parent = m.parent.clone();
        for _ in 0..=metas.len() {
            match &parent {
                Some(p) if !is_kept(p) => {
                    parent = metas
                        .iter()
                        .find(|x| &x.id == p)
                        .and_then(|x| x.parent.clone());
                }
                _ => break,
            }
        }
        let mut meta = m.clone();
        meta.parent = parent.filter(|p| is_kept(p));
        meta.converted_from = Some(SnapshotOrigin {
            from: "qemu-qcow2".into(),
            memory_lost: m.kind == SnapshotKind::Live,
            converted_at: Utc::now(),
        });
        meta.kind = SnapshotKind::Cold;
        meta.vm_state = false;
        write_snapshot_meta(&dir, &meta)?;
    }
    if let Some(cur) = read_current(bundle) {
        if !is_kept(&cur) {
            write_current(bundle, None);
        }
    }
    Ok(())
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
    // 3. Instantanés d'avant : fiches gardées (réécrites) et abandonnées (déplacées) reviennent
    // telles qu'elles étaient ; les disques d'instantanés natifs créés par la conversion
    // disparaissent.
    let sb = dir.join(SNAP_BACKUP);
    if sb.is_dir() {
        fs::create_dir_all(bundle.snapshots_dir())
            .map_err(|e| io_err("création de snapshots/", e))?;
        for e in fs::read_dir(&sb)
            .map_err(|e| io_err("lecture de la sauvegarde des instantanés", e))?
            .flatten()
        {
            let dest = bundle.snapshots_dir().join(e.file_name());
            remove_any(&dest).map_err(|e| io_err("nettoyage d'un instantané", e))?;
            fs::rename(e.path(), &dest).map_err(|e| io_err("restitution d'un instantané", e))?;
        }
    }
    if dir.join(CURRENT_BACKUP).is_file() {
        fs::rename(
            dir.join(CURRENT_BACKUP),
            bundle.snapshots_dir().join("current"),
        )
        .map_err(|e| io_err("restitution de l'instantané courant", e))?;
    }
    for tag in &meta.snapshot_tags {
        if let Ok(f) = fv_backend::native_disk_snapshot_path(bundle, tag) {
            remove_with_partial(&f);
        }
    }
    // 4. Le disque converti et la sauvegarde.
    let converted = root.join(new_name);
    let _ = remove_any(&converted);
    let _ = remove_any(&partial_of(&converted));
    let _ = remove_any(&partial_of(&partial_of(&converted)));
    remove_any(&dir).map_err(|e| io_err("suppression de la sauvegarde", e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{manager, req, FakeBackend};
    use fv_config::{BackendKind::*, VmConfig};

    fn noop(_: Progress) {}

    fn env() -> ConvertEnv {
        ConvertEnv { preflight: false }
    }

    // --- Écrivain minimal de qcow2 (v3, clusters de 512 octets, sans refcount ni compression) ---

    const CS: usize = 512;
    const COPIED: u64 = 1 << 63;
    const CLUSTERS: usize = 16;

    struct Q {
        img: Vec<u8>,
        snaps: Vec<(String, String, u64, u32)>,
    }

    impl Q {
        fn new() -> Self {
            Self {
                img: vec![0; CS],
                snaps: Vec::new(),
            }
        }
        fn plain(&mut self, d: &[u8]) -> u64 {
            let off = self.img.len();
            self.img.resize(off + CS, 0);
            self.img[off..off + d.len()].copy_from_slice(d);
            off as u64 | COPIED
        }
        fn tables(&mut self, ents: &[u64]) -> (u64, u32) {
            let l2n = CS / 8;
            let n_l1 = ents.len().div_ceil(l2n);
            let l1_off = self.img.len();
            self.img.resize(l1_off + (n_l1 * 8).div_ceil(CS) * CS, 0);
            for (i, g) in ents.chunks(l2n).enumerate() {
                if g.iter().all(|e| *e == 0) {
                    continue;
                }
                let l2 = self.img.len();
                self.img.resize(l2 + CS, 0);
                for (j, e) in g.iter().enumerate() {
                    self.img[l2 + j * 8..l2 + j * 8 + 8].copy_from_slice(&e.to_be_bytes());
                }
                let p = l1_off + i * 8;
                self.img[p..p + 8].copy_from_slice(&(l2 as u64 | COPIED).to_be_bytes());
            }
            (l1_off as u64, n_l1 as u32)
        }
        fn snapshot(&mut self, id: &str, name: &str, ents: &[u64]) {
            let (o, n) = self.tables(ents);
            self.snaps.push((id.into(), name.into(), o, n));
        }
        fn finish(mut self, ents: &[u64]) -> Vec<u8> {
            let (l1_off, l1_size) = self.tables(ents);
            let mut table = Vec::new();
            for (id, name, o, n) in &self.snaps {
                table.extend_from_slice(&o.to_be_bytes());
                table.extend_from_slice(&n.to_be_bytes());
                table.extend_from_slice(&(id.len() as u16).to_be_bytes());
                table.extend_from_slice(&(name.len() as u16).to_be_bytes());
                table.extend_from_slice(&1_700_000_000u32.to_be_bytes());
                table.extend_from_slice(&0u32.to_be_bytes());
                table.extend_from_slice(&0u64.to_be_bytes());
                table.extend_from_slice(&0u32.to_be_bytes());
                table.extend_from_slice(&16u32.to_be_bytes());
                table.extend_from_slice(&0u64.to_be_bytes());
                table.extend_from_slice(&((CLUSTERS * CS) as u64).to_be_bytes());
                table.extend_from_slice(id.as_bytes());
                table.extend_from_slice(name.as_bytes());
                table.resize(table.len().div_ceil(8) * 8, 0);
            }
            let snap_off = self.img.len() as u64;
            self.img.extend_from_slice(&table);
            self.img.resize(self.img.len().div_ceil(CS) * CS, 0);
            let h = &mut self.img;
            h[0..4].copy_from_slice(b"QFI\xfb");
            h[4..8].copy_from_slice(&3u32.to_be_bytes());
            h[20..24].copy_from_slice(&9u32.to_be_bytes());
            h[24..32].copy_from_slice(&((CLUSTERS * CS) as u64).to_be_bytes());
            h[36..40].copy_from_slice(&l1_size.to_be_bytes());
            h[40..48].copy_from_slice(&l1_off.to_be_bytes());
            h[60..64].copy_from_slice(&(self.snaps.len() as u32).to_be_bytes());
            if !table.is_empty() {
                h[64..72].copy_from_slice(&snap_off.to_be_bytes());
            }
            h[96..100].copy_from_slice(&4u32.to_be_bytes());
            h[100..104].copy_from_slice(&104u32.to_be_bytes());
            self.img
        }
    }

    /// Image de 16 clusters avec un instantané par étiquette de `tags` ; renvoie l'image, le
    /// contenu de l'état actuel et celui de chaque instantané.
    fn qcow(tags: &[&str]) -> (Vec<u8>, Vec<u8>, Vec<Vec<u8>>) {
        let mut q = Q::new();
        let mut state: Vec<Vec<u8>> = (0..CLUSTERS).map(|i| vec![i as u8 + 1; CS]).collect();
        let mut ents: Vec<u64> = state.iter().map(|d| q.plain(d)).collect();
        let mut states = Vec::new();
        for (k, tag) in tags.iter().enumerate() {
            state[k] = vec![0x40 + k as u8; CS];
            ents[k] = q.plain(&state[k]);
            states.push(state.concat());
            q.snapshot(&(k + 1).to_string(), tag, &ents.clone());
        }
        state[15] = vec![0xEE; CS];
        ents[15] = q.plain(&state[15]);
        (q.finish(&ents), state.concat(), states)
    }

    /// VM QEMU factice avec un disque qcow2 réel et un état reconnaissable (UEFI, TPM).
    fn qemu_vm(dir: &Path, name: &str) -> (Manager, FakeBackend, VmBundle, Vec<u8>) {
        let (m, fake) = manager(dir);
        let m = m.with_convert_env(env());
        let info = m.create(req(name)).unwrap();
        let b = VmBundle::at(&info.path);
        fake.set_state(&b, "windows-v1");
        let (img, cur, _) = qcow(&[]);
        fs::write(b.disk_path(), img).unwrap();
        (m, fake, b, cur)
    }

    /// VM QEMU avec deux instantanés à froid (fiches Ferrovisor + instantanés dans le qcow2).
    #[allow(clippy::type_complexity)]
    fn qemu_vm_snaps(
        dir: &Path,
        name: &str,
    ) -> (
        Manager,
        FakeBackend,
        VmBundle,
        Vec<u8>,
        Vec<Snapshot>,
        Vec<Vec<u8>>,
    ) {
        let (m, fake, b, _) = qemu_vm(dir, name);
        let s1 = m.take_snapshot(name, "avant", "", &noop).unwrap();
        fake.set_state(&b, "windows-v2");
        let s2 = m.take_snapshot(name, "apres", "", &noop).unwrap();
        let (img, cur, states) = qcow(&[&s1.disk_snapshot, &s2.disk_snapshot]);
        fs::write(b.disk_path(), img).unwrap();
        fake.set_state(&b, "windows-v3");
        fs::write(
            b.disk_path(),
            qcow(&[&s1.disk_snapshot, &s2.disk_snapshot]).0,
        )
        .unwrap();
        (m, fake, b, cur, vec![s1, s2], states)
    }

    fn convert(
        m: &Manager,
        name: &str,
        opts: ConvertOptions,
    ) -> Result<ConversionOutcome, CoreError> {
        m.convert_backend(name, Native, opts, &noop)
    }

    #[test]
    fn qemu_vers_natif_conserve_disque_uefi_et_tpm() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, cur) = qemu_vm(d.path(), "conv");
        let qcow_avant = fs::read(b.disk_path()).unwrap();
        let out = convert(&m, "conv", ConvertOptions::default()).unwrap();
        assert_eq!((out.from, out.to), (Qemu, Native));
        let cfg = b.load().unwrap();
        assert_eq!(cfg.backend, Native);
        assert!(
            cfg.firmware.ferrovisor,
            "le natif utilise le firmware Ferrovisor"
        );
        // Disque brut identique au contenu logique ; ancien qcow2 mis de côté, intact.
        assert_eq!(fs::read(b.raw_disk_path()).unwrap(), cur);
        assert!(!b.disk_path().exists());
        assert_eq!(
            fs::read(b.conversion_backup_dir().join("disk.qcow2")).unwrap(),
            qcow_avant
        );
        assert_eq!(fs::read_to_string(b.efi_vars_path()).unwrap(), "windows-v1");
        assert_eq!(
            fs::read_to_string(b.tpm_dir().join("state")).unwrap(),
            "windows-v1"
        );
        assert!(!partial_of(&b.raw_disk_path()).exists());
        let bk = m.conversion_backup("conv").unwrap().unwrap();
        assert!(bk.complete && bk.from == Qemu && bk.to == Native);
        // Validation : l'ancien disque disparaît.
        m.discard_conversion_backup("conv").unwrap();
        assert!(m.conversion_backup("conv").unwrap().is_none());
        assert!(!b.conversion_backup_dir().exists());
    }

    #[test]
    fn le_retour_vers_qemu_est_refuse_avec_une_explication() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, _) = qemu_vm(d.path(), "ret");
        // VM QEMU : refus.
        let plan = m
            .convert_plan("ret", Qemu, &ConvertOptions::default())
            .unwrap();
        assert!(!plan.possible());
        assert!(plan.blockers[0].contains("QEMU sera retiré"), "{plan:?}");
        assert!(plan.blockers[0].contains("--revert"), "{plan:?}");
        let e = m.convert_backend("ret", Qemu, ConvertOptions::default(), &noop);
        assert!(e.unwrap_err().to_string().contains("--revert"));
        assert_eq!(b.load().unwrap().backend, Qemu);
        // VM native : refus aussi.
        convert(&m, "ret", ConvertOptions::default()).unwrap();
        m.discard_conversion_backup("ret").unwrap();
        let e = m
            .convert_backend("ret", Qemu, ConvertOptions::default(), &noop)
            .unwrap_err();
        assert!(e.to_string().contains("QEMU sera retiré"), "{e}");
        assert_eq!(b.load().unwrap().backend, Native);
    }

    #[test]
    fn secure_boot_se_conserve() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake) = manager(d.path());
        let m = m
            .with_convert_env(env())
            .with_secure_boot_env(crate::secureboot::tests::env(d.path()));
        let mut r = req("sb");
        r.backend = Some(Qemu);
        r.secure_boot = crate::SecureBootChoice::On;
        let info = m.create(r).unwrap();
        let b = VmBundle::at(&info.path);
        fs::write(b.disk_path(), qcow(&[]).0).unwrap();
        let vars = fs::read(b.efi_vars_path()).unwrap();
        let plan = m
            .convert_plan("sb", Native, &ConvertOptions::default())
            .unwrap();
        assert!(
            !plan.warnings.iter().any(|w| w.contains("Secure Boot")),
            "{plan:?}"
        );
        convert(&m, "sb", ConvertOptions::default()).unwrap();
        let cfg = b.load().unwrap();
        assert_eq!(cfg.backend, Native);
        assert!(cfg.firmware.ferrovisor && cfg.firmware.secure_boot);
        assert_eq!(fs::read(b.efi_vars_path()).unwrap(), vars);
    }

    #[test]
    fn revert_remet_tout_dans_l_etat_d_avant() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, _) = qemu_vm(d.path(), "rev");
        let config_avant = fs::read(b.config_path()).unwrap();
        let qcow_avant = fs::read(b.disk_path()).unwrap();
        convert(&m, "rev", ConvertOptions::default()).unwrap();
        // L'invité modifie tout après la conversion.
        fs::write(b.raw_disk_path(), "apres").unwrap();
        fs::write(b.efi_vars_path(), "apres").unwrap();
        fs::write(b.tpm_dir().join("state"), "apres").unwrap();
        m.revert_conversion("rev", &noop).unwrap();
        assert_eq!(fs::read(b.config_path()).unwrap(), config_avant);
        assert_eq!(b.load().unwrap().backend, Qemu);
        assert_eq!(fs::read(b.disk_path()).unwrap(), qcow_avant);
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
    fn annulation_et_disque_illisible_ne_changent_rien() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, _) = qemu_vm(d.path(), "echec");
        let config_avant = fs::read(b.config_path()).unwrap();
        let qcow_avant = fs::read(b.disk_path()).unwrap();
        // Annulation demandée avant le départ.
        let e = convert(
            &m,
            "echec",
            ConvertOptions {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(e.to_string().contains("annulée"), "{e}");
        let intact = |b: &VmBundle| {
            assert_eq!(fs::read(b.config_path()).unwrap(), config_avant);
            assert_eq!(fs::read(b.disk_path()).unwrap(), qcow_avant);
            assert!(!b.raw_disk_path().exists());
            assert!(!partial_of(&b.raw_disk_path()).exists());
            assert!(!partial_of(&partial_of(&b.raw_disk_path())).exists());
            assert!(!b.conversion_backup_dir().exists());
        };
        intact(&b);
        // Disque qui n'est pas un qcow2 : refusé dès le plan.
        fs::write(b.disk_path(), "pas un qcow2").unwrap();
        let plan = m
            .convert_plan("echec", Native, &ConvertOptions::default())
            .unwrap();
        assert!(!plan.possible(), "{plan:?}");
        assert!(convert(&m, "echec", ConvertOptions::default()).is_err());
        fs::write(b.disk_path(), &qcow_avant).unwrap();
        intact(&b);
    }

    #[test]
    fn refus_vm_en_marche_deja_converti_et_double_conversion() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, _b, _) = qemu_vm(d.path(), "run");
        m.start("run").unwrap();
        assert!(matches!(
            convert(&m, "run", ConvertOptions::default()),
            Err(CoreError::Running(_))
        ));
        m.stop("run", false).unwrap();
        convert(&m, "run", ConvertOptions::default()).unwrap();
        // Une sauvegarde existante bloque une nouvelle conversion.
        let e = convert(&m, "run", ConvertOptions::default()).unwrap_err();
        assert!(e.to_string().contains("sauvegarde de conversion"), "{e}");
        m.discard_conversion_backup("run").unwrap();
        let e = convert(&m, "run", ConvertOptions::default()).unwrap_err();
        assert!(e.to_string().contains("utilise déjà"), "{e}");
    }

    #[test]
    fn sans_option_les_instantanes_font_refuser_avec_les_choix() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, _, snaps, _) = qemu_vm_snaps(d.path(), "bloc");
        let plan = m
            .convert_plan("bloc", Native, &ConvertOptions::default())
            .unwrap();
        assert!(!plan.possible());
        let t = plan.blockers.join("\n");
        assert!(
            t.contains("--drop-snapshots") && t.contains("--keep-snapshot"),
            "{t}"
        );
        assert!(t.contains("avant") && t.contains("apres"), "{t}");
        assert_eq!(plan.snapshots.len(), 2);
        assert!(plan.snapshots.iter().all(|s| !s.keep));
        let e = convert(&m, "bloc", ConvertOptions::default()).unwrap_err();
        assert!(e.to_string().contains("--drop-snapshots"), "{e}");
        // Rien n'a bougé.
        assert_eq!(b.load().unwrap().backend, Qemu);
        assert!(b.snapshot_dir(&snaps[0].id).is_dir() && b.snapshot_dir(&snaps[1].id).is_dir());
        // Règles USB du `config.json` : lues mais ignorées depuis l'étape 17b.
        let mut c = b.load().unwrap();
        c.usb.redir = true;
        b.save(&c).unwrap();
        let plan = m
            .convert_plan(
                "bloc",
                Native,
                &ConvertOptions {
                    drop_snapshots: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(plan.possible(), "{:?}", plan.blockers);
        assert!(
            plan.warnings.iter().any(|w| w.contains("abandonné")),
            "{plan:?}"
        );
    }

    #[test]
    fn drop_snapshots_abandonne_sans_orphelin_et_revert_les_rend() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, _, snaps, _) = qemu_vm_snaps(d.path(), "drop");
        let current_avant = fs::read_to_string(b.snapshots_dir().join("current")).unwrap();
        let out = convert(
            &m,
            "drop",
            ConvertOptions {
                drop_snapshots: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out.dropped_snapshots.len(), 2);
        assert!(out.kept_snapshots.is_empty());
        // Aucune fiche, aucun fichier orphelin, instantané courant effacé.
        assert!(read_metas(&b).is_empty());
        assert!(!b.snapshot_dir(&snaps[0].id).exists());
        assert!(!b.snapshots_dir().join("current").exists());
        let restes: Vec<_> = fs::read_dir(b.snapshots_dir())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != ".lock")
            .collect();
        assert!(restes.is_empty(), "{restes:?}");
        // Le qcow2 d'origine (avec ses instantanés) et les fiches sont dans la sauvegarde.
        assert!(b.conversion_backup_dir().join("disk.qcow2").is_file());
        assert!(b
            .conversion_backup_dir()
            .join("snapshots")
            .join(&snaps[1].id)
            .join("meta.json")
            .is_file());
        // --revert : tout revient.
        m.revert_conversion("drop", &noop).unwrap();
        assert_eq!(read_metas(&b).len(), 2);
        assert_eq!(
            fs::read_to_string(b.snapshots_dir().join("current")).unwrap(),
            current_avant
        );
        assert_eq!(b.load().unwrap().backend, Qemu);
        assert!(!b.conversion_backup_dir().exists());
    }

    #[test]
    fn keep_snapshot_convertit_en_instantane_a_froid_natif() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, _, snaps, states) = qemu_vm_snaps(d.path(), "keep");
        // Garder un seul instantané sans --drop-snapshots : refusé (l'autre serait perdu).
        let opts = ConvertOptions {
            keep_snapshots: vec!["avant".into()],
            ..Default::default()
        };
        let e = convert(&m, "keep", opts.clone()).unwrap_err();
        assert!(e.to_string().contains("--drop-snapshots"), "{e}");
        assert!(b.snapshot_dir(&snaps[1].id).is_dir());
        // Clé inconnue.
        let e = convert(
            &m,
            "keep",
            ConvertOptions {
                keep_snapshots: vec!["zzz".into()],
                drop_snapshots: true,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(e.to_string().contains("aucun instantané"), "{e}");
        // Gardé par nom, avec abandon explicite de l'autre.
        let out = convert(
            &m,
            "keep",
            ConvertOptions {
                drop_snapshots: true,
                ..opts
            },
        )
        .unwrap();
        assert_eq!(out.kept_snapshots, vec!["avant".to_string()]);
        assert_eq!(out.dropped_snapshots, vec!["apres".to_string()]);
        // Le disque de l'instantané est celui de l'état d'avant, au format brut.
        let f = fv_backend::native_disk_snapshot_path(&b, &snaps[0].disk_snapshot).unwrap();
        assert_eq!(fs::read(&f).unwrap(), states[0]);
        // Fiche : à froid, provenance, plus de mémoire ; configuration de l'instantané native.
        let metas = read_metas(&b);
        assert_eq!(metas.len(), 1);
        let m0 = &metas[0];
        assert_eq!(
            (m0.id.as_str(), m0.kind, m0.vm_state),
            (snaps[0].id.as_str(), SnapshotKind::Cold, false)
        );
        let o = m0.converted_from.as_ref().expect("provenance");
        assert!(!o.memory_lost && o.from == "qemu-qcow2");
        let sc = VmBundle::at(b.snapshot_dir(&m0.id)).load().unwrap();
        assert!(sc.backend == Native && sc.firmware.ferrovisor);
        // Les fichiers UEFI et TPM de l'instantané sont gardés.
        assert!(b.snapshot_dir(&m0.id).join("efi-vars.fd").is_file());
        assert!(b.snapshot_dir(&m0.id).join("tpm").is_dir());
        // Plus de fiche de l'autre, ni de fichier de disque, ni d'instantané courant qui pointe vers lui.
        assert!(!b.snapshot_dir(&snaps[1].id).exists());
        assert!(!b.snapshots_dir().join("current").exists());
        // La liste de l'API (moteur natif simulé par les fichiers) ne montre aucune entrée orpheline.
        let tags: Vec<String> = fv_backend::native_disk_snapshot_path(&b, &m0.disk_snapshot)
            .map(|p| vec![p.file_name().unwrap().to_string_lossy().into_owned()])
            .unwrap();
        assert_eq!(tags, vec![format!("{}.disk.raw", m0.disk_snapshot)]);
        // --revert : fiches d'avant, plus de disque d'instantané natif.
        m.revert_conversion("keep", &noop).unwrap();
        assert!(!f.exists());
        let metas = read_metas(&b);
        assert_eq!(metas.len(), 2);
        assert!(metas
            .iter()
            .all(|x| x.converted_from.is_none() && x.kind == SnapshotKind::Cold));
        let sc = VmBundle::at(b.snapshot_dir(&snaps[0].id)).load().unwrap();
        assert_eq!(sc.backend, Qemu);
    }

    #[test]
    fn garder_tous_les_instantanes_n_exige_pas_drop() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, _, snaps, states) = qemu_vm_snaps(d.path(), "tous");
        let out = convert(
            &m,
            "tous",
            ConvertOptions {
                keep_snapshots: vec![snaps[0].id.clone(), "apres".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out.kept_snapshots.len(), 2);
        assert!(out.dropped_snapshots.is_empty());
        for (s, st) in snaps.iter().zip(&states) {
            let f = fv_backend::native_disk_snapshot_path(&b, &s.disk_snapshot).unwrap();
            assert_eq!(&fs::read(f).unwrap(), st);
        }
        // Le parent du second est resté le premier ; l'instantané courant aussi.
        let metas = read_metas(&b);
        assert_eq!(
            metas
                .iter()
                .find(|x| x.id == snaps[1].id)
                .unwrap()
                .parent
                .as_deref(),
            Some(snaps[0].id.as_str())
        );
        assert!(b.snapshots_dir().join("current").is_file());
    }

    #[test]
    fn le_parent_d_un_instantane_garde_saute_les_abandonnes() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, _, snaps, _) = qemu_vm_snaps(d.path(), "parent");
        // Garder le second seulement : son parent (le premier) est abandonné, il n'en a plus.
        convert(
            &m,
            "parent",
            ConvertOptions {
                keep_snapshots: vec!["apres".into()],
                drop_snapshots: true,
                ..Default::default()
            },
        )
        .unwrap();
        let metas = read_metas(&b);
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].id, snaps[1].id);
        assert_eq!(metas[0].parent, None);
        // Il était l'instantané courant : il le reste.
        assert_eq!(
            fs::read_to_string(b.snapshots_dir().join("current"))
                .unwrap()
                .trim(),
            snaps[1].id
        );
    }

    #[test]
    fn instantane_a_chaud_garde_perd_sa_memoire_et_le_dit() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, _, snaps, _) = qemu_vm_snaps(d.path(), "chaud");
        // La fiche du premier dit « à chaud » (état mémoire dans le qcow2).
        let mut meta = snaps[0].clone();
        meta.kind = SnapshotKind::Live;
        meta.vm_state = true;
        write_snapshot_meta(&b.snapshot_dir(&meta.id), &meta).unwrap();
        let plan = m
            .convert_plan(
                "chaud",
                Native,
                &ConvertOptions {
                    keep_snapshots: vec!["avant".into(), "apres".into()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(plan.possible(), "{:?}", plan.blockers);
        assert!(
            plan.warnings.iter().any(|w| w.contains("mémoire perdu")),
            "{plan:?}"
        );
        convert(
            &m,
            "chaud",
            ConvertOptions {
                keep_snapshots: vec!["avant".into(), "apres".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let metas = read_metas(&b);
        let o = metas.iter().find(|x| x.id == meta.id).unwrap();
        assert_eq!(o.kind, SnapshotKind::Cold);
        assert!(o.converted_from.as_ref().unwrap().memory_lost);
        assert!(o
            .converted_from
            .as_ref()
            .unwrap()
            .describe()
            .contains("mémoire perdu"));
    }

    #[test]
    fn instantane_sans_fiche_et_fiche_orpheline() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, _, snaps, _) = qemu_vm_snaps(d.path(), "orph");
        // Un instantané du qcow2 sans fiche : toujours abandonné, même si tout le reste est gardé.
        let (img, _, _) = qcow(&[&snaps[0].disk_snapshot, &snaps[1].disk_snapshot, "inconnu"]);
        fs::write(b.disk_path(), img).unwrap();
        let keep_all = ConvertOptions {
            keep_snapshots: vec!["avant".into(), "apres".into()],
            ..Default::default()
        };
        let plan = m.convert_plan("orph", Native, &keep_all).unwrap();
        assert!(!plan.possible());
        assert_eq!(plan.untracked_snapshots.len(), 1);
        let plan = m
            .convert_plan(
                "orph",
                Native,
                &ConvertOptions {
                    drop_snapshots: true,
                    ..keep_all.clone()
                },
            )
            .unwrap();
        assert!(plan.possible(), "{:?}", plan.blockers);
        // Fiche dont l'instantané n'existe plus dans le qcow2 : ne peut pas être gardée.
        fs::write(b.disk_path(), qcow(&[&snaps[0].disk_snapshot]).0).unwrap();
        let plan = m
            .convert_plan(
                "orph",
                Native,
                &ConvertOptions {
                    drop_snapshots: true,
                    ..keep_all
                },
            )
            .unwrap();
        assert!(
            plan.blockers.iter().any(|x| x.contains("n'existe plus")),
            "{:?}",
            plan.blockers
        );
    }

    #[test]
    fn un_dossier_inconnu_dans_snapshots_bloque() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, _) = qemu_vm(d.path(), "reste");
        fs::create_dir_all(b.snapshots_dir().join(".restore-backup")).unwrap();
        let plan = m
            .convert_plan("reste", Native, &ConvertOptions::default())
            .unwrap();
        assert!(
            plan.blockers.iter().any(|x| x.contains(".restore-backup")),
            "{:?}",
            plan.blockers
        );
    }

    #[test]
    fn gpu_virgl_exige_la_pile_3d_ou_gpu_virtio() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, _) = qemu_vm(d.path(), "gpu");
        let mut c = b.load().unwrap();
        c.display.gpu = GpuMode::Virgl;
        b.save(&c).unwrap();
        let plan = m
            .convert_plan("gpu", Native, &ConvertOptions::default())
            .unwrap();
        assert!(plan.warnings.iter().any(|w| w.contains("3D")), "{plan:?}");
        convert(
            &m,
            "gpu",
            ConvertOptions {
                gpu_virtio: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(b.load().unwrap().display.gpu, GpuMode::Virtio);
    }

    #[test]
    fn les_anciennes_fiches_restent_lisibles() {
        // Sans `converted_from` (instantané pris par Ferrovisor) ni `snapshot_tags` (sauvegarde
        // d'avant 17e) : lisibles tels quels, et le champ n'est pas écrit.
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, _) = qemu_vm(d.path(), "ancien");
        let s = m.take_snapshot("ancien", "s", "", &noop).unwrap();
        let json = fs::read_to_string(b.snapshot_dir(&s.id).join("meta.json")).unwrap();
        assert!(!json.contains("converted_from"), "{json}");
        let back: Snapshot = serde_json::from_str(&json).unwrap();
        assert!(back.converted_from.is_none());
        let meta: Meta = serde_json::from_str(
            r#"{"from":"qemu","to":"native","created_at":"2026-01-01T00:00:00Z","state":"complete"}"#,
        )
        .unwrap();
        assert!(meta.snapshot_tags.is_empty());
    }

    #[test]
    fn le_nouveau_disque_n_ecrase_jamais_un_fichier_existant() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, _) = qemu_vm(d.path(), "ecr");
        let qcow_avant = fs::read(b.disk_path()).unwrap();
        fs::write(b.raw_disk_path(), "precieux").unwrap();
        let e = convert(&m, "ecr", ConvertOptions::default()).unwrap_err();
        assert!(e.to_string().contains("existe déjà"), "{e}");
        assert_eq!(fs::read_to_string(b.raw_disk_path()).unwrap(), "precieux");
        assert_eq!(fs::read(b.disk_path()).unwrap(), qcow_avant);
    }

    #[test]
    fn la_progression_monte_jusqu_au_bout() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, _b, _) = qemu_vm(d.path(), "prog");
        let seen = std::sync::Mutex::new(Vec::<Progress>::new());
        m.convert_backend("prog", Native, ConvertOptions::default(), &|p| {
            seen.lock().unwrap().push(p)
        })
        .unwrap();
        let v = seen.into_inner().unwrap();
        assert!(v.iter().any(|p| p.phase == "Conversion du disque"));
        assert!(v.iter().any(|p| p.phase.contains("vérification")));
        assert_eq!(v.last().unwrap().phase, "Terminé");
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
    fn clone_d_une_vm_convertie_n_emporte_pas_la_sauvegarde() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake, b, _) = qemu_vm(d.path(), "src");
        convert(&m, "src", ConvertOptions::default()).unwrap();
        assert!(b.conversion_backup_dir().exists());
        let c = m
            .clone_vm("src", "copie", crate::CloneOptions::default(), &noop)
            .unwrap();
        assert!(!VmBundle::at(&c.path).conversion_backup_dir().exists());
        assert!(VmBundle::at(&c.path).raw_disk_path().is_file());
    }
}
