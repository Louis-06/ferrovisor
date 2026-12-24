//! Pause (VM figée, mémoire gardée) et suspension (mémoire écrite sur le disque, VM éteinte,
//! reprise au démarrage suivant).
//!
//! La suspension s'appuie sur l'instantané à chaud : la VM reste en pause entre l'écriture de la
//! mémoire et l'arrêt du moteur, le disque est donc exactement celui que la mémoire décrit. Le
//! fichier `suspended` du bundle en contient l'identifiant ; tant qu'il est là, rien ne doit
//! toucher au disque ([`OpLock::acquire`] refuse instantanés, clones et matériel).
//!
//! Impossible avec la 3D : l'état du moteur de rendu ne se sauvegarde pas, et couper la carte dans
//! Windows le temps de la suspension fait planter les logiciels (essayé : `neptune_umd_arm64.dll`).

use std::fs;
use std::path::PathBuf;

use fv_backend::{RunningVm, VmState};
use fv_config::{VmBundle, VmConfig};
use tracing::{info, warn};

use crate::fsutil::remove_any;
use crate::snapshot::{OpLock, SnapshotKind};
use crate::{CoreError, Manager, ProgressFn};

/// Nom interne de l'instantané : jamais affiché ([`Manager::snapshots`] le retire).
const SNAPSHOT_NAME: &str = "Suspension";

fn suspended_marker(bundle: &VmBundle) -> PathBuf {
    bundle.root().join("suspended")
}

/// Réglages de l'utilisateur, mis de côté le temps de relancer le matériel de la séance suspendue.
fn kept_config(bundle: &VmBundle) -> PathBuf {
    bundle.root().join("config.before-resume.json")
}

/// Reprise interrompue (arrêt brutal) : remet les réglages de l'utilisateur.
pub(crate) fn recover_session_config(bundle: &VmBundle) {
    let kept = kept_config(bundle);
    if kept.is_file() {
        if let Err(e) = fs::rename(&kept, bundle.config_path()) {
            warn!(%e, "réglages d'avant la reprise non remis");
        }
    }
}

fn paused_marker(bundle: &VmBundle) -> PathBuf {
    bundle.run_dir().join("paused")
}

/// Identifiant de l'état suspendu, s'il existe.
pub(crate) fn suspended_id(bundle: &VmBundle) -> Option<String> {
    let id = fs::read_to_string(suspended_marker(bundle)).ok()?;
    Some(id.trim().to_string())
}

/// La VM est-elle figée ? Le marqueur d'une séance précédente ne compte pas.
pub(crate) fn is_paused(bundle: &VmBundle, state: &VmState) -> bool {
    *state == VmState::Running && paused_marker(bundle).exists()
}

/// Pause décidée par `fv-vmm`, faute de place sur le disque du Mac (voir `diskfull.rs`).
pub(crate) fn paused_by_full_disk(bundle: &VmBundle) -> bool {
    fs::read_to_string(paused_marker(bundle)).is_ok_and(|s| s.trim() == "disk-full")
}

pub(crate) fn clear_paused(bundle: &VmBundle) {
    let _ = fs::remove_file(paused_marker(bundle));
}

/// Configuration de reprise : le matériel de la séance, avec ce qui peut changer sans que
/// l'invité voie un autre appareil (réseau auquel une même carte est reliée, dossier SMB).
fn session_hardware(session: &VmConfig, current: &VmConfig) -> VmConfig {
    let mut c = session.clone();
    let macs = |c: &VmConfig| -> Vec<String> {
        c.network.adapters.iter().map(|a| a.mac.clone()).collect()
    };
    if macs(session) == macs(current) {
        c.network = current.network.clone();
    }
    if current.is_windows() {
        c.sharing = current.sharing.clone();
    }
    c
}

