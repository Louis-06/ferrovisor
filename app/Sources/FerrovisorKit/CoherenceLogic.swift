import CoreGraphics
import Foundation

// Logique pure du mode Cohérence (phase 6a) : correspondance des coordonnées Windows ↔ Mac,
// différences de listes de fenêtres, ordre Z, déroulement de l'entrée dans le mode, raccourcis
// réservés au Mac. Aucun accès à AppKit : tout est testé dans `CoherenceLogicTests`.

/// Rectangle en pixels de l'écran Windows.
public struct WinRect: Equatable, Sendable {
    public var x: Int
    public var y: Int
    public var width: Int
    public var height: Int

    public init(x: Int, y: Int, width: Int, height: Int) {
        self.x = x
        self.y = y
        self.width = width
        self.height = height
    }
}

/// Correspondance 1:1 entre le bureau de Windows (`framebuffer`, en pixels, origine en haut à
/// gauche) et l'écran principal du Mac (`screenFrame`, en points, origine en bas à gauche).
///
/// Le facteur n'est pas forcément le facteur Retina de l'écran : la largeur est arrondie à un
/// multiple de 8 et la surface plafonnée (3840×2400) ; on utilise donc le rapport réel
/// `framebuffer / écran`, séparément en x et en y.
public struct CoherenceLayout: Equatable, Sendable {
    public var screenFrame: CGRect
    public var framebuffer: PixelSize

    public init(screenFrame: CGRect, framebuffer: PixelSize) {
        self.screenFrame = screenFrame
        self.framebuffer = framebuffer
    }

    public var isValid: Bool {
        screenFrame.width > 0 && screenFrame.height > 0 && framebuffer.width > 0
            && framebuffer.height > 0
    }

    /// Pixels Windows par point du Mac.
    public var scaleX: CGFloat { CGFloat(framebuffer.width) / screenFrame.width }
    public var scaleY: CGFloat { CGFloat(framebuffer.height) / screenFrame.height }

    /// Taille du bureau Windows à demander pour un écran de `frame` points : pixels réels de
    /// l'écran (points × facteur), arrondis et plafonnés comme partout (`clampedDisplaySize`).
    public static func desktopSize(screenFrame: CGRect, backingScale: CGFloat) -> PixelSize {
        clampedDisplaySize(
            DisplayGeometry.targetPixelSize(
                points: screenFrame.size, backingScale: backingScale, retina: true))
    }

    /// Cadre Mac (points, y vers le haut) de la fenêtre Windows `rect`.
    public func macFrame(for rect: WinRect) -> CGRect {
        guard isValid else { return .zero }
        let w = CGFloat(rect.width) / scaleX
        let h = CGFloat(rect.height) / scaleY
        let x = screenFrame.minX + CGFloat(rect.x) / scaleX
        let y = screenFrame.maxY - CGFloat(rect.y + rect.height) / scaleY
        return CGRect(x: x, y: y, width: w, height: h)
    }

    /// Point de l'écran Windows (pixels) sous un point global du Mac (`NSEvent.mouseLocation`).
    /// Borné à l'écran Windows.
    public func windowsPoint(forMac p: CGPoint) -> (x: Int, y: Int) {
        guard isValid else { return (0, 0) }
        let x = Int(((p.x - screenFrame.minX) * scaleX).rounded(.down))
        let y = Int(((screenFrame.maxY - p.y) * scaleY).rounded(.down))
        return (
            max(0, min(framebuffer.width - 1, x)), max(0, min(framebuffer.height - 1, y))
        )
    }

    /// Zone de travail de Windows (pixels) correspondant à la zone utile du Mac (`visibleFrame` :
    /// hors barre des menus, encoche et Dock).
    public func workArea(metrics: ScreenMetrics) -> WinRect {
        workArea(visibleFrame: WorkAreaPolicy.usableFrame(metrics))
    }

