//! Secure Boot des VM : choix du firmware, enrôlement des clés, migration explicite
//! (`fvctl firmware <vm> secure-boot on|off|status`). Voir `docs/phase-8.md`.

use std::fs;
use std::path::{Path, PathBuf};

use fv_backend::VmState;
use fv_config::{FirmwareConfig, VmBundle};
use fv_secureboot::enroll::{self, Enrollment, SbStatus};
use fv_secureboot::firmware::FerrovisorFirmware;
use fv_secureboot::keys::{self, FerrovisorCerts};
use fv_secureboot::varstore::VarStore;
use fv_secureboot::{ms, SbError};
use serde::Serialize;
use tracing::{info, warn};

#[cfg(test)]
use crate::CreateRequest;
use crate::{CoreError, Manager, VmInfo};

/// Secure Boot demandé à la création d'une VM.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SecureBootChoice {
    /// Firmware de Homebrew, sans Secure Boot (comportement d'avant la phase 8).
    #[default]
    Off,
    /// Secure Boot si le firmware Ferrovisor est construit, sinon comme `Off`.
    Auto,
    /// Secure Boot exigé (erreur si le firmware Ferrovisor est absent).
    On,
}

/// Emplacements utilisés pour le Secure Boot (injectables pour les tests).
#[derive(Debug, Clone)]
pub struct SbEnv {
    pub keys_dir: PathBuf,
    pub ms_dir: PathBuf,
    /// Dossier contenant déjà les objets Microsoft (tests, hors ligne) ; vérifiés par empreinte.
    pub ms_offline_dir: Option<PathBuf>,
    /// Firmware Ferrovisor ; `None` : à chercher à chaque appel.
    pub firmware: Option<FerrovisorFirmware>,
    /// Chercher le firmware sur le disque quand `firmware` est `None` (faux pour les tests).
    pub discover_firmware: bool,
    /// Objets Microsoft déjà chargés (tests) : évite le réseau et la vérification d'empreinte.
    pub ms_bundle: Option<ms::MsBundle>,
}

impl Default for SbEnv {
    fn default() -> Self {
        Self {
            keys_dir: keys::keys_dir(),
            ms_dir: ms::cache_dir(),
            ms_offline_dir: std::env::var_os("FV_SB_OFFLINE_DIR").map(PathBuf::from),
            firmware: None,
            discover_firmware: true,
            ms_bundle: None,
        }
    }
}

impl SbEnv {
    fn firmware(&self) -> Option<FerrovisorFirmware> {
        self.firmware.clone().or_else(|| {
            self.discover_firmware
                .then(FerrovisorFirmware::discover)
                .flatten()
        })
    }

    fn own_certs(&self) -> Option<FerrovisorCerts> {
        FerrovisorCerts::load(&self.keys_dir).ok()
    }

    /// Clés Ferrovisor (créées au besoin) + objets Microsoft vérifiés.
    pub fn enrollment(&self) -> Result<Enrollment, SbError> {
        keys::ensure_all(&self.keys_dir)?;
        let own = FerrovisorCerts::load(&self.keys_dir)?;
        let msb = match &self.ms_bundle {
            Some(b) => b.clone(),
            None => ms::load_all(&self.ms_dir, self.ms_offline_dir.as_deref())?,
        };
        Ok(Enrollment::new(&own, &msb))
    }
}

/// Variables initiales d'une nouvelle VM.
pub(crate) struct PreparedVars {
    firmware: FerrovisorFirmware,
    pub enroll: Option<Enrollment>,
}

/// État Secure Boot d'une VM (pour `fvctl firmware <vm> secure-boot status` et l'app).
#[derive(Debug, Clone, Serialize)]
pub struct SecureBootReport {
    /// La VM utilise le firmware Ferrovisor.
    pub ferrovisor_firmware: bool,
    /// Configuration : Secure Boot demandé pour cette VM.
    pub configured: bool,
    /// Le firmware Ferrovisor est construit sur cette machine.
    pub firmware_available: bool,
    pub firmware_version: Option<String>,
    /// Contenu réel de `efi-vars.fd` (clés enrôlées), si lisible.
    pub vars: Option<SbStatus>,
    /// Secure Boot réellement actif au prochain démarrage (clés enrôlées et firmware compatible).
    pub effective: bool,
    pub notes: Vec<String>,
}

