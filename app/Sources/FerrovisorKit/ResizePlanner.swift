import Foundation
import os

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
/// - Mode « virtio seul » (accélération 3D, pilote viogpu3d) : la résolution suit l'EDID que le moteur
///   publie après `SetDesktopSize`, l'agent n'a aucun moyen d'imposer une taille (pas d'escape
///   `SET_CUSTOM_RESOLUTION`, `ChangeDisplaySettingsEx` ne connaît que les modes de l'EDID). Le
///   repli par l'agent est donc coupé (et la mémoire « agent » ignorée), l'attente est plus
///   longue et une taille restée sans effet est redemandée toutes les `retryAfter` s au lieu
///   d'être abandonnée.
/// - Limite de surface (pilote viogpudo 2D) : le segment mémoire de l'écran est fixé au démarrage
///   du pilote (16 Mio, soit 4 194 304 pixels) et Windows refuse tout mode plus grand
///   (`STATUS_NO_MEMORY`), quel que soit le chemin (docs/phase-2c.md, §2 ; mesuré aussi sous le
///   moteur natif). Une fenêtre Retina maximisée (≈ 2766×1688) dépasse cette limite : si une
///   taille plus grande échoue sur tous les chemins, on tente une fois la même forme (proportions
///   conservées) sous la limite au lieu d'abandonner. Si cette taille réduite réussit, la limite
///   est retenue (`pixelLimit`, à conserver par VM) et les demandes suivantes partent directement
///   à la bonne taille ; sinon (écran de l'invité éteint, agent absent…) rien n'est retenu. Inactif
///   en mode « virtio seul » (le pilote 3D n'a pas cette limite).
public struct ResizePlanner: Sendable {
    public static let debounce: Double = 0.3
    public static let verifyTimeout: Double = 3
    /// Attente de la réponse de Windows en mode virtio seul (3D : 1,5 à 4 s mesurés).
    public static let virtioOnlyTimeout: Double = 8
    /// Délai avant de redemander une taille restée sans effet (mode virtio seul).
    public static let retryAfter: Double = 10
    /// Hors mode virtio seul : délais (s) avant les nouvelles tentatives automatiques d'une taille
    /// restée sans effet sur tous les chemins (après le 1er, 2e, 3e puis chaque échec suivant) :
    /// l'invité n'était peut-être pas prêt (écran éteint, réveil en cours, pilote ou agent qui
    /// démarrent). Une tentative par minute au plus ensuite, tant que l'écran est affiché.
    public static let retryDelays: [Double] = [5, 15, 30, 60]
    /// Surface maximale connue du pilote 2D (16 Mio à 4 octets par pixel), apprise après un refus.
    public static let driverPixelLimit = 16 * 1024 * 1024 / 4

    /// Journal des décisions (`log show --predicate 'subsystem == "io.github.ferrovisor.app" AND
    /// category == "resize"'`) : tailles voulues, envois, réussites, échecs, nouvelles tentatives.
    public static let logger = Logger(subsystem: "io.github.ferrovisor.app", category: "resize")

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

    /// Surface maximale (pixels) apprise après un refus d'une taille plus grande (à conserver
    /// par VM, en mémoire) ; `nil` tant qu'aucune taille n'a été refusée pour cette raison.
    public var pixelLimit: Int?

    private var desired: PixelSize?
    /// Taille voulue qui a échoué alors qu'elle dépasse la limite connue du pilote : on vise
    /// maintenant sa version réduite (essai unique, voir plus haut).
    private var degradedFor: PixelSize?
    private var changedAt: Double = 0
    private var inFlight: InFlight?
    private var rejected: PixelSize?
    private var rejectedAt: Double = 0
    /// Échecs consécutifs de la taille voulue (remis à zéro à chaque réussite ou changement de taille).
    private var rejectCount = 0
    private var lastCount: UInt64?

    /// Pas de repli par l'agent (voir le mode « virtio seul » ci-dessus).
    public var virtioOnly: Bool

    /// Nom de la VM, ajouté à chaque ligne du journal.
    public var label = ""
    /// Dernière raison d'attente journalisée (une ligne par changement, pas une par tick).
    private var lastBlock: String?

    /// Autorise la taille réduite sous la limite du pilote. À couper quand la taille exacte
    /// compte (Cohérence : correspondance 1:1 des coordonnées avec l'écran du Mac).
    public var allowsReduction = true

