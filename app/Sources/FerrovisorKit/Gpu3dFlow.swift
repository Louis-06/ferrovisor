import Foundation

/// Règles de l'interrupteur « Accélération 3D » (phase 14), sans état : la logique (arrêt de Secure
/// Boot, installation du pilote, vérification, désinstallation) est dans le cœur Rust
/// (`fv_core::gpu3d`) ; l'app n'affiche, confirme et déclenche.
///
/// L'état vient de `VmInfo.gpu3dPhase` (déduit de la configuration persistée et de l'agent), donc
/// une opération lancée par `fvctl` ou reprise après la fermeture de l'app s'affiche pareil.
public enum Gpu3dFlow {
    /// Ce qui se passe quand l'utilisateur bascule l'interrupteur.
    public enum ToggleAction: Equatable, Sendable {
        /// Activer sur une VM avec Secure Boot : expliquer (mode test, filigrane) et demander.
        case confirmSecureBootCut
        /// Activer directement ; `true` : Secure Boot sera coupé (déjà confirmé).
        case enable(cutSecureBoot: Bool)
        /// Désactiver alors que le pilote est dans Windows : confirmer la désinstallation.
        case confirmUninstall
        /// Désactiver (pas de pilote : simple retour au 2D).
        case disable
    }

    public static func toggleAction(turningOn: Bool, secureBoot: Bool, driverInstalled: Bool, driverSigned: Bool = false) -> ToggleAction {
        // Pilote signé par Microsoft : compatible avec Secure Boot, rien à couper.
        if turningOn { return secureBoot && !driverSigned ? .confirmSecureBootCut : .enable(cutSecureBoot: false) }
        return driverInstalled ? .confirmUninstall : .disable
    }

    /// Une opération automatique est-elle en cours (interrupteur verrouillé) ?
    public static func isBusy(_ phase: Gpu3dPhase) -> Bool {
        switch phase {
        case .installing, .verifying, .uninstalling: true
        case .none, .pending, .failed: false
        }
    }

    /// L'interrupteur est-il utilisable ? Activer : VM arrêtée ; désactiver : VM arrêtée, ou en
    /// marche si le pilote est installé (la désinstallation passe par l'agent). Jamais pendant
    /// une opération ni si la 3D est indisponible sur l'hôte (sauf pour la couper).
    public static func toggleEnabled(
        isOn: Bool, state: VmState, driverInstalled: Bool, phase: Gpu3dPhase, idle: Bool,
        hostAvailable: Bool
    ) -> Bool {
        guard idle, !isBusy(phase) else { return false }
        if isOn { return state == .stopped || (state == .running && driverInstalled) }
        return state == .stopped && hostAvailable
    }

    /// Faut-il lancer l'opération 3D armée maintenant ? Une seule tentative par armement (jamais
    /// de boucle sur un échec : l'erreur est affichée avec « Réessayer »).
    public static func shouldRun(
        phase: Gpu3dPhase, state: VmState, agentConnected: Bool, alreadyTried: Bool, busy: Bool
    ) -> Bool {
        switch phase {
        case .pending, .installing, .verifying, .uninstalling:
            return state == .running && agentConnected && !alreadyTried && !busy
        case .none, .failed:
            return false
        }
    }

    /// La tentative en cours est oubliée (le prochain armement ou démarrage en refera une) :
    /// plus rien d'armé, ou VM qui n'est plus en marche.
    public static func forgetsAttempt(phase: Gpu3dPhase, state: VmState) -> Bool {
        phase == .none || phase == .failed || state != .running
    }

    /// Réactiver Secure Boot est proposé quand la 3D vient d'être coupée sur une VM qui l'avait.
    public static func offersSecureBootRestore(
        restoreFlag: Bool, secureBoot: Bool, gpu3d: Bool, state: VmState
    ) -> Bool {
        restoreFlag && !secureBoot && !gpu3d && state == .stopped
    }

    /// Texte de l'état du pilote sous l'interrupteur.
    public static func driverLine(gpu3d: Bool, driverInstalled: Bool, phase: Gpu3dPhase) -> String? {
        guard gpu3d else { return nil }
        switch phase {
        case .installing, .verifying, .uninstalling, .pending:
            return nil  // le bandeau parle
        case .none, .failed:
            return driverInstalled
                ? String(localized: "Pilote 3D : installé dans Windows")
                : String(localized: "Pilote 3D : pas encore installé")
        }
    }

    public static let secureBootDialogTitle = String(localized: "Activer la 3D coupe Secure Boot")
    public static let secureBootDialogConfirm = String(localized: "Couper Secure Boot et activer la 3D")
    public static let secureBootDialogMessage =
        String(localized: "Le pilote 3D n'est pas signé par Microsoft : Windows ne l'accepte qu'en mode test, incompatible avec Secure Boot. Secure Boot sera donc coupé pour cette VM et Windows affichera le filigrane « Mode test » sur le bureau. Au prochain démarrage, le pilote s'installera tout seul (Windows redémarrera une fois). Vous pourrez revenir en arrière en désactivant la 3D.")

    public static let uninstallDialogTitle = String(localized: "Désactiver la 3D ?")
    public static let uninstallDialogConfirm = String(localized: "Désinstaller le pilote et revenir au 2D")
    public static func uninstallDialogMessage(running: Bool) -> String {
        (running
            ? String(localized: "Le pilote 3D sera désinstallé de Windows, puis Windows s'arrêtera et la VM repassera en 2D.")
            : String(localized: "La VM va démarrer pour désinstaller le pilote 3D de Windows, puis elle s'arrêtera et repassera en 2D."))
            + String(localized: " Sans cela, l'écran resterait noir (erreur 43).")
    }

    public static let restoreSecureBootTitle = String(localized: "Réactiver Secure Boot ?")
    public static let restoreSecureBootConfirm = String(localized: "Réactiver Secure Boot")
    public static let restoreSecureBootMessage =
        String(localized: "La 3D est coupée et le pilote retiré : Secure Boot, que l'activation de la 3D avait coupé, peut être réactivé pour cette VM.")
}
