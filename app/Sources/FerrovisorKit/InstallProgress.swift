import Foundation

/// Textes et règle de déclenchement de l'installation automatique de Windows (phase 12b).
///
/// La phase vient de Rust (`VmInfo.installPhase`, déduite de marqueurs sur disque : agent annoncé
/// pendant la séance, aucun arrêt demandé par l'hôte). L'app n'a aucun état propre à synchroniser :
/// quand elle voit `finalizing`, elle appelle `finishInstall` (éjection puis redémarrage). Si elle
/// était fermée, le prochain démarrage de la VM (app ou fvctl) fait la même éjection d'abord.
public enum InstallProgress {
    /// Texte de la fiche VM pendant l'installation (nil : rien à dire).
    public static func label(_ phase: InstallPhase) -> String? {
        switch phase {
        case .none, .pending: nil
        case .installing: String(localized: "Installation de Windows en cours… (environ 6 minutes, la VM s'éteint puis redémarre toute seule)")
        case .finalizing: finalizingLabel
        case .failed: String(localized: "L'installation automatique a échoué : reprenez-la ou passez en installation manuelle.")
        case .timedOut: String(localized: "L'installation automatique n'a pas abouti dans le délai : reprenez-la ou passez en manuel.")
        }
    }

    /// Texte de la fiche : le détail fourni par Rust (Linux : étape, durée) s'il existe.
    public static func label(_ phase: InstallPhase, detail: String?) -> String? {
        if phase == .none { return nil }
        if let d = detail, !d.isEmpty, phase != .pending { return d }
        return label(phase)
    }

    /// L'installation Linux est en échec : proposer la reprise ou le passage en manuel.
    public static func needsRecovery(_ phase: InstallPhase) -> Bool {
        phase == .failed || phase == .timedOut
    }

    /// Le média des outils appartient à l'installation automatique tant qu'elle n'est pas finie :
    /// le retirer priverait Windows de l'agent (et l'installation recommencerait).
    public static func locksToolsMedia(_ phase: InstallPhase) -> Bool {
        phase != .none
    }

    /// Libellé de l'opération de finalisation (affiché pendant `finishInstall`).
    public static let finalizingLabel = String(localized: "Finalisation : éjection de l'ISO et redémarrage de Windows…")

    public static let eraseWarning = String(
        localized: "Le disque de la VM sera effacé, y compris un système que vous auriez installé à la main.")

    /// Faut-il lancer la finalisation maintenant ? Une seule tentative par passage en `finalizing`
    /// (jamais de boucle si l'éjection ou le redémarrage échoue : l'erreur est affichée).
    public static func shouldFinish(
        phase: InstallPhase, state: VmState, alreadyTried: Bool, busy: Bool
    ) -> Bool {
        guard phase == .finalizing, state == .stopped else { return false }
        return !alreadyTried && !busy
    }
}
