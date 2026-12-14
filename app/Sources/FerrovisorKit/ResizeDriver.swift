import Foundation

/// Cœur (testable) de `DisplayResizeController` : relie le planificateur aux évènements du
/// contrôleur (fenêtre ouverte, agent connecté ou déconnecté, refus de l'agent) à chaque tick.
///
/// Cas visés :
/// - fenêtre ouverte **avant** que l'agent se connecte (VM en démarrage) : la taille refusée ou
///   restée sans effet faute d'agent est redemandée à la connexion ;
/// - fenêtre ouverte **après** la connexion de l'agent : aucun évènement de connexion ne viendra,
///   `attach` redemande lui-même tout ce qui aurait pu rester sans effet ;
/// - un agent qui se reconnecte (mise à jour, redémarrage du service) : nouvelle tentative.
public struct ResizeDriver: Sendable {
    public var planner: ResizePlanner
    private var agentWasConnected = false
    private var seenFailures = 0

    public init(planner: ResizePlanner) {
        self.planner = planner
    }

    /// L'écran vient d'être attaché (fenêtre ouverte).
    public mutating func attach(now: Double, agentConnected: Bool, failures: Int) {
        agentWasConnected = agentConnected
        seenFailures = failures
        planner.windowOpened(now: now)
    }

    /// Un tick (150 ms) : renvoie l'envoi à effectuer.
    public mutating func tick(
        now: Double, frame: FrameState, agentConnected: Bool, failures: Int, virtioOnly: Bool,
        allowsReduction: Bool
    ) -> ResizePlanner.Action? {
        planner.virtioOnly = virtioOnly
        planner.allowsReduction = allowsReduction
        if agentConnected != agentWasConnected {
            planner.note(agentConnected ? "agent connecté" : "agent déconnecté")
            if agentConnected { planner.retryRejected(now: now) }
        }
        agentWasConnected = agentConnected
        if failures != seenFailures {
            seenFailures = failures
            planner.note("l'agent a refusé la résolution (refus cumulés : \(failures))")
            planner.agentResolutionResult(ok: false, now: now)
        }
        return planner.poll(now: now, frame: frame, agentAvailable: agentConnected)
    }
}
