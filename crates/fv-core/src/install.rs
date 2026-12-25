//! Installation automatique « en un clic » (phase 12b) : détection de la fin réelle de
//! l'installation, éjection de l'ISO et redémarrage dans la configuration normale.
//!
//! # Signal de fin
//!
//! L'`autounattend` enchaîne `Installer.cmd /silent` (pilotes, puis agent, puis service de
//! résolution) et `shutdown /s`. Deux faits, tous deux **durables sur disque** (donc lisibles par
//! n'importe quel processus, même après la mort de celui qui a lancé la VM), disent que la VM
//! vient de finir son installation :
//!
//! 1. l'agent invité s'est annoncé pendant la séance (`run/agent-seen`, posé par le relais
//!    d'agent) : Setup, les deux redémarrages, l'OOBE, l'ouverture de session et l'installation
//!    de l'agent par `Installer.cmd` ont eu lieu ;
//! 2. l'hôte n'a demandé aucun arrêt pendant la séance (`run/stop-requested`, posé par
//!    `Backend::stop` avant tout arrêt, ACPI ou forcé) : la VM s'est donc éteinte **d'elle-même**,
//!    par le `shutdown /s` final.
//!
//! Un arrêt forcé, une fermeture, une coupure ou un plantage de Setup n'ont jamais les deux.
//! Les marqueurs sont effacés au démarrage de la VM, conservés à son arrêt.
//!
//! La phase se déduit de ces marqueurs, de la configuration (`unattended`, ISO présente) et de
//! l'état de la VM : aucun état à synchroniser, aucun processus à garder en vie.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use fv_backend::{RunningVm, VmState};
use fv_config::{VmBundle, VmConfig};
use serde::Serialize;
use tracing::{info, warn};

use crate::{CoreError, Manager, VmInfo};

/// Étape de l'installation automatique d'une VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallPhase {
    /// Pas d'installation automatique (VM classique, ou ISO déjà éjectée).
    None,
    /// Installation automatique prête à démarrer, ou interrompue (arrêt forcé, plantage) : un
    /// nouveau démarrage la relance sur le disque tel qu'il est.
    Pending,
    /// La VM tourne : Setup, puis `Installer.cmd`.
    Installing,
    /// La VM s'est éteinte d'elle-même, installation terminée, ISO encore attachée : l'éjection et
    /// le redémarrage sont à faire (fait tout seul par `start`, `fvctl start` et l'app).
    Finalizing,
    /// Installation Linux : l'installateur a signalé un échec (journal série conservé).
    Failed,
    /// Installation Linux : aucun résultat dans le délai imparti.
    TimedOut,
}

impl InstallPhase {
    /// Texte pour une VM précise (Windows ou Linux).
    pub fn label_for(self, config: &VmConfig, bundle: &VmBundle) -> Option<String> {
        if config.is_linux() {
            return crate::linux_install::progress_label(config, bundle, self);
        }
        self.label().map(str::to_string)
    }

    /// Texte court, en français, pour la fiche VM et `fvctl status`.
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Pending => Some(
                "installation automatique de Windows prête, ou interrompue (le prochain démarrage \
                 la relance depuis le début)",
            ),
            Self::Installing => Some("installation de Windows en cours…"),
            Self::Finalizing => Some("finalisation : éjection de l'ISO et redémarrage"),
            Self::Failed => Some("l'installation automatique a échoué"),
            Self::TimedOut => Some("l'installation automatique n'a pas abouti dans le délai"),
        }
    }
}

/// Phase d'après la configuration, l'état de la VM et les marqueurs du bundle.
pub fn phase_of(config: &VmConfig, bundle: &VmBundle, state: &VmState) -> InstallPhase {
    if config.is_linux() {
        return if crate::linux_install::applies(config) {
            crate::linux_install::phase_of(config, bundle, state)
        } else {
            InstallPhase::None
        };
    }
    if !config.unattended || config.install_iso.is_none() {
        return InstallPhase::None;
    }
    match *state {
        VmState::Stopped => {
            if bundle.agent_seen_marker().exists() && !bundle.stop_requested_marker().exists() {
                InstallPhase::Finalizing
            } else {
                InstallPhase::Pending
            }
        }
        _ => InstallPhase::Installing,
    }
}

