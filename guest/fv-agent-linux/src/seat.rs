//! Session graphique active au siège `seat0`, lue dans l'état de logind (`/run/systemd/seats/seat0`
//! et `/run/systemd/sessions/<id>`, ce que lit `sd_login` : aucune dépendance, aucun D-Bus).
//!
//! Sert au service pour ne parler qu'à l'assistant de la session que l'utilisateur voit : un autre
//! utilisateur connecté en arrière-plan, l'écran de connexion (session `greeter`) ou un processus
//! quelconque qui se connecterait à la socket sont refusés.

use std::path::Path;

/// Session active du siège : identifiant, utilisateur et classe (`user`, `greeter`…).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveSession {
    pub id: String,
    pub uid: u32,
    pub class: String,
    pub kind: String,
}

fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .find_map(|l| l.strip_prefix(key).and_then(|r| r.strip_prefix('=')))
}

/// Identifiant de la session active d'après le contenu du fichier du siège.
pub fn parse_seat_active(seat: &str) -> Option<&str> {
    value(seat, "ACTIVE").filter(|s| !s.is_empty())
}

/// Session décrite par le contenu de son fichier.
pub fn parse_session(id: &str, text: &str) -> Option<ActiveSession> {
    Some(ActiveSession {
        id: id.to_string(),
        uid: value(text, "UID")?.parse().ok()?,
        class: value(text, "CLASS").unwrap_or("").to_string(),
        kind: value(text, "TYPE").unwrap_or("").to_string(),
    })
}

/// Session active de `seat0` sous `run` (`/run/systemd` en production).
pub fn active_session_in(run: &Path) -> Option<ActiveSession> {
    let seat = std::fs::read_to_string(run.join("seats/seat0")).ok()?;
    let id = parse_seat_active(&seat)?.to_string();
    // Un identifiant vient d'un fichier de root : pas de chemin dedans.
    if id.contains('/') || id.contains("..") {
        return None;
    }
    let text = std::fs::read_to_string(run.join("sessions").join(&id)).ok()?;
    parse_session(&id, &text)
}

/// Utilisateur de la session graphique « utilisateur » active (pas l'écran de connexion), s'il y en a une.
pub fn active_user_uid_in(run: &Path) -> Option<u32> {
    active_session_in(run)
        .filter(|s| s.class == "user")
        .map(|s| s.uid)
}

pub fn active_user_uid() -> Option<u32> {
    active_user_uid_in(Path::new("/run/systemd"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const SEAT: &str = "# This is private data. Do not parse.\nIS_SEAT0=1\nACTIVE=4\nACTIVE_UID=1000\nSESSIONS=4\nUIDS=1000\n";
    const SESSION: &str = "UID=1000\nUSER=louis\nTYPE=wayland\nCLASS=user\nSEAT=seat0\n";

    fn rig(seat: &str, id: &str, session: &str) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("seats")).unwrap();
        fs::create_dir_all(d.path().join("sessions")).unwrap();
        fs::write(d.path().join("seats/seat0"), seat).unwrap();
        fs::write(d.path().join("sessions").join(id), session).unwrap();
        d
    }

    #[test]
    fn session_active_et_utilisateur() {
        let d = rig(SEAT, "4", SESSION);
        let s = active_session_in(d.path()).unwrap();
        assert_eq!(
            (s.id.as_str(), s.uid, s.class.as_str()),
            ("4", 1000, "user")
        );
        assert_eq!(s.kind, "wayland");
        assert_eq!(active_user_uid_in(d.path()), Some(1000));
    }

    #[test]
    fn l_ecran_de_connexion_n_est_pas_un_utilisateur() {
        let d = rig(SEAT, "4", "UID=120\nTYPE=wayland\nCLASS=greeter\n");
        assert_eq!(active_session_in(d.path()).unwrap().uid, 120);
        assert_eq!(active_user_uid_in(d.path()), None);
    }

    #[test]
    fn rien_d_actif_ou_fichiers_absents() {
        let d = rig("IS_SEAT0=1\nSESSIONS=\n", "4", SESSION);
        assert_eq!(active_user_uid_in(d.path()), None);
        let vide = tempfile::tempdir().unwrap();
        assert_eq!(active_user_uid_in(vide.path()), None);
        let d = rig("ACTIVE=\n", "4", SESSION);
        assert_eq!(active_user_uid_in(d.path()), None);
    }

    #[test]
    fn identifiant_hostile_ou_uid_illisible() {
        let d = rig("ACTIVE=../../etc/passwd\n", "4", SESSION);
        assert_eq!(active_session_in(d.path()), None);
        let d = rig(SEAT, "4", "UID=abc\nCLASS=user\n");
        assert_eq!(active_session_in(d.path()), None);
        assert_eq!(parse_seat_active("ACTIVE=c1\n"), Some("c1"));
    }
}
