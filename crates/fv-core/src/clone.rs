//! Clone complet instantané d'une VM : `clonefile` du bundle entier (APFS, copie à la demande :
//! aucune place disque au départ), puis régénération de l'identité du clone.

use std::fs;

use fv_backend::VmState;
use fv_config::{CloneIdentityRequest, VmBundle, VmConfig};
use tracing::{info, warn};
use uuid::Uuid;

use crate::fsutil::{clone_tree, remove_any};
use crate::snapshot::OpLock;
use crate::{CoreError, Manager, Progress, ProgressFn, VmInfo};

/// Options de clonage.
///
/// Par défaut le clone est **identique** : TPM copié, instantanés non copiés. Le TPM copié est
/// le choix sûr tant qu'on ne sait pas si Windows a chiffré le disque (BitLocker scellé au TPM) :
/// un TPM neuf demanderait alors la clé de récupération, voire rendrait le clone inutilisable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CloneOptions {
    /// Garde les instantanés de la VM d'origine dans le clone.
    pub keep_snapshots: bool,
    /// Réinitialise le TPM (état swtpm vierge) au lieu de le copier. Avec BitLocker actif,
    /// Windows demandera la clé de récupération au premier démarrage.
    pub fresh_tpm: bool,
    /// Instantané (identifiant ou nom) dont le clone reprend le disque, le TPM et les réglages, au lieu de l'état
    /// actuel. Sa mémoire n'est pas reprise.
    pub snapshot: Option<String>,
    /// Le clone est un modèle (voir `Manager::set_template`).
    pub template: bool,
}

/// Nom d'ordinateur Windows : 15 caractères au plus, pas seulement des chiffres.
fn windows_hostname(name: &str) -> String {
    let h: String = fv_image::cloudinit::sanitize_hostname(name)
        .chars()
        .take(15)
        .collect();
    let h = h.trim_matches('-');
    if h.chars().all(|c| c.is_ascii_digit()) {
        return format!("PC-{}", h.chars().take(12).collect::<String>());
    }
    h.to_ascii_uppercase()
}

fn io_err(context: impl Into<String>, source: std::io::Error) -> CoreError {
    CoreError::Io {
        context: context.into(),
        source,
    }
}

/// Média `cidata` d'un clone dont l'original n'a plus le sien : nouvel `instance-id`, nom d'hôte
/// du clone, compte existant, **aucun mot de passe**. `None` : pas une VM créée depuis une image
/// cloud.
fn fresh_clone_cidata(config: &VmConfig, new_name: &str) -> Result<Option<Vec<u8>>, CoreError> {
    let Some(l) = config
        .linux
        .as_ref()
        .filter(|l| l.source == fv_config::LinuxSource::CloudImage)
    else {
        return Ok(None);
    };
    let Some(user) = l.username.as_deref() else {
        return Ok(None);
    };
    let groups: &[&str] = match l.distro {
        fv_config::LinuxDistro::Fedora => &["wheel"],
        _ => &["sudo", "adm"],
    };
    let id = fv_image::cloudinit::new_instance_id();
    let host = fv_image::cloudinit::sanitize_hostname(new_name);
    fv_image::cloudinit::build_iso(&fv_image::cloudinit::CloudInit {
        instance_id: &id,
        hostname: &host,
        username: user,
        password_hash: "",
        groups,
        agent: None,
        desktop: None,
        regional: None,
    })
    .map(Some)
    .map_err(|e| CoreError::InvalidIso {
        path: std::path::PathBuf::new(),
        reason: e.to_string(),
    })
}

/// VM en construction dans un dossier à part, invisible de la liste, puis publiée par renommage.
/// Le dossier est verrouillé tant qu'il sert : les restes d'une construction coupée net (sans
/// verrou) sont retirés à la suivante. Supprimé à la sortie s'il n'a pas été publié.
pub(crate) struct Building {
    dir: std::path::PathBuf,
    _lock: fs::File,
}

