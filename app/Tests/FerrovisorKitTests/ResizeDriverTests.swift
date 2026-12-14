import Testing

@testable import FerrovisorKit

/// Scénarios du contrôleur d'affichage (via `ResizeDriver`, sa partie sans AppKit) : ordre entre
/// la connexion de l'agent et l'ouverture de la fenêtre.
@Suite struct ResizeDriverTests {
    let start = PixelSize(width: 1920, height: 1200)
    let want = PixelSize(width: 2460, height: 1566)

    func frame(_ s: PixelSize, _ n: UInt64) -> FrameState { FrameState(size: s, resizeCount: n) }

    func driver(remembered: ResizePath? = nil) -> ResizeDriver {
        ResizeDriver(planner: ResizePlanner(remembered: remembered))
    }

    func tick(
        _ d: inout ResizeDriver, _ now: Double, _ f: FrameState, agent: Bool, failures: Int = 0
    ) -> ResizePlanner.Action? {
        d.tick(
            now: now, frame: f, agentConnected: agent, failures: failures, virtioOnly: false,
            allowsReduction: true)
    }

    /// Cas de l'essai réel : l'agent est connecté AVANT l'ouverture de la fenêtre.
    @Test func agentDejaConnecteALOuvertureDeLaFenetre() {
        var d = driver()
        d.attach(now: 100, agentConnected: true, failures: 0)
        d.planner.want(want, now: 100)
        #expect(tick(&d, 100.2, frame(start, 0), agent: true) == nil)  // anti-rebond
        #expect(tick(&d, 100.4, frame(start, 0), agent: true) == .sendVirtio(want))
        // Le serveur ne répond pas (pilote sans service de redimensionnement) : repli agent.
        #expect(tick(&d, 103.5, frame(start, 0), agent: true) == .sendAgent(want))
        #expect(tick(&d, 104, frame(want, 1), agent: true) == nil)
        #expect(d.planner.remembered == .agent)
    }

    /// Même cas, mais Windows ignore tout (écran éteint) : refus de l'agent, puis la reprise
    /// automatique après le réveil. Avant la correction, la taille restait refusée pour toujours.
    @Test func ecranEteintALOuvertureLaTailleFinitParEtreAppliquee() {
        var d = driver()
        d.attach(now: 100, agentConnected: true, failures: 0)
        d.planner.want(want, now: 100)
        #expect(tick(&d, 100.4, frame(start, 0), agent: true) == .sendVirtio(want))
        #expect(tick(&d, 103.5, frame(start, 0), agent: true) == .sendAgent(want))
        #expect(tick(&d, 104, frame(start, 0), agent: true, failures: 1) == nil)  // refus
        #expect(tick(&d, 108, frame(start, 0), agent: true, failures: 1) == nil)
        // Nouvelle tentative 5 s après l'échec ; cette fois Windows est réveillé.
        #expect(tick(&d, 109.1, frame(start, 0), agent: true, failures: 1) == .sendVirtio(want))
        #expect(tick(&d, 109.5, frame(want, 1), agent: true, failures: 1) == nil)
        #expect(!d.planner.isBusy)
    }

    /// Fenêtre ouverte pendant le démarrage : rien ne part sans agent, puis la connexion relance.
    @Test func fenetreOuverteAvantLAgent() {
        var d = driver()
        d.attach(now: 10, agentConnected: false, failures: 0)
        d.planner.want(want, now: 10)
        #expect(tick(&d, 10.4, frame(start, 0), agent: false) == .sendVirtio(want))
        #expect(tick(&d, 14, frame(start, 0), agent: false) == nil)  // échec sans agent
        // L'agent se connecte : la taille est redemandée aussitôt (après l'anti-rebond).
        #expect(tick(&d, 20, frame(start, 0), agent: true) == nil)
        #expect(tick(&d, 20.4, frame(start, 0), agent: true) == .sendVirtio(want))
    }

    /// Un agent qui se reconnecte (mise à jour automatique) relance une taille restée sans effet.
    @Test func reconnexionDeLAgent() {
        var d = driver()
        d.attach(now: 0, agentConnected: true, failures: 0)
        d.planner.want(want, now: 0)
        #expect(tick(&d, 0.4, frame(start, 0), agent: true) == .sendVirtio(want))
        #expect(tick(&d, 3.5, frame(start, 0), agent: true) == .sendAgent(want))
        #expect(tick(&d, 7, frame(start, 0), agent: false) == nil)  // agent perdu : échec
        #expect(tick(&d, 7.5, frame(start, 0), agent: false) == nil)
        #expect(tick(&d, 8, frame(start, 0), agent: true) == nil)
        #expect(tick(&d, 8.4, frame(start, 0), agent: true) == .sendVirtio(want))
    }

    /// Ouvrir une seconde fois la fenêtre (nouveau contrôleur) avec l'agent connecté et Windows
    /// déjà à la bonne taille : rien à envoyer.
    @Test func dejaALaBonneTaille() {
        var d = driver(remembered: .agent)
        d.attach(now: 0, agentConnected: true, failures: 0)
        d.planner.want(want, now: 0)
        #expect(tick(&d, 1, frame(want, 0), agent: true) == nil)
        #expect(!d.planner.isBusy)
    }

    /// La mémoire « agent » d'une session précédente part directement par l'agent.
    @Test func cheminAgentMemoriseALOuverture() {
        var d = driver(remembered: .agent)
        d.attach(now: 0, agentConnected: true, failures: 0)
        d.planner.want(want, now: 0)
        #expect(tick(&d, 0.4, frame(start, 0), agent: true) == .sendAgent(want))
    }
}