impl Manager {
    /// Fige la VM : elle ne consomme plus de processeur mais garde sa mémoire.
    pub fn pause(&self, name: &str) -> Result<(), CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _lock = OpLock::acquire(&bundle, name)?;
        self.must_run(&bundle)?;
        self.backend.vm_pause(&bundle)?;
        fs::write(paused_marker(&bundle), "").map_err(|source| CoreError::Io {
            context: "enregistrement de la pause".into(),
            source,
        })
    }

    /// Relance une VM figée (sans effet sur une VM qui tourne).
    pub fn unpause(&self, name: &str) -> Result<(), CoreError> {
        let bundle = self.existing_bundle(name)?;
        self.must_run(&bundle)?;
        self.unpause_bundle(&bundle)
    }

    pub(crate) fn unpause_bundle(&self, bundle: &VmBundle) -> Result<(), CoreError> {
        if is_paused(bundle, &self.backend.status(bundle)) {
            self.backend.vm_resume(bundle)?;
            clear_paused(bundle);
            self.sync_guest_clock(bundle);
        }
        Ok(())
    }

    fn must_run(&self, bundle: &VmBundle) -> Result<(), CoreError> {
        match self.backend.status(bundle) {
            VmState::Running => Ok(()),
            _ => Err(CoreError::Suspend("la VM n'est pas en marche".into())),
        }
    }

    /// La VM peut-elle être suspendue ? `Err(raison)` sinon.
    pub fn suspend_support(&self, name: &str) -> Result<(), String> {
        let bundle = self.existing_bundle(name).map_err(|e| e.to_string())?;
        self.backend.live_snapshot_support(&bundle)
    }

    /// Écrit la mémoire de la VM sur le disque puis l'éteint. Sur échec, la VM continue.
    pub fn suspend(&self, name: &str, progress: ProgressFn<'_>) -> Result<(), CoreError> {
        let bundle = self.existing_bundle(name)?;
        self.refuse_legacy(&bundle)?;
        let _lock = OpLock::acquire(&bundle, name)?;
        self.must_run(&bundle)?;
        let config = bundle.load()?;
        if crate::snapshot::unattended_install_running(&config) {
            return Err(CoreError::Suspend(
                "l'installation automatique est en cours : attendez qu'elle soit terminée".into(),
            ));
        }
        if let Err(why) = self.backend.live_snapshot_support(&bundle) {
            return Err(CoreError::Suspend(format!(
                "cette VM ne peut pas être suspendue : {why}. Vous pouvez la mettre en pause"
            )));
        }
        let was_paused = is_paused(&bundle, &self.backend.status(&bundle));
        // Mise en pause ici : `take_live` ne relance que ce qu'il a figé lui-même.
        if !was_paused {
            self.backend.vm_pause(&bundle)?;
        }
        let saved = self
            .take_live(&bundle, &config, SNAPSHOT_NAME, "", progress)
            .and_then(|meta| {
                let session = bundle.session_config();
                if session.is_file() {
                    let _ = fs::copy(session, bundle.snapshot_dir(&meta.id).join("config.json"));
                }
                fs::write(suspended_marker(&bundle), &meta.id).map_err(|source| {
                    let _ = remove_any(&bundle.snapshot_dir(&meta.id));
                    let _ = self
                        .backend
                        .live_snapshot_delete(&bundle, &meta.disk_snapshot);
                    CoreError::Io {
                        context: "enregistrement de la suspension".into(),
                        source,
                    }
                })
            });
        if let Err(e) = saved {
            if !was_paused {
                let _ = self.backend.vm_resume(&bundle);
            }
            return Err(e);
        }
        // Immédiat : l'invité est figé, il ne répondrait pas à une demande d'extinction.
        if let Err(e) = self.backend.stop(&bundle, false) {
            // Une VM encore en marche rendrait la mémoire enregistrée fausse.
            self.drop_suspended(&bundle);
            if !was_paused {
                let _ = self.backend.vm_resume(&bundle);
            }
            return Err(e.into());
        }
        clear_paused(&bundle);
        info!(vm = name, "VM suspendue");
        Ok(())
    }

    /// Reprend une VM suspendue. Sur échec, elle reste suspendue : l'utilisateur peut réessayer
    /// ou abandonner sa mémoire ([`Manager::discard_suspended`]). Verrou d'opération tenu.
    pub(crate) fn resume_suspended(
        &self,
        bundle: &VmBundle,
        name: &str,
        id: &str,
    ) -> Result<RunningVm, CoreError> {
        let failed = |why: String| {
            CoreError::Suspend(format!(
                "la VM n'a pas pu reprendre : {why}. Réessayez, ou abandonnez l'état suspendu \
                 pour la démarrer normalement (le travail non enregistré sera perdu)"
            ))
        };
        let meta = crate::snapshot::read_metas(bundle)
            .into_iter()
            .find(|m| m.id == id && m.kind == SnapshotKind::Live)
            .ok_or_else(|| failed("la mémoire enregistrée est introuvable".into()))?;
        // Le matériel doit être celui de la séance suspendue ; les réglages modifiés depuis
        // reviennent aussitôt après et compteront au prochain vrai démarrage.
        let current = bundle.load()?;
        // Un micro coupé pendant la suspension ne se rallume pas tout seul.
        if meta.hardware.as_ref().is_some_and(|h| h.mic) && !(current.audio && current.mic) {
            return Err(failed(
                "micro coupé depuis : réactivez-le pour reprendre cette séance".into(),
            ));
        }
        let session = VmBundle::at(bundle.snapshot_dir(id)).load().ok();
        if let Some(s) = &session {
            let kept = kept_config(bundle);
            let tmp = kept.with_extension("tmp");
            fs::copy(bundle.config_path(), &tmp)
                .and_then(|_| fs::rename(&tmp, &kept))
                .map_err(|source| CoreError::Io {
                    context: "sauvegarde des réglages".into(),
                    source,
                })?;
            bundle.save(&session_hardware(s, &current))?;
        }
        let resumed = self.reload_memory(bundle, &meta, &current, &|_| {});
        bundle.save(&current)?;
        let _ = remove_any(&kept_config(bundle));
        let vm = resumed.map_err(failed)?;
        self.drop_suspended(bundle);
        self.sync_guest_clock(bundle);
        info!(vm = name, "VM suspendue reprise");
        Ok(vm)
    }

    /// Abandonne l'état suspendu : la VM démarrera comme après une coupure de courant.
    pub fn discard_suspended(&self, name: &str) -> Result<(), CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _lock = OpLock::acquire_suspended(&bundle, name)?;
        self.drop_suspended(&bundle);
        Ok(())
    }

    /// Le marqueur part en premier : une mémoire déjà consommée ne doit jamais être rechargée sur
    /// un disque qui a évolué depuis.
    fn drop_suspended(&self, bundle: &VmBundle) {
        let Some(id) = suspended_id(bundle) else {
            return;
        };
        if let Err(e) = fs::remove_file(suspended_marker(bundle)) {
            warn!(%e, "état suspendu non effacé");
            return;
        }
        let valid = id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit());
        if valid {
            let _ = remove_any(&bundle.snapshot_dir(&id));
            self.drop_disk_snapshot(bundle, &id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{self, req};
    use crate::{HardwareUpdate, RestoreOptions};

    fn setup() -> (tempfile::TempDir, Manager, testutil::FakeBackend, VmBundle) {
        let d = tempfile::tempdir().unwrap();
        let (m, fake) = testutil::manager(d.path());
        m.create(req("k")).unwrap();
        let b = m.existing_bundle("k").unwrap();
        fs::write(b.efi_vars_path(), "efi").unwrap();
        fs::create_dir_all(b.tpm_dir()).unwrap();
        m.start("k").unwrap();
        (d, m, fake, b)
    }

    #[test]
    fn suspend_puis_reprend_sans_laisser_d_instantane() {
        let (_d, m, _fake, b) = setup();
        m.suspend("k", &|_| {}).unwrap();
        let i = m.get("k").unwrap();
        assert_eq!(i.state, VmState::Stopped);
        assert!(i.suspended);
        assert!(m.snapshots("k").unwrap().is_empty(), "état interne caché");
        // Rien ne touche au disque d'une VM suspendue.
        let up = HardwareUpdate {
            disk_gib: Some(9),
            ..Default::default()
        };
        assert!(matches!(
            m.update_hardware("k", &up),
            Err(CoreError::Suspend(_))
        ));
        assert!(matches!(
            m.take_snapshot("k", "x", "", &|_| {}),
            Err(CoreError::Suspend(_))
        ));
        assert!(matches!(
            m.restore_snapshot("k", "x", RestoreOptions::default(), &|_| {}),
            Err(CoreError::Suspend(_))
        ));
        m.start("k").unwrap();
        let i = m.get("k").unwrap();
        assert_eq!(i.state, VmState::Running);
        assert!(!i.suspended && !i.paused);
        assert!(crate::snapshot::read_metas(&b).is_empty());
    }

    #[test]
    fn reglages_changes_pendant_la_seance_gardes_pour_la_suite() {
        let (_d, m, _fake, b) = setup();
        fs::create_dir_all(b.run_dir()).unwrap();
        fs::copy(b.config_path(), b.session_config()).unwrap();
        let old = b.load().unwrap();
        let mut c = old.clone();
        c.audio = !c.audio;
        b.save(&c).unwrap();
        assert_eq!(session_hardware(&old, &c).audio, old.audio);
        m.suspend("k", &|_| {}).unwrap();
        m.start("k").unwrap();
        assert_eq!(b.load().unwrap().audio, c.audio);
    }

    #[test]
    fn echec_de_suspension_laisse_la_vm_en_marche() {
        let (_d, m, fake, b) = setup();
        fake.fail("live_save");
        assert!(m.suspend("k", &|_| {}).is_err());
        assert_eq!(m.get("k").unwrap().state, VmState::Running);
        assert!(!fake.is_paused());
        assert_eq!(suspended_id(&b), None);
    }

    #[test]
    fn echec_de_reprise_garde_l_etat_puis_abandon() {
        let (_d, m, fake, b) = setup();
        m.suspend("k", &|_| {}).unwrap();
        fake.fail("live_load");
        assert!(matches!(m.start("k"), Err(CoreError::Suspend(_))));
        assert!(m.get("k").unwrap().suspended, "réessai possible");
        fake.clear_failures();
        m.discard_suspended("k").unwrap();
        assert!(!m.get("k").unwrap().suspended);
        assert!(crate::snapshot::read_metas(&b).is_empty());
        m.start("k").unwrap();
    }

    #[test]
    fn pause_et_reprise() {
        let (_d, m, fake, _b) = setup();
        m.pause("k").unwrap();
        assert!(fake.is_paused() && m.get("k").unwrap().paused);
        m.unpause("k").unwrap();
        assert!(!fake.is_paused() && !m.get("k").unwrap().paused);
        // Une VM figée s'arrête quand même : elle est relancée d'abord.
        m.pause("k").unwrap();
        m.stop("k", true).unwrap();
        assert!(!fake.is_paused());
    }
}
