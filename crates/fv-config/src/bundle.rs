use std::fs;
use std::path::{Path, PathBuf};

use fv_net::editlock::EditLock;
use serde::{Deserialize, Serialize};

use crate::{validate_name, ConfigError, VmConfig};

/// Demande d'identité d'un clone Linux (`clone-identity.json`), sans secret : posée par le clonage,
/// transmise à l'agent invité par le relais d'agent au premier `hello`, retirée quand l'agent
/// confirme (voir [`VmBundle::clone_identity_request`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloneIdentityRequest {
    /// Nom d'hôte du clone (déjà assaini).
    pub hostname: String,
    /// Régénérer `/etc/machine-id`.
    #[serde(default)]
    pub machine_id: bool,
    /// Régénérer les clés d'hôte SSH.
    #[serde(default)]
    pub ssh_keys: bool,
}

impl CloneIdentityRequest {
    /// Lit la demande ; `None` si le fichier est absent ou illisible.
    pub fn read(path: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }

    /// Écrit la demande (atomique : écriture puis renommage).
    pub fn write(&self, path: &Path) -> std::io::Result<()> {
        let tmp = path.with_extension("json.tmp");
        fs::write(
            &tmp,
            serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?,
        )?;
        fs::rename(&tmp, path)
    }
}

/// Extension d'un bundle de VM.
pub const BUNDLE_EXTENSION: &str = "fvm";

/// Dossier de données : `~/Library/Application Support/Ferrovisor`, ou `$FV_HOME` s'il est défini.
/// Contient `VMs/`, `cache/` (ISO téléchargées) et `tools/` (média des outils invité).
pub fn data_root() -> PathBuf {
    data_root_from(
        std::env::var_os("FV_HOME").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
    )
}

/// Dossiers de données de Ferrovisor (celui en service et celui par défaut), en chemins réels : jamais montrés à une VM par un
/// dossier partagé. Elle y changerait les réglages des VM (dossiers partagés, micro) ou leurs disques.
pub fn protected_roots() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut v: Vec<PathBuf> = [data_root(), data_root_from(None, home)]
        .iter()
        .filter_map(|p| p.canonicalize().ok())
        .collect();
    v.dedup();
    v
}

/// Dossier racine des VM : `<data_root>/VMs`.
pub fn vms_root() -> PathBuf {
    data_root().join("VMs")
}

fn data_root_from(fv_home: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = fv_home.filter(|p| !p.as_os_str().is_empty()) {
        return dir;
    }
    home.unwrap_or_else(|| PathBuf::from("."))
        .join("Library/Application Support/Ferrovisor")
}

/// Chemins d'un bundle `<nom>.fvm` (voir docs/ARCHITECTURE.md).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmBundle {
    root: PathBuf,
}