    public func workArea(visibleFrame: CGRect) -> WinRect {
        guard isValid else { return WinRect(x: 0, y: 0, width: 0, height: 0) }
        let v = visibleFrame.intersection(screenFrame)
        guard !v.isNull, v.width > 0, v.height > 0 else {
            return WinRect(x: 0, y: 0, width: framebuffer.width, height: framebuffer.height)
        }
        let x0 = Int(((v.minX - screenFrame.minX) * scaleX).rounded())
        let y0 = Int(((screenFrame.maxY - v.maxY) * scaleY).rounded())
        let x1 = Int(((v.maxX - screenFrame.minX) * scaleX).rounded())
        let y1 = Int(((screenFrame.maxY - v.minY) * scaleY).rounded())
        return WinRect(
            x: max(0, x0), y: max(0, y0), width: min(framebuffer.width, x1) - max(0, x0),
            height: min(framebuffer.height, y1) - max(0, y0))
    }

    /// Échelle d'affichage de Windows (%) pour que l'interface ait la même taille que sur le Mac.
    public var displayScalePercent: Int { max(100, Int((scaleX * 100).rounded())) }

    /// Position (en points, dans une vue dont le cadre est `windowFrame`) du coin bas-gauche du
    /// framebuffer entier : sert à ne montrer dans chaque fenêtre que sa part du même bureau.
    public func framebufferOrigin(inWindow windowFrame: CGRect) -> CGPoint {
        CGPoint(x: screenFrame.minX - windowFrame.minX, y: screenFrame.minY - windowFrame.minY)
    }

    /// Taille (points) du framebuffer entier une fois posé sur l'écran.
    public var framebufferPoints: CGSize { screenFrame.size }
}

/// Position globale du pointeur, indépendante de toute fenêtre.
public enum GlobalPointer {
    /// Point global du Mac (points, origine en bas à gauche de l'écran principal) pour un point
    /// Quartz (`CGEvent.location` : origine en haut à gauche de l'écran principal).
    public static func macPoint(quartz p: CGPoint, primaryHeight: CGFloat) -> CGPoint {
        CGPoint(x: p.x, y: primaryHeight - p.y)
    }
}

/// Ce que l'on sait de l'écran principal du Mac pour calculer la zone utile de Windows.
public struct ScreenMetrics: Equatable, Sendable {
    public var frame: CGRect
    /// `NSScreen.visibleFrame` : peut être transitoirement faux (barre des menus masquée ou
    /// application inactive, Dock en cours d'apparition).
    public var visibleFrame: CGRect
    /// `NSScreen.safeAreaInsets.top` (encoche), 0 sans encoche.
    public var safeAreaTop: CGFloat
    /// Hauteur mesurée de la barre des menus (`NSMenu.menuBarHeight`), 0 si inconnue.
    public var menuBarHeight: CGFloat
    /// Dock en masquage automatique : il ne réserve alors aucune place.
    public var dockAutoHide: Bool

    public init(
        frame: CGRect, visibleFrame: CGRect, safeAreaTop: CGFloat = 0, menuBarHeight: CGFloat = 0,
        dockAutoHide: Bool = false
    ) {
        self.frame = frame
        self.visibleFrame = visibleFrame
        self.safeAreaTop = safeAreaTop
        self.menuBarHeight = menuBarHeight
        self.dockAutoHide = dockAutoHide
    }
}

public enum WorkAreaPolicy {
    /// Hauteur minimale réservée en haut de l'écran principal (barre des menus standard).
    public static let minimumMenuBar: CGFloat = 24

    /// Zone utile (points, y vers le haut) : l'écran moins la barre des menus (jamais 0 : le
    /// plus grand de l'écart `visibleFrame`, de l'encoche, de la barre mesurée et de 24 pt) et
    /// moins le Dock seulement s'il n'est pas en masquage automatique.
    public static func usableFrame(_ m: ScreenMetrics) -> CGRect {
        let f = m.frame
        guard f.width > 0, f.height > 0 else { return f }
        let v = m.visibleFrame.intersection(f)
        let valid = !v.isNull && v.width > 0 && v.height > 0
        let top = max(
            valid ? max(0, f.maxY - v.maxY) : 0, m.safeAreaTop, m.menuBarHeight, minimumMenuBar)
        var left: CGFloat = 0
        var right: CGFloat = 0
        var bottom: CGFloat = 0
        if valid, !m.dockAutoHide {
            left = max(0, v.minX - f.minX)
            right = max(0, f.maxX - v.maxX)
            bottom = max(0, v.minY - f.minY)
        }
        let r = CGRect(
            x: f.minX + left, y: f.minY + bottom, width: f.width - left - right,
            height: f.height - bottom - top)
        return r.width > 0 && r.height > 0 ? r : f
    }
}

