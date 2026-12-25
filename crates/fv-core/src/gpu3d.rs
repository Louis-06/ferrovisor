//! « 3D au quotidien » (phase 14) : un seul interrupteur pour activer ou couper l'accélération 3D,
//! l'installation du pilote `viogpu3d` dans Windows étant menée toute seule.
//!
//! # Principe
//!
//! L'activation (`Manager::enable_3d`) ne touche pas Windows : elle coupe Secure Boot si
//! l'utilisateur l'a confirmé (seulement pour un pilote signé par notre certificat de test, qui
//! demande le mode test de Windows ; le pilote livré, signé par Microsoft, garde Secure Boot),
//! passe la VM en `virgl` et écrit dans la
//! configuration **l'opération à mener** (`display.gpu_driver_task`). Rien d'autre n'est à
//! synchroniser : n'importe quel processus (app, `fvctl`) qui voit la VM en marche et l'agent
//! connecté l'exécute ([`Manager::run_gpu3d_task`]), comme l'installation automatique de la
//! phase 12b se déduit de marqueurs sur disque.
//!
//! Installation : `Install` → (certificat, mode test, `pnputil`, redémarrage de Windows) →
//! `Verify` → (le pilote « 3D controller » est chargé sans erreur) → `None`. Désinstallation :
//! `Uninstall` → (pilote et mode test retirés, arrêt de Windows) → VM repassée en 2D.
//! Un échec écrit `gpu_driver_error` et remet la tâche à `None` : jamais de boucle.
//!
//! # Code Integrity
//!
//! Une politique signée de l'image (jalon 10h, phase 10 §15.3) refuse `viogpu3d.sys` (événements
//! 3077/3004). L'agent s'arrête à l'étape `politique-ci` avant de rien modifier, et la
//! vérification finale lit les événements Code Integrity : dans les deux cas
//! [`explain_failure`] écrit un message qui nomme la cause et la commande à utiliser. Aucune
//! politique n'est retirée sans demande explicite (`--remove-ci-policy`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use fv_agent_proto::{GpuDriverAction, GpuDriverStatus};
use fv_backend::VmState;
use fv_config::{GpuDriverTask, GpuMode, VmBundle, VmConfig};
use serde::Serialize;
use tracing::{info, warn};

use crate::agent::{AgentError, AgentLink, GpuDriverReport};
use crate::{CoreError, Manager, VmInfo};

/// Étape de l'activation/désactivation automatique de la 3D, calculée à chaque lecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Gpu3dPhase {
    /// Aucune opération en attente (la 3D est active ou non, mais rien n'est en cours).
    None,
    /// Une opération est armée : elle commencera dès que la VM tourne et que l'agent est connecté.
    Pending,
    /// Installation du pilote en cours dans Windows (certificat, mode test, pilote).
    Installing,
    /// Pilote installé : Windows redémarre, puis on vérifie que le pilote 3D est chargé.
    Verifying,
    /// Désinstallation du pilote en cours, puis arrêt de Windows et retour en 2D.
    Uninstalling,
    /// La dernière opération a échoué (voir `gpu_driver_error`) ; rien n'est en cours.
    Failed,
}

impl Gpu3dPhase {
    /// Texte court, en français, pour la fiche VM et `fvctl status`.
    pub fn label(self, task: GpuDriverTask) -> Option<&'static str> {
        match (self, task) {
            (Self::None | Self::Failed, _) => None,
            (Self::Pending, GpuDriverTask::Uninstall) => Some(
                "désinstallation du pilote 3D prête : elle commence dès que Windows tourne avec \
                 l'agent connecté",
            ),
            (Self::Pending, GpuDriverTask::Verify) => {
                Some("pilote 3D installé : vérification dès que Windows a redémarré")
            }
            (Self::Pending, _) => Some(
                "pilote 3D à installer : l'installation commence dès que Windows tourne avec \
                 l'agent connecté",
            ),
            (Self::Installing, _) => {
                Some("installation du pilote 3D dans Windows, puis redémarrage…")
            }
            (Self::Verifying, _) => Some("vérification du pilote 3D après le redémarrage…"),
            (Self::Uninstalling, _) => {
                Some("désinstallation du pilote 3D, arrêt de Windows puis retour à l'affichage 2D…")
            }
        }
    }
}

/// Phase d'après la configuration, l'état de la VM et les marqueurs du bundle.
pub fn phase_of(config: &VmConfig, bundle: &VmBundle, state: &VmState) -> Gpu3dPhase {
    let task = config.display.gpu_driver_task;
    if task == GpuDriverTask::None {
        return if config.display.gpu_driver_error.is_some() {
            Gpu3dPhase::Failed
        } else {
            Gpu3dPhase::None
        };
    }
    let agent = !matches!(state, VmState::Stopped) && bundle.agent_seen_marker().exists();
    if !agent {
        return Gpu3dPhase::Pending;
    }
    match task {
        GpuDriverTask::Install => Gpu3dPhase::Installing,
        GpuDriverTask::Verify => Gpu3dPhase::Verifying,
        GpuDriverTask::Uninstall => Gpu3dPhase::Uninstalling,
        GpuDriverTask::None => Gpu3dPhase::None,
    }
}

/// Problème de la pile 3D de l'hôte (message lisible), `None` si elle est utilisable.
/// `prefix` : préfixe de la pile (voir `fv_backend::host3d`) ; il porte libvirglrenderer et le
/// serveur de rendu, que le moteur natif charge (`--3d-prefix`).
pub fn stack_problem(prefix: Option<&std::path::Path>) -> Option<String> {
    let Some(prefix) = prefix else {
        return Some(format!(
            "pile 3D introuvable : {}.",
            fv_backend::host3d::HINT_3D_STACK
        ));
    };
    for rel in [
        "lib/libvirglrenderer.1.dylib",
        "libexec/virgl_render_server",
    ] {
        if !prefix.join(rel).is_file() {
            return Some(format!(
                "pile 3D incomplète : {} est absent de {} (scripts/build-3d-stack.sh ou scripts/package-3d-stack.sh).",
                rel,
                prefix.display()
            ));
        }
    }
    let need = std::fs::read(prefix.join("lib/libvirglrenderer.1.dylib"))
        .ok()
        .and_then(|b| macho_min_macos(&b));
    macos_problem(need, macos_version())
}

/// Version minimale de macOS (majeure, mineure) écrite dans un Mach-O 64 bits (`LC_BUILD_VERSION`).
fn macho_min_macos(b: &[u8]) -> Option<(u32, u32)> {
    let u32_at = |o: usize| Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?));
    if u32_at(0)? != 0xfeed_facf {
        return None;
    }
    let mut at = 32usize;
    for _ in 0..u32_at(16)? {
        let (cmd, size) = (u32_at(at)?, u32_at(at + 4)? as usize);
        if cmd == 0x32 {
            let v = u32_at(at + 12)?;
            return Some((v >> 16, (v >> 8) & 0xff));
        }
        if size < 8 {
            return None;
        }
        at = at.checked_add(size)?;
    }
    None
}

/// Version de macOS (majeure, mineure) de ce Mac.
fn macos_version() -> Option<(u32, u32)> {
    let mut buf = [0u8; 32];
    let mut len = buf.len();
    // SAFETY: nom terminé par NUL ; `buf` et `len` sont valides pendant l'appel, `len` est sa taille.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    let text = std::str::from_utf8(buf.get(..len)?).ok()?;
    let mut parts = text.trim_end_matches('\0').split('.').map(str::parse);
    Some((
        parts.next()?.ok()?,
        parts.next().and_then(Result::ok).unwrap_or(0),
    ))
}

/// macOS trop ancien pour la pile 3D ? Version inconnue d'un côté ou de l'autre : pas de blocage.
fn macos_problem(need: Option<(u32, u32)>, have: Option<(u32, u32)>) -> Option<String> {
    let (need, have) = (need?, have?);
    (have < need).then(|| {
        format!(
            "la 3D demande macOS {}.{} ou plus récent (ce Mac : {}.{}).",
            need.0, need.1, have.0, have.1
        )
    })
}

/// Les nouvelles VM Windows peuvent-elles avoir la 3D par défaut ? Il faut que l'hôte soit prêt et que le
/// pilote soit signé par Microsoft : la 3D ne doit jamais coûter Secure Boot sans que l'utilisateur le demande.
pub fn default_on() -> bool {
    host_problem().is_none() && fv_backend::tools_media::gpu_driver_package_signed()
}

