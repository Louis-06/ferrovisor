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

    /// Cadre Mac de la fenêtre Windows `rect` élargi de ses bordures de saisie invisibles `grab`
    /// (pixels Windows) : le cadre de la NSWindow, et les marges (points) à y laisser transparentes.
    public func macFrame(for rect: WinRect, grab: PixelMargins) -> (frame: CGRect, insets: GrabInsets) {
        let visible = macFrame(for: rect)
        guard isValid, visible != .zero else { return (visible, GrabInsets()) }
        let insets = GrabInsets(
            left: CGFloat(grab.left) / scaleX, top: CGFloat(grab.top) / scaleY,
            right: CGFloat(grab.right) / scaleX, bottom: CGFloat(grab.bottom) / scaleY)
        return (insets.expanding(visible), insets)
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
    /// Marges (points) de `frame` qui prolongent la fenêtre visible : bordures de redimensionnement
    /// invisibles de Windows. Transparentes à l'affichage, elles reçoivent la souris.
    public var insets: GrabInsets

    public init(
        id: UInt64, title: String, frame: CGRect, level: WindowLevelKind, z: Int, kind: WinKind,
        foreground: Bool, insets: GrabInsets = GrabInsets()
    ) {
        self.insets = insets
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
                let placed = layout.macFrame(
                    for: WinRect(
                        x: Int(w.rect.x), y: Int(w.rect.y), width: Int(w.rect.width),
                        height: Int(w.rect.height)),
                    grab: GrabPolicy.margins(for: w))
                return WindowSpec(
                    id: w.id, title: w.title, frame: placed.frame,
                    level: level(kind: w.kind, topmost: w.topmost), z: Int(w.z), kind: w.kind,
                    foreground: w.foreground, insets: placed.insets)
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
                if previous.frame != spec.frame || previous.insets != spec.insets
                    || previous.title != spec.title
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
    public static let resizeTimeout: Double = 20
    /// Instants (depuis le début de l'étape de redimensionnement) où l'écran de l'invité est
    /// réveillé et la demande de résolution refaite : Windows éteint l'écran après quelques minutes
    /// d'inactivité et n'y applique alors pas les changements de résolution. Le premier réveil est
    /// fait par l'appelant à l'entrée (avant toute demande), `begin` le compte.
    public static let wakeDelays: [Double] = [0, 3.5, 7, 10.5]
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
        /// Réveiller l'écran de l'invité (appui-relâchement de Maj) puis refaire la demande de
        /// résolution si elle avait été refusée.
        case wake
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
    private var wakesDone = 0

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
        // L'appelant réveille l'écran à l'entrée, avant toute demande de résolution.
        wakesDone = 1
    }

    /// Nouvelle taille d'écran pendant le mode : on repasse par le redimensionnement (les
    /// fenêtres restent affichées, l'agent garde son bail grâce aux battements).
    public mutating func retarget(_ newTarget: PixelSize, now: Double) {
        guard phase != .off, newTarget != target else { return }
        target = newTarget
        phase = .resizing
        phaseSince = now
        stableSince = nil
        wakesDone = 0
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
        wakesDone = 0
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
            // Écran de l'invité en veille : le réveiller (puis redemander la résolution) tant que
            // la taille n'est pas prise, avant d'abandonner.
            if frame != target, wakesDone < Self.wakeDelays.count,
                now - phaseSince >= Self.wakeDelays[wakesDone]
            {
                wakesDone += 1
                return .wake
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
    /// Variante par caractère : sur un clavier AZERTY, la touche « A » a le code de la position Q
    /// (0x0C) : ⌘A ne doit pas être pris pour ⌘Q, ni ⌘Q (code 0x00) pour ⌘A. Les touches sans lettre
    /// (Espace, Tab, accent grave) gardent leur code.
    public static func reservedByMac(keyCode: UInt16, characters: String?, flags: ModifierSet) -> Bool {
        guard flags.contains(.command) else { return false }
        if let characters, characters.count == 1, let c = characters.lowercased().first,
            c.isASCII, c.isLetter
        {
            switch c {
            case "q", "h": return true
            case "c", "f": return flags.contains(.control)
            default: return false
            }
        }
        // Espace, Tab, accent grave ou pas de lettre latine : positions ANSI, comme macOS.
        return reservedByMac(keyCode: keyCode, flags: flags)
    }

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

/// Suivi d'un glisser (bouton enfoncé) : tant qu'un bouton est tenu, la suite des événements
/// (mouvements, relâchement) est relayée à l'invité **où que soit le pointeur** (autre fenêtre
/// Cohérence, bureau ou fenêtre du Mac), par des moniteurs d'événements installés pour la durée du
/// glisser. Quand le pointeur est dans la fenêtre d'appui, AppKit livre aussi l'événement à la
/// vue : `accept` écarte ce doublon (même horodatage, même nature).
/// Boutons : bits 1 gauche, 2 milieu, 4 droit (comme `PointerSequencer`).
public struct DragRelay: Equatable, Sendable {
    public private(set) var held: UInt8 = 0
    private var last: (stamp: Double, bit: UInt8, up: Bool)?

    public init() {}

    /// Un glisser est en cours : les moniteurs doivent être installés.
    public var isActive: Bool { held != 0 }

    /// Appui dans une fenêtre Cohérence.
    public mutating func press(bit: UInt8) { held |= bit }

    /// Mouvement bouton(s) maintenu(s) : faux si déjà relayé, ou si aucun glisser n'est suivi.
    public mutating func acceptDrag(stamp: Double) -> Bool {
        guard held != 0 else { return true }  // glisser non suivi (état déjà corrigé ailleurs)
        return fresh(stamp: stamp, bit: 0, up: false)
    }

    /// Relâchement : faux si déjà relayé. Le bouton cesse d'être suivi.
    public mutating func acceptRelease(bit: UInt8, stamp: Double) -> Bool {
        guard fresh(stamp: stamp, bit: bit, up: true) else { return false }
        held &= ~bit
        return true
    }

    /// Garde-fou : boutons suivis mais plus enfoncés d'après le système (relâchement manqué).
    /// Retourne ces boutons et cesse de les suivre ; l'appelant envoie un relâchement.
    public mutating func lost(pressed: UInt8) -> UInt8 {
        let gone = held & ~pressed
        held &= pressed
        return gone
    }

    public mutating func reset() {
        held = 0
        last = nil
    }

    private mutating func fresh(stamp: Double, bit: UInt8, up: Bool) -> Bool {
        if let l = last, l.stamp == stamp, l.bit == bit, l.up == up { return false }
        last = (stamp, bit, up)
        return true
    }

    public static func == (a: DragRelay, b: DragRelay) -> Bool { a.held == b.held }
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

// MARK: Bordures de redimensionnement invisibles

/// Marges (points, y vers le haut : `top` est en haut de la fenêtre côté Mac) d'une NSWindow de
/// Cohérence qui dépassent de la fenêtre Windows visible : ses bordures de redimensionnement
/// invisibles (`GetWindowRect` − cadre DWM). Transparentes à l'affichage, elles reçoivent la
/// souris pour que l'utilisateur puisse saisir un bord comme sous Windows.
public struct GrabInsets: Equatable, Sendable {
    public var left: CGFloat
    public var top: CGFloat
    public var right: CGFloat
    public var bottom: CGFloat

    public init(left: CGFloat = 0, top: CGFloat = 0, right: CGFloat = 0, bottom: CGFloat = 0) {
        self.left = left
        self.top = top
        self.right = right
        self.bottom = bottom
    }

    public var isZero: Bool { left == 0 && top == 0 && right == 0 && bottom == 0 }

    /// `visible` (fenêtre visible) élargi de ces marges.
    public func expanding(_ visible: CGRect) -> CGRect {
        CGRect(
            x: visible.minX - left, y: visible.minY - bottom,
            width: visible.width + left + right, height: visible.height + top + bottom)
    }

    /// Fenêtre visible dans une vue de cadre `bounds` (le cadre élargi).
    public func visible(in bounds: CGRect) -> CGRect {
        CGRect(
            x: bounds.minX + left, y: bounds.minY + bottom,
            width: max(0, bounds.width - left - right), height: max(0, bounds.height - top - bottom))
    }
}

public enum GrabPolicy {
    /// Bordure maximale acceptée (pixels) : au-delà, la mesure de l'agent est jugée aberrante.
    public static let maxPixels: UInt32 = 48

    /// Marges de saisie à donner à la NSWindow de `w` : seulement une fenêtre ordinaire ou une
    /// boîte de dialogue (l'agent n'en annonce que pour les fenêtres redimensionnables et non
    /// maximisées ; on ne se fie pas à lui pour le reste), plafonnées.
    public static func margins(for w: WinInfo) -> PixelMargins {
        guard w.kind == .normal || w.kind == .dialog, !w.minimized else {
            return PixelMargins(left: 0, top: 0, right: 0, bottom: 0)
        }
        return PixelMargins(
            left: min(w.grab.left, maxPixels), top: min(w.grab.top, maxPixels),
            right: min(w.grab.right, maxPixels), bottom: min(w.grab.bottom, maxPixels))
    }
}

/// Forme du pointeur sur une poignée de redimensionnement.
public enum ResizeCursorKind: Equatable, Sendable {
    /// Bords gauche et droit.
    case horizontal
    /// Bords haut et bas.
    case vertical
    /// Coins haut-gauche et bas-droit (↖↘).
    case diagonalNWSE
    /// Coins haut-droit et bas-gauche (↗↙).
    case diagonalNESW
}

public enum GrabGeometry {
    /// Zones de pointeur de redimensionnement d'une vue de cadre `bounds` (y vers le haut) dont les
    /// marges transparentes sont `insets` : les marges plus `inside` points à l'intérieur de la
    /// fenêtre visible, coins d'au moins `corner` points. Sans marge : aucune (fenêtre non
    /// redimensionnable ou maximisée). Les zones ne se recouvrent pas.
    public static func cursorRects(
        bounds: CGRect, insets: GrabInsets, inside: CGFloat = 3, corner: CGFloat = 12
    ) -> [(rect: CGRect, kind: ResizeCursorKind)] {
        guard !insets.isZero else { return [] }
        let l = insets.left + inside
        let r = insets.right + inside
        let t = insets.top + inside
        let b = insets.bottom + inside
        let cl = max(l, corner)
        let cr = max(r, corner)
        let ct = max(t, corner)
        let cb = max(b, corner)
        let x0 = bounds.minX, x1 = bounds.maxX, y0 = bounds.minY, y1 = bounds.maxY
        var out: [(CGRect, ResizeCursorKind)] = []
        func add(_ rect: CGRect, _ kind: ResizeCursorKind) {
            if rect.width > 0, rect.height > 0 { out.append((rect, kind)) }
        }
        add(CGRect(x: x0, y: y1 - ct, width: cl, height: ct), .diagonalNWSE)
        add(CGRect(x: x1 - cr, y: y1 - ct, width: cr, height: ct), .diagonalNESW)
        add(CGRect(x: x0, y: y0, width: cl, height: cb), .diagonalNESW)
        add(CGRect(x: x1 - cr, y: y0, width: cr, height: cb), .diagonalNWSE)
        add(CGRect(x: x0 + cl, y: y1 - t, width: x1 - x0 - cl - cr, height: t), .vertical)
        add(CGRect(x: x0 + cl, y: y0, width: x1 - x0 - cl - cr, height: b), .vertical)
        add(CGRect(x: x0, y: y0 + cb, width: l, height: y1 - y0 - ct - cb), .horizontal)
        add(CGRect(x: x1 - r, y: y0 + cb, width: r, height: y1 - y0 - ct - cb), .horizontal)
        return out
    }

    /// Forme du pointeur au point `p` de la vue (`nil` : pas une poignée).
    public static func cursorKind(
        at p: CGPoint, bounds: CGRect, insets: GrabInsets
    ) -> ResizeCursorKind? {
        cursorRects(bounds: bounds, insets: insets).first { $0.rect.contains(p) }?.kind
    }
}

// MARK: Réveil de l'écran de l'invité

/// Limite la fréquence des réveils de l'écran de l'invité déclenchés par l'interface (ouverture
/// de la fenêtre Écran, survol).
public struct WakeThrottle: Sendable {
    private var last: Double?

    public init() {}

    /// `true` si un réveil peut partir maintenant (et l'enregistre).
    public mutating func allow(now: Double, minInterval: Double) -> Bool {
        if let last, now - last < minInterval { return false }
        last = now
        return true
    }
}

// MARK: Fenêtres de l'app masquées pendant la Cohérence

/// Mémoire des fenêtres de l'app (Écran, liste des VM…) rendues transparentes pendant la
/// Cohérence. Toute sortie du mode (normale, abandon, erreur, déconnexion, VM arrêtée) doit les
/// rendre toutes : `restore` est idempotent, ne rend jamais une fenêtre transparente (une valeur
/// mémorisée quasi nulle vient d'une fenêtre déjà masquée) et `hide` n'écrase jamais l'état
/// mémorisé d'une fenêtre déjà masquée.
public struct AppWindowHider<ID: Hashable>: Sendable where ID: Sendable {
    public struct Saved: Equatable, Sendable {
        public var id: ID
        public var alpha: Double
        public var ignoresMouse: Bool
    }

    private var saved: [Saved] = []

    public init() {}

    public var isHiding: Bool { !saved.isEmpty }

    /// Mémorise les fenêtres données (`id`, opacité, insensible à la souris) ; renvoie celles à
    /// masquer (pas déjà masquées).
    public mutating func hide(_ windows: [(id: ID, alpha: Double, ignoresMouse: Bool)]) -> [ID] {
        var out: [ID] = []
        for w in windows where !saved.contains(where: { $0.id == w.id }) {
            saved.append(Saved(id: w.id, alpha: w.alpha, ignoresMouse: w.ignoresMouse))
            out.append(w.id)
        }
        return out
    }

    /// État à rendre à chaque fenêtre masquée ; vide la mémoire.
    public mutating func restore() -> [Saved] {
        defer { saved = [] }
        return saved.map {
            let wasHidden = $0.alpha < 0.5
            return Saved(
                id: $0.id, alpha: wasHidden ? 1 : $0.alpha,
                ignoresMouse: wasHidden ? false : $0.ignoresMouse)
        }
    }
}
