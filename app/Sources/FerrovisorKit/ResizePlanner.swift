import Foundation

/// Chemin utilisé pour changer la résolution de l'invité.
public enum ResizePath: String, Sendable, Equatable {
    /// VNC `SetDesktopSize` → virtio-gpu → vgpusrv/viogpuap dans Windows.
    case virtio
    /// Repli : `SetResolution` envoyé à l'agent.
    case agent
}

/// État du framebuffer observé : taille et compteur de redimensionnements.
public struct FrameState: Equatable, Sendable {
    public var size: PixelSize
    public var resizeCount: UInt64

    public init(size: PixelSize, resizeCount: UInt64) {
        self.size = size
        self.resizeCount = resizeCount
    }
}

/// Décide quand et par quel chemin demander une nouvelle résolution (logique pure, le temps
/// est fourni par l'appelant en secondes).
///
/// - Anti-rebond : la demande part `debounce` s après la dernière taille voulue.
/// - Chemin principal : virtio-gpu. Si le framebuffer n'a pas changé de taille après
///   `verifyTimeout` s, repli sur l'agent (s'il est connecté).
/// - Le chemin qui a fonctionné est mémorisé (`remembered`) : s'il s'agit de l'agent, il est
///   utilisé directement ensuite, sans attendre 3 s.
/// - Une taille qui a échoué sur tous les chemins n'est pas redemandée tant que la taille
///   voulue ou celle du framebuffer (changement venu de l'invité) ne change pas.
public struct ResizePlanner: Sendable {
    public static let debounce: Double = 0.3
    public static let verifyTimeout: Double = 3

    public enum Action: Equatable, Sendable {
        case sendVirtio(PixelSize)
        case sendAgent(PixelSize)
    }

    private struct InFlight: Sendable {
        var path: ResizePath
        var target: PixelSize
        var sentAt: Double
        var startCount: UInt64
    }

    /// Chemin qui a fonctionné la dernière fois (à conserver par VM, en mémoire).
    public var remembered: ResizePath?

    private var desired: PixelSize?
    private var changedAt: Double = 0
    private var inFlight: InFlight?
    private var rejected: PixelSize?
    private var lastCount: UInt64?

    public init(remembered: ResizePath? = nil) {
        self.remembered = remembered
    }

    /// Nouvelle taille voulue (déjà arrondie/bornée), à l'instant `now`.
    public mutating func want(_ size: PixelSize, now: Double) {
        if desired != size {
            desired = size
            changedAt = now
            if rejected != size { rejected = nil }
        } else {
            // Même taille (ex. évènement de mise en page répété) : l'anti-rebond repart.
            changedAt = now
        }
    }

    /// Retente la taille voulue même si elle avait été refusée (écran de l'invité réveillé entre-temps).
    /// Sans effet pendant une demande en vol.
    public mutating func retryRejected(now: Double) {
        guard inFlight == nil else { return }
        rejected = nil
        changedAt = now
    }

    /// Plus de taille voulue (mode « fixe ») ; une demande en vol reste suivie.
    public mutating func clearWanted() {
        desired = nil
    }

    /// Une demande est en cours de vérification.
    public var isBusy: Bool { inFlight != nil }

    /// Retour de l'agent à `SetResolution` : un refus met fin à l'attente tout de suite.
    public mutating func agentResolutionResult(ok: Bool) {
        guard let f = inFlight, f.path == .agent, !ok else { return }
        fail(f)
    }

    /// À appeler périodiquement. Renvoie l'envoi à effectuer, s'il y en a un.
    public mutating func poll(now: Double, frame: FrameState, agentAvailable: Bool) -> Action? {
        let guestChanged = lastCount.map { $0 != frame.resizeCount } ?? false
        lastCount = frame.resizeCount

        if let f = inFlight {
            if frame.resizeCount != f.startCount {
                // La taille a changé : le chemin fonctionne.
                remembered = f.path
                inFlight = nil
                rejected = nil
            } else if now - f.sentAt >= Self.verifyTimeout {
                if f.path == .virtio && agentAvailable {
                    inFlight = InFlight(
                        path: .agent, target: f.target, sentAt: now, startCount: f.startCount)
                    return .sendAgent(f.target)
                }
                fail(f)
                return nil
            } else {
                return nil
            }
        } else if guestChanged {
            // L'invité a changé de taille de lui-même (démarrage de Windows, pilote) : on
            // peut retenter une taille qui avait échoué.
            rejected = nil
        }

        guard let target = desired, target != frame.size, target != rejected,
            now - changedAt >= Self.debounce
        else { return nil }
        if remembered == .agent && agentAvailable {
            inFlight = InFlight(
                path: .agent, target: target, sentAt: now, startCount: frame.resizeCount)
            return .sendAgent(target)
        }
        inFlight = InFlight(
            path: .virtio, target: target, sentAt: now, startCount: frame.resizeCount)
        return .sendVirtio(target)
    }

    private mutating func fail(_ f: InFlight) {
        inFlight = nil
        rejected = f.target
        // L'agent n'a pas fonctionné : on réessaiera d'abord par virtio la prochaine fois.
        if f.path == .agent { remembered = nil }
    }
}
