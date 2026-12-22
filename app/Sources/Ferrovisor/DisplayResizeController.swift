import AppKit
import FerrovisorKit
import os

/// Fait suivre à la résolution de l'invité la taille de la vue Écran (thread principal).
///
/// La vue signale sa taille en points et son facteur d'échelle ; la logique de décision
/// (anti-rebond, chemin virtio-gpu puis repli agent, mémorisation) est dans `ResizePlanner`.
/// Une boucle légère (150 ms) interroge l'état du framebuffer tant que l'écran est attaché.
@MainActor
final class DisplayResizeController {
    /// Planificateur et pilote de redimensionnement : en Rust (`fv_core::logic::resize`).
    private let driver: ResizeDriver
    private static let logger = Logger(subsystem: "io.github.ferrovisor.app", category: "resize")
    private var display: VMDisplay?
    private var auto = true
    private var retina = true
    /// Réglages d'écran de la VM (étape 20a) : résolution imposée (mode fixe) et échelle choisie.
    private var fixedSize: PixelSize?
    private var scaleOverride: Int?
    private var metrics: (points: CGSize, scale: CGFloat)?
    private var task: Task<Void, Never>?
    private var lastReported: PixelSize?
    private var lastRemembered: ResizePathKind?
    /// Mode Cohérence : taille de bureau imposée (pixels) et mise à l'échelle de Windows (%) ;
    /// ils priment sur la fenêtre et sur le mode Fixe tant qu'ils sont posés.
    private var coherence: (size: PixelSize, scalePercent: Int)?
    /// Instant avant lequel la taille de la Cohérence n'est pas demandée (réveil de l'écran).
    private var coherenceNotBefore = 0.0

    private let name: String
    private let agent: () -> AgentModel?
    private let remember: (ResizePathKind?) -> Void
    private let onSize: (PixelSize?) -> Void
    private let virtioOnly: () -> Bool
    private let rememberLimit: (Int?) -> Void
    private var lastLimit: Int?

    /// `virtioOnly` : la VM tourne en 3D (viogpu3d), seul `SetDesktopSize` peut changer la taille.
    /// `agent` : lien courant avec l'agent de la VM ; `remember` : mémorise le chemin qui a
    /// fonctionné (par VM, en mémoire) ; `onSize` : taille courante du framebuffer (`nil` à
    /// la fermeture).
    init(
        name: String = "",
        remembered: ResizePathKind?,
        agent: @escaping () -> AgentModel?,
        remember: @escaping (ResizePathKind?) -> Void,
        onSize: @escaping (PixelSize?) -> Void,
        virtioOnly: @escaping () -> Bool = { false },
        pixelLimit: Int? = nil,
        rememberLimit: @escaping (Int?) -> Void = { _ in }
    ) {
        driver = ResizeDriver(
            remembered: virtioOnly() ? nil : remembered, virtioOnly: virtioOnly(),
            pixelLimit: pixelLimit.map { UInt64(max(0, $0)) })
        self.name = name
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
        let frame = display.frameState
        note(
            "écran attaché : framebuffer \(frame.width)x\(frame.height), agent "
                + "\(agent()?.isConnected == true ? "connecté" : "non connecté"), vue "
                + "\(metrics.map { "\(Int($0.points.width))x\(Int($0.points.height)) pt @\($0.scale)x" } ?? "pas encore mesurée"), "
                + "mode \(auto ? "auto" : "fixe"), Retina \(retina)")
        refreshWanted()
        driver.attach(
            now: now(), agentConnected: agent()?.isConnected ?? false,
            failures: UInt64(agent()?.resolutionFailures ?? 0))
        flushNotes()
        task?.cancel()
        task = Task { [weak self] in
            while !Task.isCancelled {
                self?.tick()
                try? await Task.sleep(for: .milliseconds(150))
            }
        }
    }

    func detach() {
        note("écran détaché")
        task?.cancel()
        task = nil
        display = nil
        lastReported = nil
        onSize(nil)
    }

    /// Réglages de la VM (menu « Affichage »).
    func setSettings(
        auto: Bool, retina: Bool, fixedSize: PixelSize? = nil, scalePercent: Int? = nil
    ) {
        guard auto != self.auto || retina != self.retina || fixedSize != self.fixedSize
            || scalePercent != self.scaleOverride
        else { return }
        note(
            "réglages : mode \(auto ? "auto" : "fixe"), Retina \(retina), résolution fixe "
                + "\(fixedSize.map { "\($0.width)x\($0.height)" } ?? "aucune"), échelle "
                + "\(scalePercent.map { "\($0) %" } ?? "auto")")
        self.auto = auto
        self.retina = retina
        self.fixedSize = fixedSize
        self.scaleOverride = scalePercent
        refreshWanted()
    }