/// Niveau d'une fenêtre côté Mac.
public enum WindowLevelKind: Equatable, Sendable {
    case normal
    /// Toujours au-dessus des fenêtres ordinaires (fenêtre Windows « toujours dessus »).
    case floating
    /// Menus, info-bulles, menu Démarrer : au-dessus de tout (niveau des menus).
    case popUp
}

/// Description d'une fenêtre Windows à afficher sur le Mac.
public struct WindowSpec: Equatable, Sendable {
    public var id: UInt64
    public var title: String
    public var frame: CGRect
    public var level: WindowLevelKind
    /// 0 = au-dessus de toutes les autres.
    public var z: Int
    public var kind: WinKind
    public var foreground: Bool

    public init(
        id: UInt64, title: String, frame: CGRect, level: WindowLevelKind, z: Int, kind: WinKind,
        foreground: Bool
    ) {
        self.id = id
        self.title = title
        self.frame = frame
        self.level = level
        self.z = z
        self.kind = kind
        self.foreground = foreground
    }

    /// Une fenêtre de menu ou d'info-bulle ne prend jamais le clavier ni l'activation du Mac.
    public var canBecomeKey: Bool { kind != .menu && kind != .tooltip }

    /// Une info-bulle laisse passer la souris.
    public var ignoresMouse: Bool { kind == .tooltip }
}

/// Fabrique les `WindowSpec` d'une liste de l'agent.
public enum CoherenceSpecs {
    public static func level(kind: WinKind, topmost: Bool) -> WindowLevelKind {
        switch kind {
        case .menu, .tooltip: return .popUp
        case .popup: return topmost ? .popUp : .normal
        case .normal, .dialog: return topmost ? .floating : .normal
        }
    }

    /// Fenêtres retenues, triées de la plus haute (z = 0) à la plus basse. Les fenêtres vides ou
    /// minimisées sont écartées (l'agent le fait déjà ; ceinture et bretelles).
    public static func specs(from windows: [WinInfo], layout: CoherenceLayout) -> [WindowSpec] {
        windows
            .filter { !$0.minimized && $0.rect.width > 0 && $0.rect.height > 0 }
            .sorted { $0.z < $1.z }
            .map { w in
                WindowSpec(
                    id: w.id, title: w.title,
                    frame: layout.macFrame(
                        for: WinRect(
                            x: Int(w.rect.x), y: Int(w.rect.y), width: Int(w.rect.width),
                            height: Int(w.rect.height))),
                    level: level(kind: w.kind, topmost: w.topmost), z: Int(w.z), kind: w.kind,
                    foreground: w.foreground)
            }
    }
}

/// Travail à faire sur les NSWindow pour passer d'une liste à la suivante.
public struct CoherencePlan: Equatable, Sendable {
    public var created: [WindowSpec] = []
    public var updated: [WindowSpec] = []
    public var removed: [UInt64] = []
    /// Fenêtres à ramener devant, **dans l'ordre à appliquer** (de la plus basse à la plus
    /// haute) : seulement à partir de la première dont la place relative a changé.
    public var orderFront: [UInt64] = []
    /// Fenêtre au premier plan de Windows, si elle a changé depuis la liste précédente.
    public var newForeground: UInt64?

    public var isEmpty: Bool {
        created.isEmpty && updated.isEmpty && removed.isEmpty && orderFront.isEmpty
            && newForeground == nil
    }
}

