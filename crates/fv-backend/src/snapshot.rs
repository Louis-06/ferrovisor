//! Instantanés du disque et de la machine (QEMU) : `qemu-img snapshot` à froid, QMP
//! `snapshot-save` / `snapshot-load` / `snapshot-delete` à chaud (HVF : voir docs/phase-5a.md).

use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use fv_config::VmBundle;
use serde_json::{json, Value};

use crate::qemu::QmpSession;
use crate::{
    Backend, BackendError, DiskSnapshot, Progress, ProgressFn, QemuBackend, RunState, VmState,
};

/// Durée maximale d'un travail d'instantané (écriture de la mémoire sur disque).
const JOB_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Nom du périphérique (`-drive id=`) du disque système dans la ligne de commande QEMU.
const DISK_DEVICE: &str = "disk0";

/// Le message QMP décrit-il un appareil non migrable (donc un instantané à chaud impossible) ?
pub(crate) fn is_blocked_message(msg: &str) -> bool {
    let m = msg.to_lowercase();
    m.contains("migrat") || m.contains("blocked")
}

fn classify(msg: String) -> BackendError {
    if is_blocked_message(&msg) {
        BackendError::LiveSnapshotBlocked(msg)
    } else {
        BackendError::Qmp(msg)
    }
}

/// Extrait la liste des instantanés de la sortie JSON de `qemu-img info`.
pub(crate) fn parse_disk_snapshots(info: &Value) -> Vec<DiskSnapshot> {
    info["snapshots"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    Some(DiskSnapshot {
                        tag: s["name"].as_str()?.to_string(),
                        vm_state_size: s["vm-state-size"].as_u64().unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn file_len(path: &Path) -> u64 {
    path.metadata().map(|m| m.len()).unwrap_or(0)
}

impl QemuBackend {
    fn qemu_img_run(
        &self,
        args: &[&str],
        disk: &Path,
    ) -> Result<std::process::Output, BackendError> {
        let tools = self.tools()?;
        Command::new(&tools.qemu_img)
            .args(args)
            .arg(disk)
            .output()
            .map_err(|e| BackendError::io("lancement de qemu-img", e))
    }

    /// Instantanés internes du disque (`-U` : lecture possible VM en marche).
    pub(crate) fn disk_snapshots(
        &self,
        bundle: &VmBundle,
    ) -> Result<Vec<DiskSnapshot>, BackendError> {
        let out = self.qemu_img_run(&["info", "-U", "--output=json"], &bundle.disk_path())?;
        if !out.status.success() {
            return Err(BackendError::CommandFailed {
                program: "qemu-img info".into(),
                status: out.status.to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
        let v: Value = serde_json::from_slice(&out.stdout)
            .map_err(|e| BackendError::Qmp(format!("sortie qemu-img invalide : {e}")))?;
        Ok(parse_disk_snapshots(&v))
    }

    /// `qemu-img snapshot <flag> <tag>` sur un disque qu'aucun QEMU n'a ouvert.
    pub(crate) fn offline_snapshot_op(
        &self,
        bundle: &VmBundle,
        flag: &str,
        tag: &str,
    ) -> Result<(), BackendError> {
        // Jamais `qemu-img snapshot` sur un disque ouvert par QEMU (corruption possible).
        if self.status(bundle) != VmState::Stopped {
            return Err(BackendError::AlreadyRunning);
        }
        let out = self.qemu_img_run(&["snapshot", flag, tag], &bundle.disk_path())?;
        if out.status.success() {
            return Ok(());
        }
        Err(BackendError::CommandFailed {
            program: format!("qemu-img snapshot {flag}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        })
    }

    pub(crate) fn run_state(bundle: &VmBundle) -> Result<RunState, BackendError> {
        let v = Self::qmp_call(bundle, "query-status", None)?;
        Ok(RunState {
            running: v["running"].as_bool().unwrap_or(false),
            status: v["status"].as_str().unwrap_or("").to_string(),
        })
    }

    /// Nom du noeud bloc du disque système (les noms automatiques `#blockNNN` changent à chaque
    /// démarrage) : celui du `-drive id=disk0`, sinon le noeud qcow2 du fichier du bundle.
    fn disk_node(qmp: &mut QmpSession, bundle: &VmBundle) -> Result<String, BackendError> {
        let blocks = qmp.client.execute("query-block", None)?;
        let by_device = blocks.as_array().and_then(|a| {
            a.iter()
                .find(|b| b["device"] == DISK_DEVICE)
                .and_then(|b| b["inserted"]["node-name"].as_str())
        });
        if let Some(n) = by_device {
            return Ok(n.to_string());
        }
        let disk = bundle.disk_path();
        let nodes = qmp.client.execute("query-named-block-nodes", None)?;
        nodes
            .as_array()
            .and_then(|a| {
                a.iter()
                    .find(|n| n["drv"] == "qcow2" && n["file"].as_str() == disk.to_str())
            })
            .and_then(|n| n["node-name"].as_str())
            .map(str::to_string)
            .ok_or_else(|| BackendError::Qmp("noeud bloc du disque introuvable".into()))
    }

    /// Lance une commande QMP qui crée un travail, attend sa conclusion et le détruit.
    /// La lecture QMP a un long délai : pendant `snapshot-save`/`-load`, QEMU peut ne pas
    /// répondre tant que la mémoire n'est pas écrite ou relue.
    fn run_job(
        qmp: &mut QmpSession,
        command: &str,
        job_id: &str,
        args: &Value,
    ) -> Result<(), BackendError> {
        qmp.ctl
            .set_read_timeout(Some(JOB_TIMEOUT))
            .map_err(|e| BackendError::io("délai QMP", e))?;
        if let Err(e) = qmp.client.execute(command, Some(args)) {
            return Err(match e {
                BackendError::Qmp(m) => classify(m),
                other => other,
            });
        }
        let start = Instant::now();
        loop {
            let jobs = qmp.client.execute("query-jobs", None)?;
            let job = jobs
                .as_array()
                .and_then(|a| a.iter().find(|j| j["id"] == job_id))
                .cloned();
            match job {
                None => return Ok(()),
                Some(j) if matches!(j["status"].as_str(), Some("concluded" | "null")) => {
                    let _ = qmp
                        .client
                        .execute("job-dismiss", Some(&json!({ "id": job_id })));
                    return match j["error"].as_str() {
                        Some(e) => Err(classify(e.to_string())),
                        None => Ok(()),
                    };
                }
                Some(_) => {}
            }
            if start.elapsed() > JOB_TIMEOUT {
                return Err(BackendError::Timeout(format!(
                    "le travail {command} dure depuis plus de {} min",
                    JOB_TIMEOUT.as_secs() / 60
                )));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn job_id(prefix: &str, tag: &str) -> String {
        format!("fv-{prefix}-{tag}")
    }

    pub(crate) fn live_save(
        &self,
        bundle: &VmBundle,
        tag: &str,
        progress: ProgressFn<'_>,
    ) -> Result<u64, BackendError> {
        let memory_bytes = bundle.load()?.memory_mib.saturating_mul(1 << 20).max(1);
        let disk = bundle.disk_path();
        let before = file_len(&disk);
        let mut qmp = Self::qmp_session(bundle)?;
        let node = Self::disk_node(&mut qmp, bundle)?;
        let args = json!({
            "job-id": Self::job_id("save", tag),
            "tag": tag,
            "vmstate": node,
            "devices": [node],
        });
        progress(Progress::new("Enregistrement de la mémoire", Some(0.0)));
        let done = AtomicBool::new(false);
        let result = std::thread::scope(|scope| {
            // QEMU ne publie pas d'avancement (job 1/1) : on le déduit de la croissance du
            // qcow2 par rapport à la mémoire de la VM (estimation, plafonnée à 97 %).
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(250));
                    let grown = file_len(&disk).saturating_sub(before) as f64;
                    let f = (grown / memory_bytes as f64).min(0.97);
                    progress(Progress::new("Enregistrement de la mémoire", Some(f)));
                }
            });
            let r = Self::run_job(&mut qmp, "snapshot-save", &Self::job_id("save", tag), &args);
            done.store(true, Ordering::Relaxed);
            r
        });
        drop(qmp);
        if let Err(e) = result {
            // Un instantané partiel ne doit pas rester dans le qcow2.
            if self
                .disk_snapshots(bundle)
                .is_ok_and(|l| l.iter().any(|s| s.tag == tag))
            {
                let _ = self.live_delete(bundle, tag);
            }
            return Err(e);
        }
        progress(Progress::new("Enregistrement de la mémoire", Some(1.0)));
        Ok(self
            .disk_snapshots(bundle)?
            .into_iter()
            .find(|s| s.tag == tag)
            .map_or(0, |s| s.vm_state_size))
    }

    pub(crate) fn live_load(
        &self,
        bundle: &VmBundle,
        tag: &str,
        progress: ProgressFn<'_>,
    ) -> Result<(), BackendError> {
        let mut qmp = Self::qmp_session(bundle)?;
        let node = Self::disk_node(&mut qmp, bundle)?;
        let args = json!({
            "job-id": Self::job_id("load", tag),
            "tag": tag,
            "vmstate": node,
            "devices": [node],
        });
        progress(Progress::new("Restauration de la mémoire", None));
        Self::run_job(&mut qmp, "snapshot-load", &Self::job_id("load", tag), &args)?;
        drop(qmp);
        // Un hôte lancé avec `-S` reste en pause après le chargement : on le reprend.
        let st = Self::run_state(bundle)?;
        if !st.running && matches!(st.status.as_str(), "paused" | "prelaunch") {
            Self::qmp_call(bundle, "cont", None)?;
        }
        Self::wake_display(bundle);
        progress(Progress::new("Restauration de la mémoire", Some(1.0)));
        Ok(())
    }

    /// Réveille l'écran de Windows après un retour à chaud : si l'instantané a été pris (ou
    /// repris) alors que Windows avait éteint l'écran (veille de l'écran, quelques minutes
    /// d'inactivité), l'invité reste écran éteint (image noire, changements de résolution sans
    /// effet visible, premier appui sur le bouton ACPI absorbé par le réveil). Un simple appui
    /// sur Maj (sans effet dans Windows) le rallume ; sans écran éteint, il est inoffensif.
    /// Au mieux : une erreur n'invalide pas la restauration.
    fn wake_display(bundle: &VmBundle) {
        let key = |down: bool| json!({"type": "key", "data": {"down": down, "key": {"type": "qcode", "data": "shift"}}});
        std::thread::sleep(Duration::from_millis(300));
        let args = json!({"events": [key(true), key(false)]});
        if let Err(e) = Self::qmp_call(bundle, "input-send-event", Some(&args)) {
            tracing::warn!(%e, "réveil de l'écran après restauration : échec ignoré");
        }
    }

    pub(crate) fn live_delete(&self, bundle: &VmBundle, tag: &str) -> Result<(), BackendError> {
        let mut qmp = Self::qmp_session(bundle)?;
        let node = Self::disk_node(&mut qmp, bundle)?;
        let args = json!({
            "job-id": Self::job_id("del", tag),
            "tag": tag,
            "devices": [node],
        });
        Self::run_job(
            &mut qmp,
            "snapshot-delete",
            &Self::job_id("del", tag),
            &args,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyse_de_qemu_img_info() {
        let v = json!({
            "virtual-size": 1,
            "snapshots": [
                {"id": "1", "name": "a1b2c3d4", "vm-state-size": 106954752, "date-sec": 1},
                {"id": "2", "name": "e5f6a7b8", "vm-state-size": 0},
            ]
        });
        let l = parse_disk_snapshots(&v);
        assert_eq!(
            l,
            vec![
                DiskSnapshot {
                    tag: "a1b2c3d4".into(),
                    vm_state_size: 106_954_752
                },
                DiskSnapshot {
                    tag: "e5f6a7b8".into(),
                    vm_state_size: 0
                },
            ]
        );
        assert!(parse_disk_snapshots(&json!({"virtual-size": 1})).is_empty());
    }

    #[test]
    fn classement_des_erreurs_de_migration() {
        assert!(matches!(
            classify("State blocked by non-migratable device 'x'".into()),
            BackendError::LiveSnapshotBlocked(_)
        ));
        assert!(matches!(
            classify("Unknown section or instance".into()),
            BackendError::Qmp(_)
        ));
        assert!(is_blocked_message("Migration is disabled when VirtIO-FS"));
    }
}
