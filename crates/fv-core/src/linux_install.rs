//! Installation automatique de Linux depuis une ISO (étape 16f) : état, suivi par la console
//! série et phases (voir `docs/phase-16f.md`).
//!
//! # Signal de fin
//!
//! Pas d'agent dans l'installateur : c'est la **console série** qui parle. Le script `fv.sh`
//! (média d'amorçage) écrit des lignes `FVINSTALL: stage=…` et `FVINSTALL: result=ok|fail…` sur
//! `/dev/ttyAMA0`, que `fv-vmm` recopie dans `logs/serial.log` (recréé à chaque démarrage de la
//! VM). Comme pour Windows, tout est **durable sur disque** : n'importe quel processus déduit la
//! phase, sans état à synchroniser.
//!
//! - `result=ok` + VM arrêtée : [`InstallPhase::Finalizing`] (éjection, effacement du média,
//!   redémarrage) ; l'arrêt venu de l'hôte n'y change rien, la preuve est dans le journal ;
//! - `result=fail` : [`InstallPhase::Failed`] ;
//! - VM en marche depuis plus de [`TIMEOUT_SECS`] sans résultat : [`InstallPhase::TimedOut`] ;
//! - VM arrêtée sans résultat : [`InstallPhase::Pending`] (jamais lancée, ou interrompue).

use std::io::{Read, Seek, SeekFrom};
use std::time::{SystemTime, UNIX_EPOCH};

use fv_backend::VmState;
use fv_config::{VmBundle, VmConfig};
use serde::{Deserialize, Serialize};

use crate::install::InstallPhase;

/// Durée maximale d'une installation avant de la déclarer en délai dépassé.
pub const TIMEOUT_SECS: u64 = 2 * 60 * 60;

/// Silence de la console série au-delà duquel on prévient qu'une question ou une erreur attend
/// peut-être à l'écran (l'installateur ne l'annonce pas lui-même : réseau coupé, par exemple).
pub const SILENCE_SECS: u64 = 10 * 60;

/// État persistant (sans aucun secret).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinuxInstallState {
    /// Clé de l'installateur (`debian`, `kali`, `ubuntu`, `fedora`).
    pub installer: String,
    /// Description de l'ISO (`.disk/info`).
    pub description: String,
    /// Début de la séance d'installation en cours (secondes Unix), `None` : pas démarrée.
    pub started_at: Option<u64>,
    pub timeout_secs: u64,
}

impl LinuxInstallState {
    pub fn new(installer: &str, description: &str) -> Self {
        Self {
            installer: installer.into(),
            description: description.into(),
            started_at: None,
            timeout_secs: TIMEOUT_SECS,
        }
    }
}

pub fn load(bundle: &VmBundle) -> Option<LinuxInstallState> {
    let t = std::fs::read_to_string(bundle.linux_install_state()).ok()?;
    serde_json::from_str(&t).ok()
}