fn sb_err(e: SbError) -> CoreError {
    CoreError::SecureBoot(e.to_string())
}

impl Manager {
    pub(crate) fn prepare_new_vm_secure_boot(
        &self,
        choice: SecureBootChoice,
    ) -> Result<Option<PreparedVars>, CoreError> {
        if choice == SecureBootChoice::Off {
            return Ok(None);
        }
        let Some(firmware) = self.sb.firmware() else {
            return if choice == SecureBootChoice::On {
                Err(CoreError::SecureBoot(
                    "firmware Ferrovisor introuvable : construisez-le avec \
                     scripts/build-firmware.sh"
                        .into(),
                ))
            } else {
                Ok(None)
            };
        };
        let enroll = self.sb.enrollment().map_err(|e| {
            CoreError::SecureBoot(format!(
                "{e} (créez la VM sans Secure Boot avec --secure-boot off si besoin)"
            ))
        })?;
        Ok(Some(PreparedVars {
            firmware,
            enroll: Some(enroll),
        }))
    }

    pub(crate) fn write_initial_vars(
        &self,
        bundle: &VmBundle,
        p: &PreparedVars,
    ) -> Result<(), CoreError> {
        let template = read(&p.firmware.vars)?;
        let image = enroll::build_vars(&template, p.enroll.as_ref(), None).map_err(sb_err)?;
        write_atomic(&bundle.efi_vars_path(), &image)
    }

