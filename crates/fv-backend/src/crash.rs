//! Arrêt inattendu d'une VM (plantage ou erreur fatale de `fv-vmm`) : détection d'après les
//! marqueurs de séance (`run/stop-requested`) et le journal du moteur.
//!
//! Une séance commence par une ligne d'en-tête ajoutée au journal (`vmm.log`) juste
//! avant le lancement du moteur : on ne regarde que ce qui suit le dernier en-tête, donc un
//! plantage d'une séance précédente n'est jamais attribué à la suivante. Un arrêt demandé par
//! l'hôte (marqueur `stop-requested`) ou une extinction normale de Windows (aucune ligne d'erreur)
//! ne déclenche rien.

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use fv_config::VmBundle;

/// Début de la ligne d'en-tête de séance.
pub const SESSION_HEADER: &str = "=== séance Ferrovisor";

/// Combien de fin de journal on relit au plus (les journaux de `fv-vmm` sont bornés à 8 Mio ; une
/// erreur fatale est toujours dans les dernières lignes).
const TAIL_BYTES: u64 = 1 << 20;

/// Un arrêt que ni l'utilisateur ni Windows n'ont demandé.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct UnexpectedStop {
    /// Dernière ligne d'erreur du journal, sans préfixe (« vCPU 0 : abandon de données… »).
    pub detail: String,
    /// Journal du moteur, à ouvrir pour le détail.
    pub log: PathBuf,
}

/// Note le début d'une séance dans le journal du moteur (créé au besoin).
pub fn begin_log_session(log: &Path) {
    if let Some(dir) = log.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let _ = writeln!(f, "{SESSION_HEADER} {now} ===");
    }
}

fn read_tail(path: &Path) -> Option<String> {
    let mut f = fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Dernière ligne d'erreur de la séance courante d'après le texte du journal (`None` : pas
/// d'en-tête de séance, ou aucune erreur après le dernier).
pub fn last_error_line(log: &str) -> Option<String> {
    let start = log.rfind(SESSION_HEADER)?;
    let session = &log[start..];
    session.lines().rev().find_map(|l| {
        let l = l.trim();
        if let Some(m) = l.strip_prefix("fv-vmm : erreur fatale :") {
            return Some(m.trim().to_string());
        }
        l.contains("panicked at").then(|| l.to_string())
    })
}

/// La VM arrêtée s'est-elle arrêtée de façon inattendue pendant sa dernière séance ? À appeler
/// seulement quand la VM n'est pas en marche.
pub fn unexpected_stop(bundle: &VmBundle) -> Option<UnexpectedStop> {
    if bundle.stop_requested_marker().exists() {
        return None;
    }
    // `logs/qemu.log` d'une ancienne VM n'est jamais lu : seul le journal de `fv-vmm` compte.
    let log = bundle.vmm_log();
    let detail = last_error_line(&read_tail(&log)?)?;
    Some(UnexpectedStop { detail, log })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FATAL: &str = "fv-vmm : erreur fatale : vCPU 0 : abandon de données (pc=0x1)";

    #[test]
    fn derniere_erreur_de_la_seance_seulement() {
        let old = format!("{SESSION_HEADER} 1 ===\n{FATAL}\n");
        // Séance précédente plantée, séance courante propre : rien.
        let log = format!("{old}{SESSION_HEADER} 2 ===\nfv-vmm : redémarrage de la machine\n");
        assert_eq!(last_error_line(&log), None);
        // Séance courante plantée : message sans préfixe.
        let log = format!("{old}{SESSION_HEADER} 2 ===\nbruit\n{FATAL}\n");
        assert_eq!(
            last_error_line(&log).as_deref(),
            Some("vCPU 0 : abandon de données (pc=0x1)")
        );
        // Journal sans en-tête (ancienne séance) : on ne devine pas.
        assert_eq!(last_error_line(FATAL), None);
    }

    #[test]
    fn panique_du_moteur() {
        let log = format!("{SESSION_HEADER} 1 ===\nthread 'vcpu0' panicked at src/vm.rs:1:2:\n");
        assert!(last_error_line(&log).unwrap().contains("panicked"));
    }

    #[test]
    fn marqueur_arret_demande_et_extinction_normale() {
        let d = tempfile::tempdir().unwrap();
        let b = VmBundle::at(d.path().join("t.fvm"));
        fs::create_dir_all(b.run_dir()).unwrap();
        begin_log_session(&b.vmm_log());
        // Extinction normale de Windows : le journal n'a aucune erreur.
        fs::OpenOptions::new()
            .append(true)
            .open(b.vmm_log())
            .unwrap()
            .write_all(b"fv-vmm : redemarrage\n")
            .unwrap();
        assert_eq!(unexpected_stop(&b), None);
        // Plantage, sans arrêt demandé : détecté, avec le chemin du journal.
        fs::OpenOptions::new()
            .append(true)
            .open(b.vmm_log())
            .unwrap()
            .write_all(format!("{FATAL}\n").as_bytes())
            .unwrap();
        let u = unexpected_stop(&b).unwrap();
        assert!(u.detail.starts_with("vCPU 0"));
        assert_eq!(u.log, b.vmm_log());
        // Même journal, mais l'hôte avait demandé l'arrêt : jamais signalé.
        fs::write(b.stop_requested_marker(), "").unwrap();
        assert_eq!(unexpected_stop(&b), None);
        // Nouvelle séance : l'ancien plantage n'est plus attribué.
        fs::remove_file(b.stop_requested_marker()).unwrap();
        begin_log_session(&b.vmm_log());
        assert_eq!(unexpected_stop(&b), None);
    }
}