    public init(
        remembered: ResizePath? = nil, virtioOnly: Bool = false, pixelLimit: Int? = nil
    ) {
        self.remembered = remembered
        self.virtioOnly = virtioOnly
        self.pixelLimit = pixelLimit
    }

    /// Taille réellement visée : la taille voulue, ramenée sous la limite de surface apprise.
    private var goal: PixelSize? {
        guard let d = desired else { return nil }
        guard !virtioOnly, allowsReduction else { return d }
        if let limit = pixelLimit, d.width * d.height > limit {
            return Self.reduced(d, toPixels: limit)
        }
        if degradedFor == d { return Self.reduced(d, toPixels: Self.driverPixelLimit) }
        return d
    }

    /// `size` ramenée à au plus `limit` pixels, mêmes proportions, largeur multiple de 8.
    public static func reduced(_ size: PixelSize, toPixels limit: Int) -> PixelSize {
        let area = size.width * size.height
        guard area > limit, area > 0 else { return size }
        let k = (Double(limit) / Double(area)).squareRoot()
        let w = max(640, Int(Double(size.width) * k) / 8 * 8)
        let h = max(480, Int(Double(size.height) * k))
        return PixelSize(width: w, height: h)
    }

    func note(_ text: String) {
        Self.logger.notice("[\(label, privacy: .public)] \(text, privacy: .public)")
    }

    private static func describe(_ s: PixelSize) -> String { "\(s.width)x\(s.height)" }

    /// Nouvelle taille voulue (déjà arrondie/bornée), à l'instant `now`.
    public mutating func want(_ size: PixelSize, now: Double) {
        if desired != size {
            note("taille voulue \(Self.describe(size)) (avant : \(desired.map(Self.describe) ?? "aucune"))")
            desired = size
            degradedFor = nil
            changedAt = now
            if rejected != size {
                rejected = nil
                rejectCount = 0
            }
        } else {
            // Même taille (ex. évènement de mise en page répété) : l'anti-rebond repart.
            changedAt = now
        }
    }

    /// Retente la taille voulue même si elle avait été refusée (écran de l'invité réveillé entre-temps).
    /// Sans effet pendant une demande en vol.
    public mutating func retryRejected(now: Double) {
        guard inFlight == nil else {
            note("nouvelle tentative demandée mais une demande est en vol : ignorée")
            return
        }
        note("nouvelle tentative demandée (refusée : \(rejected.map(Self.describe) ?? "aucune"))")
        rejected = nil
        rejectCount = 0
        changedAt = now
    }

    /// L'écran vient d'être affiché dans une fenêtre : toute taille restée sans effet avant (écran de
    /// l'invité éteint, agent pas encore là) est redemandée, quel que soit l'ordre des évènements
    /// (agent connecté avant ou après l'ouverture de la fenêtre).
    public mutating func windowOpened(now: Double) {
        note("fenêtre ouverte")
        lastBlock = nil
        retryRejected(now: now)
    }

    /// Plus de taille voulue (mode « fixe ») ; une demande en vol reste suivie.
    public mutating func clearWanted() {
        if desired != nil { note("plus de taille voulue (mode fixe ou vue sans taille)") }
        desired = nil
    }

    /// Une demande est en cours de vérification.
    public var isBusy: Bool { inFlight != nil }

    /// Retour de l'agent à `SetResolution` : un refus met fin à l'attente tout de suite.
    public mutating func agentResolutionResult(ok: Bool, now: Double = 0) {
        guard let f = inFlight, f.path == .agent, !ok else { return }
        note("l'agent refuse \(Self.describe(f.target))")
        fail(f, now: now)
    }