/// macOS minimal pour la 3D des VM Windows : le pilote place ses blobs à 4 Kio près, et le granule de 4 Kio
/// de Hypervisor.framework (`hv_vm_config_set_ipa_granule`) n'existe que depuis macOS 26.
const WINDOWS_MIN_MACOS: (u32, u32) = (26, 0);

/// Tout ce qui manque sur l'hôte pour la 3D d'une VM Windows : macOS, pile de rendu et paquet du pilote.
/// `None` : prêt.
pub fn host_problem() -> Option<String> {
    if let Some(p) = macos_problem(Some(WINDOWS_MIN_MACOS), macos_version()) {
        return Some(p);
    }
    if let Some(p) = stack_problem(fv_backend::host3d::prefix_3d().as_deref()) {
        return Some(p);
    }
    if fv_backend::tools_media::find_gpu_driver_dir().is_none() {
        return Some(
            "paquet du pilote 3D introuvable (target/guest/viogpu3d-arm64, scripts/build-viogpu3d.sh, \
             ou FV_GPU_DRIVER_DIR)."
                .to_string(),
        );
    }
    None
}

/// Problème de la pile 3D pour une VM **Linux** (étape 20c) : seule la pile de rendu compte (pas de
/// pilote à installer : les pilotes DRM et Mesa de la distribution suffisent). `None` : prête.
pub fn linux_host_problem() -> Option<String> {
    stack_problem(fv_backend::host3d::prefix_3d().as_deref())
}

/// Nom et état de l'adaptateur virtio d'après `GpuDriverStatus::adapter`
/// (« nom | état | code d'erreur | version », éventuellement plusieurs séparés par « ; »).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterState {
    pub name: String,
    pub status: String,
    pub error_code: u32,
}

/// Lit le premier adaptateur de la chaîne de l'agent ; `None` si vide ou illisible.
pub fn parse_adapter(adapter: &str) -> Option<AdapterState> {
    let first = adapter.split(" ; ").find(|s| !s.trim().is_empty())?;
    let mut parts = first.split('|').map(str::trim);
    let name = parts.next()?.to_string();
    let status = parts.next().unwrap_or_default().to_string();
    let error_code = parts.next().and_then(|c| c.parse().ok()).unwrap_or(0);
    (!name.is_empty()).then_some(AdapterState {
        name,
        status,
        error_code,
    })
}

/// Le pilote 3D est-il chargé et sans erreur ?
pub fn driver_loaded(status: &GpuDriverStatus) -> bool {
    parse_adapter(&status.adapter)
        .is_some_and(|a| a.name.contains("3D") && a.error_code == 0 && a.status == "OK")
}

/// Windows refuse de charger le pilote (erreur 39 ou 52 : pilote illisible ou signature non
/// valide) **et** une politique Code Integrity est appliquée (lue par l'agent) : cause très
/// probable, inutile d'attendre un redémarrage de plus.
pub fn ci_policy_blocks_driver(status: &GpuDriverStatus) -> bool {
    status.ci_read
        && !status.ci_policies.is_empty()
        && parse_adapter(&status.adapter)
            .is_some_and(|a| a.name.contains("3D") && matches!(a.error_code, 39 | 52))
}

/// La sortie de `wevtutil` (journal Code Integrity) mentionne-t-elle un refus de `viogpu3d.sys` ?
/// Événements 3077 (bloqué par la politique), 3004 (signature non valide pour ce niveau).
pub fn mentions_ci_block(wevtutil_output: &str) -> bool {
    let low = wevtutil_output.to_lowercase();
    low.contains("viogpu3d") && (low.contains("3077") || low.contains("3004"))
}

/// Message lisible pour un échec de l'installation. `step` : étape de l'agent (`politique-ci`,
/// `secureboot`, `fichiers`, `pnputil`…) ou `verification`.
pub fn explain_failure(vm: &str, step: &str, message: &str, ci_block: bool) -> String {
    match step {
        "politique-ci-redemarrage" => format!(
            "La politique Code Integrity est retirée mais Windows la garde jusqu'au redémarrage \
             ({message}) : redémarrez Windows puis relancez fvctl agent {vm} gpu-driver install \
             --testsigning."
        ),
        "politique-ci" => format!(
            "Une politique Code Integrity de Windows refuse les pilotes de test ({message}). Rien \
             n'a été modifié. Pour la retirer (VM jetable seulement) : fvctl agent {vm} gpu-driver \
             install --testsigning --remove-ci-policy"
        ),
        "secureboot" | "testsigning" => format!(
            "Windows refuse le mode test ({message}) : Secure Boot est encore actif dans l'invité. \
             Éteignez la VM, vérifiez fvctl firmware {vm} secure-boot status (doit être coupé) \
             puis relancez."
        ),
        "verification" if ci_block => format!(
            "Windows a installé le pilote 3D mais refuse de le charger : une politique Code \
             Integrity (événements 3077/3004) bloque viogpu3d.sys ({message}). Retirez la \
             politique avec fvctl agent {vm} gpu-driver install --testsigning --remove-ci-policy \
             --reboot (VM jetable) : après le redémarrage Windows charge le pilote déjà installé \
             (vérifiez avec fvctl agent {vm} gpu-driver status ; l'échec affiché ici s'efface). \
             Sinon revenez au 2D."
        ),
        "verification" => format!(
            "Le pilote 3D est installé mais Windows ne l'a pas chargé ({message}). Si l'écran reste \
             noir : fvctl gpu {vm} virtio --auto-driver (retour au 2D) ; détails : fvctl agent {vm} \
             gpu-driver status."
        ),
        _ => format!("Installation du pilote 3D impossible (étape « {step} ») : {message}"),
    }
}

/// L'installation a échoué parce que le mode test, inscrit à l'instant, n'est pas encore effectif ?
pub fn retry_after_reboot(r: &GpuDriverReport) -> bool {
    r.step == "pnputil" && r.status.testsigning
}

/// Identifiant du démarrage courant de Windows (instant du dernier démarrage).
const BOOT_ID_COMMAND: &str = r#"powershell -NoProfile -Command "(Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToString('o')""#;

enum RebootWait {
    /// Windows a redémarré et l'agent répond.
    Back,
    Cancelled,
    Failed(String),
}

/// Ce que l'exécuteur demande à l'invité : l'agent réel ([`AgentLink`]), ou un faux en test.
pub trait Gpu3dGuest {
    /// L'agent s'est-il annoncé ?
    fn connected(&self) -> bool;
    /// Avant l'installation : l'agent doit connaître les fichiers du paquet.
    fn prepare(&self) {}
    /// Opération sur le pilote 3D (`Status` doit répondre vite).
    fn driver(
        &self,
        action: GpuDriverAction,
        testsigning: bool,
    ) -> Result<GpuDriverReport, AgentError>;
    /// Arrête (`reboot = false`) ou redémarre Windows.
    fn power(&self, reboot: bool) -> Result<(), AgentError>;
    /// Exécute une commande dans Windows (sortie texte).
    fn exec(&self, command: &str, timeout: Duration) -> Result<String, AgentError>;
}

impl Gpu3dGuest for AgentLink {
    fn connected(&self) -> bool {
        self.agent_info().is_some()
    }
    fn prepare(&self) {
        self.ensure_current_agent(Duration::from_secs(90));
    }
    fn driver(
        &self,
        action: GpuDriverAction,
        testsigning: bool,
    ) -> Result<GpuDriverReport, AgentError> {
        self.gpu_driver(action, None, testsigning)
    }
    fn power(&self, reboot: bool) -> Result<(), AgentError> {
        self.shutdown(reboot)
    }
    fn exec(&self, command: &str, timeout: Duration) -> Result<String, AgentError> {
        self.exec_sync(command, timeout)
    }
}

/// Délais de l'exécuteur (réduits en test).
#[derive(Debug, Clone, Copy)]
pub struct Gpu3dTimings {
    /// Attente de l'agent au début.
    pub agent: Duration,
    /// Attente maximale du pilote chargé après le redémarrage.
    pub verify: Duration,
    /// Intervalle entre deux lectures de l'état.
    pub poll: Duration,
    /// Attente de l'arrêt de Windows après la désinstallation.
    pub stop: Duration,
    /// Durée pendant laquelle un refus « code 39 » avec une politique Code Integrity appliquée
    /// doit rester inchangé pour abandonner sans attendre `verify` en entier (étape 20b : 5 minutes
    /// d'attente pour un échec certain).
    pub ci_early: Duration,
}

/// Identifiant du démarrage en cours de Windows ; `None` si l'agent ne répond pas.
fn boot_id(g: &dyn Gpu3dGuest) -> Option<String> {
    g.exec(BOOT_ID_COMMAND, Duration::from_secs(10))
        .ok()
        .map(|o| o.trim().to_string())
        .filter(|o| !o.is_empty())
}

