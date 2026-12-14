import AppKit
import FerrovisorKit

/// Fait suivre à la résolution de l'invité la taille de la vue Écran (thread principal).
///
/// La vue signale sa taille en points et son facteur d'échelle ; la logique de décision
/// (anti-rebond, chemin virtio-gpu puis repli agent, mémorisation) est dans `ResizePlanner`.
/// Une boucle légère (150 ms) interroge l'état du framebuffer tant que l'écran est attaché.
@MainActor
final class DisplayResizeController {
    private var planner: ResizePlanner
    private var display: VMDisplay?
    private var auto = true
    private var retina = true
    private var metrics: (points: CGSize, scale: CGFloat)?
    private var task: Task<Void, Never>?
    private var lastReported: PixelSize?
    private var lastRemembered: ResizePath?
    private var seenAgentFailures = 0
    private var agentWasConnected = false
    /// Mode Cohérence : taille de bureau imposée (pixels) et mise à l'échelle de Windows (%) ;
    /// ils priment sur la fenêtre et sur le mode Fixe tant qu'ils sont posés.
    private var coherence: (size: PixelSize, scalePercent: Int)?
    /// Instant avant lequel la taille de la Cohérence n'est pas demandée (réveil de l'écran).
    private var coherenceNotBefore = 0.0

    private let agent: () -> AgentModel?
    private let remember: (ResizePath?) -> Void
    private let onSize: (PixelSize?) -> Void
    private let virtioOnly: () -> Bool
    private let rememberLimit: (Int?) -> Void
    private var lastLimit: Int?

    /// `virtioOnly` : la VM tourne en 3D (viogpu3d), seul `SetDesktopSize` peut changer la taille.
    /// `agent` : lien courant avec l'agent de la VM ; `remember` : mémorise le chemin qui a
    /// fonctionné (par VM, en mémoire) ; `onSize` : taille courante du framebuffer (`nil` à
    /// la fermeture).
    init(
        remembered: ResizePath?,
        agent: @escaping () -> AgentModel?,
        remember: @escaping (ResizePath?) -> Void,
        onSize: @escaping (PixelSize?) -> Void,
        virtioOnly: @escaping () -> Bool = { false },
        pixelLimit: Int? = nil,
        rememberLimit: @escaping (Int?) -> Void = { _ in }
    ) {
        planner = ResizePlanner(
            remembered: virtioOnly() ? nil : remembered, virtioOnly: virtioOnly(),
            pixelLimit: pixelLimit)
        lastLimit = pixelLimit
        self.rememberLimit = rememberLimit
        self.virtioOnly = virtioOnly
        lastRemembered = remembered
        self.agent = agent
        self.remember = remember
        self.onSize = onSize
    }

    /// Branche l'écran d'une VM : la taille de la fenêtre est appliquée une première fois (après
    /// l'anti-rebond) dès que la vue a signalé sa taille.
    func attach(_ display: VMDisplay) {
        self.display = display
        seenAgentFailures = agent()?.resolutionFailures ?? 0
        refreshWanted()
        task?.cancel()
        task = Task { [weak self] in
            while !Task.isCancelled {
                self?.tick()
                try? await Task.sleep(for: .milliseconds(150))
            }
        }
    }

    func detach() {
        task?.cancel()
        task = nil
        display = nil
        lastReported = nil
        onSize(nil)
    }

    /// Réglages de la VM (menu « Affichage »).
    func setSettings(auto: Bool, retina: Bool) {
        guard auto != self.auto || retina != self.retina else { return }
        self.auto = auto
        self.retina = retina
        refreshWanted()
    }

    /// Pose (ou retire, avec `nil`) la taille imposée par la Cohérence. Au retrait, le mode Auto
    /// redemande de lui-même la taille de la fenêtre ; en mode Fixe, la résolution d'avant est
    /// restaurée par l'agent (`restore_size`), la demande explicite `restoreSize` est un filet.
    func setCoherence(
        _ value: (size: PixelSize, scalePercent: Int)?, restoreSize: PixelSize? = nil,
        notBefore: Double = 0
    ) {
        coherence = value
        coherenceNotBefore = notBefore
        refreshWanted()
        if value == nil, !auto, let size = restoreSize {
            planner.want(clampedDisplaySize(size), now: now())
        }
    }

    /// Refait la demande de taille refusée (après le réveil de l'écran de l'invité).
    func retryRejected() { planner.retryRejected(now: now()) }

    /// Une demande de redimensionnement est en vol (réponse de Windows pas encore vue).
    var isBusy: Bool { planner.isBusy }

    /// Taille de la vue (points) et facteur d'échelle de son écran.
    func viewChanged(points: CGSize, scale: CGFloat) {
        metrics = (points, scale)
        refreshWanted()
    }

    private func now() -> Double { ProcessInfo.processInfo.systemUptime }

    private func refreshWanted() {
        if let coherence {
            planner.want(clampedDisplaySize(coherence.size), now: max(now(), coherenceNotBefore))
            return
        }
        guard auto, let m = metrics, m.points.width > 0, m.points.height > 0 else {
            planner.clearWanted()
            return
        }
        let target = DisplayGeometry.targetPixelSize(
            points: m.points, backingScale: m.scale, retina: retina)
        planner.want(clampedDisplaySize(target), now: now())
    }

    private func tick() {
        guard let display, !display.isClosed else { return }
        let frame = display.frameState
        if frame.size != lastReported {
            lastReported = frame.size
            onSize(frame.size)
        }
        planner.virtioOnly = virtioOnly()
        planner.allowsReduction = coherence == nil
        let agent = agent()
        // L'agent vient de se connecter (démarrage de Windows) : une taille refusée ou restée sans
        // effet faute d'agent (ouverture de la fenêtre pendant le démarrage) est redemandée.
        let connected = agent?.isConnected ?? false
        if connected && !agentWasConnected { planner.retryRejected(now: now()) }
        agentWasConnected = connected
        pushScale(to: agent)
        if let failures = agent?.resolutionFailures, failures != seenAgentFailures {
            seenAgentFailures = failures
            planner.agentResolutionResult(ok: false, now: now())
        }
        let action = planner.poll(
            now: now(), frame: frame, agentAvailable: agent?.isConnected ?? false)
        switch action {
        case .sendVirtio(let size):
            do {
                try display.requestSize(size)
            } catch {
                // Le serveur n'accepte pas (encore) SetDesktopSize : le repli prendra le relais.
                FileHandle.standardError.write(
                    Data("[affichage] SetDesktopSize \(size) impossible : \(message(for: error))\n".utf8))
            }
        case .sendAgent(let size):
            agent?.requestResolution(width: size.width, height: size.height)
        case nil:
            break
        }
        if planner.pixelLimit != lastLimit {
            lastLimit = planner.pixelLimit
            rememberLimit(lastLimit)
        }
        if planner.remembered != lastRemembered {
            lastRemembered = planner.remembered
            remember(planner.remembered)
        }
    }

    /// Mise à l'échelle de Windows : 200 % en Retina automatique (facteur 2), 100 % sinon.
    private func pushScale(to agent: AgentModel?) {
        if let coherence, let agent {
            agent.setDesiredScale(coherence.scalePercent)
            return
        }
        guard let agent, let m = metrics else { return }
        agent.setDesiredScale(
            DisplayGeometry.displayScalePercent(auto: auto, retina: retina, backingScale: m.scale))
    }
}