    /// À appeler périodiquement. Renvoie l'envoi à effectuer, s'il y en a un.
    public mutating func poll(now: Double, frame: FrameState, agentAvailable: Bool) -> Action? {
        let agentAvailable = agentAvailable && !virtioOnly
        let guestChanged = lastCount.map { $0 != frame.resizeCount } ?? false
        lastCount = frame.resizeCount

        if let f = inFlight {
            if frame.resizeCount != f.startCount {
                // La taille a changé : le chemin fonctionne.
                remembered = f.path
                inFlight = nil
                rejected = nil
                rejectCount = 0
                note(
                    "réussi par \(f.path.rawValue) : \(Self.describe(f.target)) demandé, framebuffer "
                        + "\(Self.describe(frame.size)) après \(Self.seconds(now - f.sentAt)) s")
                // La taille réduite a réussi alors que la pleine taille avait échoué : c'est bien
                // la limite du pilote.
                if degradedFor != nil, pixelLimit == nil, f.target != degradedFor {
                    pixelLimit = Self.driverPixelLimit
                    note("limite de surface du pilote retenue : \(Self.driverPixelLimit) pixels")
                }
            } else if now - f.sentAt >= (virtioOnly ? Self.virtioOnlyTimeout : Self.verifyTimeout) {
                if f.path == .virtio && agentAvailable {
                    note(
                        "virtio sans effet après \(Self.seconds(now - f.sentAt)) s : repli sur l'agent "
                            + "pour \(Self.describe(f.target))")
                    inFlight = InFlight(
                        path: .agent, target: f.target, sentAt: now, startCount: f.startCount)
                    return .sendAgent(f.target)
                }
                note(
                    "\(f.path.rawValue) sans effet après \(Self.seconds(now - f.sentAt)) s pour "
                        + "\(Self.describe(f.target)) (agent \(agentAvailable ? "joignable" : "absent"))")
                fail(f, now: now)
                return nil
            } else {
                return nil
            }
        } else if guestChanged {
            // L'invité a changé de taille de lui-même (démarrage de Windows, pilote) : on
            // peut retenter une taille qui avait échoué.
            if rejected != nil { note("l'invité a changé de taille (\(Self.describe(frame.size))) : nouvelle tentative") }
            rejected = nil
            rejectCount = 0
        }

        if let r = rejected, retryDue(now: now) {
            note("nouvelle tentative de \(Self.describe(r)) (échec n° \(rejectCount))")
            rejected = nil
        }
        guard let target = goal, target != frame.size, target != rejected,
            now - changedAt >= Self.debounce
        else {
            block(reason(frame: frame, now: now))
            return nil
        }
        lastBlock = nil
        if remembered == .agent && agentAvailable {
            note("envoi à l'agent (chemin mémorisé) : \(Self.describe(target)), framebuffer \(Self.describe(frame.size))")
            inFlight = InFlight(
                path: .agent, target: target, sentAt: now, startCount: frame.resizeCount)
            return .sendAgent(target)
        }
        note(
            "envoi virtio : \(Self.describe(target)), framebuffer \(Self.describe(frame.size)), "
                + "agent \(agentAvailable ? "joignable" : "absent")")
        inFlight = InFlight(
            path: .virtio, target: target, sentAt: now, startCount: frame.resizeCount)
        return .sendVirtio(target)
    }

    /// Une taille refusée est-elle à redemander ? Mode virtio seul : toutes les `retryAfter` s sans
    /// limite ; sinon quelques essais espacés (`retryDelays`), pour le cas d'un invité qui n'était
    /// pas encore prêt (écran éteint, réveil en cours, agent ou pilote qui démarrent).
    private func retryDue(now: Double) -> Bool {
        if virtioOnly { return now - rejectedAt >= Self.retryAfter }
        guard rejectCount >= 1 else { return false }
        return now - rejectedAt >= Self.retryDelays[min(rejectCount, Self.retryDelays.count) - 1]
    }

    private static func seconds(_ t: Double) -> String { String(format: "%.1f", t) }

    private func reason(frame: FrameState, now: Double) -> String? {
        guard let d = desired else { return "aucune taille voulue" }
        let g = goal ?? d
        if g == frame.size { return "framebuffer déjà à \(Self.describe(frame.size))" }
        if g == rejected {
            return "\(Self.describe(g)) refusée (\(rejectCount) échec(s)), prochaine tentative automatique plus tard"
        }
        return nil
    }

    private mutating func block(_ reason: String?) {
        guard let reason, reason != lastBlock else { return }
        lastBlock = reason
        note("en attente : \(reason)")
    }

    private mutating func fail(_ f: InFlight, now: Double) {
        inFlight = nil
        rejectedAt = now
        // Taille trop grande pour le pilote 2D : un seul essai de la taille réduite.
        if !virtioOnly, allowsReduction, degradedFor == nil, pixelLimit == nil, desired == f.target,
            f.target.width * f.target.height > Self.driverPixelLimit
        {
            degradedFor = f.target
            rejected = nil
            note("taille supérieure à la limite du pilote 2D : essai de la version réduite")
            // Le chemin lui-même n'est pas en cause : on garde l'agent s'il a été essayé.
            if f.path == .agent {
                remembered = .agent
                return
            }
        } else {
            rejected = f.target
            rejectCount += 1
        }
        // L'agent n'a pas fonctionné : on réessaiera d'abord par virtio la prochaine fois.
        if f.path == .agent { remembered = nil }
    }
}