impl Default for Gpu3dTimings {
    fn default() -> Self {
        Self {
            agent: Duration::from_secs(180),
            verify: Duration::from_secs(300),
            poll: Duration::from_secs(5),
            stop: Duration::from_secs(120),
            ci_early: Duration::from_secs(30),
        }
    }
}

/// Événement de [`Manager::run_gpu3d_task`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gpu3dEvent {
    /// Attente de l'agent.
    WaitingAgent,
    /// Installation du pilote (certificat, mode test, pnputil).
    Installing,
    /// Windows redémarre.
    Rebooting,
    /// Vérification du pilote chargé.
    Verifying,
    /// Désinstallation du pilote.
    Uninstalling,
    /// Arrêt de Windows.
    ShuttingDown,
}

/// Issue de [`Manager::run_gpu3d_task`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gpu3dOutcome {
    /// Aucune opération à mener.
    NothingToDo,
    /// Pilote installé et chargé (état « 3D controller » sans erreur).
    Installed(String),
    /// Pilote désinstallé, VM arrêtée et repassée en 2D.
    Uninstalled,
    /// Échec (le message est aussi dans `gpu_driver_error`).
    Failed(String),
    /// Une autre exécution (autre processus) mène déjà l'opération.
    Busy,
    /// Annulée par l'appelant (la configuration reste telle quelle).
    Cancelled,
}

/// Verrou d'exécution par VM (fichier `run/gpu3d.lock`, `flock` : relâché à la mort du processus).
// Le verrou est relâché à la fermeture du fichier (fin de la portée ou du processus).
struct RunLock(#[allow(dead_code)] std::fs::File);

impl RunLock {
    fn try_acquire(bundle: &VmBundle) -> Option<Self> {
        let dir = bundle.run_dir();
        std::fs::create_dir_all(&dir).ok()?;
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("gpu3d.lock"))
            .ok()?;
        use std::os::fd::AsRawFd;
        // SAFETY: descripteur valide pour la durée de l'appel ; flock n'a pas d'autre effet.
        let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        (rc == 0).then_some(Self(f))
    }
}