    /// Active (`true`) ou coupe (`false`) Secure Boot pour une VM **arrêtée** : bascule sur le
    /// firmware Ferrovisor et reconstruit `efi-vars.fd` (les entrées de démarrage sont reprises ;
    /// l'ancien fichier est conservé dans `efi-vars.fd.avant-secure-boot`). Jamais appliqué
    /// automatiquement à une VM existante.
    pub fn set_secure_boot(&self, name: &str, on: bool) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        // Refusé aussi sur une VM suspendue : sa mémoire va avec les variables UEFI actuelles.
        let _lock = crate::snapshot::OpLock::acquire(&bundle, name)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        if !matches!(self.backend.status(&bundle), VmState::Stopped) {
            return Err(CoreError::Running(name.to_string()));
        }
        if on
            && config.gpu3d_excludes_secure_boot()
            && (config.display.gpu == fv_config::GpuMode::Virgl
                || config.display.gpu_driver_installed)
        {
            return Err(CoreError::SecureBoot(format!(
                "« {name} » utilise la 3D (pilote signé par un certificat de test, mode test de \
                 Windows) : Secure Boot l'empêcherait de charger le pilote (erreur 52, écran \
                 inactif). Désinstallez le pilote 3D et repassez en 2D d'abord (fvctl agent {name} \
                 gpu-driver uninstall, puis fvctl gpu {name} virtio), ou gardez Secure Boot coupé."
            )));
        }
        if !on && !config.firmware.ferrovisor {
            // Déjà sur le firmware de Homebrew : Secure Boot n'a jamais été actif.
            return self.info(bundle);
        }
        let firmware = self.sb.firmware().ok_or_else(|| {
            CoreError::SecureBoot(
                "firmware Ferrovisor introuvable : construisez-le avec scripts/build-firmware.sh"
                    .into(),
            )
        })?;
        let enroll = if on {
            Some(self.sb.enrollment().map_err(sb_err)?)
        } else {
            None
        };
        let template = read(&firmware.vars)?;
        let current = bundle.efi_vars_path();
        let previous = fs::read(&current)
            .ok()
            .and_then(|b| VarStore::parse(&b).ok());
        if previous.is_none() && current.exists() {
            warn!(
                vm = name,
                "variables UEFI existantes illisibles : entrées de démarrage non reprises"
            );
        }
        let image =
            enroll::build_vars(&template, enroll.as_ref(), previous.as_ref()).map_err(sb_err)?;
        if current.exists() {
            let backup = bundle.root().join("efi-vars.fd.avant-secure-boot");
            fs::copy(&current, &backup).map_err(|e| CoreError::Io {
                context: format!("sauvegarde de {}", current.display()),
                source: e,
            })?;
        }
        write_atomic(&current, &image)?;
        config.firmware = FirmwareConfig {
            ferrovisor: true,
            secure_boot: on,
        };
        bundle.save(&config)?;
        info!(vm = name, secure_boot = on, "Secure Boot modifié");
        self.info(bundle)
    }

    /// Rapport Secure Boot d'une VM (sans rien modifier).
    pub fn secure_boot_report(&self, name: &str) -> Result<SecureBootReport, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let config = bundle.load()?;
        let firmware = self.sb.firmware();
        let own = self.sb.own_certs();
        let vars = fs::read(bundle.efi_vars_path())
            .ok()
            .and_then(|b| enroll::status(&b, own.as_ref()).ok());
        let mut notes = Vec::new();
        if config.firmware.secure_boot && firmware.is_none() {
            notes.push(
                "firmware Ferrovisor introuvable : la VM ne démarrera pas \
                 (scripts/build-firmware.sh)"
                    .to_string(),
            );
        }
        if config.firmware.secure_boot && vars.as_ref().is_some_and(|v| !v.pk_enrolled) {
            notes.push("configuré actif mais aucune clé enrôlée dans efi-vars.fd".into());
        }
        if !config.firmware.ferrovisor && vars.as_ref().is_some_and(|v| v.pk_enrolled) {
            notes.push(
                "des clés sont enrôlées mais le firmware de Homebrew ne les vérifie pas".into(),
            );
        }
        let effective = config.firmware.ferrovisor
            && config.firmware.secure_boot
            && vars.as_ref().is_some_and(|v| v.active);
        Ok(SecureBootReport {
            ferrovisor_firmware: config.firmware.ferrovisor,
            configured: config.firmware.secure_boot,
            firmware_available: firmware.is_some(),
            firmware_version: firmware
                .as_ref()
                .and_then(|f| f.manifest.as_ref())
                .map(|m| m.edk2_tag.clone()),
            vars,
            effective,
            notes,
        })
    }
}

fn read(p: &Path) -> Result<Vec<u8>, CoreError> {
    fs::read(p).map_err(|e| CoreError::Io {
        context: format!("lecture de {}", p.display()),
        source: e,
    })
}

