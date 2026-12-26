//! Réponses de l'agent quand une demande exige la session graphique de l'utilisateur et qu'aucun
//! assistant de session n'est là : l'hôte reçoit un échec explicite, jamais le silence.

use fv_agent_proto::{GuestMessage, HostMessage, LogLevel};

fn warn_log(text: &str) -> GuestMessage {
    GuestMessage::Log {
        level: LogLevel::Warn,
        text: text.to_string(),
    }
}

/// Réponses (éventuellement aucune) à une demande « de session » (presse-papiers, résolution,
/// échelle, montages, glisser-déposer, fichiers, Cohérence, lancement) quand l'assistant est
/// absent, pour la raison `absent`. `None` : le message n'est pas de cette catégorie (il est
/// traité par le service lui-même : `Hello`, `Ping`, arrêt, diagnostic, mise à jour, exécution,
/// informations, pilote 3D).
pub fn session_unavailable(msg: &HostMessage, absent: &str) -> Option<Vec<GuestMessage>> {
    Some(match msg {
        HostMessage::Hello { .. }
        | HostMessage::Ping { .. }
        | HostMessage::Shutdown { .. }
        | HostMessage::Diagnose
        | HostMessage::UpdateAgentChunk { .. }
        | HostMessage::UpdateAgentCommit { .. }
        | HostMessage::Exec { .. }
        | HostMessage::Info
        | HostMessage::SetIdentity { .. }
        | HostMessage::SyncClock { .. }
        | HostMessage::ClipboardSharing { .. }
        | HostMessage::GpuDriverFile { .. }
        | HostMessage::GpuDriver { .. } => return None,
        HostMessage::ClipboardSet { .. } => {
            vec![warn_log(&format!("presse-papiers : {absent}"))]
        }
        HostMessage::SetResolution { width, height } => vec![
            GuestMessage::ResolutionResult {
                ok: false,
                width: 0,
                height: 0,
                message: absent.into(),
            },
            warn_log(&format!("résolution {width}x{height} refusée : {absent}")),
        ],
        HostMessage::SetDisplayScale { percent } => vec![
            GuestMessage::ScaleResult {
                ok: false,
                percent: 0,
            },
            warn_log(&format!("échelle {percent} % : {absent}")),
        ],
        HostMessage::MountShare { letter, .. } | HostMessage::UnmountShare { letter } => {
            vec![GuestMessage::MountResult {
                ok: false,
                letter: letter.clone(),
                message: absent.into(),
            }]
        }
        HostMessage::MountFolder { name, .. } | HostMessage::MountVirtiofs { name, .. } => {
            vec![GuestMessage::MountResult {
                ok: false,
                letter: name.clone(),
                message: absent.into(),
            }]
        }
        HostMessage::UnmountFolder { name } => vec![GuestMessage::MountResult {
            ok: false,
            letter: name.clone(),
            message: absent.into(),
        }],
        HostMessage::FetchFiles { id, .. } => vec![GuestMessage::ExportResult {
            id: id.clone(),
            ok: false,
            message: absent.into(),
            items: Vec::new(),
        }],
        HostMessage::MountTransfer { .. } | HostMessage::MountTransferVirtiofs { .. } => {
            vec![GuestMessage::TransferResult {
                ok: false,
                message: absent.into(),
            }]
        }
        HostMessage::DropFiles { id, .. } => vec![GuestMessage::DropResult {
            id: id.clone(),
            ok: false,
            effect: 0,
            message: absent.into(),
        }],
        HostMessage::ExportFiles { id, .. } => vec![GuestMessage::ExportResult {
            id: id.clone(),
            ok: false,
            message: absent.into(),
            items: Vec::new(),
        }],
        HostMessage::ClipboardPutFiles { id, .. } => vec![GuestMessage::ClipboardPutResult {
            id: id.clone(),
            ok: false,
            message: absent.into(),
        }],
        HostMessage::TestStreamFile { .. } => {
            vec![warn_log(&format!("fichier de test : {absent}"))]
        }
        // Pas d'assistant : aucun glisser de fichiers possible (réponse vide, jamais le silence).
        HostMessage::DragProbe { seq, .. } => vec![GuestMessage::DragFiles {
            seq: *seq,
            items: Vec::new(),
            total_size: 0,
        }],
        // Rien à annuler ni à terminer sans assistant.
        HostMessage::ExportCancel { .. } | HostMessage::DragFinish { .. } => Vec::new(),
        HostMessage::Coherence { enabled: true, .. } => vec![GuestMessage::CoherenceResult {
            ok: false,
            enabled: false,
            message: absent.into(),
        }],
        // Rien n'a été modifié sans assistant : rien à restaurer.
        HostMessage::Coherence { enabled: false, .. }
        | HostMessage::WindowActivate { .. }
        | HostMessage::WindowClose { .. }
        | HostMessage::WindowMinimize { .. }
        | HostMessage::WindowRestore { .. }
        | HostMessage::PointerAt { .. }
        | HostMessage::StartMenu => Vec::new(),
        HostMessage::ListWindows => vec![GuestMessage::WindowsUpdate {
            seq: 0,
            windows: Vec::new(),
        }],
        HostMessage::LaunchApp { .. } => vec![GuestMessage::LaunchResult {
            ok: false,
            message: absent.into(),
        }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn les_messages_du_service_ne_sont_pas_de_session() {
        for m in [
            HostMessage::Ping { id: 1 },
            HostMessage::Diagnose,
            HostMessage::Info,
            HostMessage::Shutdown { reboot: false },
        ] {
            assert!(session_unavailable(&m, "x").is_none());
        }
    }

    #[test]
    fn jamais_le_silence_pour_une_demande_avec_reponse() {
        let r =
            session_unavailable(&HostMessage::SetDisplayScale { percent: 150 }, "absent").unwrap();
        assert_eq!(r.len(), 2);
        let r = session_unavailable(&HostMessage::ListWindows, "absent").unwrap();
        assert!(matches!(r[0], GuestMessage::WindowsUpdate { .. }));
        assert!(session_unavailable(&HostMessage::StartMenu, "absent")
            .unwrap()
            .is_empty());
    }
}
