//! Emplacement de l'assistant de session (étape 16d, **non implémenté**).
//!
//! Le service (root) ne voit ni le presse-papiers ni l'écran de l'utilisateur. Comme sous Windows
//! (service + assistant), un assistant par utilisateur (`systemd --user` ou démarrage XDG)
//! se connectera à la socket Unix [`SOCKET`] (mode 0660, identité des clients vérifiée par
//! `SO_PEERCRED`) et recevra les messages « de session » : presse-papiers, résolution, échelle,
//! dépôt de fichiers. Tant qu'aucun assistant n'est relié, [`unavailable`] donne la réponse
//! explicite que l'hôte reçoit (jamais le silence).

use fv_agent_core::absent::session_unavailable;
use fv_agent_proto::{GuestMessage, HostMessage};

/// Socket du service pour l'assistant de session (créée à partir de 16d).
#[allow(dead_code)]
pub const SOCKET: &str = "/run/ferrovisor/agent.sock";

/// Raison donnée à l'hôte quand un message exige la session graphique.
pub const ABSENT: &str =
    "assistant de session absent (presse-papiers et résolution Linux : étape 16d)";

/// Un assistant de session est-il relié ? (Toujours faux avant 16d.)
pub fn available() -> bool {
    false
}

/// Réponses à un message de session sans assistant (`None` : pas un message de session).
pub fn unavailable(msg: &HostMessage) -> Option<Vec<GuestMessage>> {
    session_unavailable(msg, ABSENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pas_d_assistant_donc_un_echec_explicite() {
        assert!(!available());
        let r = unavailable(&HostMessage::SetResolution {
            width: 1024,
            height: 768,
        })
        .unwrap();
        assert!(matches!(
            &r[0],
            GuestMessage::ResolutionResult { ok: false, message, .. } if message.contains("16d")
        ));
        assert!(unavailable(&HostMessage::Ping { id: 1 }).is_none());
    }
}
