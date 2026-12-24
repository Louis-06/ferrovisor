//! État de la première configuration (étape 16e) : cloud-init, installation du bureau, paquets de
//! langue. L'hôte s'en sert pour savoir quand le média `cidata` (qui contient le hachage du mot de
//! passe) peut être détaché : seulement quand tout est terminé, jamais avant.
//!
//! - `none` : cloud-init n'a pas tourné sur ce démarrage (désactivé faute de média, ou absent) ;
//! - `running` : cloud-init, le bureau ou les paquets de langue ne sont pas finis ;
//! - `done` : tout est terminé, sans erreur ;
//! - `failed` : cloud-init ou le bureau a échoué : le média est conservé.

use std::fs;
use std::path::Path;
use std::time::Duration;

const CLOUD_DIR: &str = "/run/cloud-init";

/// `(état, détail)` à partir des éléments lus (fonction pure, testée).
pub fn decide(
    cloud: CloudState,
    desktop: &str,
    desktop_detail: &str,
    regional: &str,
) -> (&'static str, String) {
    match cloud {
        CloudState::Absent => return ("none", String::new()),
        CloudState::Running => return ("running", "cloud-init en cours".into()),
        CloudState::Failed(why) => return ("failed", format!("cloud-init : {why}")),
        CloudState::Done => {}
    }
    match desktop {
        "pending" | "installing" => ("running", "installation du bureau en cours".into()),
        "failed" => (
            "failed",
            format!("installation du bureau : {desktop_detail}"),
        ),
        _ => match regional {
            // Les paquets de langue attendent le réseau ; un échec n'est pas une panne de la
            // première configuration (retentés à chaque démarrage).
            "pending" | "installing" => ("running", "paquets de langue en cours".into()),
            "failed" => ("done", "paquets de langue non installés (réseau ?)".into()),
            _ => ("done", String::new()),
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudState {
    Absent,
    Running,
    Done,
    Failed(String),
}

/// Contenu de la liste `"errors"` de `result.json` (sans analyseur JSON : l'agent n'en a pas).
fn errors_of(t: &str) -> String {
    let Some(i) = t.find("\"errors\"") else {
        return String::new();
    };
    let rest = &t[i..];
    let (Some(a), Some(b)) = (rest.find('['), rest.find(']')) else {
        return String::new();
    };
    if a < b {
        rest[a + 1..b].trim().trim_matches('"').to_string()
    } else {
        String::new()
    }
}

/// Lit l'état de cloud-init dans `dir` (`/run/cloud-init`).
pub fn cloud_state_in(dir: &Path) -> CloudState {
    if dir.join("disabled").exists() {
        return CloudState::Absent;
    }
    match fs::read_to_string(dir.join("result.json")) {
        Ok(t) => {
            let errors = errors_of(&t);
            if errors.is_empty() {
                CloudState::Done
            } else {
                CloudState::Failed(errors)
            }
        }
        Err(_) if dir.exists() => CloudState::Running,
        Err(_) => CloudState::Absent,
    }
}

/// Système installé par Ferrovisor depuis une ISO (étape 16f) : pas de cloud-init ; la première
/// configuration est celle de `fv-agent firstboot`.
pub fn current_in(state_dir: &Path, cloud_dir: &Path) -> (&'static str, String) {
    let d = crate::desktop::read_state();
    let (r, _) = crate::regional::read_state();
    if state_dir.join(crate::target::INSTALLED_MARKER).exists() {
        if state_dir.join(crate::target::PENDING_MARKER).exists() {
            return ("running", "première configuration en attente".into());
        }
        return decide(CloudState::Done, &d.state, &d.detail, &r);
    }
    decide(cloud_state_in(cloud_dir), &d.state, &d.detail, &r)
}

pub fn current() -> (&'static str, String) {
    current_in(Path::new(crate::target::STATE_DIR), Path::new(CLOUD_DIR))
}

/// Ce qui, en changeant, fait republier l'état : y compris le détail de l'avancement du bureau et
/// des paquets de langue, écrit par un autre processus et que le résumé ne reprend pas.
fn change_key(
    provision: (&str, &str),
    desktop: (&str, &str),
    regional: (&str, &str),
) -> [String; 6] {
    [
        provision.0,
        provision.1,
        desktop.0,
        desktop.1,
        regional.0,
        regional.1,
    ]
    .map(String::from)
}

/// Surveille l'état et le publie à l'hôte à chaque changement (cloud-init ne prévient personne).
pub fn start() {
    std::thread::spawn(|| {
        let mut last = None;
        loop {
            let (s, d) = current();
            let desktop = crate::desktop::read_state();
            let (region, region_detail) = crate::regional::read_state();
            let key = change_key(
                (s, &d),
                (&desktop.state, &desktop.detail),
                (&region, &region_detail),
            );
            if last.as_ref() != Some(&key) {
                last = Some(key);
                crate::session::publish();
            }
            std::thread::sleep(Duration::from_secs(if s == "running" || s == "none" {
                5
            } else {
                30
            }));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions() {
        use CloudState::*;
        assert_eq!(decide(Absent, "none", "", "none").0, "none");
        assert_eq!(decide(Running, "none", "", "none").0, "running");
        assert_eq!(decide(Failed("x".into()), "none", "", "none").0, "failed");
        assert_eq!(decide(Done, "installing", "", "none").0, "running");
        assert_eq!(decide(Done, "failed", "boum", "none").0, "failed");
        assert_eq!(decide(Done, "done", "", "pending").0, "running");
        assert_eq!(decide(Done, "done", "", "failed").0, "done");
        assert_eq!(decide(Done, "none", "", "none"), ("done", String::new()));
    }

    #[test]
    fn l_avancement_change_la_cle() {
        let key = |detail| {
            change_key(
                ("running", "installation du bureau en cours"),
                ("installing", detail),
                ("none", ""),
            )
        };
        assert_ne!(key("paquets : 1/100"), key("paquets : 2/100"));
    }

    #[test]
    fn lecture_de_cloud_init() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(cloud_state_in(&d.path().join("absent")), CloudState::Absent);
        assert_eq!(cloud_state_in(d.path()), CloudState::Running);
        fs::write(d.path().join("result.json"), r#"{"v1":{"errors":[]}}"#).unwrap();
        assert_eq!(cloud_state_in(d.path()), CloudState::Done);
        fs::write(
            d.path().join("result.json"),
            r#"{"v1":{"errors":["boum"]}}"#,
        )
        .unwrap();
        assert_eq!(cloud_state_in(d.path()), CloudState::Failed("boum".into()));
        fs::write(d.path().join("disabled"), "").unwrap();
        assert_eq!(cloud_state_in(d.path()), CloudState::Absent);
    }
}