const BUILDING_SUFFIX: &str = ".fvm.partial";

fn try_flock(dir: &std::path::Path) -> Option<fs::File> {
    use std::os::fd::AsRawFd;
    let f = fs::File::open(dir).ok()?;
    // SAFETY: descripteur valide pendant l'appel.
    (unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(f)
}

impl Building {
    pub(crate) fn begin(root: &std::path::Path, name: &str) -> Result<Self, CoreError> {
        for e in fs::read_dir(root).into_iter().flatten().flatten() {
            // Âge minimal : un autre processus vient peut-être de créer le sien, pas encore verrouillé.
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|a| a.as_secs() > 60));
            let stale = e.file_name().to_string_lossy().ends_with(BUILDING_SUFFIX);
            if stale && old && try_flock(&e.path()).is_some() {
                let _ = remove_any(&e.path());
            }
        }
        let id = &Uuid::new_v4().simple().to_string()[..8];
        let dir = root.join(format!("{name}.{id}{BUILDING_SUFFIX}"));
        fs::create_dir(&dir).map_err(|e| io_err(format!("création de {}", dir.display()), e))?;
        let Some(lock) = try_flock(&dir) else {
            let _ = remove_any(&dir);
            return Err(CoreError::Busy(name.to_string()));
        };
        Ok(Self { dir, _lock: lock })
    }

    pub(crate) fn bundle(&self) -> VmBundle {
        VmBundle::at(self.dir.join("vm"))
    }

    pub(crate) fn publish(self, dest: &VmBundle) -> Result<(), CoreError> {
        // Le renommage échoue de lui-même si une VM de ce nom a été créée entre-temps.
        fs::rename(self.dir.join("vm"), dest.root())
            .map_err(|e| io_err(format!("création de {}", dest.root().display()), e))
    }
}

impl Drop for Building {
    fn drop(&mut self) {
        let _ = remove_any(&self.dir);
    }
}