impl VmBundle {
    /// Bundle situé à un chemin donné (sans accès disque).
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Bundle d'une VM nommée dans `vms_root`.
    pub fn named(vms_root: &Path, name: &str) -> Result<Self, ConfigError> {
        validate_name(name)?;
        Ok(Self::at(
            vms_root.join(format!("{name}.{BUNDLE_EXTENSION}")),
        ))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn config_path(&self) -> PathBuf {
        self.root.join("config.json")
    }
    pub fn disk_path(&self) -> PathBuf {
        self.root.join("disk.qcow2")
    }
    /// Disque brut du backend natif (`fv-vmm` ne lit pas le qcow2) : présent seulement s'il a été
    /// fourni (copie APFS d'un disque brut…).
    pub fn raw_disk_path(&self) -> PathBuf {
        self.root.join("disk.raw")
    }
    pub fn efi_vars_path(&self) -> PathBuf {
        self.root.join("efi-vars.fd")
    }
    pub fn tpm_dir(&self) -> PathBuf {
        self.root.join("tpm")
    }
    /// Instantanés de la VM : un sous-dossier par instantané (`meta.json`, `efi-vars.fd`,
    /// `tpm/`, `config.json`). L'état du disque est dans `disk.qcow2` (instantanés internes).
    pub fn snapshots_dir(&self) -> PathBuf {
        self.root.join("snapshots")
    }
    pub fn snapshot_dir(&self, id: &str) -> PathBuf {
        self.snapshots_dir().join(id)
    }
    pub fn run_dir(&self) -> PathBuf {
        self.root.join("run")
    }
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }
    pub fn unattend_dir(&self) -> PathBuf {
        self.root.join("unattend")
    }
    pub fn unattend_xml(&self) -> PathBuf {
        self.unattend_dir().join("autounattend.xml")
    }
    pub fn unattend_iso(&self) -> PathBuf {
        self.root.join("unattend.iso")
    }
    /// Média cloud-init NoCloud (étiquette `cidata`) des VM Linux créées depuis une image cloud.
    pub fn cidata_iso(&self) -> PathBuf {
        self.root.join("cidata.iso")
    }
    /// Média d'amorçage et de réponses de l'installation automatique d'une VM Linux depuis une
    /// ISO (étape 16f) : contient le hachage du mot de passe ; effacé puis supprimé à la fin.
    pub fn answers_iso(&self) -> PathBuf {
        self.root.join("answers.iso")
    }
    /// Demande d'identité d'un clone Linux (étape 16h, `clone-identity.json`, sans secret) : nom
    /// d'hôte à appliquer, clés à régénérer. Posée au clonage, retirée par le relais d'agent quand
    /// l'agent de l'invité confirme l'avoir appliquée. Capturée avec les instantanés à froid.
    pub fn clone_identity_request(&self) -> PathBuf {
        self.root.join("clone-identity.json")
    }
    /// État de l'installation automatique Linux (`install-linux.json`, sans secret).
    pub fn linux_install_state(&self) -> PathBuf {
        self.root.join("install-linux.json")
    }
    /// Copie du journal série de la séance précédente d'une installation Linux (diagnostic).
    pub fn install_previous_log(&self) -> PathBuf {
        self.logs_dir().join("install-previous.log")
    }
    pub fn qmp_socket(&self) -> PathBuf {
        self.run_dir().join("qmp.sock")
    }
    pub fn vnc_socket(&self) -> PathBuf {
        self.run_dir().join("vnc.sock")
    }
    /// Socket de l'écran `screen` : 0 pour le principal.
    pub fn screen_socket(&self, screen: u32) -> PathBuf {
        if screen == 0 {
            return self.vnc_socket();
        }
        self.run_dir().join(format!("vnc{}.sock", screen + 1))
    }
    /// Socket des clients hôtes de l'agent (app, fvctl), servi par le relais.
    pub fn agent_socket(&self) -> PathBuf {
        self.run_dir().join("agent.sock")
    }
    /// Socket du relais d'agent côté moteur : le moteur s'y connecte en client.
    pub fn agent_engine_socket(&self) -> PathBuf {
        self.run_dir().join("agent-engine.sock")
    }
    /// Fichier pid du relais d'agent hôte (`fv-agent-relay`).
    pub fn agent_relay_pid_file(&self) -> PathBuf {
        self.run_dir().join("agent-relay.pid")
    }
    pub fn agent_relay_log(&self) -> PathBuf {
        self.logs_dir().join("agent-relay.log")
    }
    /// Dossier du partage Samba de la VM (`smb.conf`, base de comptes, mot de passe, journaux).
    pub fn shares_dir(&self) -> PathBuf {
        self.root.join("shares")
    }
    /// Marqueur écrit au démarrage du moteur quand la redirection SMB (`guestfwd`) est active.
    pub fn share_active_marker(&self) -> PathBuf {
        self.run_dir().join("share.active")
    }
    /// Marqueur écrit au démarrage du moteur quand les dossiers partagés passent par virtio-fs
    /// (VM Linux, étape 19e) : une ligne `étiquette<TAB>lecture-seule<TAB>chemin` par périphérique.
    pub fn virtiofs_active_marker(&self) -> PathBuf {
        self.run_dir().join("virtiofs.active")
    }
    /// Configuration avec laquelle la séance en cours a démarré (elle a pu être modifiée depuis).
    pub fn session_config(&self) -> PathBuf {
        self.run_dir().join("session.json")
    }
    /// Dossiers virtio-fs imposés au prochain démarrage : ceux que décrit la mémoire à recharger.
    /// Même format que [`Self::virtiofs_active_marker`] ; vide : aucun.
    pub fn virtiofs_resume(&self) -> PathBuf {
        self.root.join("virtiofs-resume")
    }
    /// Marqueur durable : le dernier `Hello` de l'agent Linux annonçait `virtiofs` (agent à jour et
    /// noyau capable). Sert au réglage « auto » des dossiers partagés ; absent : CIFS comme avant.
    pub fn virtiofs_support_marker(&self) -> PathBuf {
        self.root.join("linux-virtiofs")
    }
    /// Marqueur posé par le relais d'agent dès que l'agent de l'invité s'annonce (`hello`) : preuve
    /// que `Installer.cmd` a installé l'agent pendant cette séance (installation automatique,
    /// phase 12b). Retiré au démarrage de la VM, jamais à son arrêt.
    pub fn agent_seen_marker(&self) -> PathBuf {
        self.run_dir().join("agent-seen")
    }
    /// Marqueur posé par le relais d'agent quand l'invité annonce que sa première configuration est
    /// terminée sans erreur (cloud-init, bureau, redémarrage compris ; étape 16e) : le média
    /// `cidata` peut alors être détaché. Jamais retiré au démarrage ni à l'arrêt : c'est une
    /// preuve durable, consommée par `Manager::finish_cidata`.
    pub fn provisioned_marker(&self) -> PathBuf {
        self.run_dir().join("provisioned")
    }
    /// Marqueur posé par l'hôte avant tout arrêt qu'il demande (`fvctl stop`, app, fermeture) :
    /// un arrêt venu de l'hôte n'est jamais la fin d'une installation automatique. Retiré au
    /// démarrage de la VM, jamais à son arrêt.
    pub fn stop_requested_marker(&self) -> PathBuf {
        self.run_dir().join("stop-requested")
    }
    /// Marqueur écrit au démarrage d'une VM Linux lancée avec la 3D expérimentale
    /// (`FV_EXPERIMENTAL_LINUX_3D`, étape 16g) : l'instantané à chaud la refuse d'après ce que la
    /// VM en marche utilise réellement, pas d'après l'environnement du processus qui le demande.
    pub fn linux_3d_marker(&self) -> PathBuf {
        self.run_dir().join("linux-3d")
    }
    pub fn tpm_socket(&self) -> PathBuf {
        self.run_dir().join("tpm.sock")
    }
    /// Fichier pid d'un moteur lancé hors `fv-vmm` (le relais d'agent s'arrête quand il meurt).
    pub fn engine_pid_file(&self) -> PathBuf {
        self.run_dir().join("engine.pid")
    }
    pub fn swtpm_pid_file(&self) -> PathBuf {
        self.run_dir().join("swtpm.pid")
    }
    /// Fichier pid du VMM natif `fv-vmm` (phase 10).
    pub fn vmm_pid_file(&self) -> PathBuf {
        self.run_dir().join("vmm.pid")
    }
    /// Console série du VMM natif (socket Unix : l'hôte s'y connecte).
    pub fn serial_socket(&self) -> PathBuf {
        self.run_dir().join("serial.sock")
    }
    /// Journal du VMM natif (sortie d'erreur).
    pub fn vmm_log(&self) -> PathBuf {
        self.logs_dir().join("vmm.log")
    }
    /// Copie de la console série de l'invité (VMM natif).
    pub fn serial_log(&self) -> PathBuf {
        self.logs_dir().join("serial.log")
    }
    pub fn swtpm_log(&self) -> PathBuf {
        self.logs_dir().join("swtpm.log")
    }