public enum CoherenceDiff {
    /// Différence entre l'ancienne liste (`old`, du dessus au dessous) et la nouvelle.
    public static func plan(old: [WindowSpec], new: [WindowSpec]) -> CoherencePlan {
        var plan = CoherencePlan()
        let oldByID = Dictionary(old.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
        let newIDs = Set(new.map(\.id))
        for spec in new {
            if let previous = oldByID[spec.id] {
                if previous.frame != spec.frame || previous.title != spec.title
                    || previous.level != spec.level || previous.kind != spec.kind
                {
                    plan.updated.append(spec)
                }
            } else {
                plan.created.append(spec)
            }
        }
        plan.removed = old.map(\.id).filter { !newIDs.contains($0) }

        // Ordre Z, du bas vers le haut. Les fenêtres conservées gardent-elles leur ordre
        // relatif ? Sinon (ou si une fenêtre apparaît), on ramène devant, du plus bas rang
        // modifié jusqu'en haut, ce qui rétablit l'ordre sans toucher aux fenêtres du dessous.
        let newBottomUp = new.map(\.id).reversed() as [UInt64]
        let oldSurvivors = old.map(\.id).filter { newIDs.contains($0) }.reversed() as [UInt64]
        let newSurvivors = newBottomUp.filter { oldByID[$0] != nil }
        var firstChange: Int?
        if oldSurvivors != newSurvivors {
            // Premier rang (dans la nouvelle liste) où l'ordre des survivants diverge.
            let divergence = zip(oldSurvivors, newSurvivors).enumerated().first { $0.element.0 != $0.element.1 }
                .map(\.offset)
            let pivot = divergence.map { newSurvivors[$0] }
            firstChange = pivot.flatMap { newBottomUp.firstIndex(of: $0) }
        }
        if let firstCreated = newBottomUp.firstIndex(where: { oldByID[$0] == nil }) {
            firstChange = min(firstChange ?? Int.max, firstCreated)
        }
        if let from = firstChange {
            plan.orderFront = Array(newBottomUp[from...])
        }
        let oldForeground = old.first(where: \.foreground)?.id
        let newForeground = new.first(where: \.foreground)?.id
        if newForeground != oldForeground { plan.newForeground = newForeground }
        return plan
    }
}

/// Déroulement de l'entrée dans le mode et de son maintien (logique pure, le temps est fourni
/// par l'appelant en secondes).
///
/// 1. `begin` : l'écran de Windows doit prendre la taille de l'écran du Mac (`resizing`) ;
/// 2. quand le framebuffer a cette taille, on envoie `coherence on` (`enabling`) ;
/// 3. sur réponse favorable de l'agent, le mode est établi (`on`) ; un battement renouvelle le
///    bail de l'agent toutes les 2 s ;
/// 4. tout accroc (agent déconnecté, taille perdue, réponse négative, bail perdu) arrête le mode.
public struct CoherenceFlow: Sendable {
    public static let heartbeat: Double = 2
    /// Bail demandé à l'agent : quatre battements.
    public static let leaseMs: UInt32 = 8000
    public static let resizeTimeout: Double = 15
    public static let enableTimeout: Double = 10
    /// Durée pendant laquelle le framebuffer doit rester à la taille voulue avant `coherence on` :
    /// un redimensionnement antérieur (fenêtre Écran) peut encore arriver juste après.
    public static let stableDelay: Double = 0.6
    /// Reprises permises si Windows change de résolution pendant l'entrée.
    public static let maxRetries = 1

    public enum Phase: Equatable, Sendable {
        case off
        case resizing
        case enabling
        case on
    }

    public enum Action: Equatable, Sendable {
        /// Envoyer `coherence { enabled: true, … }` (première fois ou battement).
        case sendEnable
        /// Le mode est établi : montrer les fenêtres.
        case activated
        /// Arrêter le mode (restaurer côté Mac ; l'agent restaure seul à la fin du bail ou à
        /// `coherence off`). Le texte dit pourquoi.
        case abort(String)
    }

    public private(set) var phase: Phase = .off
    public private(set) var target = PixelSize(width: 0, height: 0)
    private var phaseSince: Double = 0
    private var lastSend: Double = -1000
    private var result: (ok: Bool, enabled: Bool, message: String)?
    private var stableSince: Double?
    private var retries = 0

    public init() {}

    public var isActive: Bool { phase != .off }