pub fn save(bundle: &VmBundle, s: &LinuxInstallState) -> std::io::Result<()> {
    let json = serde_json::to_string_pretty(s).map_err(std::io::Error::other)?;
    std::fs::write(bundle.linux_install_state(), json)
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Ce que dit la console série.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Serial {
    /// Dernière étape annoncée (`start`, `partition`, `agent`).
    pub stage: Option<String>,
    pub result: Option<SerialResult>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SerialResult {
    Ok,
    /// Détail (`fail`, `fail:agent`).
    Failed(String),
}

/// Analyse un extrait de `serial.log` (les lignes parasites du noyau sont ignorées).
pub fn parse_serial(text: &str) -> Serial {
    let mut s = Serial::default();
    for line in text.lines() {
        let Some(i) = line.find(fv_image::linuxinstall::answers::SENTINEL) else {
            continue;
        };
        let rest = line[i + fv_image::linuxinstall::answers::SENTINEL.len()..].trim();
        let word = rest.split_whitespace().next().unwrap_or("");
        if let Some(st) = word.strip_prefix("stage=") {
            if st
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                && st.len() < 32
            {
                s.stage = Some(st.to_string());
            }
        } else if word == "result=ok" {
            s.result = Some(SerialResult::Ok);
        } else if let Some(f) = word.strip_prefix("result=") {
            if f.starts_with("fail") {
                s.result = Some(SerialResult::Failed(f.chars().take(40).collect()));
            }
        }
    }
    s
}

/// Lit la fin du journal série (1 Mio au plus).
pub fn read_serial(bundle: &VmBundle) -> Serial {
    let Ok(mut f) = std::fs::File::open(bundle.serial_log()) else {
        return Serial::default();
    };
    let len = f.metadata().map_or(0, |m| m.len());
    let from = len.saturating_sub(1 << 20);
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(from)).is_err() || f.take(1 << 20).read_to_end(&mut buf).is_err() {
        return Serial::default();
    }
    parse_serial(&String::from_utf8_lossy(&buf))
}

/// L'installation automatique Linux est-elle le sujet de cette VM ?
pub fn applies(config: &VmConfig) -> bool {
    config.is_linux() && config.unattended && config.install_iso.is_some()
}

pub fn timed_out(state: Option<&LinuxInstallState>, now: u64) -> bool {
    state.is_some_and(|s| {
        s.started_at
            .is_some_and(|t| now.saturating_sub(t) > s.timeout_secs)
    })
}

/// Phase (fonction pure sauf lecture de l'état et du journal sur disque).
pub fn phase_of(_config: &VmConfig, bundle: &VmBundle, vm: &VmState) -> InstallPhase {
    phase_from(read_serial(bundle), load(bundle).as_ref(), vm, now_secs())
}

pub fn phase_from(
    serial: Serial,
    state: Option<&LinuxInstallState>,
    vm: &VmState,
    now: u64,
) -> InstallPhase {
    match (vm, &serial.result) {
        (_, Some(SerialResult::Failed(_))) => InstallPhase::Failed,
        (VmState::Stopped, Some(SerialResult::Ok)) => InstallPhase::Finalizing,
        (VmState::Stopped, None) => InstallPhase::Pending,
        (_, _) if timed_out(state, now) => InstallPhase::TimedOut,
        _ => InstallPhase::Installing,
    }
}

/// Étape lisible et avancement approximatif (pourcentage).
pub fn stage_label(stage: Option<&str>) -> (&'static str, u8) {
    match stage {
        None => ("démarrage de l'installateur", 2),
        Some("start") => ("l'installateur a démarré (disque, réseau, paquets)", 10),
        Some("partition") => ("partitionnement, puis installation des paquets", 20),
        Some("agent") => ("installation de l'agent Ferrovisor dans le système", 90),
        Some(_) => ("installation en cours", 50),
    }
}

/// Avertissement si la console série se tait depuis longtemps (`None` : rien à signaler). Ce n'est
/// pas un échec : certaines étapes (mises à jour d'Ubuntu) sont longues et silencieuses.
pub fn silence_hint(silent_secs: u64) -> Option<String> {
    (silent_secs >= SILENCE_SECS).then(|| {
        format!(
            " ; aucune nouvelle depuis {} min : regardez l'écran de la VM, l'installateur attend \
             peut-être une réponse",
            silent_secs / 60
        )
    })
}

/// Secondes écoulées depuis la dernière écriture du journal série.
fn serial_silence(bundle: &VmBundle) -> u64 {
    std::fs::metadata(bundle.serial_log())
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map_or(0, |d| d.as_secs())
}

/// Texte de progression pour `fvctl status`, `fvctl install` et l'app.
pub fn progress_label(config: &VmConfig, bundle: &VmBundle, phase: InstallPhase) -> Option<String> {
    if !applies(config) {
        return None;
    }
    let state = load(bundle);
    let serial = read_serial(bundle);
    let who = state.as_ref().map_or("Linux", |s| s.installer.as_str());
    let elapsed = state
        .as_ref()
        .and_then(|s| s.started_at)
        .map(|t| now_secs().saturating_sub(t))
        .map(|s| format!(" ({} min {:02} s)", s / 60, s % 60))
        .unwrap_or_default();
    Some(match phase {
        InstallPhase::Installing => {
            let (l, pct) = stage_label(serial.stage.as_deref());
            let hint = silence_hint(serial_silence(bundle)).unwrap_or_default();
            format!("installation automatique de {who} : {l}, environ {pct} %{elapsed}{hint}")
        }
        InstallPhase::Pending => format!(
            "installation automatique de {who} prête, ou interrompue (le prochain démarrage la \
             relance depuis le début)"
        ),
        InstallPhase::Finalizing => {
            "installation terminée : éjection de l'ISO, effacement du média de réponses et \
             redémarrage"
                .to_string()
        }
        InstallPhase::Failed => format!(
            "l'installation de {who} a échoué ({}) : journal série conservé (fvctl install NOM \
             log), reprise possible par fvctl install NOM retry ou en manuel (fvctl install NOM \
             manual)",
            match &serial.result {
                Some(SerialResult::Failed(f)) => f.as_str(),
                _ => "erreur",
            }
        ),
        InstallPhase::TimedOut => format!(
            "installation de {who} sans résultat après {} min{elapsed} : dernière étape connue : \
             {} (fvctl install NOM log, retry, manual ou cancel)",
            state.as_ref().map_or(TIMEOUT_SECS, |s| s.timeout_secs) / 60,
            stage_label(serial.stage.as_deref()).0
        ),
        InstallPhase::None => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_de_la_console_signale() {
        assert!(silence_hint(SILENCE_SECS - 1).is_none());
        let h = silence_hint(12 * 60).unwrap();
        assert!(h.contains("12 min") && h.contains("écran"), "{h}");
    }

    #[test]
    fn analyse_du_journal_serie() {
        let t = "[    0.000] Linux version 6\r\nFVINSTALL: stage=start\r\nbruit\nFVINSTALL: stage=agent\nFVINSTALL: result=ok\n";
        let s = parse_serial(t);
        assert_eq!(s.stage.as_deref(), Some("agent"));
        assert_eq!(s.result, Some(SerialResult::Ok));
        let s = parse_serial("[ 1.0] FVINSTALL: result=fail:agent\n");
        assert_eq!(s.result, Some(SerialResult::Failed("fail:agent".into())));
        // Étape mal formée ou texte quelconque : ignoré.
        let s = parse_serial("FVINSTALL: stage=a;b\nFVINSTALL: truc\nFVINSTALL:\n");
        assert_eq!(s, Serial::default());
        assert_eq!(parse_serial(""), Serial::default());
    }

    #[test]
    fn phases() {
        let st = LinuxInstallState {
            started_at: Some(1000),
            ..LinuxInstallState::new("debian", "d")
        };
        let ok = Serial {
            stage: None,
            result: Some(SerialResult::Ok),
        };
        let ko = Serial {
            stage: None,
            result: Some(SerialResult::Failed("fail".into())),
        };
        let none = Serial::default();
        let run = VmState::Running;
        let stop = VmState::Stopped;
        assert_eq!(
            phase_from(none.clone(), Some(&st), &stop, 2000),
            InstallPhase::Pending
        );
        assert_eq!(
            phase_from(none.clone(), Some(&st), &run, 1500),
            InstallPhase::Installing
        );
        assert_eq!(
            phase_from(none.clone(), Some(&st), &run, 1000 + TIMEOUT_SECS + 1),
            InstallPhase::TimedOut
        );
        assert_eq!(
            phase_from(ok.clone(), Some(&st), &stop, 2000),
            InstallPhase::Finalizing
        );
        // Résultat ok mais la VM tourne encore : l'installateur finit de s'éteindre.
        assert_eq!(
            phase_from(ok.clone(), Some(&st), &run, 2000),
            InstallPhase::Installing
        );
        assert_eq!(
            phase_from(ko.clone(), Some(&st), &run, 2000),
            InstallPhase::Failed
        );
        assert_eq!(phase_from(ko, Some(&st), &stop, 2000), InstallPhase::Failed);
        // Pas de début enregistré : jamais de délai.
        assert_eq!(
            phase_from(none, None, &run, u64::MAX),
            InstallPhase::Installing
        );
    }

    // --- Création et cycle de vie, avec le moteur factice et de petites ISO factices -----------

    use crate::testutil::{manager, req};
    use crate::{CoreError, CreateRequest, LinuxCreate, Secret};
    use fv_image::iso9660::{self, IsoFile};
    use std::fs;
    use std::path::{Path, PathBuf};

    fn fake_iso(dir: &Path, name: &str, label: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let f: Vec<IsoFile> = files
            .iter()
            .map(|(n, d)| IsoFile { name: n, data: d })
            .collect();
        let p = dir.join(name);
        fs::write(&p, iso9660::build(label, &f).unwrap()).unwrap();
        p
    }

    fn debian_iso(dir: &Path) -> PathBuf {
        fake_iso(
            dir,
            "debian.iso",
            "Debian 13 arm64 n",
            &[
                (
                    ".disk/info",
                    b"Debian GNU/Linux 13.8.0 \"Trixie\" - Official arm64 NETINST\n",
                ),
                ("install.a64/vmlinuz", b"k"),
                ("install.a64/initrd.gz", b"i"),
                ("EFI/boot/bootaa64.efi", b"shim"),
                ("EFI/boot/grubaa64.efi", b"grub"),
            ],
        )
    }

    /// Faux agent Linux, posé une fois pour tout le processus de test (il ne doit jamais
    /// disparaître : les autres tests lisent la même variable d'environnement en parallèle).
    fn agent_file(_dir: &Path) {
        static PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        let p = PATH.get_or_init(|| {
            let p =
                std::env::temp_dir().join(format!("fv-agent-linux-test-{}", std::process::id()));
            fs::write(&p, vec![0x7f; 3000]).unwrap();
            p
        });
        std::env::set_var("FV_AGENT_LINUX", p);
    }

    fn lreq(name: &str, iso: PathBuf, password: Option<&str>) -> CreateRequest {
        let mut r = req(name);
        r.backend = Some(fv_config::BackendKind::Native);
        r.iso = Some(iso);
        r.unattended = true;
        r.secure_boot = crate::SecureBootChoice::Off;
        r.linux = Some(LinuxCreate {
            username: Some("louis".into()),
            password: password.map(Secret::new),
            ..Default::default()
        });
        r
    }

    #[test]
    fn creation_unattended_ecrit_le_media_sans_secret_en_clair() {
        if !crate::native_firmware_reads_cdrom() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        agent_file(d.path());
        let (m, _) = manager(d.path());
        let iso = debian_iso(d.path());
        let before = fs::read(&iso).unwrap();
        let info = m
            .create(lreq("deb", iso.clone(), Some("Sup3r-Secret")))
            .unwrap();
        let c = &info.config;
        assert!(c.unattended && c.install_iso.is_some());
        assert_eq!(
            c.linux.as_ref().unwrap().distro,
            fv_config::LinuxDistro::Debian
        );
        let b = m.existing_bundle("deb").unwrap();
        // Média de réponses : privé (0600), hachage présent, jamais le mot de passe.
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(b.answers_iso()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let raw = fs::read(b.answers_iso()).unwrap();
        assert!(!raw.windows(12).any(|w| w == b"Sup3r-Secret"));
        let cfg = fs::read_to_string(b.config_path()).unwrap();
        assert!(!cfg.contains("Sup3r") && !cfg.contains("$6$"));
        let st = load(&b).unwrap();
        assert_eq!(st.installer, "debian");
        assert_eq!(st.started_at, None);
        assert_eq!(info.install, InstallPhase::Pending);
        assert!(info.install_detail.unwrap().contains("debian"));
        // L'ISO de l'utilisateur n'a pas bougé d'un octet.
        assert_eq!(fs::read(&iso).unwrap(), before);
        // Pas de média des outils Windows ni de touche automatique.
        assert!(!m.needs_autokey("deb").unwrap());
    }

    #[test]
    fn refus_sans_effet_de_bord() {
        if !crate::native_firmware_reads_cdrom() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        agent_file(d.path());
        let (m, _) = manager(d.path());
        let alpine = fake_iso(d.path(), "alpine.iso", "alpine-virt", &[("boot/x", b"x")]);
        let x86 = fake_iso(
            d.path(),
            "x86.iso",
            "d",
            &[
                (".disk/info", b"Debian GNU/Linux 13 amd64 NETINST\n"),
                ("EFI/boot/bootx64.efi", b"s"),
            ],
        );
        for (name, iso, pw, expect) in [
            ("alp", alpine, Some("x"), "non reconnue"),
            ("x86", x86, Some("x"), "x86_64"),
            ("nopw", debian_iso(d.path()), None, "mot de passe"),
        ] {
            let e = m.create(lreq(name, iso, pw)).unwrap_err();
            assert!(matches!(e, CoreError::InvalidIso { .. }), "{e}");
            assert!(e.to_string().contains(expect), "{e}");
            assert!(
                m.existing_bundle(name).is_err(),
                "aucun bundle créé pour {name}"
            );
        }
    }

    #[test]
    fn cycle_de_vie_succes_echec_reprise_et_manuel() {
        if !crate::native_firmware_reads_cdrom() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        agent_file(d.path());
        let (m, fake) = manager(d.path());
        m.create(lreq("deb", debian_iso(d.path()), Some("pw-un")))
            .unwrap();
        let b = m.existing_bundle("deb").unwrap();
        fs::create_dir_all(b.logs_dir()).unwrap();
        fs::create_dir_all(b.run_dir()).unwrap();

        // Démarrage : l'état note le début.
        m.start("deb").unwrap();
        assert!(load(&b).unwrap().started_at.is_some());
        assert_eq!(m.install_phase("deb").unwrap(), InstallPhase::Installing);
        fs::write(
            b.serial_log(),
            "FVINSTALL: stage=start\nFVINSTALL: stage=agent\n",
        )
        .unwrap();
        let detail = m.get("deb").unwrap().install_detail.unwrap();
        assert!(detail.contains("90 %"), "{detail}");

        // Échec signalé par l'installateur : phase Failed, journal conservé à la reprise.
        fs::write(
            b.serial_log(),
            "FVINSTALL: stage=start\nFVINSTALL: result=fail\n",
        )
        .unwrap();
        assert_eq!(m.install_phase("deb").unwrap(), InstallPhase::Failed);
        fake.set_running(false);
        assert_eq!(m.install_phase("deb").unwrap(), InstallPhase::Failed);
        fs::write(b.raw_disk_path(), b"installation a moitie").unwrap();
        m.retry_install("deb").unwrap();
        assert!(fs::read_to_string(b.install_previous_log())
            .unwrap()
            .contains("result=fail"));
        assert_eq!(
            fs::metadata(b.raw_disk_path()).unwrap().len(),
            1 << 30,
            "disque vierge"
        );
        assert!(
            b.answers_iso().is_file(),
            "le média de réponses sert encore"
        );

        // Succès : VM éteinte avec result=ok -> finalisation au démarrage.
        fs::write(b.serial_log(), "FVINSTALL: result=ok\n").unwrap();
        fake.set_running(false);
        assert_eq!(m.install_phase("deb").unwrap(), InstallPhase::Finalizing);
        let info = m.finalize_install("deb").unwrap();
        assert!(info.config.install_iso.is_none());
        assert!(!b.answers_iso().exists() && !b.linux_install_state().exists());
        assert_eq!(info.install, InstallPhase::None);
    }

    #[test]
    fn retour_en_manuel_et_annulation() {
        if !crate::native_firmware_reads_cdrom() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        agent_file(d.path());
        let (m, _) = manager(d.path());
        let iso = debian_iso(d.path());
        m.create(lreq("deb", iso.clone(), Some("pw-un"))).unwrap();
        let b = m.existing_bundle("deb").unwrap();
        m.start("deb").unwrap();
        // Annulation en marche : arrêt, média effacé, disque vierge, ISO conservée, manuel.
        let info = m.revert_to_manual("deb").unwrap();
        assert!(!info.config.unattended);
        assert_eq!(
            info.config.install_iso.as_deref(),
            Some(iso.canonicalize().unwrap().as_path())
        );
        assert!(!b.answers_iso().exists());
        assert_eq!(info.install, InstallPhase::None);
        // Plus d'installation automatique à abandonner.
        assert!(m.revert_to_manual("deb").is_err());
        assert!(m.retry_install("deb").is_err());
    }
}