impl Manager {
    /// Phase de l'activation/désactivation automatique de la 3D.
    pub fn gpu3d_phase(&self, name: &str) -> Result<Gpu3dPhase, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let config = bundle.load()?;
        Ok(phase_of(&config, &bundle, &self.backend.status(&bundle)))
    }

    fn update_config(
        &self,
        bundle: &VmBundle,
        f: impl FnOnce(&mut VmConfig),
    ) -> Result<(), CoreError> {
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        f(&mut config);
        bundle.save(&config)?;
        Ok(())
    }

    /// Active la 3D sur une VM **arrêtée** et arme l'installation automatique du pilote.
    ///
    /// Secure Boot actif : sans `cut_secure_boot` la demande est refusée
    /// ([`CoreError::Gpu3dNeedsSecureBootOff`], l'app affiche alors sa boîte de confirmation) ;
    /// avec, Secure Boot est coupé (la VM garde le souvenir de l'avoir eu, voir
    /// `restore_secure_boot`). Refus propre si la pile 3D ou le paquet du pilote manquent.
    pub fn enable_3d(&self, name: &str, cut_secure_boot: bool) -> Result<VmInfo, CoreError> {
        // Pilote signé par Microsoft : retenu avant le reste, Secure Boot n'est alors pas touché. Un
        // pilote de test déjà dans Windows garde ses contraintes jusqu'à sa désinstallation.
        let signed = fv_backend::tools_media::gpu_driver_package_signed();
        let bundle = self.existing_bundle(name)?;
        let config = bundle.load()?;
        if !config.display.gpu_driver_installed
            && config.display.gpu_driver_signed != signed
            && matches!(self.backend.status(&bundle), VmState::Stopped)
        {
            self.update_config(&bundle, |c| c.display.gpu_driver_signed = signed)?;
        }
        self.enable_3d_checked(name, cut_secure_boot, host_problem())
    }

    /// Nouvelle VM Windows dont l'installation est finie (ISO éjectée ou agent vu en installation
    /// manuelle) : passe en 3D et arme l'installation du pilote. `ready` : [`default_on`]. Un refus ne doit
    /// jamais empêcher la VM de démarrer : elle reste alors en 2D.
    pub(crate) fn enable_3d_after_install(
        &self,
        bundle: &VmBundle,
        ready: bool,
    ) -> Result<(), CoreError> {
        let config = bundle.load()?;
        let installing = config.unattended && config.install_iso.is_some();
        if !config.display.gpu3d_after_install
            || installing
            || !bundle.agent_seen_marker().exists()
            || !matches!(self.backend.status(bundle), VmState::Stopped)
        {
            return Ok(());
        }
        let name = config.name.clone();
        self.update_config(bundle, |c| {
            c.display.gpu3d_after_install = false;
            c.display.gpu_driver_signed = ready;
        })?;
        if !ready {
            warn!(%name, "3D par défaut impossible sur ce Mac : la VM reste en 2D");
        } else if let Err(e) = self.enable_3d_checked(&name, false, None) {
            warn!(%name, "3D par défaut non activée, la VM reste en 2D : {e}");
        }
        Ok(())
    }

    pub(crate) fn enable_3d_checked(
        &self,
        name: &str,
        cut_secure_boot: bool,
        host_problem: Option<String>,
    ) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let config = bundle.load()?;
        if !matches!(self.backend.status(&bundle), VmState::Stopped) {
            return Err(CoreError::Running(name.to_string()));
        }
        if let Some(problem) = host_problem {
            return Err(CoreError::Gpu3d(problem));
        }
        let had_secure_boot = config.firmware.secure_boot;
        if had_secure_boot && config.gpu3d_excludes_secure_boot() {
            if !cut_secure_boot {
                return Err(CoreError::Gpu3dNeedsSecureBootOff(name.to_string()));
            }
            self.set_secure_boot(name, false)?;
        }
        self.set_display_gpu(name, GpuMode::Virgl)?;
        self.update_config(&bundle, |c| {
            c.display.restore_secure_boot |= had_secure_boot && !c.firmware.secure_boot;
            c.display.gpu_driver_error = None;
            // Pilote déjà installé et chargé lors d'une activation précédente : rien à refaire.
            c.display.gpu_driver_task = if c.display.gpu_driver_installed {
                GpuDriverTask::Verify
            } else {
                GpuDriverTask::Install
            };
        })?;
        self.info(bundle)
    }

    /// Désactive la 3D. Pilote installé dans Windows : arme sa désinstallation (la VM doit
    /// tourner avec l'agent, qui mène l'opération, arrête Windows et repasse la VM en 2D) ;
    /// sinon repasse en 2D tout de suite (VM arrêtée). Renvoie `true` si la désinstallation reste
    /// à faire.
    pub fn disable_3d(&self, name: &str) -> Result<(VmInfo, bool), CoreError> {
        let bundle = self.existing_bundle(name)?;
        let config = bundle.load()?;
        if config.display.gpu3d_after_install {
            // 3D seulement prévue (VM neuve) : on y renonce, même pendant l'installation de Windows.
            self.update_config(&bundle, |c| c.display.gpu3d_after_install = false)?;
            return Ok((self.info(bundle)?, false));
        }
        if config.display.gpu_driver_installed {
            self.update_config(&bundle, |c| {
                c.display.gpu_driver_task = GpuDriverTask::Uninstall;
                c.display.gpu_driver_error = None;
            })?;
            return Ok((self.info(bundle)?, true));
        }
        if !matches!(self.backend.status(&bundle), VmState::Stopped) {
            return Err(CoreError::Running(name.to_string()));
        }
        self.set_display_gpu(name, GpuMode::Virtio)?;
        self.update_config(&bundle, |c| {
            c.display.gpu_driver_task = GpuDriverTask::None;
            c.display.gpu_driver_error = None;
        })?;
        Ok((self.info(bundle)?, false))
    }

    /// Relance l'installation après un échec (les causes ont été traitées par l'utilisateur).
    pub fn retry_3d(&self, name: &str) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let config = bundle.load()?;
        if config.display.gpu != GpuMode::Virgl {
            return Err(CoreError::Gpu3d(format!(
                "la 3D n'est pas activée pour « {name} »"
            )));
        }
        self.update_config(&bundle, |c| {
            c.display.gpu_driver_error = None;
            c.display.gpu_driver_task = GpuDriverTask::Install;
        })?;
        self.info(bundle)
    }

    /// Réactive Secure Boot après la désactivation de la 3D (VM arrêtée, en 2D, pilote retiré) et
    /// oublie le souvenir de l'avoir eu.
    pub fn restore_secure_boot(&self, name: &str) -> Result<VmInfo, CoreError> {
        self.set_secure_boot(name, true)?;
        let bundle = self.existing_bundle(name)?;
        self.update_config(&bundle, |c| c.display.restore_secure_boot = false)?;
        self.info(bundle)
    }

    /// Mène l'opération armée sur le pilote 3D, `guest` étant le canal de l'agent de cette VM.
    /// Bloquant (jusqu'à ~10 min) : hors du fil principal. Reprenable : l'état est dans la
    /// configuration, un autre processus peut la poursuivre (un seul à la fois, voir `Busy`).
    pub fn run_gpu3d_task(
        &self,
        name: &str,
        guest: &dyn Gpu3dGuest,
        cancel: &AtomicBool,
        timings: Gpu3dTimings,
        mut on_event: impl FnMut(Gpu3dEvent),
    ) -> Result<Gpu3dOutcome, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let task = bundle.load()?.display.gpu_driver_task;
        if task == GpuDriverTask::None {
            return Ok(Gpu3dOutcome::NothingToDo);
        }
        let Some(_lock) = RunLock::try_acquire(&bundle) else {
            return Ok(Gpu3dOutcome::Busy);
        };
        // La tâche a pu être menée à bien par un autre processus pendant l'attente du verrou.
        let task = bundle.load()?.display.gpu_driver_task;
        let result = match task {
            GpuDriverTask::None => return Ok(Gpu3dOutcome::NothingToDo),
            GpuDriverTask::Install => {
                self.do_install(name, &bundle, guest, cancel, timings, &mut on_event)
            }
            GpuDriverTask::Verify => {
                self.do_verify(name, &bundle, guest, None, cancel, timings, &mut on_event)
            }
            GpuDriverTask::Uninstall => {
                self.do_uninstall(name, &bundle, guest, cancel, timings, &mut on_event)
            }
        };
        if let Ok(Gpu3dOutcome::Failed(message)) = &result {
            warn!(%name, %message, "opération 3D en échec");
            let message = message.clone();
            self.update_config(&bundle, |c| {
                c.display.gpu_driver_task = GpuDriverTask::None;
                c.display.gpu_driver_error = Some(message);
            })?;
        }
        result
    }

    fn wait_agent(
        &self,
        bundle: &VmBundle,
        guest: &dyn Gpu3dGuest,
        cancel: &AtomicBool,
        timings: Gpu3dTimings,
        on_event: &mut impl FnMut(Gpu3dEvent),
    ) -> Result<bool, CoreError> {
        let start = Instant::now();
        on_event(Gpu3dEvent::WaitingAgent);
        while !guest.connected() {
            if cancel.load(Ordering::SeqCst) {
                return Ok(false);
            }
            if matches!(self.backend.status(bundle), VmState::Stopped)
                || start.elapsed() >= timings.agent
            {
                return Ok(false);
            }
            std::thread::sleep(timings.poll.min(Duration::from_millis(500)));
        }
        Ok(true)
    }

    fn do_install(
        &self,
        name: &str,
        bundle: &VmBundle,
        guest: &dyn Gpu3dGuest,
        cancel: &AtomicBool,
        timings: Gpu3dTimings,
        on_event: &mut impl FnMut(Gpu3dEvent),
    ) -> Result<Gpu3dOutcome, CoreError> {
        let config = bundle.load()?;
        let signed = config.display.gpu_driver_signed;
        if config.display.gpu != GpuMode::Virgl || (config.firmware.secure_boot && !signed) {
            return Ok(Gpu3dOutcome::Failed(
                "la VM doit être en 3D et sans Secure Boot pour installer le pilote (fvctl gpu \
                 <vm> virgl --auto-driver)"
                    .into(),
            ));
        }
        if !self.wait_agent(bundle, guest, cancel, timings, on_event)? {
            return Ok(if cancel.load(Ordering::SeqCst) {
                Gpu3dOutcome::Cancelled
            } else {
                Gpu3dOutcome::Failed(
                    "l'agent Ferrovisor ne s'est pas connecté (Windows arrêté ou agent absent) : \
                     redémarrez la VM, l'installation reprendra"
                        .into(),
                )
            });
        }
        guest.prepare();
        info!(%name, "installation automatique du pilote 3D");
        // Le mode test que l'agent active par `bcdedit` n'est effectif qu'au démarrage suivant : si
        // `pnputil` refuse le catalogue (éditeur non approuvé) alors que le mode test est inscrit
        // dans la configuration de démarrage, Windows redémarre une fois et on réessaie.
        let mut rebooted = false;
        loop {
            on_event(Gpu3dEvent::Installing);
            let r = guest
                .driver(GpuDriverAction::Install, !signed)
                .map_err(|e| CoreError::Gpu3d(format!("agent : {e}")))?;
            if r.ok {
                break;
            }
            if !rebooted && retry_after_reboot(&r) {
                rebooted = true;
                on_event(Gpu3dEvent::Rebooting);
                match self.reboot_and_wait(bundle, guest, cancel, timings, on_event)? {
                    RebootWait::Back => continue,
                    RebootWait::Cancelled => return Ok(Gpu3dOutcome::Cancelled),
                    RebootWait::Failed(m) => return Ok(Gpu3dOutcome::Failed(m)),
                }
            }
            return Ok(Gpu3dOutcome::Failed(explain_failure(
                name, &r.step, &r.message, false,
            )));
        }
        self.update_config(bundle, |c| {
            c.display.gpu_driver_installed = true;
            c.display.gpu_driver_task = GpuDriverTask::Verify;
        })?;
        on_event(Gpu3dEvent::Rebooting);
        // Le pilote peut répondre « OK » avant que Windows ne s'éteigne : seule compte la séance suivante.
        let before = boot_id(guest);
        if let Err(e) = guest.power(true) {
            return Ok(Gpu3dOutcome::Failed(format!(
                "pilote installé, mais le redémarrage de Windows a échoué ({e}) : redémarrez \
                 Windows, la vérification reprendra"
            )));
        }
        self.do_verify(name, bundle, guest, before, cancel, timings, on_event)
    }

    /// Redémarre Windows et attend le démarrage suivant (l'identifiant de démarrage change).
    fn reboot_and_wait(
        &self,
        bundle: &VmBundle,
        guest: &dyn Gpu3dGuest,
        cancel: &AtomicBool,
        timings: Gpu3dTimings,
        on_event: &mut impl FnMut(Gpu3dEvent),
    ) -> Result<RebootWait, CoreError> {
        let before = boot_id(guest);
        if let Err(e) = guest.power(true) {
            return Ok(RebootWait::Failed(format!(
                "le redémarrage de Windows a échoué ({e}) : redémarrez Windows puis fvctl gpu <vm> retry"
            )));
        }
        let start = Instant::now();
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Ok(RebootWait::Cancelled);
            }
            if matches!(self.backend.status(bundle), VmState::Stopped) {
                return Ok(RebootWait::Cancelled);
            }
            if start.elapsed() >= timings.verify {
                return Ok(RebootWait::Failed(
                    "Windows n'est pas revenu après le redémarrage (agent muet)".into(),
                ));
            }
            std::thread::sleep(timings.poll);
            if guest.connected() {
                if let (Some(b), Some(a)) = (&before, boot_id(guest)) {
                    if *b != a {
                        on_event(Gpu3dEvent::WaitingAgent);
                        return Ok(RebootWait::Back);
                    }
                }
            }
        }
    }

    /// Vérifie que le pilote est chargé. `before` : séance de Windows d'avant le redémarrage demandé, dont
    /// les réponses ne comptent pas.
    #[allow(clippy::too_many_arguments)]
    fn do_verify(
        &self,
        name: &str,
        bundle: &VmBundle,
        guest: &dyn Gpu3dGuest,
        before: Option<String>,
        cancel: &AtomicBool,
        timings: Gpu3dTimings,
        on_event: &mut impl FnMut(Gpu3dEvent),
    ) -> Result<Gpu3dOutcome, CoreError> {
        on_event(Gpu3dEvent::Verifying);
        let start = Instant::now();
        let mut last = String::new();
        // Instant depuis lequel le refus « politique Code Integrity » dure sans interruption.
        let mut ci_since: Option<Instant> = None;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Ok(Gpu3dOutcome::Cancelled);
            }
            if matches!(self.backend.status(bundle), VmState::Stopped) {
                // L'utilisateur a éteint la VM : la vérification reprendra au prochain démarrage.
                return Ok(Gpu3dOutcome::Cancelled);
            }
            let restarted = before.is_none() || boot_id(guest).is_some_and(|b| Some(b) != before);
            if restarted && guest.connected() {
                if let Ok(r) = guest.driver(GpuDriverAction::Status, false) {
                    last.clone_from(&r.status.adapter);
                    if driver_loaded(&r.status) {
                        self.update_config(bundle, |c| {
                            c.display.gpu_driver_installed = true;
                            c.display.gpu_driver_task = GpuDriverTask::None;
                            c.display.gpu_driver_error = None;
                        })?;
                        return Ok(Gpu3dOutcome::Installed(r.status.adapter));
                    }
                    if ci_policy_blocks_driver(&r.status) {
                        ci_since.get_or_insert_with(Instant::now);
                    } else {
                        ci_since = None;
                    }
                }
            }
            if start.elapsed() >= timings.verify
                || ci_since.is_some_and(|t| t.elapsed() >= timings.ci_early)
            {
                break;
            }
            std::thread::sleep(timings.poll);
        }
        // Échec : cherche un refus de Code Integrity pour le dire.
        let events = guest
            .exec(
                r#"wevtutil qe Microsoft-Windows-CodeIntegrity/Operational /q:"*[System[(EventID=3077 or EventID=3004)]]" /c:5 /rd:true /f:text"#,
                Duration::from_secs(30),
            )
            .unwrap_or_default();
        let blocked = mentions_ci_block(&events);
        let shown = if last.is_empty() {
            "aucun adaptateur virtio lu".to_string()
        } else {
            format!("adaptateur : {last}")
        };
        Ok(Gpu3dOutcome::Failed(explain_failure(
            name,
            "verification",
            &shown,
            blocked,
        )))
    }

    fn do_uninstall(
        &self,
        name: &str,
        bundle: &VmBundle,
        guest: &dyn Gpu3dGuest,
        cancel: &AtomicBool,
        timings: Gpu3dTimings,
        on_event: &mut impl FnMut(Gpu3dEvent),
    ) -> Result<Gpu3dOutcome, CoreError> {
        if !self.wait_agent(bundle, guest, cancel, timings, on_event)? {
            return Ok(if cancel.load(Ordering::SeqCst) {
                Gpu3dOutcome::Cancelled
            } else {
                Gpu3dOutcome::Failed(
                    "l'agent Ferrovisor ne s'est pas connecté : démarrez Windows pour désinstaller \
                     le pilote (sinon l'affichage 2D donnerait l'erreur 43)"
                        .into(),
                )
            });
        }
        on_event(Gpu3dEvent::Uninstalling);
        info!(%name, "désinstallation automatique du pilote 3D");
        // `testsigning = true` retire aussi le mode test : Secure Boot pourra être réactivé.
        let r = guest
            .driver(GpuDriverAction::Uninstall, true)
            .map_err(|e| CoreError::Gpu3d(format!("agent : {e}")))?;
        if !r.ok {
            return Ok(Gpu3dOutcome::Failed(format!(
                "désinstallation du pilote 3D impossible (étape « {} ») : {}",
                r.step, r.message
            )));
        }
        // Le pilote n'est plus dans Windows : le retour au 2D n'est plus dangereux.
        self.update_config(bundle, |c| {
            c.display.gpu_driver_installed = false;
            c.display.gpu_driver_signed = false;
        })?;
        on_event(Gpu3dEvent::ShuttingDown);
        let _ = guest.power(false);
        let start = Instant::now();
        while !matches!(self.backend.status(bundle), VmState::Stopped) {
            if start.elapsed() >= timings.stop {
                // Windows n'a pas éteint la VM : bouton d'alimentation virtuel.
                let _ = self.stop(name, true);
                if start.elapsed() >= timings.stop * 2 {
                    return Ok(Gpu3dOutcome::Failed(
                        "Windows ne s'est pas arrêté après la désinstallation : arrêtez la VM, \
                         puis fvctl gpu <vm> virtio"
                            .into(),
                    ));
                }
            }
            std::thread::sleep(timings.poll.min(Duration::from_millis(500)));
        }
        self.set_display_gpu(name, GpuMode::Virtio)?;
        self.update_config(bundle, |c| {
            c.display.gpu_driver_task = GpuDriverTask::None;
            c.display.gpu_driver_error = None;
        })?;
        Ok(Gpu3dOutcome::Uninstalled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::FakeBackend;
    use crate::CreateRequest;
    use std::cell::RefCell;
    use std::fs;

    struct Rig {
        _d: tempfile::TempDir,
        fake: FakeBackend,
        m: Manager,
        b: VmBundle,
    }

    fn rig() -> Rig {
        let d = tempfile::tempdir().unwrap();
        let fake = FakeBackend::default();
        let m = Manager::with_backend(d.path().join("VMs"), Box::new(fake.clone()));
        let info = m
            .create(CreateRequest {
                name: "g".into(),
                cpus: Some(1),
                memory_mib: Some(512),
                disk_gib: Some(1),
                no_disk: true,
                ..Default::default()
            })
            .unwrap();
        let b = VmBundle::at(&info.path);
        fs::create_dir_all(b.run_dir()).unwrap();
        Rig { _d: d, fake, m, b }
    }

    impl Rig {
        fn cfg(&self) -> VmConfig {
            self.b.load().unwrap()
        }
        fn set(&self, f: impl FnOnce(&mut VmConfig)) {
            let mut c = self.cfg();
            f(&mut c);
            self.b.save(&c).unwrap();
        }
    }

    fn status(adapter: &str) -> GpuDriverStatus {
        GpuDriverStatus {
            adapter: adapter.into(),
            ..Default::default()
        }
    }

    fn report(ok: bool, step: &str, adapter: &str) -> GpuDriverReport {
        GpuDriverReport {
            ok,
            step: step.into(),
            message: format!("msg {step}"),
            reboot_required: true,
            status: status(adapter),
        }
    }

    /// Invité factice : réponses programmées, journal des appels.
    struct FakeGuest {
        connected: bool,
        install: GpuDriverReport,
        uninstall: GpuDriverReport,
        /// Adaptateurs successifs renvoyés par `Status` (le dernier se répète).
        statuses: RefCell<Vec<String>>,
        calls: RefCell<Vec<String>>,
        events: String,
        stop_vm: Option<FakeBackend>,
        /// Premier résultat d'`Install`, consommé une fois (puis `install`).
        first_install: RefCell<Option<GpuDriverReport>>,
        boot: std::cell::Cell<u32>,
        boot_delay: std::cell::Cell<u32>,
        /// `Status` annonce une politique Code Integrity appliquée (et lue).
        ci_policy: bool,
    }

    impl FakeGuest {
        fn new() -> Self {
            Self {
                connected: true,
                install: report(true, "", ""),
                uninstall: report(true, "", ""),
                statuses: RefCell::new(vec![
                    "Red Hat VirtIO GPU DOD controller | OK | 0 | 100.0".into(),
                    "Red Hat VirtIO GPU 3D controller | OK | 0 | 100.6".into(),
                ]),
                calls: RefCell::new(Vec::new()),
                events: String::new(),
                stop_vm: None,
                first_install: RefCell::new(None),
                boot: std::cell::Cell::new(1),
                boot_delay: std::cell::Cell::new(0),
                ci_policy: false,
            }
        }
        fn calls(&self) -> Vec<String> {
            self.calls.borrow().clone()
        }
    }

    impl Gpu3dGuest for FakeGuest {
        fn connected(&self) -> bool {
            self.connected
        }
        fn driver(
            &self,
            action: GpuDriverAction,
            testsigning: bool,
        ) -> Result<GpuDriverReport, AgentError> {
            self.calls
                .borrow_mut()
                .push(format!("{action:?}:{testsigning}"));
            Ok(match action {
                GpuDriverAction::Install => self
                    .first_install
                    .borrow_mut()
                    .take()
                    .unwrap_or_else(|| self.install.clone()),
                GpuDriverAction::Uninstall => self.uninstall.clone(),
                GpuDriverAction::Status => {
                    let mut s = self.statuses.borrow_mut();
                    let a = if s.len() > 1 {
                        s.remove(0)
                    } else {
                        s[0].clone()
                    };
                    let mut r = report(true, "", &a);
                    if self.ci_policy {
                        r.status.ci_read = true;
                        r.status
                            .ci_policies
                            .push(fv_agent_proto::CiPolicy::default());
                    }
                    r
                }
            })
        }
        fn power(&self, reboot: bool) -> Result<(), AgentError> {
            self.calls.borrow_mut().push(format!("power:{reboot}"));
            if reboot {
                self.boot.set(self.boot.get() + 1);
            }
            if !reboot {
                if let Some(f) = &self.stop_vm {
                    f.set_running(false);
                }
            }
            Ok(())
        }
        fn exec(&self, command: &str, _t: Duration) -> Result<String, AgentError> {
            if command == BOOT_ID_COMMAND {
                let late = self.boot.get() > 1 && self.boot_delay.get() > 0;
                if late {
                    self.boot_delay.set(self.boot_delay.get() - 1);
                }
                return Ok(format!("boot{}\r\n", self.boot.get() - u32::from(late)));
            }
            self.calls.borrow_mut().push(format!("exec:{command}"));
            Ok(self.events.clone())
        }
    }

    fn fast() -> Gpu3dTimings {
        Gpu3dTimings {
            agent: Duration::from_millis(50),
            verify: Duration::from_millis(80),
            poll: Duration::from_millis(5),
            stop: Duration::from_millis(60),
            ci_early: Duration::from_millis(20),
        }
    }

    fn run(
        r: &Rig,
        g: &FakeGuest,
        events: &mut Vec<Gpu3dEvent>,
    ) -> Result<Gpu3dOutcome, CoreError> {
        r.m.run_gpu3d_task("g", g, &AtomicBool::new(false), fast(), |e| events.push(e))
    }

    #[test]
    fn adaptateur_lu_et_pilote_charge() {
        let a =
            parse_adapter("Red Hat VirtIO GPU 3D controller | OK | 0 | 100.6.101.58000").unwrap();
        assert_eq!(a.name, "Red Hat VirtIO GPU 3D controller");
        assert_eq!((a.status.as_str(), a.error_code), ("OK", 0));
        assert!(driver_loaded(&status(
            "Red Hat VirtIO GPU 3D controller | OK | 0 | 1"
        )));
        assert!(!driver_loaded(&status(
            "Red Hat VirtIO GPU 3D controller | Error | 43 | 1"
        )));
        assert!(!driver_loaded(&status(
            "Red Hat VirtIO GPU DOD controller | OK | 0 | 1"
        )));
        assert!(!driver_loaded(&status("")));
        assert_eq!(parse_adapter(""), None);
    }

    #[test]
    fn refus_code_integrity_detecte_et_explique() {
        let ev = "Event[0]: Id: 3077 ... Code Integrity determined that a process attempted to load \\Device\\HarddiskVolume3\\Windows\\System32\\drivers\\viogpu3d.sys that did not meet the policy";
        assert!(mentions_ci_block(ev));
        assert!(!mentions_ci_block("Id: 3077 autre.sys"));
        assert!(!mentions_ci_block(""));
        let m = explain_failure("vm1", "politique-ci", "a0e4 (Ferrovisor drivers)", false);
        assert!(
            m.contains("Code Integrity") && m.contains("--remove-ci-policy") && m.contains("vm1")
        );
        let m = explain_failure("vm1", "verification", "adaptateur : x", true);
        assert!(m.contains("3077/3004") && m.contains("--remove-ci-policy"));
        let m = explain_failure("vm1", "verification", "adaptateur : x", false);
        assert!(m.contains("virtio --auto-driver"));
        assert!(explain_failure("vm1", "pnputil", "boum", false).contains("pnputil"));
    }

    #[test]
    fn pile_3d_absente_ou_incomplete() {
        assert!(stack_problem(None).unwrap().contains("FV_3D_PREFIX"));
        let d = tempfile::tempdir().unwrap();
        assert!(stack_problem(Some(d.path()))
            .unwrap()
            .contains("incomplète"));
        fs::create_dir_all(d.path().join("lib")).unwrap();
        fs::create_dir_all(d.path().join("libexec")).unwrap();
        fs::write(d.path().join("lib/libvirglrenderer.1.dylib"), "x").unwrap();
        fs::write(d.path().join("libexec/virgl_render_server"), "x").unwrap();
        assert_eq!(stack_problem(Some(d.path())), None);
    }

    #[test]
    fn activation_refusee_si_pile_absente() {
        let r = rig();
        let e =
            r.m.enable_3d_checked("g", true, Some("pile 3D introuvable".into()));
        assert!(matches!(e, Err(CoreError::Gpu3d(m)) if m.contains("pile 3D")));
        assert_eq!(r.cfg().display.gpu, GpuMode::Virtio);
        assert_eq!(r.cfg().display.gpu_driver_task, GpuDriverTask::None);
    }

    #[test]
    fn activation_sans_secure_boot_arme_l_installation() {
        let r = rig();
        r.set(|c| c.firmware.secure_boot = false);
        let info = r.m.enable_3d_checked("g", false, None).unwrap();
        assert_eq!(info.config.display.gpu, GpuMode::Virgl);
        assert_eq!(info.config.display.gpu_driver_task, GpuDriverTask::Install);
        assert!(!info.config.display.restore_secure_boot);
        assert_eq!(info.gpu3d, Gpu3dPhase::Pending);
    }

    #[test]
    fn activation_avec_secure_boot_demande_confirmation() {
        let r = rig();
        r.set(|c| c.firmware.secure_boot = true);
        let e = r.m.enable_3d_checked("g", false, None);
        assert!(matches!(e, Err(CoreError::Gpu3dNeedsSecureBootOff(n)) if n == "g"));
        assert!(
            r.cfg().firmware.secure_boot,
            "rien n'a changé sans confirmation"
        );
        assert_eq!(r.cfg().display.gpu, GpuMode::Virtio);
    }

    /// Pilote signé par Microsoft : Secure Boot reste actif, sans confirmation.
    #[test]
    fn activation_pilote_signe_garde_secure_boot() {
        let r = rig();
        r.set(|c| {
            c.firmware.secure_boot = true;
            c.display.gpu_driver_signed = true;
        });
        let info = r.m.enable_3d_checked("g", false, None).unwrap();
        assert!(info.config.firmware.secure_boot);
        assert!(!info.config.display.restore_secure_boot);
        assert_eq!(info.config.display.gpu, GpuMode::Virgl);
        assert_eq!(info.config.display.gpu_driver_task, GpuDriverTask::Install);
    }

    #[test]
    fn activation_vm_en_marche_refusee() {
        let r = rig();
        r.fake.set_running(true);
        assert!(matches!(
            r.m.enable_3d_checked("g", true, None),
            Err(CoreError::Running(_))
        ));
    }

    #[test]
    fn desactivation_sans_pilote_repasse_en_2d_tout_de_suite() {
        let r = rig();
        r.set(|c| {
            c.display.gpu = GpuMode::Virgl;
            c.display.gpu_driver_task = GpuDriverTask::Install;
        });
        let (info, pending) = r.m.disable_3d("g").unwrap();
        assert!(!pending);
        assert_eq!(info.config.display.gpu, GpuMode::Virtio);
        assert_eq!(info.config.display.gpu_driver_task, GpuDriverTask::None);
    }

    #[test]
    fn desactivation_avec_pilote_arme_la_desinstallation() {
        let r = rig();
        r.set(|c| {
            c.display.gpu = GpuMode::Virgl;
            c.display.gpu_driver_installed = true;
        });
        let (info, pending) = r.m.disable_3d("g").unwrap();
        assert!(pending);
        assert_eq!(
            info.config.display.gpu_driver_task,
            GpuDriverTask::Uninstall
        );
        assert_eq!(
            info.config.display.gpu,
            GpuMode::Virgl,
            "toujours 3D tant que le pilote est là"
        );
    }

    #[test]
    fn phases_selon_vm_et_agent() {
        let r = rig();
        let phase = |r: &Rig| r.m.gpu3d_phase("g").unwrap();
        assert_eq!(phase(&r), Gpu3dPhase::None);
        r.set(|c| {
            c.display.gpu = GpuMode::Virgl;
            c.display.gpu_driver_task = GpuDriverTask::Install;
        });
        assert_eq!(phase(&r), Gpu3dPhase::Pending, "VM arrêtée");
        r.fake.set_running(true);
        assert_eq!(phase(&r), Gpu3dPhase::Pending, "agent pas encore vu");
        fs::write(r.b.agent_seen_marker(), "").unwrap();
        assert_eq!(phase(&r), Gpu3dPhase::Installing);
        r.set(|c| c.display.gpu_driver_task = GpuDriverTask::Verify);
        assert_eq!(phase(&r), Gpu3dPhase::Verifying);
        r.set(|c| c.display.gpu_driver_task = GpuDriverTask::Uninstall);
        assert_eq!(phase(&r), Gpu3dPhase::Uninstalling);
        r.set(|c| {
            c.display.gpu_driver_task = GpuDriverTask::None;
            c.display.gpu_driver_error = Some("boum".into());
        });
        assert_eq!(phase(&r), Gpu3dPhase::Failed);
        assert!(Gpu3dPhase::Installing
            .label(GpuDriverTask::Install)
            .is_some());
        assert!(Gpu3dPhase::None.label(GpuDriverTask::None).is_none());
    }

    #[test]
    fn installation_complete_puis_verification() {
        let r = rig();
        r.set(|c| {
            c.display.gpu = GpuMode::Virgl;
            c.display.gpu_driver_task = GpuDriverTask::Install;
        });
        r.fake.set_running(true);
        let g = FakeGuest::new();
        let mut ev = Vec::new();
        let out = run(&r, &g, &mut ev).unwrap();
        assert_eq!(
            out,
            Gpu3dOutcome::Installed("Red Hat VirtIO GPU 3D controller | OK | 0 | 100.6".into())
        );
        let c = r.cfg();
        assert!(c.display.gpu_driver_installed);
        assert_eq!(c.display.gpu_driver_task, GpuDriverTask::None);
        assert!(c.display.gpu_driver_error.is_none());
        let calls = g.calls();
        assert_eq!(calls[0], "Install:true", "mode test demandé");
        assert_eq!(calls[1], "power:true", "Windows redémarre");
        assert!(calls[2..].iter().all(|c| c == "Status:false"));
        assert_eq!(
            ev,
            vec![
                Gpu3dEvent::WaitingAgent,
                Gpu3dEvent::Installing,
                Gpu3dEvent::Rebooting,
                Gpu3dEvent::Verifying
            ]
        );
    }

    #[test]
    fn l_etat_lu_avant_le_redemarrage_ne_compte_pas() {
        let r = rig();
        r.set(|c| {
            c.display.gpu = GpuMode::Virgl;
            c.display.gpu_driver_task = GpuDriverTask::Install;
        });
        r.fake.set_running(true);
        let g = FakeGuest::new();
        g.boot_delay.set(3);
        // Le pilote 3D s'annonce chargé dès la séance d'avant : seul le numéro de séance doit faire attendre.
        *g.statuses.borrow_mut() = vec!["Red Hat VirtIO GPU 3D controller | OK | 0 | 100.6".into()];
        // Délai large : le test compte les lectures de la séance, il ne dépend pas de la charge de la machine.
        let timings = Gpu3dTimings {
            verify: Duration::from_secs(60),
            ..fast()
        };
        let outcome =
            r.m.run_gpu3d_task("g", &g, &AtomicBool::new(false), timings, |_| {})
                .unwrap();
        assert!(matches!(outcome, Gpu3dOutcome::Installed(_)));
        assert_eq!(g.boot_delay.get(), 0, "attend la séance suivante");
    }

    #[test]
    fn mode_test_pas_encore_effectif_redemarre_une_fois_puis_reessaie() {
        let r = rig();
        r.set(|c| {
            c.display.gpu = GpuMode::Virgl;
            c.display.gpu_driver_task = GpuDriverTask::Install;
        });
        r.fake.set_running(true);
        let g = FakeGuest::new();
        let mut refus = report(false, "pnputil", "");
        refus.status.testsigning = true;
        *g.first_install.borrow_mut() = Some(refus);
        let mut ev = Vec::new();
        assert!(matches!(
            run(&r, &g, &mut ev).unwrap(),
            Gpu3dOutcome::Installed(_)
        ));
        let calls = g.calls();
        // Install (refusé) → redémarrage → Install (accepté) → redémarrage → vérification.
        assert_eq!(
            &calls[..4],
            ["Install:true", "power:true", "Install:true", "power:true"]
        );
        assert_eq!(g.boot.get(), 3, "deux redémarrages exactement");
        assert!(r.cfg().display.gpu_driver_installed);
    }

    #[test]
    fn refus_pnputil_persistant_apres_redemarrage_echoue_sans_boucle() {
        let r = rig();
        r.set(|c| {
            c.display.gpu = GpuMode::Virgl;
            c.display.gpu_driver_task = GpuDriverTask::Install;
        });
        r.fake.set_running(true);
        let mut g = FakeGuest::new();
        let mut refus = report(false, "pnputil", "");
        refus.status.testsigning = true;
        g.install = refus;
        let mut ev = Vec::new();
        let Gpu3dOutcome::Failed(m) = run(&r, &g, &mut ev).unwrap() else {
            panic!()
        };
        assert!(m.contains("pnputil"), "{m}");
        assert_eq!(g.boot.get(), 2, "un seul redémarrage de rattrapage");
        assert!(!r.cfg().display.gpu_driver_installed);
    }

    #[test]
    fn installation_bloquee_par_politique_ci_ne_modifie_rien_et_explique() {
        let r = rig();
        r.set(|c| {
            c.display.gpu = GpuMode::Virgl;
            c.display.gpu_driver_task = GpuDriverTask::Install;
        });
        r.fake.set_running(true);
        let mut g = FakeGuest::new();
        g.install = report(false, "politique-ci", "");
        let mut ev = Vec::new();
        let out = run(&r, &g, &mut ev).unwrap();
        let Gpu3dOutcome::Failed(m) = out else {
            panic!("{out:?}")
        };
        assert!(
            m.contains("Code Integrity") && m.contains("--remove-ci-policy"),
            "{m}"
        );
        let c = r.cfg();
        assert!(!c.display.gpu_driver_installed);
        assert_eq!(c.display.gpu_driver_task, GpuDriverTask::None);
        assert_eq!(c.display.gpu_driver_error.as_deref(), Some(m.as_str()));
        assert_eq!(r.m.gpu3d_phase("g").unwrap(), Gpu3dPhase::Failed);
        assert_eq!(g.calls(), vec!["Install:true"], "pas de redémarrage");
    }

    #[test]
    fn politique_ci_appliquee_et_code_39_abandonne_sans_attendre_le_delai_complet() {
        let r = rig();
        r.set(|c| {
            c.display.gpu = GpuMode::Virgl;
            c.display.gpu_driver_task = GpuDriverTask::Verify;
            c.display.gpu_driver_installed = true;
        });
        r.fake.set_running(true);
        let mut g = FakeGuest::new();
        g.ci_policy = true;
        *g.statuses.borrow_mut() = vec!["Red Hat VirtIO GPU 3D controller | Error | 39 | 1".into()];
        g.events = "Id: 3077 ... viogpu3d.sys".into();
        let mut t = fast();
        t.verify = Duration::from_secs(60);
        let start = Instant::now();
        let Gpu3dOutcome::Failed(m) =
            r.m.run_gpu3d_task("g", &g, &AtomicBool::new(false), t, |_| {})
                .unwrap()
        else {
            panic!()
        };
        assert!(start.elapsed() < Duration::from_secs(5), "attente complète");
        assert!(m.contains("3077/3004"), "{m}");
    }

    #[test]
    fn pilote_constate_charge_efface_l_echec_memorise() {
        let r = rig();
        r.set(|c| {
            c.display.gpu = GpuMode::Virgl;
            c.display.gpu_driver_error = Some("échec ancien".into());
        });
        r.m.confirm_gpu_driver_loaded("g").unwrap();
        let c = r.cfg();
        assert!(c.display.gpu_driver_installed);
        assert!(c.display.gpu_driver_error.is_none());
        // Une désinstallation armée n'est pas annulée.
        r.set(|c| c.display.gpu_driver_task = GpuDriverTask::Uninstall);
        r.m.confirm_gpu_driver_loaded("g").unwrap();
        assert_eq!(r.cfg().display.gpu_driver_task, GpuDriverTask::Uninstall);
    }

    #[test]
    fn code_39_sans_politique_lue_attend_le_delai_complet() {
        let mut s = status("Red Hat VirtIO GPU 3D controller | Error | 39 | 1");
        assert!(
            !ci_policy_blocks_driver(&s),
            "ci_read faux : pas de conclusion"
        );
        s.ci_read = true;
        assert!(!ci_policy_blocks_driver(&s), "aucune politique");
        s.ci_policies.push(fv_agent_proto::CiPolicy::default());
        assert!(ci_policy_blocks_driver(&s));
        s.adapter = "Red Hat VirtIO GPU 3D controller | Error | 10 | 1".into();
        assert!(!ci_policy_blocks_driver(&s), "autre erreur");
        s.adapter = "Red Hat VirtIO GPU DOD controller | Error | 39 | 1".into();
        assert!(!ci_policy_blocks_driver(&s), "pilote 2D");
    }

    #[test]
    fn verification_en_echec_lit_les_evenements_code_integrity() {
        let r = rig();
        r.set(|c| {
            c.display.gpu = GpuMode::Virgl;
            c.display.gpu_driver_task = GpuDriverTask::Verify;
            c.display.gpu_driver_installed = true;
        });
        r.fake.set_running(true);
        let mut g = FakeGuest::new();
        *g.statuses.borrow_mut() = vec!["Red Hat VirtIO GPU 3D controller | Error | 39 | 1".into()];
        g.events = "Id: 3077 ... viogpu3d.sys".into();
        let mut ev = Vec::new();
        let Gpu3dOutcome::Failed(m) = run(&r, &g, &mut ev).unwrap() else {
            panic!()
        };
        assert!(m.contains("3077/3004") && m.contains("Error | 39"), "{m}");
        assert!(
            r.cfg().display.gpu_driver_installed,
            "le pilote reste noté installé"
        );
        assert!(g.calls().iter().any(|c| c.starts_with("exec:wevtutil")));
    }

    #[test]
    fn agent_absent_echoue_sans_boucle() {
        let r = rig();
        r.set(|c| {
            c.display.gpu = GpuMode::Virgl;
            c.display.gpu_driver_task = GpuDriverTask::Install;
        });
        r.fake.set_running(true);
        let mut g = FakeGuest::new();
        g.connected = false;
        let mut ev = Vec::new();
        assert!(matches!(
            run(&r, &g, &mut ev).unwrap(),
            Gpu3dOutcome::Failed(_)
        ));
        assert_eq!(r.cfg().display.gpu_driver_task, GpuDriverTask::None);
    }

    #[test]
    fn desinstallation_arrete_windows_et_repasse_en_2d() {
        let r = rig();
        r.set(|c| {
            c.display.gpu = GpuMode::Virgl;
            c.display.gpu_driver_installed = true;
            c.display.gpu_driver_task = GpuDriverTask::Uninstall;
            c.display.restore_secure_boot = true;
        });
        r.fake.set_running(true);
        let mut g = FakeGuest::new();
        g.stop_vm = Some(r.fake.clone());
        let mut ev = Vec::new();
        assert_eq!(run(&r, &g, &mut ev).unwrap(), Gpu3dOutcome::Uninstalled);
        let c = r.cfg();
        assert_eq!(c.display.gpu, GpuMode::Virtio);
        assert!(!c.display.gpu_driver_installed);
        assert_eq!(c.display.gpu_driver_task, GpuDriverTask::None);
        assert!(
            c.display.restore_secure_boot,
            "proposition de réactiver Secure Boot conservée"
        );
        assert_eq!(g.calls(), vec!["Uninstall:true", "power:false"]);
        assert_eq!(
            ev,
            vec![
                Gpu3dEvent::WaitingAgent,
                Gpu3dEvent::Uninstalling,
                Gpu3dEvent::ShuttingDown
            ]
        );
    }

    #[test]
    fn desinstallation_en_echec_garde_la_3d() {
        let r = rig();
        r.set(|c| {
            c.display.gpu = GpuMode::Virgl;
            c.display.gpu_driver_installed = true;
            c.display.gpu_driver_task = GpuDriverTask::Uninstall;
        });
        r.fake.set_running(true);
        let mut g = FakeGuest::new();
        g.uninstall = report(false, "pnputil", "");
        let mut ev = Vec::new();
        assert!(matches!(
            run(&r, &g, &mut ev).unwrap(),
            Gpu3dOutcome::Failed(_)
        ));
        let c = r.cfg();
        assert!(c.display.gpu_driver_installed && c.display.gpu == GpuMode::Virgl);
    }

    #[test]
    fn version_de_macos_exigee_par_la_pile() {
        let mut b = vec![0u8; 32];
        b[..4].copy_from_slice(&0xfeed_facfu32.to_le_bytes());
        b[16..20].copy_from_slice(&2u32.to_le_bytes());
        for w in [0x1bu32, 8] {
            b.extend(w.to_le_bytes());
        }
        for w in [0x32u32, 24, 1, 0x001b_0200, 0, 0] {
            b.extend(w.to_le_bytes());
        }
        assert_eq!(macho_min_macos(&b), Some((27, 2)));
        assert_eq!(macho_min_macos(&b[..45]), None);
        assert_eq!(macho_min_macos(b"x"), None);
        assert!(macos_problem(Some((27, 2)), Some((26, 5))).is_some());
        assert!(macos_problem(Some((27, 2)), Some((27, 1))).is_some());
        assert_eq!(macos_problem(Some((27, 2)), Some((27, 2))), None);
        assert_eq!(macos_problem(None, Some((15, 0))), None);
        assert!(macos_problem(Some(WINDOWS_MIN_MACOS), Some((15, 6))).is_some());
        assert_eq!(macos_problem(Some(WINDOWS_MIN_MACOS), Some((26, 0))), None);
        assert!(macos_version().is_some_and(|v| v.0 >= 15));
    }

    #[test]
    fn trois_d_par_defaut_apres_l_installation() {
        let r = rig();
        let arm = |r: &Rig| {
            r.set(|c| {
                c.display.gpu3d_after_install = true;
                c.firmware.ferrovisor = true;
                c.firmware.secure_boot = true;
                c.unattended = true;
                c.install_iso = Some("/w.iso".into());
            })
        };
        // Windows pas encore installé, puis agent jamais vu : rien ne bouge.
        arm(&r);
        fs::write(r.b.agent_seen_marker(), "").unwrap();
        r.m.enable_3d_after_install(&r.b, true).unwrap();
        assert!(r.cfg().display.gpu3d_after_install);
        r.set(|c| c.install_iso = None);
        fs::remove_file(r.b.agent_seen_marker()).unwrap();
        r.m.enable_3d_after_install(&r.b, true).unwrap();
        assert_eq!(r.cfg().display.gpu, GpuMode::Virtio);
        // Installé : 3D, pilote à installer, Secure Boot conservé.
        fs::write(r.b.agent_seen_marker(), "").unwrap();
        r.m.enable_3d_after_install(&r.b, true).unwrap();
        let c = r.cfg();
        assert_eq!(c.display.gpu, GpuMode::Virgl);
        assert_eq!(c.display.gpu_driver_task, GpuDriverTask::Install);
        assert!(c.firmware.secure_boot && c.display.gpu_driver_signed);
        assert!(!c.display.gpu3d_after_install);
        // Mac qui ne peut pas : la VM reste en 2D, Secure Boot intact, sans nouvel essai.
        let r = rig();
        arm(&r);
        r.set(|c| c.install_iso = None);
        fs::write(r.b.agent_seen_marker(), "").unwrap();
        r.m.enable_3d_after_install(&r.b, false).unwrap();
        let c = r.cfg();
        assert_eq!(c.display.gpu, GpuMode::Virtio);
        assert!(c.firmware.secure_boot && !c.display.gpu3d_after_install);
        // L'utilisateur y renonce pendant l'installation (VM en marche).
        let r = rig();
        arm(&r);
        r.fake.set_running(true);
        assert!(!r.m.disable_3d("g").unwrap().1);
        assert!(!r.cfg().display.gpu3d_after_install);
    }

    #[test]
    fn rien_a_faire_et_verrou() {
        let r = rig();
        let g = FakeGuest::new();
        let mut ev = Vec::new();
        assert_eq!(run(&r, &g, &mut ev).unwrap(), Gpu3dOutcome::NothingToDo);
        r.set(|c| c.display.gpu_driver_task = GpuDriverTask::Install);
        let _held = RunLock::try_acquire(&r.b).unwrap();
        assert_eq!(run(&r, &g, &mut ev).unwrap(), Gpu3dOutcome::Busy);
        assert!(g.calls().is_empty());
    }

    #[test]
    fn nouvel_essai_et_reactivation_de_secure_boot() {
        let r = rig();
        assert!(
            matches!(r.m.retry_3d("g"), Err(CoreError::Gpu3d(_))),
            "pas en 3D"
        );
        r.set(|c| {
            c.display.gpu = GpuMode::Virgl;
            c.display.gpu_driver_error = Some("x".into());
        });
        let info = r.m.retry_3d("g").unwrap();
        assert_eq!(info.config.display.gpu_driver_task, GpuDriverTask::Install);
        assert!(info.config.display.gpu_driver_error.is_none());
    }
}