    public mutating func begin(target: PixelSize, now: Double) {
        self.target = target
        phase = .resizing
        phaseSince = now
        lastSend = -1000
        result = nil
        stableSince = nil
        retries = 0
    }

    /// Nouvelle taille d'écran pendant le mode : on repasse par le redimensionnement (les
    /// fenêtres restent affichées, l'agent garde son bail grâce aux battements).
    public mutating func retarget(_ newTarget: PixelSize, now: Double) {
        guard phase != .off, newTarget != target else { return }
        target = newTarget
        phase = .resizing
        phaseSince = now
        stableSince = nil
    }

    /// Réponse `CoherenceResult` de l'agent.
    public mutating func agentResult(ok: Bool, enabled: Bool, message: String) {
        result = (ok, enabled, message)
    }

    public mutating func end() {
        phase = .off
        result = nil
    }

    /// Une reprise (une seule) : on repasse par le redimensionnement, puis `coherence on` repart.
    private mutating func retry(now: Double) -> Bool {
        guard retries < Self.maxRetries else { return false }
        retries += 1
        phase = .resizing
        phaseSince = now
        stableSince = nil
        result = nil
        return true
    }

    /// `resizerBusy` : une demande de redimensionnement est encore en vol (celle de la fenêtre
    /// Écran, par exemple) ; `coherence on` attend qu'elle soit terminée.
    public mutating func poll(
        now: Double, frame: PixelSize, agentConnected: Bool, resizerBusy: Bool = false
    ) -> Action? {
        guard phase != .off else { return nil }
        guard agentConnected else { return .abort("l'agent Windows est déconnecté") }
        if frame == target {
            if stableSince == nil { stableSince = now }
        } else {
            stableSince = nil
        }
        if let r = result {
            result = nil
            if !r.ok { return .abort(r.message.isEmpty ? "l'agent a refusé la Cohérence" : r.message) }
            if !r.enabled, phase == .on || phase == .enabling {
                return .abort(
                    r.message.isEmpty
                        ? "l'agent a quitté la Cohérence" : "l'agent a quitté la Cohérence (\(r.message))")
            }
            if r.enabled, phase == .enabling {
                phase = .on
                phaseSince = now
                return .activated
            }
        }
        switch phase {
        case .off:
            return nil
        case .resizing:
            if frame == target, !resizerBusy, let since = stableSince,
                now - since >= Self.stableDelay
            {
                phase = .enabling
                phaseSince = now
                lastSend = now
                return .sendEnable
            }
            if now - phaseSince >= Self.resizeTimeout {
                return .abort(
                    "Windows n'a pas pris la résolution \(target) (en vigueur : \(frame))")
            }
            return nil
        case .enabling:
            if frame != target {
                // Windows a changé de résolution entre-temps (redimensionnement tardif).
                if retry(now: now) { return nil }
                return .abort("la résolution de Windows a changé (\(frame))")
            }
            if now - phaseSince >= Self.enableTimeout {
                return .abort("l'agent Windows n'a pas répondu")
            }
            if now - lastSend >= Self.heartbeat {
                lastSend = now
                return .sendEnable
            }
            return nil
        case .on:
            if frame != target {
                // Résolution changée de l'extérieur (Windows, ou un autre client).
                if now - phaseSince >= 3 {
                    if retry(now: now) { return nil }
                    return .abort("la résolution de Windows a changé (\(frame))")
                }
                return nil
            }
            phaseSince = now
            if now - lastSend >= Self.heartbeat {
                lastSend = now
                return .sendEnable
            }
            return nil
        }
    }
}

/// Raccourcis qui restent au Mac en Cohérence : ⌘Q, ⌘H, ⌘Espace, ⌘Tab, ⌘`, ⌃⌘C (entrer/sortir
/// du mode), ⌃⌘F (plein écran). Tout le reste, ⌘ compris, part vers Windows.
public enum CoherenceShortcuts {
    public static func reservedByMac(keyCode: UInt16, flags: ModifierSet) -> Bool {
        guard flags.contains(.command) else { return false }
        switch keyCode {
        case 0x0C, 0x04, 0x31, 0x30, 0x32: return true  // Q, H, Espace, Tab, `
        case 0x08, 0x03: return flags.contains(.control)  // ⌃⌘C, ⌃⌘F
        default: return false
        }
    }
}

// MARK: Souris

/// Un événement de pointeur à envoyer à Windows (RFB `PointerEvent`) : position en pixels de
/// l'écran Windows et boutons enfoncés (bit 0 gauche, 1 milieu, 2 droit).
public struct PointerStep: Equatable, Sendable {
    public var x: Int
    public var y: Int
    public var buttons: UInt8