/// Événement de [`Manager::supervise_install`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallEvent {
    /// La VM installe Windows.
    Installing,
    /// Installation terminée : éjection de l'ISO.
    Finalizing,
    /// ISO éjectée : redémarrage dans la configuration normale.
    Restarting,
    /// Installation Linux : nouvelle étape annoncée par l'installateur (texte de progression).
    Progress(String),
}

/// Issue de [`Manager::supervise_install`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallOutcome {
    /// La VM n'a pas d'installation automatique en cours.
    NotApplicable,
    /// Installation finie, ISO éjectée, VM redémarrée.
    Completed,
    /// La VM s'est arrêtée sans finir (arrêt forcé, plantage) : l'ISO reste attachée.
    Interrupted,
    /// Surveillance annulée par l'appelant (la VM continue).
    Cancelled,
    /// Installation Linux : échec signalé par l'installateur (journal série conservé).
    Failed,
    /// Installation Linux : délai dépassé sans résultat.
    TimedOut,
}

impl Manager {
    /// Phase d'installation automatique d'une VM.
    pub fn install_phase(&self, name: &str) -> Result<InstallPhase, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let config = bundle.load()?;
        Ok(phase_of(&config, &bundle, &self.backend.status(&bundle)))
    }

    /// Attend que l'agent s'annonce (séance courante) ; `false` au délai ou si la VM s'arrête.
    pub fn wait_agent_seen(&self, name: &str, timeout: Duration) -> Result<bool, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let start = Instant::now();
        loop {
            if bundle.agent_seen_marker().exists() {
                return Ok(true);
            }
            if self.backend.status(&bundle) == VmState::Stopped || start.elapsed() >= timeout {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Installation automatique interrompue (arrêt forcé, plantage) et déjà écrite sur le disque :
    /// Setup, relancé sur ce disque, s'arrête sur « Il semble que vous ayez lancé une mise à
    /// niveau… » (une boîte de dialogue que personne ne valide) ; le disque est donc vidé (un
    /// nouveau disque vierge, même taille) avant de relancer l'installation, que l'`autounattend`
    /// aurait de toute façon effacé (`WillWipeDisk`). Ne touche que `phase == Pending` avec ISO
    /// encore attachée : une installation terminée est d'abord finalisée (jamais vidée).
    pub(crate) fn reset_interrupted_install(&self, bundle: &VmBundle) -> Result<(), CoreError> {
        let config = bundle.load()?;
        if !self.is_interrupted_install(bundle, &config) {
            return Ok(());
        }
        warn!(name = %config.name, "installation interrompue : disque vidé avant la relance");
        self.wipe_install_disk(bundle, &config)
    }

    /// Le prochain démarrage videra-t-il le disque ? À confirmer par l'utilisateur : il a pu
    /// terminer l'installation à la main.
    pub fn start_erases_disk(&self, name: &str) -> Result<bool, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let config = bundle.load()?;
        Ok(self.is_interrupted_install(&bundle, &config))
    }

    fn is_interrupted_install(&self, bundle: &VmBundle, config: &VmConfig) -> bool {
        phase_of(config, bundle, &self.backend.status(bundle)) == InstallPhase::Pending
            // Garde-fou : l'agent s'est annoncé, donc Windows est installé ; jamais d'effacement.
            && !bundle.agent_seen_marker().exists()
            && self.backend.disk_usage_bytes(bundle).unwrap_or(0) >= crate::AUTOKEY_DISK_THRESHOLD
    }

    /// Remplace le disque par un disque vierge de même taille.
    pub(crate) fn wipe_install_disk(
        &self,
        bundle: &VmBundle,
        config: &VmConfig,
    ) -> Result<(), CoreError> {
        let path = bundle.raw_disk_path();
        std::fs::remove_file(&path).map_err(|e| CoreError::Io {
            context: format!("remise à zéro du disque {}", path.display()),
            source: e,
        })?;
        crate::create_sparse_raw_disk(&path, config.disk_gib)
    }

    /// Garde le journal série de la séance précédente (le moteur le recrée au démarrage).
    pub(crate) fn keep_previous_install_log(&self, bundle: &VmBundle) {
        let log = bundle.serial_log();
        if log.metadata().is_ok_and(|m| m.len() > 0) {
            let _ = std::fs::create_dir_all(bundle.logs_dir());
            let _ = std::fs::copy(&log, bundle.install_previous_log());
        }
    }

    /// Éjecte ce qui ne sert plus une fois Windows installé : ISO d'installation, média
    /// `autounattend` et média des outils (pilotes et agent sont dans Windows). Refusé hors de la
    /// phase [`InstallPhase::Finalizing`] : un arrêt forcé ne doit jamais éjecter. En cas
    /// d'échec la configuration n'a pas changé (la phase reste `Finalizing`, on peut réessayer).
    pub fn finalize_install(&self, name: &str) -> Result<VmInfo, CoreError> {
        self.finalize_install_inner(name, false)
    }

    /// Éjection après un arrêt demandé par l'hôte alors que l'agent s'était annoncé (voir
    /// [`Manager::start_with`]).
    pub(crate) fn finalize_install_after_host_stop(&self, name: &str) -> Result<VmInfo, CoreError> {
        self.finalize_install_inner(name, true)
    }

    /// `windows_installed` : l'agent s'est annoncé lors de la dernière séance mais l'hôte a
    /// demandé l'arrêt (l'utilisateur a éteint la VM avant l'extinction finale de l'installation).
    /// Windows est alors installé : on éjecte au démarrage suivant, au lieu de laisser la VM en
    /// « installation » et de risquer d'effacer un disque déjà utilisé.
    fn finalize_install_inner(
        &self,
        name: &str,
        windows_installed: bool,
    ) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        let phase = phase_of(&config, &bundle, &self.backend.status(&bundle));
        let accepted = phase == InstallPhase::Finalizing
            || (windows_installed
                && phase == InstallPhase::Pending
                && bundle.agent_seen_marker().exists());
        if !accepted {
            return Err(CoreError::Install(format!(
                "l'installation de « {name} » n'est pas terminée (état : {phase:?}) : rien n'est éjecté"
            )));
        }
        // Les fichiers d'abord : si l'écriture de la configuration échoue ensuite, `prepare`
        // régénère le média au prochain démarrage et la phase reste `Finalizing`.
        crate::remove_unattend(&bundle)
            .map_err(|e| CoreError::Install(format!("éjection du média autounattend : {e}")))?;
        if config.is_linux() {
            // Média de réponses (hachage du mot de passe) : écrasé puis supprimé, sans attendre.
            if !crate::wipe_and_remove(&bundle.answers_iso()) {
                return Err(CoreError::Install(
                    "suppression du média de réponses impossible".into(),
                ));
            }
            let _ = std::fs::remove_file(bundle.linux_install_state());
        }
        config.install_iso = None;
        config.tools_media = false;
        bundle
            .save(&config)
            .map_err(|e| CoreError::Install(format!("enregistrement de la configuration : {e}")))?;
        info!(%name, "installation terminée : ISO, média de réponses et outils éjectés");
        self.info(bundle)
    }

    /// Finit l'installation : éjection ([`Manager::finalize_install`]) puis démarrage dans la
    /// configuration normale (virtio-gpu, sans lecteur de CD). Une seule tentative, jamais de
    /// boucle : si le redémarrage échoue, Windows reste installé, l'ISO éjectée, la VM arrêtée, et
    /// l'erreur le dit.
    pub fn complete_install(&self, name: &str) -> Result<RunningVm, CoreError> {
        self.finalize_install(name)?;
        self.start(name).map_err(|e| {
            CoreError::Install(format!(
                "Windows est installé et l'ISO éjectée, mais le redémarrage a échoué : {e}. \
                 Relancez la VM (fvctl start {name})."
            ))
        })
    }

    /// Surveille l'installation automatique jusqu'au bout : attend l'extinction de la VM, puis,
    /// si l'installation est terminée, éjecte et redémarre. Bloquant ; `poll` espace les lectures.
    /// Utilisable par n'importe quel processus et reprenable à tout moment (l'état est sur
    /// disque) : `fvctl start` s'en sert, l'app fait la même chose depuis son rafraîchissement.
    pub fn supervise_install(
        &self,
        name: &str,
        poll: Duration,
        cancel: &AtomicBool,
        mut on_event: impl FnMut(InstallEvent),
    ) -> Result<InstallOutcome, CoreError> {
        let mut announced = false;
        let mut last_detail = String::new();
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Ok(InstallOutcome::Cancelled);
            }
            match self.install_phase(name)? {
                InstallPhase::None => {
                    return Ok(if announced {
                        InstallOutcome::Completed
                    } else {
                        InstallOutcome::NotApplicable
                    })
                }
                InstallPhase::Pending => return Ok(InstallOutcome::Interrupted),
                InstallPhase::Failed => return Ok(InstallOutcome::Failed),
                InstallPhase::TimedOut => return Ok(InstallOutcome::TimedOut),
                InstallPhase::Installing => {
                    if !announced {
                        announced = true;
                        on_event(InstallEvent::Installing);
                    }
                    if let Ok(i) = self.get(name) {
                        if let Some(d) = i.install_detail.filter(|d| *d != last_detail) {
                            last_detail = d.clone();
                            on_event(InstallEvent::Progress(d));
                        }
                    }
                    std::thread::sleep(poll);
                }
                InstallPhase::Finalizing => {
                    on_event(InstallEvent::Finalizing);
                    self.finalize_install(name)?;
                    on_event(InstallEvent::Restarting);
                    if let Err(e) = self.start(name) {
                        warn!(%e, "redémarrage après installation impossible");
                        return Err(CoreError::Install(format!(
                            "le système est installé et l'ISO éjectée, mais le redémarrage a échoué : \
                             {e}. Relancez la VM (fvctl start {name})."
                        )));
                    }
                    return Ok(InstallOutcome::Completed);
                }
            }
        }
    }

    /// Installation Linux en échec, en délai dépassé ou interrompue : repart de zéro (disque
    /// vierge, minuteur remis à zéro) et relance la VM. La VM est arrêtée de force si elle tourne.
    pub fn retry_install(&self, name: &str) -> Result<RunningVm, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let config = bundle.load()?;
        if !crate::linux_install::applies(&config) {
            return Err(CoreError::Install(format!(
                "« {name} » n'a pas d'installation automatique Linux à reprendre"
            )));
        }
        if !bundle.answers_iso().is_file() {
            return Err(CoreError::Install(
                "le média de réponses n'existe plus : reprenez en manuel (fvctl install NOM manual)"
                    .into(),
            ));
        }
        let phase = self.install_phase(name)?;
        if !matches!(
            phase,
            InstallPhase::Failed | InstallPhase::TimedOut | InstallPhase::Pending
        ) {
            return Err(CoreError::Install(format!(
                "l'installation de « {name} » n'est pas en échec (état : {phase:?})"
            )));
        }
        if self.backend.status(&bundle) != VmState::Stopped {
            self.stop(name, false)?;
        }
        self.keep_previous_install_log(&bundle);
        let _ = std::fs::remove_file(bundle.serial_log());
        self.wipe_install_disk(&bundle, &config)?;
        if let Some(mut st) = crate::linux_install::load(&bundle) {
            st.started_at = None;
            let _ = crate::linux_install::save(&bundle, &st);
        }
        self.start(name)
    }

    /// Abandonne l'installation automatique d'une VM Linux : arrête la VM si besoin, efface le
    /// média de réponses (hachage du mot de passe), remet un disque vierge et repasse en
    /// installation assistée : l'ISO reste attachée, le prochain démarrage ouvre le menu normal
    /// de l'installateur. Sert à l'annulation et à la reprise en manuel.
    pub fn revert_to_manual(&self, name: &str) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        if !crate::linux_install::applies(&config) {
            return Err(CoreError::Install(format!(
                "« {name} » n'a pas d'installation automatique Linux en cours"
            )));
        }
        // Terminée mais pas encore finalisée : le disque contient le système installé.
        if self.install_phase(name)? == InstallPhase::Finalizing {
            return Err(CoreError::Install(format!(
                "l'installation de « {name} » est terminée : `fvctl start {name}` la finalise (disque \
                 conservé)"
            )));
        }
        if self.backend.status(&bundle) != VmState::Stopped {
            self.stop(name, false)?;
        }
        self.keep_previous_install_log(&bundle);
        if !crate::wipe_and_remove(&bundle.answers_iso()) {
            return Err(CoreError::Install(
                "suppression du média de réponses impossible".into(),
            ));
        }
        let _ = std::fs::remove_file(bundle.linux_install_state());
        self.wipe_install_disk(&bundle, &config)?;
        config.unattended = false;
        bundle.save(&config)?;
        info!(%name, "installation automatique abandonnée : installation assistée");
        self.info(bundle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::FakeBackend;
    use crate::CreateRequest;
    use std::fs;

    struct Rig {
        _d: tempfile::TempDir,
        fake: FakeBackend,
        m: Manager,
        b: VmBundle,
    }

    fn rig(unattended: bool) -> Rig {
        let d = tempfile::tempdir().unwrap();
        let fake = FakeBackend::default();
        let m = Manager::with_backend(d.path().join("VMs"), Box::new(fake.clone()));
        let iso = d.path().join("w.iso");
        fs::write(&iso, b"iso").unwrap();
        let info = m
            .create(CreateRequest {
                name: "w".into(),
                iso: Some(iso),
                cpus: Some(1),
                memory_mib: Some(512),
                disk_gib: Some(1),
                no_disk: true,
                unattended,
                ..Default::default()
            })
            .unwrap();
        let b = VmBundle::at(&info.path);
        fs::create_dir_all(b.run_dir()).unwrap();
        // Média autounattend et outils, comme après `fvctl create --unattended`.
        fs::create_dir_all(b.unattend_dir()).unwrap();
        fs::write(b.unattend_xml(), "x").unwrap();
        fs::write(b.unattend_iso(), "x").unwrap();
        let mut c = b.load().unwrap();
        c.tools_media = true;
        b.save(&c).unwrap();
        Rig { _d: d, fake, m, b }
    }

    impl Rig {
        fn phase(&self) -> InstallPhase {
            self.m.install_phase("w").unwrap()
        }
        fn marks(&self, agent: bool, stop: bool) {
            let _ = fs::remove_file(self.b.agent_seen_marker());
            let _ = fs::remove_file(self.b.stop_requested_marker());
            if agent {
                fs::write(self.b.agent_seen_marker(), "").unwrap();
            }
            if stop {
                fs::write(self.b.stop_requested_marker(), "").unwrap();
            }
        }
    }

    #[test]
    fn phases_selon_l_etat_et_les_marqueurs() {
        let r = rig(true);
        assert_eq!(r.phase(), InstallPhase::Pending, "prête, jamais démarrée");
        r.m.start("w").unwrap();
        assert_eq!(r.phase(), InstallPhase::Installing);
        // Éteinte sans agent vu (plantage de Setup, coupure) : pas terminée.
        r.fake.set_running(false);
        assert_eq!(r.phase(), InstallPhase::Pending);
        // Agent vu et extinction venue de l'invité : terminée.
        r.marks(true, false);
        assert_eq!(r.phase(), InstallPhase::Finalizing);
        // Agent vu mais arrêt demandé par l'hôte (stop --force, fermeture) : jamais terminée.
        r.marks(true, true);
        assert_eq!(r.phase(), InstallPhase::Pending);
        // Arrêt demandé sans agent vu.
        r.marks(false, true);
        assert_eq!(r.phase(), InstallPhase::Pending);
    }

    #[test]
    fn sans_installation_automatique_aucune_phase() {
        let r = rig(false);
        r.marks(true, false);
        assert_eq!(r.phase(), InstallPhase::None, "installation assistée");
        let r = rig(true);
        r.m.eject("w").unwrap();
        r.marks(true, false);
        assert_eq!(r.phase(), InstallPhase::None, "ISO déjà éjectée");
    }

    #[test]
    fn finalisation_ejecte_tout_et_refuse_un_arret_force() {
        let r = rig(true);
        r.marks(true, true);
        let e = r.m.finalize_install("w").unwrap_err();
        assert!(matches!(e, CoreError::Install(_)), "{e}");
        let c = r.b.load().unwrap();
        assert!(
            c.install_iso.is_some() && c.tools_media,
            "rien n'est éjecté"
        );
        assert!(r.b.unattend_iso().exists());

        r.marks(true, false);
        let info = r.m.finalize_install("w").unwrap();
        assert!(info.config.install_iso.is_none());
        assert!(!info.config.tools_media);
        assert_eq!(info.install, InstallPhase::None);
        assert!(!r.b.unattend_iso().exists() && !r.b.unattend_dir().exists());
    }

    #[test]
    fn rattrapage_au_demarrage_sans_superviseur() {
        let r = rig(true);
        r.marks(true, false);
        assert_eq!(r.phase(), InstallPhase::Finalizing);
        r.m.start("w").unwrap();
        let c = r.b.load().unwrap();
        assert!(c.install_iso.is_none() && !c.tools_media);
        assert!(r.fake.log().contains(&"start".to_string()));
        assert_eq!(r.phase(), InstallPhase::None);
    }

    #[test]
    fn demarrage_apres_arret_force_n_ejecte_pas() {
        let r = rig(true);
        r.marks(false, true);
        r.m.start("w").unwrap();
        assert!(r.b.load().unwrap().install_iso.is_some());
        assert_eq!(r.phase(), InstallPhase::Installing);
    }

    #[test]
    fn arret_demande_apres_l_agent_ejecte_au_demarrage_suivant_sans_effacer() {
        // Windows installé (agent vu), mais l'utilisateur a éteint la VM avant l'extinction
        // finale : le démarrage suivant éjecte l'ISO et ne vide jamais le disque.
        let r = rig(true);
        let disk = r.b.raw_disk_path();
        fs::write(&disk, vec![1u8; 4096]).unwrap();
        r.marks(true, true);
        assert_eq!(r.phase(), InstallPhase::Pending);
        r.m.start("w").unwrap();
        let c = r.b.load().unwrap();
        assert!(c.install_iso.is_none() && !c.tools_media, "ISO éjectée");
        assert!(disk.exists(), "disque conservé");
    }

    #[test]
    fn supervision_enchaine_ejection_et_redemarrage() {
        let r = rig(true);
        r.m.start("w").unwrap();
        r.fake.clear_log();
        let fake = r.fake.clone();
        let b = r.b.clone();
        // L'invité finit et s'éteint seul peu après.
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            fs::write(b.agent_seen_marker(), "").unwrap();
            fake.set_running(false);
        });
        let mut events = Vec::new();
        let out =
            r.m.supervise_install(
                "w",
                Duration::from_millis(20),
                &AtomicBool::new(false),
                |e| {
                    if !matches!(e, InstallEvent::Progress(_)) {
                        events.push(e)
                    }
                },
            )
            .unwrap();
        t.join().unwrap();
        assert_eq!(out, InstallOutcome::Completed);
        assert_eq!(
            events,
            [
                InstallEvent::Installing,
                InstallEvent::Finalizing,
                InstallEvent::Restarting
            ]
        );
        assert_eq!(r.fake.log(), ["start"]);
        assert!(r.b.load().unwrap().install_iso.is_none());
    }

    #[test]
    fn supervision_interrompue_par_un_arret_force() {
        let r = rig(true);
        r.m.start("w").unwrap();
        let (fake, b) = (r.fake.clone(), r.b.clone());
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            fs::write(b.agent_seen_marker(), "").unwrap();
            fs::write(b.stop_requested_marker(), "").unwrap();
            fake.set_running(false);
        });
        let out =
            r.m.supervise_install(
                "w",
                Duration::from_millis(20),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        t.join().unwrap();
        assert_eq!(out, InstallOutcome::Interrupted);
        assert!(r.b.load().unwrap().install_iso.is_some(), "ISO conservée");
    }

    #[test]
    fn relance_apres_interruption_vide_le_disque_et_appuie_sur_une_touche() {
        let r = rig(true);
        let target = r.b.raw_disk_path();
        fs::write(&target, b"installation a moitie ecrite").unwrap();
        // Interrompue avant que l'agent ne s'annonce (sinon Windows est installé : jamais vidé).
        r.marks(false, true);
        // Disque neuf : on n'y touche pas.
        r.fake.set_disk_usage(0);
        r.m.start("w").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"installation a moitie ecrite");
        assert!(
            r.m.needs_autokey("w").unwrap(),
            "installation automatique : touche"
        );
        r.fake.set_running(false);
        r.marks(false, true);
        // Disque déjà écrit par une installation interrompue : vidé avant la relance.
        assert!(!r.m.start_erases_disk("w").unwrap(), "disque presque vide");
        r.fake.set_disk_usage(8 << 30);
        assert!(r.m.start_erases_disk("w").unwrap(), "à confirmer d'abord");
        r.m.start("w").unwrap();
        assert!(r.b.load().unwrap().install_iso.is_some(), "ISO conservée");
        assert!(
            fs::metadata(&target).map_or(true, |m| m.len() != 28),
            "disque remis à zéro"
        );
    }

    #[test]
    fn le_media_des_outils_est_branche_au_demarrage_de_l_installation() {
        let r = rig(true);
        let mut c = r.b.load().unwrap();
        c.tools_media = false;
        r.b.save(&c).unwrap();
        r.fake.clear_log();
        r.m.start("w").unwrap();
        assert!(
            r.b.load().unwrap().tools_media,
            "sans outils, pas d'agent : boucle"
        );
        assert!(
            r.fake.log().iter().any(|l| l == "prepare_tools_media"),
            "le média des outils est préparé au démarrage de l'installation : {:?}",
            r.fake.log()
        );
    }

    #[test]
    fn un_disque_ecrit_n_est_jamais_vide_quand_l_installation_est_finie() {
        let r = rig(true);
        let target = r.b.raw_disk_path();
        fs::write(&target, b"windows installe").unwrap();
        r.fake.set_disk_usage(8 << 30);
        r.marks(true, false);
        assert!(!r.m.start_erases_disk("w").unwrap());
        r.m.start("w").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"windows installe");
        assert!(r.b.load().unwrap().install_iso.is_none());
    }

    #[test]
    fn echec_du_redemarrage_laisse_un_etat_coherent_sans_boucle() {
        let r = rig(true);
        r.marks(true, false);
        r.fake.fail("start");
        let e = r.m.complete_install("w").unwrap_err();
        assert!(e.to_string().contains("redémarrage a échoué"), "{e}");
        // ISO éjectée (Windows est installé), VM arrêtée, plus rien à finaliser : pas de boucle.
        assert!(r.b.load().unwrap().install_iso.is_none());
        assert_eq!(r.phase(), InstallPhase::None);
    }
}