    /// Pose (ou retire, avec `nil`) la taille imposée par la Cohérence. Au retrait, le mode Auto
    /// redemande de lui-même la taille de la fenêtre ; en mode Fixe, la résolution d'avant est
    /// restaurée par l'agent (`restore_size`), la demande explicite `restoreSize` est un filet.
    func setCoherence(
        _ value: (size: PixelSize, scalePercent: Int)?, restoreSize: PixelSize? = nil,
        notBefore: Double = 0
    ) {
        note(
            value.map { "Cohérence : taille imposée \($0.size.width)x\($0.size.height), échelle \($0.scalePercent) %" }
                ?? "Cohérence terminée")
        coherence = value
        coherenceNotBefore = notBefore
        refreshWanted()
        if value == nil, !auto, let size = restoreSize {
            driver.want(size: clampedDisplaySize(size).display, now: now())
            flushNotes()
        }
    }

    /// Refait la demande de taille refusée (après le réveil de l'écran de l'invité).
    func retryRejected() {
        driver.retryRejected(now: now())
        flushNotes()
    }

    /// Une demande de redimensionnement est en vol (réponse de Windows pas encore vue).
    var isBusy: Bool { driver.isBusy() }

    /// Taille de la vue (points) et facteur d'échelle de son écran.
    func viewChanged(points: CGSize, scale: CGFloat) {
        if metrics?.points != points || metrics?.scale != scale {
            note("vue : \(Int(points.width))x\(Int(points.height)) pt @\(scale)x")
        }
        metrics = (points, scale)
        refreshWanted()
    }

    private func note(_ text: String) {
        let label = self.name
        Self.logger.notice("[\(label, privacy: .public)] \(text, privacy: .public)")
    }

    /// Journal des décisions du planificateur (phrases produites côté Rust).
    private func flushNotes() {
        for text in driver.takeNotes() { note(text) }
    }

    private func now() -> Double { ProcessInfo.processInfo.systemUptime }

    private func refreshWanted() {
        if let coherence {
            driver.want(size: clampedDisplaySize(coherence.size).display, now: max(now(), coherenceNotBefore))
            flushNotes()
            return
        }
        // Résolution fixe choisie dans les réglages : imposée telle quelle, la fenêtre met
        // l'écran à l'échelle.
        if !auto, let fixedSize {
            driver.want(size: clampedDisplaySize(fixedSize).display, now: now())
            flushNotes()
            return
        }
        guard auto, let m = metrics, m.points.width > 0, m.points.height > 0 else {
            driver.clearWanted()
            flushNotes()
            return
        }
        let target = DisplayGeometry.targetPixelSize(
            points: m.points, backingScale: m.scale, retina: retina)
        driver.want(size: clampedDisplaySize(target).display, now: now())
        flushNotes()
    }

    private func tick() {
        guard let display, !display.isClosed else { return }
        let frame = display.frameState
        if frame.size != lastReported {
            lastReported = frame.size
            onSize(frame.size)
        }
        let agent = agent()
        let connected = agent?.isConnected ?? false
        pushScale(to: agent)
        let action = driver.tick(
            now: now(), frame: frame, agentConnected: connected,
            failures: UInt64(agent?.resolutionFailures ?? 0), virtioOnly: virtioOnly(),
            allowsReduction: coherence == nil && (auto || fixedSize == nil))
        // Un écran de l'invité éteint (veille) ignore les changements de résolution : une entrée
        // inoffensive (Maj, au plus une fois toutes les 10 s) le rallume avant chaque demande.
        if action != nil { display.wakeGuest() }
        switch action {
        case .sendVirtio(let wanted):
            let size = PixelSize(wanted)
            do {
                let sent = try display.requestSize(size)
                note("SetDesktopSize \(sent.width)x\(sent.height) envoyé")
            } catch {
                note("SetDesktopSize \(size.width)x\(size.height) impossible : \(message(for: error))")
                // Le serveur n'accepte pas (encore) SetDesktopSize : le repli prendra le relais.
                FileHandle.standardError.write(
                    Data("[affichage] SetDesktopSize \(size) impossible : \(message(for: error))\n".utf8))
            }
        case .sendAgent(let wanted):
            let size = PixelSize(wanted)
            note("SetResolution \(size.width)x\(size.height) envoyé à l'agent")
            agent?.requestResolution(width: size.width, height: size.height)
        case nil:
            break
        }
        flushNotes()
        let limit = driver.pixelLimit().map { Int($0) }
        if limit != lastLimit {
            lastLimit = limit
            rememberLimit(limit)
        }
        let remembered = driver.remembered()
        if remembered != lastRemembered {
            lastRemembered = remembered
            remember(remembered)
        }
    }

    /// Mise à l'échelle de Windows : 200 % en Retina automatique (facteur 2), 100 % sinon.
    private func pushScale(to agent: AgentModel?) {
        if let coherence, let agent {
            agent.setDesiredScale(coherence.scalePercent)
            return
        }
        if let scaleOverride, let agent {
            agent.setDesiredScale(scaleOverride)
            return
        }
        guard let agent, let m = metrics else { return }
        agent.setDesiredScale(
            DisplayGeometry.displayScalePercent(auto: auto, retina: retina, backingScale: m.scale))
    }
}