    public init(x: Int, y: Int, buttons: UInt8) {
        self.x = x
        self.y = y
        self.buttons = buttons
    }
}

/// Déroulement des événements souris envoyés à Windows. Règles :
/// - un appui est **toujours précédé** d'un événement de position (mêmes boutons) : Windows a
///   ainsi déjà déplacé le pointeur et survolé l'élément quand le bouton descend ;
/// - le relâchement part à la position du relâchement, après un événement de position boutons
///   maintenus (fin de glisser au bon endroit) ;
/// - l'ordre est strictement déplacement → appui → relâchement ;
/// - un état incohérent (appui reçu alors que le bouton est déjà enfoncé, ou déplacement sans
///   bouton alors que l'on en croit un enfoncé : relâchement perdu parce qu'une fenêtre a été
///   fermée sous le pointeur) est corrigé par un relâchement explicite plutôt que de laisser
///   un bouton coincé dans Windows.
public struct PointerSequencer: Sendable {
    public private(set) var buttons: UInt8 = 0

    public init() {}

    public mutating func move(x: Int, y: Int, dragged: Bool) -> [PointerStep] {
        if !dragged, buttons != 0 {
            buttons = 0
            return [PointerStep(x: x, y: y, buttons: 0)]
        }
        return [PointerStep(x: x, y: y, buttons: buttons)]
    }

    public mutating func press(bit: UInt8, x: Int, y: Int) -> [PointerStep] {
        var out: [PointerStep] = []
        if buttons & bit != 0 {
            buttons &= ~bit
            out.append(PointerStep(x: x, y: y, buttons: buttons))
        }
        out.append(PointerStep(x: x, y: y, buttons: buttons))
        buttons |= bit
        out.append(PointerStep(x: x, y: y, buttons: buttons))
        return out
    }

    public mutating func release(bit: UInt8, x: Int, y: Int) -> [PointerStep] {
        guard buttons & bit != 0 else { return [PointerStep(x: x, y: y, buttons: buttons)] }
        var out = [PointerStep(x: x, y: y, buttons: buttons)]
        buttons &= ~bit
        out.append(PointerStep(x: x, y: y, buttons: buttons))
        return out
    }

    /// Relâche tout (sortie de la Cohérence, application désactivée).
    public mutating func releaseAll(x: Int, y: Int) -> [PointerStep] {
        guard buttons != 0 else { return [] }
        buttons = 0
        return [PointerStep(x: x, y: y, buttons: 0)]
    }
}

/// Écarte les listes de fenêtres de l'agent arrivées dans le désordre (les livraisons vers le
/// fil principal ne garantissent pas l'ordre) : une liste plus ancienne que la dernière
/// appliquée ne doit pas ressusciter une fenêtre disparue. L'agent numérote ses listes à partir
/// de 1 ; la numérotation repart de 1 si l'assistant redémarre (le mode s'arrête alors).
public struct WindowsSeqGate: Sendable {
    private var last: UInt64 = 0

    public init() {}

    public mutating func accept(_ seq: UInt64) -> Bool {
        guard seq > last else { return false }
        last = seq
        return true
    }
}

/// Fenêtres Mac à fermer parce que la liste complète de l'agent ne les contient plus (fenêtre
/// fantôme : info-bulle ou menu disparu côté Windows dont la fermeture aurait été perdue).
public enum CoherencePurge {
    public static func ghosts(open: some Collection<UInt64>, wanted: [WindowSpec]) -> [UInt64] {
        let ids = Set(wanted.map(\.id))
        return open.filter { !ids.contains($0) }.sorted()
    }
}