    pub fn exists(&self) -> bool {
        self.config_path().is_file()
    }

    /// Crée l'arborescence du bundle (échoue s'il existe déjà) et écrit la configuration.
    pub fn create(&self, config: &VmConfig) -> Result<(), ConfigError> {
        if self.root.exists() {
            return Err(ConfigError::BundleExists(self.root.clone()));
        }
        for dir in [
            self.root.clone(),
            self.tpm_dir(),
            self.run_dir(),
            self.logs_dir(),
        ] {
            fs::create_dir_all(&dir)
                .map_err(|e| ConfigError::io(format!("création de {}", dir.display()), e))?;
        }
        self.save(config)
    }

    /// Charge la configuration du bundle.
    pub fn load(&self) -> Result<VmConfig, ConfigError> {
        let path = self.config_path();
        let data = fs::read(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ConfigError::BundleNotFound(self.root.clone())
            } else {
                ConfigError::io(format!("lecture de {}", path.display()), e)
            }
        })?;
        serde_json::from_slice(&data).map_err(|source| ConfigError::Json { path, source })
    }

    /// À tenir de [`Self::load`] à [`Self::save`] pour changer un réglage : sans lui, l'app et `fvctl`
    /// peuvent partir de la même version et l'un effacer le changement de l'autre.
    pub fn edit_lock(&self) -> Result<EditLock, ConfigError> {
        let path = self.root.join(".config.lock");
        EditLock::acquire(&path).map_err(|e| match e.kind() {
            std::io::ErrorKind::WouldBlock => ConfigError::Locked,
            std::io::ErrorKind::NotFound => ConfigError::BundleNotFound(self.root.clone()),
            _ => ConfigError::io(format!("verrou de {}", path.display()), e),
        })
    }

    /// Enregistre la configuration de façon atomique (fichier temporaire + rename).
    pub fn save(&self, config: &VmConfig) -> Result<(), ConfigError> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let path = self.config_path();
        // Nom propre à cette écriture : l'app et `fvctl` peuvent enregistrer au même instant.
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .root
            .join(format!("config.json.{}-{n}.tmp", std::process::id()));
        let json = serde_json::to_vec_pretty(config).map_err(|source| ConfigError::Json {
            path: path.clone(),
            source,
        })?;
        // Vraiment sur le disque avant de remplacer l'ancienne : une coupure de courant ne doit pas laisser
        // une configuration vide.
        let written = fs::File::create(&tmp).and_then(|mut f| {
            std::io::Write::write_all(&mut f, &json)?;
            f.sync_all()
        });
        written
            .map_err(|e| ConfigError::io(format!("écriture de {}", tmp.display()), e))
            .and_then(|()| {
                fs::rename(&tmp, &path)
                    .map_err(|e| ConfigError::io(format!("remplacement de {}", path.display()), e))
            })
            .inspect_err(|_| {
                let _ = fs::remove_file(&tmp);
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn racine_par_defaut_et_surcharge() {
        let def = data_root_from(None, Some(PathBuf::from("/Users/x"))).join("VMs");
        assert_eq!(
            def,
            PathBuf::from("/Users/x/Library/Application Support/Ferrovisor/VMs")
        );
        let over = data_root_from(
            Some(PathBuf::from("/tmp/fv")),
            Some(PathBuf::from("/Users/x")),
        );
        assert_eq!(over, PathBuf::from("/tmp/fv"));
    }

    #[test]
    fn chemins() {
        let b = VmBundle::named(Path::new("/r"), "win 11").unwrap();
        assert_eq!(b.root(), Path::new("/r/win 11.fvm"));
        assert_eq!(b.disk_path(), Path::new("/r/win 11.fvm/disk.qcow2"));
        assert_eq!(b.efi_vars_path(), Path::new("/r/win 11.fvm/efi-vars.fd"));
        assert_eq!(
            b.snapshot_dir("ab12cd34"),
            Path::new("/r/win 11.fvm/snapshots/ab12cd34")
        );
        assert_eq!(b.qmp_socket(), Path::new("/r/win 11.fvm/run/qmp.sock"));
        assert_eq!(b.tpm_socket(), Path::new("/r/win 11.fvm/run/tpm.sock"));
        assert_eq!(b.vnc_socket(), Path::new("/r/win 11.fvm/run/vnc.sock"));
        assert_eq!(b.agent_socket(), Path::new("/r/win 11.fvm/run/agent.sock"));
        assert_eq!(
            b.agent_engine_socket(),
            Path::new("/r/win 11.fvm/run/agent-engine.sock")
        );
        assert_eq!(
            b.agent_relay_pid_file(),
            Path::new("/r/win 11.fvm/run/agent-relay.pid")
        );
        assert_eq!(
            b.agent_relay_log(),
            Path::new("/r/win 11.fvm/logs/agent-relay.log")
        );
    }

    #[test]
    fn nom_malveillant_refuse() {
        assert!(VmBundle::named(Path::new("/r"), "../x").is_err());
    }

    #[test]
    fn create_load_save() {
        let dir = tempfile::tempdir().unwrap();
        let b = VmBundle::named(dir.path(), "t").unwrap();
        let mut c = VmConfig::new("t");
        b.create(&c).unwrap();
        for d in [b.tpm_dir(), b.run_dir(), b.logs_dir()] {
            assert!(d.is_dir());
        }
        assert_eq!(b.load().unwrap(), c);
        c.cpus = 2;
        b.save(&c).unwrap();
        assert_eq!(b.load().unwrap().cpus, 2);
        assert!(!b.root().join("config.json.tmp").exists());
        assert!(matches!(b.create(&c), Err(ConfigError::BundleExists(_))));
    }

    #[test]
    fn load_absent() {
        let dir = tempfile::tempdir().unwrap();
        let b = VmBundle::named(dir.path(), "nope").unwrap();
        assert!(matches!(b.load(), Err(ConfigError::BundleNotFound(_))));
    }
}