impl Manager {
    /// Clone une VM arrêtée sous un nouveau nom : nouvel identifiant, `run/`, `logs/` et
    /// `shares/` (donc nouveau mot de passe Samba, régénéré au démarrage) vides.
    ///
    /// Windows est en double (même SID et même nom de machine) : acceptable pour un usage
    /// personnel, à éviter si les deux VM rejoignent un même domaine ou réseau d'entreprise.
    pub fn clone_vm(
        &self,
        name: &str,
        new_name: &str,
        opts: CloneOptions,
        progress: ProgressFn<'_>,
    ) -> Result<VmInfo, CoreError> {
        let src = self.existing_bundle(name)?;
        fv_config::validate_new_name(new_name)?;
        let dest = self.bundle(new_name)?;
        if dest.root().exists() {
            return Err(CoreError::AlreadyExists(new_name.to_string()));
        }
        let _lock = OpLock::acquire(&src, name)?;
        if self.backend.status(&src) != VmState::Stopped {
            return Err(CoreError::Running(name.to_string()));
        }
        crate::snapshot::recover_interrupted(&src)?;
        let snapshot = opts
            .snapshot
            .as_deref()
            .map(|key| crate::snapshot::find(&crate::snapshot::read_metas(&src), key).cloned())
            .transpose()?;
        let building = Building::begin(&self.root, new_name)?;
        let b = building.bundle();

        progress(Progress::new("Clonage du bundle", None));
        (|| -> Result<(), CoreError> {
            clone_tree(src.root(), b.root())
                .map_err(|e| io_err(format!("clonage de {}", src.root().display()), e))?;
            progress(Progress::new("Nouvelle identité du clone", None));
            // `conversion-backup/` : ancien disque laissé par la conversion de moteur de la
            // version 1.0.0-alpha.1 ; il appartient à la VM d'origine.
            for d in [
                b.run_dir(),
                b.logs_dir(),
                b.shares_dir(),
                b.root().join("conversion-backup"),
            ] {
                remove_any(&d).map_err(|e| io_err(format!("nettoyage de {}", d.display()), e))?;
            }
            for d in [b.run_dir(), b.logs_dir()] {
                fs::create_dir_all(&d)
                    .map_err(|e| io_err(format!("création de {}", d.display()), e))?;
            }
            if let Some(meta) = &snapshot {
                progress(Progress::new("Retour du clone à l'instantané", None));
                crate::snapshot::restore_cold_inner(self, &b, meta, true, &|_| Ok(()), false)?;
                crate::snapshot::write_current(&b, Some(&meta.id));
            }
            if opts.fresh_tpm {
                remove_any(&b.tpm_dir()).map_err(|e| io_err("réinitialisation du TPM", e))?;
                fs::create_dir_all(b.tpm_dir())
                    .map_err(|e| io_err("création du dossier TPM", e))?;
            }
            let mut config = b.load()?;
            if opts.keep_snapshots {
                // Verrous et sauvegardes temporaires n'ont pas de sens dans le clone.
                for f in [".lock", ".restore-backup"] {
                    let _ = remove_any(&b.snapshots_dir().join(f));
                }
            } else {
                progress(Progress::new("Retrait des instantanés du clone", None));
                remove_any(&b.snapshots_dir())
                    .map_err(|e| io_err("suppression des instantanés du clone", e))?;
                for s in self.backend.list_disk_snapshots(&b)? {
                    self.backend.delete_disk_snapshot(&b, &s.tag)?;
                }
            }
            // Identité d'un clone Linux (étape 16h), deux niveaux qui se complètent :
            // 1. VM créée depuis une image cloud : le média `cidata` reçoit un nouvel `instance-id`
            //    **et le nom d'hôte du clone**, pour que cloud-init rejoue les étapes « par
            //    instance » (clés SSH de l'hôte, `machine-id`, nom d'hôte) :
            //    - média encore présent (premier démarrage de l'original pas terminé) : réécrit à
            //      partir de l'original (compte, hachage, agent conservés) ;
            //    - média déjà détaché (étape 16e) : un média neuf **sans mot de passe** (le compte
            //      et son mot de passe sont dans l'image clonée) ;
            // 2. toute VM Linux (image cloud **ou ISO**, sans média `cidata`) : une demande
            //    d'identité (`clone-identity.json`) que le relais d'agent transmet à l'agent invité
            //    au premier `hello` du clone (voir `fv-agent-linux::identity`).
            if config.is_linux() {
                let host = fv_image::cloudinit::sanitize_hostname(new_name);
                let cidata = b.cidata_iso();
                if cidata.is_file() {
                    let iso = fs::read(&cidata)
                        .map_err(|e| io_err(format!("lecture de {}", cidata.display()), e))?;
                    let iso = match fv_image::cloudinit::rebrand_for_clone(&iso, &host) {
                        Ok(n) => Some(n),
                        Err(e) => {
                            // Média d'une forme inconnue : au moins un nouvel instance-id ; le nom
                            // d'hôte est alors posé par l'agent.
                            warn!(clone = new_name, %e, "média cidata non réécrit : instance-id seul");
                            let mut raw = iso;
                            (fv_image::cloudinit::renew_instance_id(&mut raw) > 0).then_some(raw)
                        }
                    };
                    if let Some(iso) = iso {
                        // `clonefile` partage les blocs : on remplace le fichier au lieu de
                        // l'écrire en place, pour ne jamais toucher à celui de la VM d'origine.
                        remove_any(&cidata).map_err(|e| io_err("remplacement de cidata.iso", e))?;
                        fs::write(&cidata, iso)
                            .map_err(|e| io_err(format!("écriture de {}", cidata.display()), e))?;
                        info!(
                            clone = new_name,
                            "nouvel instance-id et nom d'hôte cloud-init pour le clone"
                        );
                    }
                } else if let Some(iso) = fresh_clone_cidata(&config, new_name)? {
                    fs::write(&cidata, iso)
                        .map_err(|e| io_err(format!("écriture de {}", cidata.display()), e))?;
                    info!(
                        clone = new_name,
                        "média cidata neuf (sans mot de passe) pour le clone"
                    );
                }
                // Image cloud : cloud-init régénère déjà les clés SSH de l'hôte (nouvelle
                // instance) ; l'agent complète par le nom d'hôte et le `machine-id` (les VM de
                // l'étape 16a n'ont pas la commande qui le régénère). ISO : tout vient de l'agent.
                let cloud = config
                    .linux
                    .as_ref()
                    .is_some_and(|l| l.source == fv_config::LinuxSource::CloudImage);
                CloneIdentityRequest {
                    hostname: host,
                    machine_id: true,
                    ssh_keys: !cloud,
                }
                .write(&b.clone_identity_request())
                .map_err(|e| io_err("écriture de clone-identity.json", e))?;
            } else {
                // Même nom d'ordinateur que l'original : les deux se gêneraient sur un réseau.
                CloneIdentityRequest {
                    hostname: windows_hostname(new_name),
                    machine_id: false,
                    ssh_keys: false,
                }
                .write(&b.clone_identity_request())
                .map_err(|e| io_err("écriture de clone-identity.json", e))?;
            }
            config.id = Uuid::new_v4();
            // Nouvelles adresses MAC : deux cartes de même MAC ne peuvent pas être sur un réseau.
            for a in &mut config.network.adapters {
                *a = fv_config::NetAdapter::new(&a.network);
            }
            config.name = new_name.to_string();
            config.created_at = chrono::Utc::now();
            // Choix propre à la VM d'origine : deux copies ne doivent pas s'ouvrir avec la session.
            config.start_at_login = false;
            config.template = opts.template;
            let config: VmConfig = config.clone();
            b.save(&config)?;
            Ok(())
        })()?;
        building.publish(&dest)?;
        info!(source = name, clone = new_name, "VM clonée");
        if opts.fresh_tpm {
            warn!("TPM réinitialisé : BitLocker demandera la clé de récupération");
        }
        progress(Progress::new("Terminé", Some(1.0)));
        self.info(dest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{manager, req};
    use crate::{RestoreOptions, SnapshotKind};

    fn noop(_: Progress) {}

    #[test]
    fn identite_regeneree_et_fichiers_exclus() {
        let d = tempfile::tempdir().unwrap();
        let (m, fake) = manager(d.path());
        let info = m.create(req("src")).unwrap();
        let sb = VmBundle::at(&info.path);
        fake.set_state(&sb, "v1");
        // Restes d'une exécution précédente et secrets à ne pas copier.
        fs::create_dir_all(sb.shares_dir()).unwrap();
        fs::write(sb.shares_dir().join("password"), "secret").unwrap();
        fs::write(sb.logs_dir().join("vmm.log"), "log").unwrap();
        fs::write(sb.run_dir().join("vmm.pid"), "1").unwrap();
        // Ancien disque laissé par une conversion faite avec la version 1.0.0-alpha.1.
        let backup = sb.root().join("conversion-backup");
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join("disk.qcow2"), "ancien").unwrap();
        let snap = m.take_snapshot("src", "s1", "", &noop).unwrap();

        let c = m
            .clone_vm("src", "copie", CloneOptions::default(), &noop)
            .unwrap();
        let cb = VmBundle::at(&c.path);
        assert_eq!(c.config.name, "copie");
        assert_ne!(c.config.id, info.config.id);
        assert_eq!(c.config.memory_mib, info.config.memory_mib);
        assert_eq!(c.state, VmState::Stopped);
        assert!(!cb.root().join("conversion-backup").exists());
        assert!(backup.is_dir(), "la sauvegarde reste à l'original");
        // Disque, UEFI et TPM copiés (clone identique par défaut).
        assert_eq!(fs::read_to_string(cb.raw_disk_path()).unwrap(), "v1");
        assert_eq!(fs::read_to_string(cb.efi_vars_path()).unwrap(), "v1");
        assert_eq!(
            fs::read_to_string(cb.tpm_dir().join("state")).unwrap(),
            "v1"
        );
        // run/ et logs/ vides, partage Samba (mot de passe) régénérable, aucun instantané.
        assert_eq!(fs::read_dir(cb.run_dir()).unwrap().count(), 0);
        assert_eq!(fs::read_dir(cb.logs_dir()).unwrap().count(), 0);
        assert!(!cb.shares_dir().exists());
        assert!(!cb.snapshots_dir().exists());
        assert!(m.snapshots("copie").unwrap().is_empty());
        assert!(
            fake.disk_tags(&cb).is_empty(),
            "instantanés internes du disque retirés"
        );
        // L'original est intact.
        assert!(sb.shares_dir().join("password").is_file());
        assert_eq!(m.snapshots("src").unwrap().len(), 1);
        assert!(fake.disk_tags(&sb).contains(&snap.id));
        assert_eq!(sb.load().unwrap().id, info.config.id);
        // Les deux VM sont indépendantes.
        fake.set_state(&cb, "autre");
        assert_eq!(fs::read_to_string(sb.raw_disk_path()).unwrap(), "v1");
        assert_eq!(m.list().unwrap().len(), 2);
    }

    #[test]
    fn le_clone_d_une_vm_cloud_recoit_un_nouvel_instance_id() {
        let d = tempfile::tempdir().unwrap();
        let (m, fake) = manager(d.path());
        let info = m.create(req("src")).unwrap();
        let sb = VmBundle::at(&info.path);
        en_linux(&sb, fv_config::LinuxSource::CloudImage);
        fake.set_state(&sb, "v1");
        let hash = fv_image::crypt::hash_password("pw");
        let id = fv_image::cloudinit::new_instance_id();
        let iso = fv_image::cloudinit::build_iso(&fv_image::cloudinit::CloudInit {
            instance_id: &id,
            hostname: "src",
            username: "louis",
            password_hash: &hash,
            groups: &["sudo"],
            agent: None,
            desktop: None,
            regional: None,
        })
        .unwrap();
        fs::write(sb.cidata_iso(), &iso).unwrap();
        let c = m
            .clone_vm("src", "copie", CloneOptions::default(), &noop)
            .unwrap();
        let cb = VmBundle::at(&c.path);
        let (orig, cloned) = (
            fs::read(sb.cidata_iso()).unwrap(),
            fs::read(cb.cidata_iso()).unwrap(),
        );
        assert_eq!(orig, iso, "l'original n'est pas modifié");
        assert_eq!(cloned.len(), orig.len());
        assert!(!String::from_utf8_lossy(&cloned).contains(&id));
        assert!(String::from_utf8_lossy(&cloned).contains(&format!("passwd: '{hash}'")));
        // Un clone du clone change encore.
        let c2 = m
            .clone_vm("copie", "copie2", CloneOptions::default(), &noop)
            .unwrap();
        assert_ne!(
            fs::read(VmBundle::at(&c2.path).cidata_iso()).unwrap(),
            cloned
        );
    }

    /// Fait de la VM `b` une VM Linux de la source donnée.
    fn en_linux(b: &VmBundle, source: fv_config::LinuxSource) {
        let mut c = b.load().unwrap();
        c.os = fv_config::GuestOs::Linux;
        c.linux = Some(fv_config::LinuxConfig {
            distro: fv_config::LinuxDistro::Ubuntu,
            source,
            username: Some("louis".into()),
            desktop: fv_config::LinuxDesktop::None,
        });
        b.save(&c).unwrap();
    }

    fn lire_cidata(b: &VmBundle) -> (String, String) {
        let (_, f) = fv_image::iso9660::read_flat(&fs::read(b.cidata_iso()).unwrap()).unwrap();
        let t =
            |n: &str| String::from_utf8(f.iter().find(|x| x.0 == n).unwrap().1.clone()).unwrap();
        (t("user-data"), t("meta-data"))
    }

    #[test]
    fn clone_cloud_avec_media_present_nouveau_nom_d_hote_et_demande_d_identite() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake) = manager(d.path());
        let info = m.create(req("src")).unwrap();
        let sb = VmBundle::at(&info.path);
        en_linux(&sb, fv_config::LinuxSource::CloudImage);
        let hash = fv_image::crypt::hash_password("pw");
        let iso = fv_image::cloudinit::build_iso(&fv_image::cloudinit::CloudInit {
            instance_id: "iid-0123456789abcdef",
            hostname: "src",
            username: "louis",
            password_hash: &hash,
            groups: &["sudo"],
            agent: Some(&[0x7f, b'E', b'L', b'F', 9]),
            desktop: None,
            regional: None,
        })
        .unwrap();
        fs::write(sb.cidata_iso(), &iso).unwrap();
        let c = m
            .clone_vm("src", "Mon Clone_2", CloneOptions::default(), &noop)
            .unwrap();
        let cb = VmBundle::at(&c.path);
        let (u, meta) = lire_cidata(&cb);
        assert!(u.contains("\nhostname: 'mon-clone-2'\n"), "{u}");
        assert!(meta.contains("local-hostname: 'mon-clone-2'\n"));
        assert!(!meta.contains("iid-0123456789abcdef"));
        assert!(
            u.contains(&format!("passwd: '{hash}'")),
            "mot de passe conservé"
        );
        assert_eq!(fs::read(sb.cidata_iso()).unwrap(), iso, "original intact");
        let r = CloneIdentityRequest::read(&cb.clone_identity_request()).unwrap();
        assert_eq!(
            r,
            CloneIdentityRequest {
                hostname: "mon-clone-2".into(),
                machine_id: true,
                ssh_keys: false
            }
        );
        assert!(
            !sb.clone_identity_request().exists(),
            "rien pour l'original"
        );
        // Le clone du clone prend son propre nom.
        let c2 = m
            .clone_vm("Mon Clone_2", "troisieme", CloneOptions::default(), &noop)
            .unwrap();
        let (u2, _) = lire_cidata(&VmBundle::at(&c2.path));
        assert!(u2.contains("\nhostname: 'troisieme'\n"));
    }

    #[test]
    fn clone_cloud_detache_media_neuf_sans_mot_de_passe() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake) = manager(d.path());
        let info = m.create(req("src")).unwrap();
        let sb = VmBundle::at(&info.path);
        en_linux(&sb, fv_config::LinuxSource::CloudImage);
        let c = m
            .clone_vm("src", "copie-2", CloneOptions::default(), &noop)
            .unwrap();
        let cb = VmBundle::at(&c.path);
        let (u, meta) = lire_cidata(&cb);
        assert!(
            u.contains("\nhostname: 'copie-2'\n")
                && !u.contains("\n    passwd:")
                && !u.contains("$6$")
        );
        assert!(meta.starts_with("instance-id: iid-"));
        let r = CloneIdentityRequest::read(&cb.clone_identity_request()).unwrap();
        assert!(r.machine_id && !r.ssh_keys && r.hostname == "copie-2");
    }

    #[test]
    fn clone_d_une_vm_installee_depuis_une_iso_tout_passe_par_l_agent() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake) = manager(d.path());
        let info = m.create(req("debian")).unwrap();
        let sb = VmBundle::at(&info.path);
        en_linux(&sb, fv_config::LinuxSource::Iso);
        let c = m
            .clone_vm("debian", "Debian Test", CloneOptions::default(), &noop)
            .unwrap();
        let cb = VmBundle::at(&c.path);
        assert!(
            !cb.cidata_iso().exists(),
            "pas de média cidata pour une VM d'ISO"
        );
        let r = CloneIdentityRequest::read(&cb.clone_identity_request()).unwrap();
        assert_eq!(
            r,
            CloneIdentityRequest {
                hostname: "debian-test".into(),
                machine_id: true,
                ssh_keys: true
            }
        );
        // Aucun secret dans la demande.
        let brut = fs::read_to_string(cb.clone_identity_request()).unwrap();
        assert!(!brut.contains("pass") && !brut.contains("$6$"), "{brut}");
    }

    #[test]
    fn clone_windows_seulement_un_nouveau_nom_d_ordinateur() {
        let d = tempfile::tempdir().unwrap();
        let (m, _fake) = manager(d.path());
        let info = m.create(req("win")).unwrap();
        let sb = VmBundle::at(&info.path);
        CloneIdentityRequest {
            hostname: "x".into(),
            machine_id: true,
            ssh_keys: true,
        }
        .write(&sb.clone_identity_request())
        .unwrap();
        let c = m
            .clone_vm("win", "win2", CloneOptions::default(), &noop)
            .unwrap();
        let r =
            CloneIdentityRequest::read(&VmBundle::at(&c.path).clone_identity_request()).unwrap();
        assert_eq!(
            (r.hostname.as_str(), r.machine_id, r.ssh_keys),
            ("WIN2", false, false)
        );
        assert!(sb.clone_identity_request().exists());
    }

    #[test]
    fn options_tpm_neuf_et_instantanes_gardes() {
        let d = tempfile::tempdir().unwrap();
        let (m, fake) = manager(d.path());
        let info = m.create(req("src")).unwrap();
        let sb = VmBundle::at(&info.path);
        fake.set_state(&sb, "v1");
        let s = m.take_snapshot("src", "s1", "", &noop).unwrap();
        fake.set_state(&sb, "v2");

        let c = m
            .clone_vm(
                "src",
                "neuf",
                CloneOptions {
                    keep_snapshots: true,
                    fresh_tpm: true,
                    ..Default::default()
                },
                &noop,
            )
            .unwrap();
        let cb = VmBundle::at(&c.path);
        assert!(cb.tpm_dir().is_dir());
        assert_eq!(fs::read_dir(cb.tpm_dir()).unwrap().count(), 0, "TPM vierge");
        assert_eq!(
            fs::read_to_string(cb.efi_vars_path()).unwrap(),
            "v2",
            "UEFI gardé"
        );
        let l = m.snapshots("neuf").unwrap();
        assert_eq!(l.len(), 1);
        assert!(l[0].disk_present && l[0].meta.kind == SnapshotKind::Cold);
        assert!(
            !cb.snapshots_dir().join(".lock").exists()
                || cb.snapshots_dir().join(".lock").is_file()
        );
        // L'instantané du clone ramène son propre TPM d'origine (copie du TPM de l'original à
        // l'époque), indépendamment de l'original.
        m.restore_snapshot("neuf", &s.id, RestoreOptions::default(), &noop)
            .unwrap();
        assert_eq!(
            fs::read_to_string(cb.tpm_dir().join("state")).unwrap(),
            "v1"
        );
        assert_eq!(
            fs::read_to_string(sb.tpm_dir().join("state")).unwrap(),
            "v2"
        );
    }

    #[test]
    fn refus_et_nettoyage_en_cas_d_echec() {
        let d = tempfile::tempdir().unwrap();
        let (m, fake) = manager(d.path());
        m.create(req("src")).unwrap();
        m.create(req("autre")).unwrap();
        assert!(matches!(
            m.clone_vm("src", "autre", CloneOptions::default(), &noop),
            Err(CoreError::AlreadyExists(_))
        ));
        assert!(matches!(
            m.clone_vm("src", "../mal", CloneOptions::default(), &noop),
            Err(CoreError::Config(_))
        ));
        assert!(matches!(
            m.clone_vm("zz", "x", CloneOptions::default(), &noop),
            Err(CoreError::NotFound(_))
        ));
        m.start("src").unwrap();
        assert!(matches!(
            m.clone_vm("src", "x", CloneOptions::default(), &noop),
            Err(CoreError::Running(_))
        ));
        m.stop("src", true).unwrap();
        // Échec en cours de route (retrait d'un instantané interne) : aucun bundle à moitié fait.
        m.take_snapshot("src", "s", "", &noop).unwrap();
        fake.fail("delete_disk");
        assert!(m
            .clone_vm("src", "x", CloneOptions::default(), &noop)
            .is_err());
        assert_eq!(m.list().unwrap().len(), 2);
        let leftovers: Vec<_> = fs::read_dir(m.root())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !leftovers.iter().any(|n| n.contains("partial")),
            "{leftovers:?}"
        );
    }

    #[test]
    fn modele_verrouille_et_vm_creee_a_partir_de_lui() {
        let d = tempfile::tempdir().unwrap();
        let (m, fake) = manager(d.path());
        m.create(req("base")).unwrap();
        m.set_start_at_login("base", true).unwrap();
        let t = m.set_template("base", true).unwrap();
        assert!(t.config.template && !t.config.start_at_login);
        assert!(matches!(m.start("base"), Err(CoreError::Template(_))));
        assert!(!fake.log().iter().any(|l| l.starts_with("start")));

        let c = m
            .clone_vm(
                "base",
                "Poste de travail 12",
                CloneOptions::default(),
                &noop,
            )
            .unwrap();
        assert!(!c.config.template, "une VM ordinaire");
        let id = CloneIdentityRequest::read(&VmBundle::at(&c.path).clone_identity_request());
        assert_eq!(id.unwrap().hostname, "POSTE-DE-TRAVAI");
        m.start("Poste de travail 12").unwrap();
        assert!(matches!(
            m.set_template("Poste de travail 12", true),
            Err(CoreError::Running(_))
        ));

        fake.set_running(false);
        let opts = CloneOptions {
            template: true,
            ..Default::default()
        };
        assert!(
            m.clone_vm("base", "b2", opts, &noop)
                .unwrap()
                .config
                .template
        );
        m.set_template("base", false).unwrap();
        m.start("base").unwrap();
    }

    #[test]
    fn clone_depuis_un_instantane() {
        let d = tempfile::tempdir().unwrap();
        let (m, fake) = manager(d.path());
        let info = m.create(req("src")).unwrap();
        let sb = VmBundle::at(&info.path);
        let state = |b: &VmBundle| fs::read_to_string(b.raw_disk_path()).unwrap();
        fake.set_state(&sb, "v1");
        m.take_snapshot("src", "avant", "", &noop).unwrap();
        fake.set_state(&sb, "v2");
        let from = |s: &str| CloneOptions {
            snapshot: Some(s.into()),
            ..Default::default()
        };
        let c = m.clone_vm("src", "ancien", from("avant"), &noop).unwrap();
        assert_eq!(state(&VmBundle::at(&c.path)), "v1");
        assert_eq!(state(&sb), "v2", "original intact");
        assert_eq!(c.config.name, "ancien");
        assert_ne!(c.config.id, info.config.id);
        assert!(m.snapshots("ancien").unwrap().is_empty());
        assert_eq!(m.snapshots("src").unwrap().len(), 1);
        assert!(m.clone_vm("src", "x", from("inconnu"), &noop).is_err());
        assert!(!d.path().join("x.fvm").exists());
    }

    #[test]
    fn noms_d_ordinateur_windows() {
        for (n, h) in [
            ("win11-test", "WIN11-TEST"),
            ("Mon PC de jeu à moi", "MON-PC-DE-JEU-M"),
            ("2024", "PC-2024"),
        ] {
            assert_eq!(windows_hostname(n), h);
        }
    }
}