fn write_atomic(p: &Path, data: &[u8]) -> Result<(), CoreError> {
    let tmp = p.with_extension("fd.tmp");
    let io = |what: &str, e| CoreError::Io {
        context: format!("{what} {}", p.display()),
        source: e,
    };
    fs::write(&tmp, data).map_err(|e| io("écriture de", e))?;
    fs::rename(&tmp, p).map_err(|e| io("remplacement de", e))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testutil::{manager, req};
    use fv_secureboot::esl;
    use fv_secureboot::guid::owner_microsoft;
    use fv_secureboot::varstore::{synthetic_template, Variable, ATTR_BS, ATTR_NV, ATTR_RT};

    pub(crate) fn env(dir: &Path) -> SbEnv {
        let fw = dir.join("fw");
        fs::create_dir_all(&fw).unwrap();
        fs::write(fw.join("code.fd"), b"code").unwrap();
        fs::write(fw.join("vars.fd"), synthetic_template(true)).unwrap();
        SbEnv {
            keys_dir: dir.join("keys"),
            ms_dir: dir.join("ms"),
            ms_offline_dir: None,
            firmware: Some(FerrovisorFirmware {
                code: fw.join("code.fd"),
                vars: fw.join("vars.fd"),
                manifest: None,
            }),
            discover_firmware: false,
            ms_bundle: Some(ms::MsBundle {
                kek: vec![vec![4; 400]],
                db: vec![vec![6; 500], vec![7; 510]],
                dbx: esl::x509_list(owner_microsoft(), &[9; 40]),
            }),
        }
    }

    fn legacy_vars(dir: &Path) -> Vec<u8> {
        // « efi-vars.fd » d'une VM existante : modèle + une entrée de démarrage.
        let mut s = VarStore::parse(&synthetic_template(true)).unwrap();
        s.set(Variable {
            name: "Boot0003".into(),
            guid: fv_secureboot::guid::global_variable(),
            attributes: ATTR_NV | ATTR_BS | ATTR_RT,
            timestamp: [0; 16],
            data: vec![1, 2, 3],
        })
        .unwrap();
        let _ = dir;
        s.to_image()
    }

    #[test]
    fn nouvelle_vm_par_defaut_sans_secure_boot() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        let m = m.with_secure_boot_env(env(d.path()));
        let info = m.create(req("a")).unwrap();
        assert_eq!(info.config.firmware, FirmwareConfig::default());
        let r = m.secure_boot_report("a").unwrap();
        assert!(!r.effective && !r.configured && r.firmware_available);
    }

    #[test]
    fn nouvelle_vm_secure_boot_enrole_les_cles() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        let m = m.with_secure_boot_env(env(d.path()));
        let mut r = req("b");
        r.secure_boot = SecureBootChoice::On;
        let info = m.create(r).unwrap();
        assert!(info.config.firmware.ferrovisor && info.config.firmware.secure_boot);
        let rep = m.secure_boot_report("b").unwrap();
        assert!(rep.effective);
        let v = rep.vars.unwrap();
        assert_eq!(v.pk[0].name, "Ferrovisor Platform Key");
        assert_eq!(v.db.last().unwrap().name, "Ferrovisor Driver Signing");
        assert_eq!(v.kek.len(), 2);
        // les clés privées sont bien dans le dossier de l'environnement, droits 0600
        assert!(keys::audit_permissions(&d.path().join("keys")).is_empty());
    }

    /// Créer une nouvelle VM ne régénère ni ne réécrit jamais les clés existantes, et ne touche
    /// pas aux variables UEFI des VM déjà créées (étape 19b : clés en Rust).
    #[test]
    fn nouvelle_vm_ne_touche_ni_aux_cles_ni_aux_vm_existantes() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        let m = m.with_secure_boot_env(env(d.path()));
        let mut r = req("vieille");
        r.secure_boot = SecureBootChoice::On;
        m.create(r).unwrap();
        let keys_dir = d.path().join("keys");
        let snapshot = |dir: &Path| -> Vec<(String, Vec<u8>)> {
            let mut v: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.path().is_file())
                .map(|e| {
                    (
                        e.file_name().to_string_lossy().into_owned(),
                        fs::read(e.path()).unwrap(),
                    )
                })
                .collect();
            v.sort();
            v
        };
        let before = snapshot(&keys_dir);
        assert_eq!(before.len(), 9, "3 clés x (key, der, pem)");
        let vars_path = m.existing_bundle("vieille").unwrap().efi_vars_path();
        let vars_before = fs::read(&vars_path).unwrap();
        for name in ["nouvelle-1", "nouvelle-2"] {
            let mut r = req(name);
            r.secure_boot = SecureBootChoice::On;
            m.create(r).unwrap();
        }
        assert_eq!(
            snapshot(&keys_dir),
            before,
            "clés inchangées octet pour octet"
        );
        assert_eq!(fs::read(&vars_path).unwrap(), vars_before);
        // Les trois VM portent le même PK.
        for name in ["nouvelle-1", "nouvelle-2"] {
            let v = m.secure_boot_report(name).unwrap().vars.unwrap();
            assert_eq!(v.pk[0].name, "Ferrovisor Platform Key");
        }
    }

    fn native(name: &str, choice: SecureBootChoice) -> CreateRequest {
        let mut r = req(name);
        r.secure_boot = choice;
        r
    }

    #[test]
    fn nouvelle_vm_native_on_et_auto_enrolent_les_cles() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        let m = m.with_secure_boot_env(env(d.path()));
        for (name, choice) in [
            ("n-on", SecureBootChoice::On),
            ("n-auto", SecureBootChoice::Auto),
        ] {
            let info = m.create(native(name, choice)).unwrap();
            assert_eq!(info.config.backend, fv_config::BackendKind::Native);
            assert!(info.config.firmware.ferrovisor && info.config.firmware.secure_boot);
            let rep = m.secure_boot_report(name).unwrap();
            assert!(rep.effective, "{rep:?}");
            let v = rep.vars.unwrap();
            assert_eq!(v.pk[0].name, "Ferrovisor Platform Key");
            assert_eq!(v.kek.len(), 2);
            // `prepare` du backend ne remplace pas les variables enrôlées par le modèle vierge.
            let b = m.existing_bundle(name).unwrap();
            let vars = VarStore::parse(&fs::read(b.efi_vars_path()).unwrap()).unwrap();
            assert!(vars
                .get("PK", fv_secureboot::guid::global_variable())
                .is_some());
            assert!(b.raw_disk_path().is_file());
        }
    }

    #[test]
    fn nouvelle_vm_native_off_sans_secure_boot_et_on_exige_le_firmware() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        let m = m.with_secure_boot_env(env(d.path()));
        let info = m.create(native("n-off", SecureBootChoice::Off)).unwrap();
        assert!(!info.config.firmware.secure_boot);
        assert!(!m.secure_boot_report("n-off").unwrap().effective);
        // Sans firmware Ferrovisor : `auto` retombe sur « sans », `on` est refusé (rien créé).
        let (m, _) = manager(d.path());
        let mut e = env(d.path());
        e.firmware = None;
        let m = m.with_secure_boot_env(e);
        let info = m.create(native("n-auto", SecureBootChoice::Auto)).unwrap();
        assert_eq!(info.config.firmware, FirmwareConfig::default());
        assert!(matches!(
            m.create(native("n-on", SecureBootChoice::On)),
            Err(CoreError::SecureBoot(_))
        ));
        assert!(!m.root().join("n-on.fvm").exists());
    }

    #[test]
    fn demarrage_refuse_3d_avec_secure_boot_meme_natif() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        let m = m.with_secure_boot_env(env(d.path()));
        m.create(native("n3d", SecureBootChoice::On)).unwrap();
        // Les deux réglages s'excluent dans les deux sens.
        let e = m
            .set_display_gpu("n3d", fv_config::GpuMode::Virgl)
            .unwrap_err()
            .to_string();
        assert!(e.contains("secure-boot off"), "{e}");
        // Configuration modifiée à la main : le démarrage refuse.
        let b = m.existing_bundle("n3d").unwrap();
        let mut c = b.load().unwrap();
        c.display.gpu = fv_config::GpuMode::Virgl;
        b.save(&c).unwrap();
        let e = m.start("n3d").unwrap_err();
        assert!(matches!(e, CoreError::SecureBoot(_)), "{e}");
        c.display.gpu = fv_config::GpuMode::Virtio;
        b.save(&c).unwrap();
        m.start("n3d").unwrap();
        m.stop("n3d", true).unwrap();
        // Et l'activation sur une VM native en 3D est refusée.
        m.create(native("n3d-b", SecureBootChoice::Off)).unwrap();
        m.set_display_gpu("n3d-b", fv_config::GpuMode::Virgl)
            .unwrap();
        assert!(matches!(
            m.set_secure_boot("n3d-b", true),
            Err(CoreError::SecureBoot(_))
        ));
    }

    #[test]
    fn auto_sans_firmware_reste_comme_avant_et_on_echoue() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        let mut e = env(d.path());
        e.firmware = None;
        let m = m.with_secure_boot_env(e);
        let mut r = req("c");
        r.secure_boot = SecureBootChoice::Auto;
        assert_eq!(
            m.create(r).unwrap().config.firmware,
            FirmwareConfig::default()
        );
        let mut r = req("d");
        r.secure_boot = SecureBootChoice::On;
        assert!(matches!(m.create(r), Err(CoreError::SecureBoot(_))));
        assert!(
            !m.root().join("d.fvm").exists(),
            "aucun bundle à moitié créé"
        );
    }

    #[test]
    fn migration_explicite_et_retour() {
        let d = tempfile::tempdir().unwrap();
        let (m, fake) = manager(d.path());
        let m = m.with_secure_boot_env(env(d.path()));
        m.create(req("v")).unwrap();
        let bundle = m.existing_bundle("v").unwrap();
        fs::write(bundle.efi_vars_path(), legacy_vars(d.path())).unwrap();

        // jamais appliqué tout seul
        assert!(!m.secure_boot_report("v").unwrap().configured);

        // refusé VM en marche
        fs::write(bundle.efi_vars_path(), legacy_vars(d.path())).unwrap();
        m.start("v").unwrap();
        assert!(matches!(
            m.set_secure_boot("v", true),
            Err(CoreError::Running(_))
        ));
        m.stop("v", true).unwrap();
        let _ = &fake;

        let info = m.set_secure_boot("v", true).unwrap();
        assert!(info.config.firmware.ferrovisor && info.config.firmware.secure_boot);
        assert!(bundle
            .root()
            .join("efi-vars.fd.avant-secure-boot")
            .is_file());
        let vars = VarStore::parse(&fs::read(bundle.efi_vars_path()).unwrap()).unwrap();
        assert!(vars
            .get("Boot0003", fv_secureboot::guid::global_variable())
            .is_some());
        assert!(m.secure_boot_report("v").unwrap().effective);

        let info = m.set_secure_boot("v", false).unwrap();
        assert!(info.config.firmware.ferrovisor && !info.config.firmware.secure_boot);
        let rep = m.secure_boot_report("v").unwrap();
        assert!(!rep.effective && !rep.vars.unwrap().pk_enrolled);
        let vars = VarStore::parse(&fs::read(bundle.efi_vars_path()).unwrap()).unwrap();
        assert!(vars
            .get("Boot0003", fv_secureboot::guid::global_variable())
            .is_some());
    }

    #[test]
    fn secure_boot_et_3d_s_excluent() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        let m = m.with_secure_boot_env(env(d.path()));
        m.create(req("g")).unwrap();
        m.set_display_gpu("g", fv_config::GpuMode::Virgl).unwrap();
        let e = m.set_secure_boot("g", true).unwrap_err().to_string();
        assert!(
            e.contains("3D") && e.contains("gpu-driver uninstall"),
            "{e}"
        );
        m.set_display_gpu("g", fv_config::GpuMode::Virtio).unwrap();
        m.set_secure_boot("g", true).unwrap();
        let e = m
            .set_display_gpu("g", fv_config::GpuMode::Virgl)
            .unwrap_err()
            .to_string();
        assert!(e.contains("secure-boot off"), "{e}");
        m.set_secure_boot("g", false).unwrap();
        m.set_display_gpu("g", fv_config::GpuMode::Virgl).unwrap();
    }

    #[test]
    fn off_sur_vm_homebrew_ne_change_rien() {
        let d = tempfile::tempdir().unwrap();
        let (m, _) = manager(d.path());
        let m = m.with_secure_boot_env(env(d.path()));
        m.create(req("h")).unwrap();
        let before = m.get("h").unwrap().config;
        let after = m.set_secure_boot("h", false).unwrap().config;
        assert_eq!(before.firmware, after.firmware);
    }
}
