//! Logique du presse-papiers texte, indépendante du bureau (testée sans session graphique).
//!
//! - **Sans boucle d'écho** : un texte reçu de l'hôte puis posé dans le presse-papiers de
//!   l'invité provoque, côté invité, un événement « changé » avec le même texte ; il est consommé
//!   une fois (dans un court délai) au lieu d'être renvoyé à l'hôte. Une copie identique plus
//!   tard, faite par l'utilisateur, repart normalement. Les doublons d'un même changement
//!   (certains bureaux notifient deux fois) sont fusionnés.
//! - **Limite de taille** : celle du protocole (`MAX_LINE_BYTES`) ; un texte plus long est tronqué
//!   à une frontière de caractère (`truncate_to_fit`).
//! - **Réglage de la VM** : désactivé, rien n'est lu, transmis ni posé.
//! - **Confidentialité** : le contenu n'est jamais écrit dans un journal ; seul le nombre
//!   d'octets l'est (par l'appelant).

use std::time::{Duration, Instant};

/// Durée pendant laquelle l'écho d'un texte posé par l'hôte est attendu.
const ECHO_WINDOW: Duration = Duration::from_secs(3);
/// Deux notifications du même texte plus rapprochées que ceci sont un seul changement.
const DUPLICATE_WINDOW: Duration = Duration::from_millis(600);

#[derive(Debug)]
pub struct ClipSync {
    enabled: bool,
    /// Texte posé par l'hôte dont l'écho est encore attendu, et l'instant de la pose.
    echo: Option<(String, Instant)>,
    /// Dernier texte envoyé à l'hôte, et l'instant de l'envoi.
    sent: Option<(String, Instant)>,
}

impl Default for ClipSync {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipSync {
    /// Actif par défaut : un hôte qui ne transmet pas le réglage (ancienne version de l'app)
    /// applique lui-même le sien.
    pub fn new() -> Self {
        Self {
            enabled: true,
            echo: None,
            sent: None,
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Renvoie vrai si le réglage a changé.
    pub fn set_enabled(&mut self, on: bool) -> bool {
        let changed = self.enabled != on;
        self.enabled = on;
        if !on {
            self.echo = None;
            self.sent = None;
        }
        changed
    }

    /// Texte de l'hôte : `Some(texte)` à poser dans le presse-papiers de l'invité.
    pub fn on_host_text(&mut self, text: &str, now: Instant) -> Option<String> {
        if !self.enabled {
            return None;
        }
        self.echo = Some((text.to_string(), now));
        Some(text.to_string())
    }

    /// Texte vu dans le presse-papiers de l'invité : `Some(texte)` à envoyer à l'hôte.
    pub fn on_guest_text(&mut self, text: &str, now: Instant) -> Option<String> {
        if !self.enabled || text.is_empty() {
            return None;
        }
        if let Some((t, at)) = &self.echo {
            if now.duration_since(*at) <= ECHO_WINDOW {
                if t == text {
                    // Écho de ce que l'hôte vient de poser : consommé une fois.
                    self.echo = None;
                    return None;
                }
            } else {
                self.echo = None;
            }
        }
        if let Some((t, at)) = &self.sent {
            if t == text && now.duration_since(*at) <= DUPLICATE_WINDOW {
                return None;
            }
        }
        self.sent = Some((text.to_string(), now));
        Some(fv_agent_proto::truncate_to_fit(text).unwrap_or_else(|| text.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(ms: u64) -> Instant {
        // Base commune : les instants de ces tests sont relatifs à un même point.
        static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *BASE.get_or_init(Instant::now) + Duration::from_millis(ms)
    }

    #[test]
    fn un_texte_de_l_hote_est_pose_et_son_echo_n_est_pas_renvoye() {
        let mut s = ClipSync::new();
        assert_eq!(
            s.on_host_text("Bonjour é 😀\nligne 2", t(0)).as_deref(),
            Some("Bonjour é 😀\nligne 2")
        );
        assert_eq!(
            s.on_guest_text("Bonjour é 😀\nligne 2", t(50)),
            None,
            "écho"
        );
        // L'écho est consommé : la même copie faite ensuite par l'utilisateur repart.
        assert_eq!(
            s.on_guest_text("Bonjour é 😀\nligne 2", t(4000)).as_deref(),
            Some("Bonjour é 😀\nligne 2")
        );
    }

    #[test]
    fn un_autre_texte_n_est_pas_un_echo() {
        let mut s = ClipSync::new();
        s.on_host_text("a", t(0));
        assert_eq!(s.on_guest_text("b", t(10)).as_deref(), Some("b"));
        // L'écho attendu reste valable jusqu'à son délai.
        assert_eq!(s.on_guest_text("a", t(100)), None);
    }

    #[test]
    fn l_echo_tardif_n_est_plus_attendu() {
        let mut s = ClipSync::new();
        s.on_host_text("a", t(0));
        assert_eq!(s.on_guest_text("a", t(5000)).as_deref(), Some("a"));
    }

    #[test]
    fn doublons_d_un_meme_changement_fusionnes() {
        let mut s = ClipSync::new();
        assert_eq!(s.on_guest_text("x", t(0)).as_deref(), Some("x"));
        assert_eq!(s.on_guest_text("x", t(100)), None);
        assert_eq!(s.on_guest_text("x", t(2000)).as_deref(), Some("x"));
        assert_eq!(s.on_guest_text("y", t(2010)).as_deref(), Some("y"));
    }

    #[test]
    fn vide_ignore() {
        let mut s = ClipSync::new();
        assert_eq!(s.on_guest_text("", t(0)), None);
    }

    #[test]
    fn reglage_desactive_rien_ne_passe() {
        let mut s = ClipSync::new();
        s.on_host_text("a", t(0));
        s.set_enabled(false);
        assert!(!s.enabled());
        assert_eq!(s.on_host_text("b", t(1)), None);
        assert_eq!(s.on_guest_text("c", t(2)), None);
        s.set_enabled(true);
        // Réactivé : l'ancien écho n'est plus attendu, les flux reprennent.
        assert_eq!(s.on_guest_text("a", t(3)).as_deref(), Some("a"));
        assert_eq!(s.on_host_text("d", t(4)).as_deref(), Some("d"));
    }

    #[test]
    fn texte_trop_long_tronque_a_une_frontiere_de_caractere() {
        let mut s = ClipSync::new();
        let big = "é".repeat(fv_agent_proto::MAX_LINE_BYTES);
        let out = s.on_guest_text(&big, t(0)).unwrap();
        assert!(out.len() < fv_agent_proto::MAX_LINE_BYTES);
        assert!(out.chars().all(|c| c == 'é'));
        assert!(
            fv_agent_proto::encode(&fv_agent_proto::GuestMessage::ClipboardChanged { text: out })
                .is_ok()
        );
    }
}
