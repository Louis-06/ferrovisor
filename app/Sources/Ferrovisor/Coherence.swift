import AppKit
import FerrovisorKit
import IOSurface
import Observation
import ProxyKit
import QuartzCore

// Mode Cohérence (phase 6a) : chaque fenêtre de premier niveau de Windows devient une NSWindow
// sans bordure du bureau du Mac. Le bureau de Windows a exactement la taille de l'écran
// principal en pixels ; chaque NSWindow montre la part du framebuffer qui lui revient (la même
// image, décalée), sans copie par fenêtre. La logique pure (coordonnées, différences de listes,
// déroulement de l'entrée) est dans `FerrovisorKit/CoherenceLogic.swift`.

// MARK: Miroir du framebuffer

/// Copie le framebuffer de la VM dans deux IOSurface alternées (double tampon, comme la vue
/// Écran) et les remet à ses abonnés. Pendant la Cohérence, c'est l'unique lecteur du framebuffer.
@MainActor
final class FrameMirror: NSObject {
    private let display: VMDisplay
    private var surfaces: [IOSurface] = []
    private var backIndex = 0
    private var previousDirty = (x: 0, y: 0, w: 0, h: 0)
    private var lastGeneration = UInt64.max
    private var link: CADisplayLink?
    private(set) var current: IOSurface?
    var onSurface: ((IOSurface) -> Void)?

    init(display: VMDisplay) {
        self.display = display
    }

    func start(screen: NSScreen) {
        display.readerSuspended = true
        let l = screen.displayLink(target: self, selector: #selector(tick(_:)))
        l.preferredFrameRateRange = CAFrameRateRange(minimum: 30, maximum: 60, preferred: 60)
        l.add(to: .main, forMode: .common)
        link = l
    }

    func stop() {
        link?.invalidate()
        link = nil
        display.resumeReader()
    }

    @objc private func tick(_ link: CADisplayLink) {
        var published: IOSurface?
        _ = display.withFrame { f -> Void in
            guard f.width > 0, f.height > 0 else { return }
            let resized = surfaces.count != 2 || current == nil
                || surfaces[0].width != f.width || surfaces[0].height != f.height
            guard resized || f.generation != lastGeneration else { return }
            let full = (x: 0, y: 0, w: f.width, h: f.height)
            if resized {
                surfaces = [0, 1].compactMap { _ in Self.makeSurface(width: f.width, height: f.height) }
                guard surfaces.count == 2 else { return }
                previousDirty = full
            }
            lastGeneration = f.generation
            let surface = surfaces[backIndex]
            backIndex = 1 - backIndex
            let cur = resized ? full : (x: f.dirtyX, y: f.dirtyY, w: f.dirtyWidth, h: f.dirtyHeight)
            let (x, y, w, h) = Self.union(cur, previousDirty)
            previousDirty = cur
            guard w > 0, h > 0 else { return }
            surface.lock(options: [], seed: nil)
            let dst = surface.baseAddress
            let dstStride = surface.bytesPerRow
            for row in y..<min(y + h, f.height) {
                memcpy(
                    dst + row * dstStride + x * 4, f.pixels + row * f.stride + x * 4,
                    min(w, f.width - x) * 4)
            }
            surface.unlock(options: [], seed: nil)
            published = surface
        }
        if let s = published {
            current = s
            onSurface?(s)
        }
    }

    private static func union(
        _ a: (x: Int, y: Int, w: Int, h: Int), _ b: (x: Int, y: Int, w: Int, h: Int)
    ) -> (Int, Int, Int, Int) {
        if a.w <= 0 || a.h <= 0 { return (b.x, b.y, b.w, b.h) }
        if b.w <= 0 || b.h <= 0 { return (a.x, a.y, a.w, a.h) }
        let x0 = min(a.x, b.x)
        let y0 = min(a.y, b.y)
        let x1 = max(a.x + a.w, b.x + b.w)
        let y1 = max(a.y + a.h, b.y + b.h)
        return (x0, y0, x1 - x0, y1 - y0)
    }

    private static func makeSurface(width: Int, height: Int) -> IOSurface? {
        IOSurface(properties: [
            .width: width, .height: height, .bytesPerElement: 4,
            .pixelFormat: UInt32(0x4247_5241),  // 'BGRA'
        ])
    }
}

// MARK: Fenêtres

/// Fenêtre Windows ordinaire : sans bordure, peut prendre le clavier.
final class CoherenceWindow: NSWindow {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }
    /// Windows place ses fenêtres où il veut (même sous la barre des menus) : ne pas les déplacer.
    override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect { frameRect }
}

/// Menus et info-bulles : au-dessus de tout, sans jamais prendre le clavier ni activer l'app.
final class CoherencePanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
    override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect { frameRect }
}

/// Contenu d'une fenêtre de la Cohérence : le framebuffer entier, posé au même endroit que sur
/// l'écran (décalé de la position de la fenêtre) et rogné par la fenêtre. Transmet la souris, le
/// clavier et les dépôts de fichiers au contrôleur.
@MainActor
final class CoherenceView: NSView {
    private unowned let controller: CoherenceController
    /// Partie visible de la fenêtre Windows : rogne le framebuffer et laisse transparentes les
    /// marges de saisie (bordures de redimensionnement invisibles de Windows).
    private let clipLayer = CALayer()
    private let fbLayer = CALayer()
    private var geometry: (layout: CoherenceLayout, windowFrame: CGRect, insets: GrabInsetsInfo)?

    init(controller: CoherenceController) {
        self.controller = controller
        super.init(frame: .zero)
        wantsLayer = true
        layer?.masksToBounds = true
        layer?.backgroundColor = NSColor.black.cgColor
        clipLayer.masksToBounds = true
        clipLayer.backgroundColor = NSColor.black.cgColor
        layer?.addSublayer(clipLayer)
        fbLayer.contentsGravity = .resize
        fbLayer.magnificationFilter = .nearest
        fbLayer.minificationFilter = .nearest
        fbLayer.anchorPoint = .zero
        clipLayer.addSublayer(fbLayer)
        registerForDraggedTypes(
            [.fileURL] + NSFilePromiseReceiver.readableDraggedTypes.map { .init($0) })
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("init(coder:) non supporté") }

    func setSurface(_ surface: IOSurface) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        fbLayer.contents = surface
        CATransaction.commit()
    }

    /// Place le framebuffer pour que le pixel (0, 0) de Windows tombe sur le coin de l'écran.
    func setGeometry(layout: CoherenceLayout, windowFrame: CGRect, insets: GrabInsetsInfo) {
        let changed = geometry?.insets != insets
        geometry = (layout, windowFrame, insets)
        applyGeometry()
        if changed { window?.invalidateCursorRects(for: self) }
    }

    private func applyGeometry() {
        guard let g = geometry else { return }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        let origin = g.layout.framebufferOrigin(inWindow: g.windowFrame)
        let inner = g.insets.visible(in: bounds)
        // Marges de saisie : presque transparentes (un pixel tout à fait transparent laisserait
        // passer la souris au bureau du Mac), sans rien dessiner de visible.
        layer?.backgroundColor =
            g.insets.isZero ? NSColor.black.cgColor : NSColor.black.withAlphaComponent(0.02).cgColor
        clipLayer.frame = inner
        fbLayer.frame = CGRect(
            origin: CGPoint(x: origin.x - inner.minX, y: origin.y - inner.minY),
            size: g.layout.framebufferPoints)
        fbLayer.contentsScale = window?.backingScaleFactor ?? 2
        CATransaction.commit()
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        applyGeometry()
    }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        applyGeometry()
    }

    // MARK: Focus

    override var acceptsFirstResponder: Bool { true }
    override var mouseDownCanMoveWindow: Bool { false }
    /// Le premier clic sur une fenêtre inactive est transmis à Windows (pas seulement activant).
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func becomeFirstResponder() -> Bool {
        controller.keyboard?.focusGained()
        return true
    }

    override func resetCursorRects() {
        // Le pointeur de Windows est rendu invisible par l'agent (sinon il serait dessiné dans
        // l'image, décalé de celui du Mac) : on montre la flèche du Mac.
        let insets = geometry?.insets ?? .zero
        let zones = grabCursorZones(bounds: MacRect(bounds), insets: insets)
        guard !zones.isEmpty else {
            addCursorRect(bounds, cursor: .arrow)
            return
        }
        // Poignées de redimensionnement autour, flèche à l'intérieur (zones sans recouvrement).
        for z in zones { addCursorRect(z.rect.cg, cursor: z.kind.cursor) }
        let band = (
            l: insets.left + 3, r: insets.right + 3, t: insets.top + 3, b: insets.bottom + 3
        )
        addCursorRect(
            CGRect(
                x: bounds.minX + band.l, y: bounds.minY + band.b,
                width: max(0, bounds.width - band.l - band.r),
                height: max(0, bounds.height - band.t - band.b)),
            cursor: .arrow)
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        for a in trackingAreas { removeTrackingArea(a) }
        addTrackingArea(
            NSTrackingArea(
                rect: .zero,
                options: [.mouseMoved, .mouseEnteredAndExited, .activeAlways, .inVisibleRect],
                owner: self, userInfo: nil))
    }

    // MARK: Souris

    override func mouseDown(with event: NSEvent) { controller.mouse(event, bit: 1, down: true) }
    override func mouseUp(with event: NSEvent) { controller.mouse(event, bit: 1, down: false) }
    override func rightMouseDown(with event: NSEvent) { controller.mouse(event, bit: 4, down: true) }
    override func rightMouseUp(with event: NSEvent) { controller.mouse(event, bit: 4, down: false) }
    override func otherMouseDown(with event: NSEvent) { controller.mouse(event, bit: 2, down: true) }
    override func otherMouseUp(with event: NSEvent) { controller.mouse(event, bit: 2, down: false) }
    override func mouseMoved(with event: NSEvent) { controller.mouse(event, bit: nil, down: false) }
    override func mouseDragged(with event: NSEvent) {
        controller.mouse(event, bit: nil, down: false, dragged: true)
    }
    override func rightMouseDragged(with event: NSEvent) {
        controller.mouse(event, bit: nil, down: false, dragged: true)
    }
    override func otherMouseDragged(with event: NSEvent) {
        controller.mouse(event, bit: nil, down: false, dragged: true)
    }
    override func mouseEntered(with event: NSEvent) { controller.mouse(event, bit: nil, down: false) }
    override func mouseExited(with event: NSEvent) { controller.mouse(event, bit: nil, down: false) }
    override func scrollWheel(with event: NSEvent) { controller.scroll(event) }

    // MARK: Clavier

    override func keyDown(with event: NSEvent) { controller.keyboard?.keyDown(event) }
    override func keyUp(with event: NSEvent) { controller.keyboard?.keyUp(event) }
    override func flagsChanged(with event: NSEvent) { _ = controller.keyboard?.flagsChanged(event) }

    /// Tout va à Windows, sauf les raccourcis réservés au Mac (⌘Q, ⌘Tab, ⌘Espace, ⌃⌘C…).
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard event.type == .keyDown else { return false }
        let flags = KeyboardForwarder.modifierSet(event.modifierFlags)
        if shortcutReservedByMac(
            keyCode: event.keyCode, characters: event.charactersIgnoringModifiers,
            command: flags.contains(.command), control: flags.contains(.control))
        {
            return false
        }
        return controller.keyboard?.performKeyEquivalent(event) ?? false
    }

    // MARK: Dépôt de fichiers (Mac → Windows)

    private func urls(_ info: NSDraggingInfo) -> [URL] {
        let options: [NSPasteboard.ReadingOptionKey: Any] = [.urlReadingFileURLsOnly: true]
        return info.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: options)
            as? [URL] ?? []
    }

    override func draggingEntered(_ sender: any NSDraggingInfo) -> NSDragOperation {
        if sender.draggingSource is CoherenceView { return controller.dragOutReturned() ? .copy : [] }
        return controller.dropEntered(urls: urls(sender)) ? .copy : []
    }

    override func draggingUpdated(_ sender: any NSDraggingInfo) -> NSDragOperation {
        if sender.draggingSource is CoherenceView { return controller.dragOutReturned() ? .copy : [] }
        return controller.dropMoved() ? .copy : []
    }

    override func draggingExited(_ sender: (any NSDraggingInfo)?) {
        if sender?.draggingSource is CoherenceView { return controller.dragOutLeftAgain() }
        controller.dropExited()
    }

    override func prepareForDragOperation(_ sender: any NSDraggingInfo) -> Bool {
        if sender.draggingSource is CoherenceView { return controller.dragOutReturned() }
        return controller.dropMoved()
    }

    override func performDragOperation(_ sender: any NSDraggingInfo) -> Bool {
        if sender.draggingSource is CoherenceView { return controller.dragOutReturned() }
        return controller.dropPerform(urls: urls(sender))
    }
}

// MARK: Glisser Windows → Mac

extension CoherenceView: NSDraggingSource {
    func draggingSession(
        _ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext
    ) -> NSDragOperation { .copy }

    func draggingSession(
        _ session: NSDraggingSession, endedAt screenPoint: NSPoint, operation: NSDragOperation
    ) { controller.dragOutEnded(dropped: !operation.isEmpty) }
}

extension ResizeCursorKind {
    /// Pointeur Mac de la poignée (curseurs de cadre de fenêtre de macOS 15).
    var cursor: NSCursor {
        switch self {
        case .horizontal: return .resizeLeftRight
        case .vertical: return .resizeUpDown
        case .diagonalNwse: return .frameResize(position: .topLeft, directions: .all)
        case .diagonalNesw: return .frameResize(position: .topRight, directions: .all)
        }
    }
}

/// Élément de menu à fermeture (menu du Dock).
final class ClosureMenuItem: NSMenuItem {
    private let handler: () -> Void

    init(title: String, handler: @escaping () -> Void) {
        self.handler = handler
        super.init(title: title, action: #selector(fire), keyEquivalent: "")
        target = self
    }

    @available(*, unavailable)
    required init(coder: NSCoder) { fatalError("init(coder:) non supporté") }

    @objc private func fire() { handler() }
}

// MARK: Contrôleur

@MainActor @Observable
final class CoherenceController {
    /// VM en Cohérence (ou en cours d'entrée).
    private(set) var activeVM: String?
    /// Message d'état affiché par le menu pendant l'entrée.
    private(set) var progress: String?

    @ObservationIgnored weak var model: AppModel?
    @ObservationIgnored private(set) var keyboard: KeyboardForwarder?

    @ObservationIgnored private var flow = CoherenceFlow()
    @ObservationIgnored private var layout = CoherenceLayout(
        screenFrame: .zero, framebuffer: PixelSize(width: 0, height: 0))
    @ObservationIgnored private var display: VMDisplay?
    @ObservationIgnored private var agent: AgentModel?
    @ObservationIgnored private var displayModel: DisplayModel?
    @ObservationIgnored private var mirror: FrameMirror?
    @ObservationIgnored private var task: Task<Void, Never>?
    @ObservationIgnored private var savedSize: PixelSize?
    @ObservationIgnored private var activated = false
    @ObservationIgnored private var windows: [UInt64: NSWindow] = [:]
    @ObservationIgnored private var specs: [WindowSpecInfo] = []
    @ObservationIgnored private var latest: [WinInfo] = []
    @ObservationIgnored private var icons: [UInt64: NSImage] = [:]
    /// Relais du Dock : une icône par application Windows (phase 6b).
    @ObservationIgnored private var proxies: CoherenceProxies?
    @ObservationIgnored private let hider = AppWindowHider()
    @ObservationIgnored private var hiddenWindows: [UInt64: NSWindow] = [:]
    @ObservationIgnored private var observers: [NSObjectProtocol] = []
    @ObservationIgnored private var keyObservers: [UInt64: NSObjectProtocol] = [:]
    @ObservationIgnored private var suppressedActivation: UInt64?
    @ObservationIgnored private var lastForeground: UInt64?
    /// Activation d'une fenêtre restaurée dont la NSWindow n'existe pas encore (voir `ActivationGate`).
    @ObservationIgnored private var gate = ActivationGate()
    @ObservationIgnored private var pointer = PointerSequencer()
    @ObservationIgnored private var drag = DragRelay()
    @ObservationIgnored private var dragMonitors: [Any] = []
    @ObservationIgnored private var dragGuard: Timer?
    @ObservationIgnored private var windowsSeq = WindowsSeqGate()
    @ObservationIgnored private var lastListRequest = 0.0
    @ObservationIgnored private var lastPointer = (x: Int32(0), y: Int32(0))
    @ObservationIgnored private var scrollAccumulator = (x: 0.0, y: 0.0)
    @ObservationIgnored private var dropAllowed = false
    /// Glisser Windows → Mac : détection, vue de l'appui (source de la session du Mac) et cadre de sa
    /// fenêtre à l'appui, sonde posée dans Windows.
    @ObservationIgnored private var dragOut = DragOutState()
    @ObservationIgnored private weak var dragOutView: CoherenceView?
    @ObservationIgnored private var dragOutFrame = CGRect.zero
    @ObservationIgnored private var dragOutSeq: UInt64 = 0
    @ObservationIgnored private var dragOutProbe = WinPoint(x: 0, y: 0)
    /// Session du Mac en cours : elle a pris la souris, Windows garde le bouton enfoncé.
    @ObservationIgnored private var dragOutPromises: DragPromiseDelegate?
    /// Le pointeur est revenu sur une fenêtre Windows pendant la session.
    @ObservationIgnored private var dragOutInside = false
    /// Relâchement du bouton de Windows en cours après la session (jeton : voir `dragOutRelease`).
    @ObservationIgnored private var dragOutReleasing: Int?
    @ObservationIgnored private var dragOutToken = 0

    private func now() -> Double { ProcessInfo.processInfo.systemUptime }

    var isActive: Bool { activeVM != nil }

    /// Pourquoi la Cohérence est impossible pour cette VM (`nil` : possible).
    func unavailableReason(for vm: String?) -> String? {
        guard let vm, let model else { return String(localized: "aucune machine virtuelle sélectionnée") }
        if let active = activeVM { return active == vm ? nil : String(localized: "la Cohérence est active sur « \(active) »") }
        guard model.vms.first(where: { $0.name == vm })?.state == .running else {
            return String(localized: "la machine virtuelle n'est pas en marche")
        }
        guard model.vms.first(where: { $0.name == vm })?.extraScreens == 0 else {
            return String(localized: "la machine virtuelle a plusieurs écrans")
        }
        guard model.agents[vm]?.isConnected == true else {
            return String(localized: "l'agent de la VM n'est pas connecté (installez les outils Ferrovisor dans la VM)")
        }
        guard case .live = model.displayModel(for: vm).phase else {
            return String(localized: "ouvrez d'abord la fenêtre Écran de la machine")
        }
        return nil
    }

    /// Entrée depuis le menu : sans VM visée on le dit au lieu de ne rien faire.
    func enterFromMenu(_ vm: String?) {
        guard let vm else {
            model?.errorMessage = String(localized: "Cohérence impossible : \(unavailableReason(for: nil) ?? String(localized: "aucune machine virtuelle")).")
            return
        }
        enter(vm)
    }

    // MARK: Entrée

    func enter(_ vm: String) {
        guard activeVM == nil, let model else { return }
        // Reste d'une entrée précédente : l'Écran doit être visible avant toute chose.
        restoreAppWindows()
        if let reason = unavailableReason(for: vm) {
            model.errorMessage = String(localized: "Cohérence impossible : \(reason).")
            return
        }
        guard let agent = model.agents[vm], let screen = NSScreen.screens.first,
            case .live(let display) = model.displayModel(for: vm).phase
        else { return }
        if NSApp.windows.contains(where: { $0.styleMask.contains(.fullScreen) }) {
            model.errorMessage = String(localized: "Cohérence impossible : quittez d'abord le plein écran.")
            return
        }
        let target = CoherenceLayout.desktopSize(
            screenFrame: screen.frame, backingScale: screen.backingScaleFactor)
        layout = CoherenceLayout(screenFrame: screen.frame, framebuffer: target)
        guard layout.isValid else { return }
        let dm = model.displayModel(for: vm)
        self.display = display
        self.agent = agent
        displayModel = dm
        savedSize = display.frameState.size
        activeVM = vm
        activated = false
        progress = String(localized: "Passage à la résolution de l'écran du Mac…")
        flow = CoherenceFlow()
        flow.begin(target: target.display, now: now())
        // Écran de Windows peut-être en veille (il n'applique alors pas la résolution) : le
        // réveiller avant toute demande ; la demande part un peu plus tard, le temps du réveil.
        display.wakeGuest(force: true)
        dm.resizer.setCoherence(
            (size: target, scalePercent: layout.displayScalePercent), notBefore: now() + 0.8)
        windowsSeq = WindowsSeqGate()
        pointer = PointerSequencer()
        drag.reset()
        stopDragRelay()
        agent.onWindowsUpdate = { [weak self] seq, list in self?.windowsUpdate(seq, list) }
        agent.onWindowIcon = { [weak self] id, png in self?.icon(id, png) }
        agent.onAppIcon = { [weak self] appId, exePath, png in
            self?.proxies?.setIcon(appId: appId, exePath: exePath, png: png)
        }
        let relays = CoherenceProxies(vm: vm)
        relays.onEvent = { [weak self] key, event in self?.proxyEvent(key, event) }
        relays.start()
        proxies = relays
        agent.onCoherenceResult = { [weak self] ok, enabled, message in
            self?.flow.agentResult(ok: ok, enabled: enabled, message: message)
        }
        observers.append(
            NotificationCenter.default.addObserver(
                forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated { self?.screenParametersChanged() }
            })
        observers.append(
            NotificationCenter.default.addObserver(
                forName: NSApplication.didResignActiveNotification, object: nil, queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated {
                    guard let self else { return }
                    self.keyboard?.releaseAll()
                    // Dépôt dans une autre app : la fin de la session relâche le bouton elle-même.
                    guard self.dragOutPromises == nil, self.dragOutReleasing == nil else { return }
                    self.send(self.pointer.releaseAll(x: self.lastPointer.x, y: self.lastPointer.y))
                    self.drag.reset()
                    self.stopDragRelay()
                }
            })
        task = Task { [weak self] in
            while !Task.isCancelled {
                self?.tick()
                try? await Task.sleep(for: .milliseconds(100))
            }
        }
    }

    /// Mesures de l'écran principal, relues à chaque battement : `visibleFrame` seul est peu sûr
    /// (barre des menus absente quand l'app n'est pas active, Dock qui apparaît).
    static func screenMetrics(_ fallback: CGRect) -> ScreenMetricsInfo {
        guard let screen = NSScreen.screens.first else {
            return ScreenMetricsInfo(frame: fallback, visibleFrame: fallback)
        }
        CFPreferencesAppSynchronize("com.apple.dock" as CFString)
        let autohide =
            (CFPreferencesCopyAppValue("autohide" as CFString, "com.apple.dock" as CFString)
                as? Bool) ?? false
        return ScreenMetricsInfo(
            frame: screen.frame, visibleFrame: screen.visibleFrame,
            safeAreaTop: screen.safeAreaInsets.top,
            menuBarHeight: NSStatusBar.system.thickness, dockAutoHide: autohide)
    }

    /// Changement de configuration : si l'écran principal garde la même géométrie (Dock, barre des
    /// menus), seule la zone de travail est renvoyée tout de suite ; sinon on quitte.
    private func screenParametersChanged() {
        guard let screen = NSScreen.screens.first, screen.frame == layout.screenFrame,
            let agent
        else {
            exit(String(localized: "la configuration des écrans a changé"))
            return
        }
        guard activated else { return }
        let area = layout.workArea(metrics: Self.screenMetrics(layout.screenFrame))
        _ = agent.setCoherence(enabled: true, workArea: area, restore: savedSize)
    }

    private func tick() {
        guard let display, let agent, activeVM != nil else { return }
        if display.isClosed {
            exit(String(localized: "la machine virtuelle s'est arrêtée"))
            return
        }
        // Tant qu'une demande de redimensionnement de la fenêtre Écran est en vol, on n'envoie pas
        // `coherence on` : sa réponse tardive écraserait la taille de la Cohérence.
        let busy = displayModel?.resizer.isBusy ?? false
        if activated {
            proxies?.pump(now: now())
            settlePending()
        }
        switch flow.poll(
            now: now(), frame: display.frameState.display, agentConnected: agent.isConnected,
            resizerBusy: busy)
        {
        case .wake:
            Self.trace("réveil de l'écran de l'invité, demande de résolution refaite")
            display.wakeGuest(force: true)
            displayModel?.resizer.retryRejected()
        case .sendEnable:
            let area = layout.workArea(metrics: Self.screenMetrics(layout.screenFrame))
            if !agent.setCoherence(enabled: true, workArea: area, restore: savedSize) {
                exit(String(localized: "l'agent de la VM est injoignable"))
            }
        case .activated:
            lastListRequest = now()
            // Après une reprise (résolution changée en cours de route) les fenêtres existent déjà.
            if !activated { activate() }
        case .abort(let reason):
            exit(reason)
        case nil:
            // Liste complète périodique : filet de sécurité contre une mise à jour perdue (une
            // fenêtre fantôme est fermée par `apply`, qui ne garde que la dernière liste).
            if activated, now() - lastListRequest >= 5 {
                lastListRequest = now()
                agent.listWindows()
            }
        }
    }

    private func activate() {
        guard let display, let screen = NSScreen.screens.first else { return }
        activated = true
        progress = nil
        keyboard = KeyboardForwarder(display: display)
        let m = FrameMirror(display: display)
        m.onSurface = { [weak self] s in
            guard let self else { return }
            for w in self.windows.values { (w.contentView as? CoherenceView)?.setSurface(s) }
        }
        mirror = m
        hideAppWindows()
        m.start(screen: screen)
        apply(latest)
    }

    /// Identifiant (adresse) d'une fenêtre de l'app pour `AppWindowHider`.
    private static func key(_ w: NSWindow) -> UInt64 { UInt64(UInt(bitPattern: ObjectIdentifier(w))) }

    /// Cache les fenêtres de l'app (Écran, liste des VM…) : transparentes et insensibles à la
    /// souris. Elles ne sont pas fermées (la fenêtre Écran garde ainsi sa session).
    private func hideAppWindows() {
        let candidates = NSApp.windows.filter {
            $0.isVisible && !($0 is CoherenceWindow) && !($0 is CoherencePanel)
        }
        let ids = hider.hide(
            windows: candidates.map {
                SavedWindowInfo(id: Self.key($0), alpha: Double($0.alphaValue), ignoresMouse: $0.ignoresMouseEvents)
            })
        for w in candidates where ids.contains(Self.key(w)) {
            hiddenWindows[Self.key(w)] = w
            w.alphaValue = 0
            w.ignoresMouseEvents = true
        }
    }

    /// Rend visibles et sensibles à la souris les fenêtres de l'app masquées (idempotent), et
    /// rend à la vue Écran la lecture du framebuffer (copie complète à la reprise).
    private func restoreAppWindows() {
        for saved in hider.restore() {
            guard let w = hiddenWindows[saved.id] else { continue }
            w.alphaValue = CGFloat(saved.alpha)
            w.ignoresMouseEvents = saved.ignoresMouse
        }
        hiddenWindows = [:]
        display?.resumeReader()
    }

    // MARK: Liste des fenêtres

    private func windowsUpdate(_ seq: UInt64, _ list: [WinInfo]) {
        // Les livraisons vers le fil principal ne sont pas ordonnées : une liste plus ancienne
        // ressusciterait une fenêtre disparue (fantôme).
        guard windowsSeq.accept(seq: seq) else {
            Self.trace("liste #\(seq) périmée ignorée")
            return
        }
        latest = list
        if activated { apply(list) }
    }

    private func icon(_ id: UInt64, _ png: Data) {
        if icons.count > 200 { icons.removeAll() }
        icons[id] = NSImage(data: png)
    }

    private func nsLevel(_ l: WindowLevel) -> NSWindow.Level {
        switch l {
        case .normal: return .normal
        case .floating: return .floating
        case .popUp: return .popUpMenu
        }
    }

    private func apply(_ list: [WinInfo]) {
        let new = coherenceSpecs(windows: list, layout: layout.info)
        let plan = coherencePlan(old: specs, new: new)
        for id in plan.removed { close(id) }
        for s in plan.created { make(s) }
        for s in plan.updated { update(s) }
        if Self.debug, !plan.orderFront.isEmpty { Self.trace("ordre \(plan.orderFront)") }
        for id in plan.orderFront { windows[id]?.orderFront(nil) }
        specs = new
        proxies?.update(groups: appGroups(windows: list), now: now())
        // Liste complète : toute NSWindow qui n'y figure pas est fermée (fantôme).
        for id in coherenceGhosts(open: Array(windows.keys), wanted: new) {
            Self.trace("fenêtre fantôme \(id) fermée")
            close(id)
        }
        // Activation en attente : on garde la fenêtre attendue pour « premier plan » et on ne rend
        // clé aucune autre fenêtre le temps qu'elle apparaisse.
        let waiting = gate.pending?.window
        lastForeground = waiting ?? new.first(where: { $0.foreground })?.id
        if let fg = plan.newForeground, waiting == nil, NSApp.isActive, let w = windows[fg],
            w.canBecomeKey
        {
            suppressedActivation = fg
            w.makeKey()
            suppressedActivation = nil
        }
        settlePending()
    }

    /// Suite d'une activation en attente : la NSWindow de la fenêtre restaurée est apparue (on met
    /// l'application devant, fenêtre clé, et on redemande le premier plan à Windows au cas où la
    /// première demande aurait précédé la restauration), ou le délai est dépassé.
    private func settlePending() {
        guard let p = gate.pending else { return }
        let resolution = gate.resolve(
            now: now(), windowReady: windows[p.window] != nil,
            windowKnown: latest.contains { $0.id == p.window })
        switch resolution {
        case .ready(let id, let key):
            Self.trace("activation en attente : fenêtre \(id) apparue, mise devant")
            guard let group = proxies?.group(for: key) else { return }
            suppressedActivation = id
            lastForeground = id
            agent?.windowActivate(id)
            raise(group, target: id)
            suppressedActivation = nil
        case .expired(let id):
            Self.trace("activation en attente de la fenêtre \(id) : délai dépassé")
            lastForeground = latest.first(where: \.foreground)?.id
        case .gone, nil:
            break
        }
    }

    private func make(_ s: WindowSpecInfo) {
        if windows[s.id] != nil { close(s.id) }
        let style: NSWindow.StyleMask = s.canBecomeKey ? [.borderless] : [.borderless, .nonactivatingPanel]
        let w: NSWindow =
            s.canBecomeKey
            ? CoherenceWindow(contentRect: s.cgFrame, styleMask: style, backing: .buffered, defer: false)
            : CoherencePanel(contentRect: s.cgFrame, styleMask: style, backing: .buffered, defer: false)
        w.isReleasedWhenClosed = false
        w.hasShadow = false
        w.isOpaque = true
        w.backgroundColor = .black
        w.animationBehavior = .none
        w.acceptsMouseMovedEvents = true
        w.collectionBehavior = [.fullScreenAuxiliary, .ignoresCycle]
        if let p = w as? NSPanel {
            p.hidesOnDeactivate = false
            p.becomesKeyOnlyIfNeeded = true
        }
        let v = CoherenceView(controller: self)
        w.contentView = v
        configure(w, v, s)
        if let surface = mirror?.current { v.setSurface(surface) }
        windows[s.id] = w
        if s.canBecomeKey {
            let id = s.id
            keyObservers[id] = NotificationCenter.default.addObserver(
                forName: NSWindow.didBecomeKeyNotification, object: w, queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated { self?.becameKey(id) }
            }
            w.makeFirstResponder(v)
        }
    }

    private func configure(_ w: NSWindow, _ v: CoherenceView, _ s: WindowSpecInfo) {
        w.title = s.title
        w.level = nsLevel(s.level)
        w.ignoresMouseEvents = s.ignoresMouse || (dragOutPromises != nil && w is CoherencePanel)
        w.setFrame(s.cgFrame, display: false)
        if w.frame != s.cgFrame {
            // AppKit a déplacé ou rogné la fenêtre (barre des menus, écran) : le contenu et la
            // souris seraient décalés. On réimpose, et on le dit en mode débogage.
            Self.trace("fenêtre \(s.id) « \(s.title) » : cadre \(w.frame) au lieu de \(s.cgFrame)")
            w.setFrame(s.cgFrame, display: false)
        }
        // Marges de saisie : fenêtre non opaque (le centre reste opaque et noir, les bords presque
        // transparents).
        w.isOpaque = s.insets.isZero
        w.backgroundColor = s.insets.isZero ? .black : .clear
        v.setGeometry(layout: layout, windowFrame: s.cgFrame, insets: s.insets)
    }

    /// `FV_DEBUG_COHERENCE=1` : journal des changements de cadre et d'ordre (stderr).
    static let debug = ProcessInfo.processInfo.environment["FV_DEBUG_COHERENCE"] == "1"
    static func trace(_ text: String) {
        guard debug else { return }
        FileHandle.standardError.write(Data("[cohérence] \(text)\n".utf8))
    }

    private func update(_ s: WindowSpecInfo) {
        Self.trace("maj \(s.id) « \(s.title) » \(s.cgFrame) z=\(s.z)")
        guard let w = windows[s.id], let v = w.contentView as? CoherenceView else { return }
        configure(w, v, s)
    }

    private func close(_ id: UInt64) {
        // Fermer la fenêtre clé : AppKit en choisit une autre ; Windows a déjà fait son choix.
        if windows[id]?.isKeyWindow == true { gate.noteProgrammaticChange(now: now()) }
        if let o = keyObservers.removeValue(forKey: id) { NotificationCenter.default.removeObserver(o) }
        windows.removeValue(forKey: id)?.close()
        icons.removeValue(forKey: id)
    }

    /// Une fenêtre prend le focus du Mac : Windows doit activer la même.
    private func becameKey(_ id: UInt64) {
        guard activated, id != suppressedActivation, id != lastForeground else { return }
        guard gate.shouldForwardKey(window: id, now: now()) else {
            Self.trace("fenêtre \(id) devenue clé sans action de l'utilisateur : pas de window_activate")
            return
        }
        lastForeground = id
        // Un clic sur la fenêtre : Windows l'active lui-même en recevant le clic. Une activation
        // explicite en parallèle (AttachThreadInput, touche Alt…) perturberait ce clic.
        if let t = NSApp.currentEvent?.type,
            t == .leftMouseDown || t == .rightMouseDown || t == .otherMouseDown
        {
            Self.trace("fenêtre \(id) activée par un clic : pas de window_activate")
            return
        }
        Self.trace("window_activate \(id) (fenêtre devenue clé)")
        agent?.windowActivate(id)
    }

    // MARK: Relais du Dock

    /// Ce que fait l'utilisateur avec l'icône d'une application Windows dans le Dock.
    private func proxyEvent(_ key: String, _ event: ProxyEvent) {
        guard activated, let group = proxies?.group(for: key) else { return }
        switch event {
        case .activate:
            bringFront(group, window: nil)
        case .window(let id):
            bringFront(group, window: id)
        case .close(let id):
            agent?.windowClose(id)
        case .quit:
            // ⌘Q sur un relais : on ferme les fenêtres de l'application Windows (pas Ferrovisor).
            for id in group.closeOrder { agent?.windowClose(id) }
        case .hello:
            break
        }
    }

    /// Amène une application Windows devant : sa fenêtre la plus récente (ou `window`) reçoit le
    /// premier plan de Windows ET le clavier du Mac, ses autres fenêtres passent devant les autres
    /// applications du Mac. Le relais a cédé l'activation à Ferrovisor ; on ne l'active jamais en
    /// retour (pas de boucle relais ↔ Ferrovisor).
    private func bringFront(_ group: AppGroupInfo, window: UInt64?) {
        var target = group.activation
        if let window, let w = group.windows.first(where: { $0.id == window }) {
            target = ActivationInfo(id: w.id, restore: w.minimized)
        }
        guard let target else { return }
        Self.trace("relais « \(group.name) » : fenêtre \(target.id)\(target.restore ? " (restaurée)" : "")")
        // `becameKey` ne doit pas renvoyer `window_activate` pour ce que l'on fait ici.
        suppressedActivation = target.id
        lastForeground = target.id
        if target.restore { agent?.windowRestore(target.id) }
        agent?.windowActivate(target.id)
        if windows[target.id] == nil {
            // Fenêtre réduite : sa NSWindow apparaîtra avec la prochaine liste de Windows. D'ici là
            // la clé ne doit pas aller à une autre application (voir `ActivationGate`).
            gate.begin(window: target.id, key: group.key, now: now())
        } else {
            gate.cancel()
        }
        raise(group, target: target.id)
        suppressedActivation = nil
    }

    /// Place les fenêtres de l'application devant les autres applications du Mac et rend clé
    /// `target` (si elle a une NSWindow). Ferrovisor est activé, jamais le relais.
    private func raise(_ group: AppGroupInfo, target: UInt64) {
        if let relay = proxies?.runningApplication(for: group.key) {
            NSRunningApplication.current.activate(from: relay, options: [])
        }
        NSApp.activate()
        // Du dessous au dessus : la fenêtre la plus récente finit devant.
        for w in group.windows.reversed() { windows[w.id]?.orderFront(nil) }
        if let w = windows[target], w.canBecomeKey { w.makeKeyAndOrderFront(nil) }
    }

    // MARK: Entrées

    /// Point de l'écran Windows (pixels) où s'est produit l'événement : sa position à lui, pas
    /// celle de la souris au moment du traitement (un clic synthétique ou une file en retard
    /// aurait sinon la position d'un événement plus récent).
    ///
    /// La position est **globale** (écran), jamais dérivée du cadre d'une NSWindow : pendant qu'on
    /// glisse une fenêtre Windows, la NSWindow qui la reflète bouge (cadre mis à jour de façon
    /// asynchrone), et une conversion locale → écran avec ce cadre mouvant ferait dériver le
    /// pointeur. Source : `CGEvent.location` (coordonnées Quartz, au moment de l'événement), à
    /// défaut `NSEvent.mouseLocation`.
    private func windowsPoint(of event: NSEvent) -> WinPoint {
        let mac: CGPoint
        if let cg = event.cgEvent, let primary = NSScreen.screens.first {
            mac = macPointFromQuartz(point: MacPoint(cg.location), primaryHeight: primary.frame.height).cg
        } else {
            mac = NSEvent.mouseLocation
        }
        return layout.windowsPoint(forMac: mac)
    }

    /// Événement souris : `bit` = bouton qui change (1 gauche, 2 milieu, 4 droit), `down` son
    /// sens ; sans `bit`, simple déplacement (`dragged` : un bouton est maintenu).
    func mouse(_ event: NSEvent, bit: UInt8?, down: Bool, dragged: Bool = false) {
        guard activated, display != nil else { return }
        // Doublon : un relais de glisser a déjà transmis cet événement (pointeur dans la fenêtre).
        if let bit, !down {
            guard drag.acceptRelease(bit: bit, stamp: event.timestamp) else { return }
        } else if bit == nil, dragged {
            guard drag.acceptDrag(stamp: event.timestamp) else { return }
        }
        guard dragOutPromises == nil else { return }
        if dragOutReleasing != nil {
            guard down else { return }
            dragOutReleaseNow()
        }
        let p = windowsPoint(of: event)
        if bit == 1 {
            if down { dragOutPressed(event) } else { dragOutCancel() }
        }
        let probe = dragged && bit == nil && dragOutShouldProbe()
        if !probe, dragged, dragOut.holdsPointer(now: now()) { return }
        let steps: [PointerStepInfo]
        let tag: String
        if let bit {
            steps = down
                ? pointer.press(bit: bit, x: p.x, y: p.y) : pointer.release(bit: bit, x: p.x, y: p.y)
            tag = down ? "appui \(bit)" : "relâchement \(bit)"
        } else {
            // Un « déplacement » peut arriver bouton tenu (événements synthétiques, tablettes) :
            // seul l'état réel des boutons du Mac dit si un relâchement a été perdu.
            let held = dragged || Self.pressedMask() & pointer.buttons() != 0
            steps = pointer.moveTo(x: p.x, y: p.y, dragged: held)
            tag = dragged ? "glisser" : "déplacement"
        }
        if Self.debug {
            let win = event.window.map { "\($0.windowNumber)" } ?? "-"
            let clicks = bit == nil ? "" : " clics=\(event.clickCount)"
            Self.trace(
                "souris \(tag) fenêtre=\(win) local=\(event.locationInWindow)\(clicks) -> windows (\(p.x), \(p.y))"
            )
        }
        send(steps)
        if probe { dragOutSendProbe(p) }
        if let bit, down {
            drag.press(bit: bit)
            startDragRelay()
        } else if !drag.isActive() {
            stopDragRelay()
        }
    }

    // MARK: Relais du glisser hors des fenêtres

    private static func pressedMask() -> UInt8 {
        let b = NSEvent.pressedMouseButtons
        return (b & 1 != 0 ? 1 : 0) | (b & 2 != 0 ? 4 : 0) | (b & 4 != 0 ? 2 : 0)
    }

    /// Pendant qu'un bouton est tenu, relaie à l'invité mouvements et relâchement même hors des
    /// fenêtres Cohérence (moniteur global : autres applications et bureau ; local : autres
    /// fenêtres de l'app). Les doublons avec la livraison normale à la vue sont écartés.
    private func startDragRelay() {
        guard dragMonitors.isEmpty else { return }
        let mask: NSEvent.EventTypeMask = [
            .leftMouseDragged, .rightMouseDragged, .otherMouseDragged,
            .leftMouseUp, .rightMouseUp, .otherMouseUp,
        ]
        let relay: (NSEvent) -> Void = { [weak self] e in
            MainActor.assumeIsolated { self?.relayDrag(e) }
        }
        if let m = NSEvent.addGlobalMonitorForEvents(matching: mask, handler: relay) {
            dragMonitors.append(m)
        }
        if let m = NSEvent.addLocalMonitorForEvents(
            matching: mask, handler: { e in relay(e); return e })
        {
            dragMonitors.append(m)
        }
        dragGuard = Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.checkDragLost() }
        }
    }

    private func stopDragRelay() {
        for m in dragMonitors { NSEvent.removeMonitor(m) }
        dragMonitors = []
        dragGuard?.invalidate()
        dragGuard = nil
    }

    private func relayDrag(_ e: NSEvent) {
        switch e.type {
        case .leftMouseDragged, .rightMouseDragged, .otherMouseDragged:
            mouse(e, bit: nil, down: false, dragged: true)
        case .leftMouseUp: mouse(e, bit: 1, down: false)
        case .rightMouseUp: mouse(e, bit: 4, down: false)
        case .otherMouseUp: mouse(e, bit: 2, down: false)
        default: break
        }
    }

    /// Relâchement manqué (moniteur retiré, bouton relevé hors de portée) : le système dit que
    /// le bouton est relevé, on le relâche chez l'invité à la position courante.
    private func checkDragLost() {
        let gone = drag.lost(pressed: Self.pressedMask())
        if gone != 0 {
            let p = layout.windowsPoint(forMac: NSEvent.mouseLocation)
            Self.trace("glisser : relâchement manqué (boutons \(gone)), relâché")
            for bit in [UInt8(1), 2, 4] where gone & bit != 0 {
                send(pointer.release(bit: bit, x: p.x, y: p.y))
            }
        }
        if !drag.isActive() { stopDragRelay() }
    }

    private func send(_ steps: [PointerStepInfo]) {
        guard let display else { return }
        for s in steps {
            lastPointer = (s.x, s.y)
            display.sendPointer(x: Int(s.x), y: Int(s.y), buttons: s.buttons)
            if Self.debug { Self.trace("  rfb pointeur (\(s.x), \(s.y)) boutons=\(s.buttons)") }
        }
    }

    func scroll(_ event: NSEvent) {
        guard activated, let display else { return }
        let step = event.hasPreciseScrollingDeltas ? 10.0 : 1.0
        scrollAccumulator.y += event.scrollingDeltaY / step
        scrollAccumulator.x += event.scrollingDeltaX / step
        let dy = Int(scrollAccumulator.y)
        let dx = Int(scrollAccumulator.x)
        guard dx != 0 || dy != 0 else { return }
        scrollAccumulator.y -= Double(dy)
        scrollAccumulator.x -= Double(dx)
        let p = windowsPoint(of: event)
        send(pointer.moveTo(x: p.x, y: p.y, dragged: pointer.buttons() != 0))
        display.sendScroll(dx: -dx, dy: dy)
    }

    func dropEntered(urls: [URL]) -> Bool {
        guard !urls.isEmpty else { return false }
        let refusal = DropFlow.refusal(
            agentConnected: agent?.isConnected ?? false, reason: agent?.dropUnavailableReason)
        dropAllowed = refusal == nil
        if let refusal { model?.errorMessage = String(localized: "Glisser-déposer indisponible : \(refusal)") }
        return dropFollow()
    }

    func dropMoved() -> Bool { dropFollow() }

    func dropExited() { dropAllowed = false }

    private func dropFollow() -> Bool {
        guard dropAllowed, let display else { return false }
        let p = layout.windowsPoint(forMac: NSEvent.mouseLocation)
        display.sendPointer(x: Int(p.x), y: Int(p.y), buttons: 0)
        return true
    }

    func dropPerform(urls: [URL]) -> Bool {
        guard dropAllowed, !urls.isEmpty, let agent else { return false }
        dropAllowed = false
        let p = layout.windowsPoint(forMac: NSEvent.mouseLocation)
        Task { [weak self] in
            let outcome = await agent.dropFiles(urls: urls, x: Int(p.x), y: Int(p.y))
            switch outcome {
            case .dropped, .arrived: break
            case .fallback, .failed: self?.model?.errorMessage = outcome.notice
            }
        }
        return true
    }

    // MARK: Glisser Windows → Mac
    //
    // Même déroulement que dans l'Écran (`VMDisplayView`) : le pointeur sort avec un bouton tenu,
    // l'agent pose sa cible sous le pointeur de Windows et répond s'il s'agit de fichiers, puis une
    // session de glisser du Mac prend le relais. Ici « dehors » est tout ce qui n'est pas une fenêtre
    // Windows : le bureau et les apps du Mac.

    private func dragOutPressed(_ event: NSEvent) {
        dragOut.mouseDown()
        dragOutView = event.window?.contentView as? CoherenceView
        dragOutFrame = event.window?.frame ?? .zero
        agent?.onDragFiles = { [weak self] seq, items, _ in self?.dragOutAnswered(seq, items) }
    }

    /// Bouton relâché (ou mode quitté) avant que la session du Mac commence.
    private func dragOutCancel() {
        if let seq = dragOut.mouseUp() { agent?.dragFinish(seq: seq, dropped: false) }
    }

    /// Le pointeur est-il sur une fenêtre Windows ? Les menus, info-bulles et l'image que Windows
    /// dessine sous le pointeur pendant un glisser ne comptent pas.
    private func pointerOverWindows() -> Bool {
        let at = NSEvent.mouseLocation
        var number = NSWindow.windowNumber(at: at, belowWindowWithWindowNumber: 0)
        for _ in 0..<windows.count {
            guard let w = windows.values.first(where: { $0.windowNumber == number }) else { return false }
            if w is CoherenceWindow { return true }
            number = NSWindow.windowNumber(at: at, belowWindowWithWindowNumber: number)
        }
        return false
    }

    private func dragOutShouldProbe() -> Bool {
        guard pointer.buttons() == 1, let window = dragOutView?.window else { return false }
        // La fenêtre a bougé depuis l'appui : c'est elle que l'on déplace ou redimensionne.
        let inside = window.frame != dragOutFrame || pointerOverWindows()
        return dragOut.mouseDraggedAt(inside: inside, now: now())
    }

    private func dragOutSendProbe(_ p: WinPoint) {
        guard let agent else { return }
        dragOutSeq = agent.nextDragSeq()
        guard agent.dragProbe(seq: dragOutSeq, x: Int(p.x), y: Int(p.y)) else { return }
        dragOut.probeSent(seq: dragOutSeq)
        dragOutProbe = p
        Self.trace("glisser vers le Mac : sonde \(dragOutSeq) en (\(p.x), \(p.y))")
    }

    private func dragOutAnswered(_ seq: UInt64, _ items: [FileEntry]) {
        Self.trace("glisser vers le Mac : réponse \(seq), \(items.count) élément(s)")
        guard dragOut.answered(seq: seq, hasFiles: !items.isEmpty) == .beginSession else { return }
        guard activated, let view = dragOutView, let window = view.window,
            let coordinator = agent?.dragCoordinator(seq: seq, items: items)
        else {
            agent?.dragFinish(seq: seq, dropped: false)
            return
        }
        // L'événement reçu peut venir d'une autre app (moniteur global) : AppKit en veut un de la
        // fenêtre source.
        let location = window.convertPoint(fromScreen: NSEvent.mouseLocation)
        guard
            let event = NSEvent.mouseEvent(
                with: .leftMouseDragged, location: location, modifierFlags: [],
                timestamp: now(), windowNumber: window.windowNumber, context: nil,
                eventNumber: 0, clickCount: 1, pressure: 1)
        else {
            agent?.dragFinish(seq: seq, dropped: false)
            return
        }
        dragOut.sessionStarted()
        // La session prend la souris : le garde-fou du relais croirait le relâchement manqué.
        drag.reset()
        stopDragRelay()
        dragOutInside = false
        let promises = DragPromiseDelegate(coordinator: coordinator)
        dragOutPromises = promises
        for case let panel as CoherencePanel in windows.values { panel.ignoresMouseEvents = true }
        view.beginDraggingSession(
            with: promises.draggingItems(at: view.convert(location, from: nil)), event: event, source: view)
    }

    /// Retour sur une fenêtre Windows pendant la session : le glisser de Windows, toujours en cours,
    /// suit de nouveau la souris, et c'est lui qui dépose (copie d'une fenêtre Windows à une autre).
    func dragOutReturned() -> Bool {
        guard dragOutPromises != nil else { return false }
        dragOutInside = true
        let p = layout.windowsPoint(forMac: NSEvent.mouseLocation)
        send(pointer.moveTo(x: p.x, y: p.y, dragged: true))
        return true
    }

    func dragOutLeftAgain() {
        guard dragOutPromises != nil else { return }
        dragOutInside = false
        send(pointer.moveTo(x: dragOutProbe.x, y: dragOutProbe.y, dragged: true))
    }

    func dragOutEnded(dropped: Bool) {
        guard let promises = dragOutPromises else { return }
        dragOutPromises = nil
        for s in specs {
            if let panel = windows[s.id] as? CoherencePanel { panel.ignoresMouseEvents = s.ignoresMouse }
        }
        let inside = dragOutInside && dropped
        Self.trace("glisser vers le Mac : fin, déposé=\(dropped) dans Windows=\(inside)")
        // Le verdict part avant le relâchement du bouton dans Windows.
        agent?.dragFinish(seq: dragOutSeq, dropped: dropped && !inside)
        promises.discardLater()
        dragOutRelease(at: inside ? WinPoint(x: lastPointer.x, y: lastPointer.y) : dragOutProbe)
    }

    /// Relâche le bouton de Windows sur `p`, un instant après y avoir ramené le pointeur ; répété un
    /// peu plus tard, un bouton resté enfoncé étant pire que superflu.
    private func dragOutRelease(at p: WinPoint) {
        dragOutToken += 1
        let token = dragOutToken
        dragOutReleasing = token
        send(pointer.moveTo(x: p.x, y: p.y, dragged: true))
        Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(120))
            guard let self, self.dragOutReleasing == token else { return }
            self.send(self.pointer.release(bit: 1, x: p.x, y: p.y))
            try? await Task.sleep(for: .milliseconds(300))
            guard self.dragOutReleasing == token else { return }
            self.send(self.pointer.moveTo(x: p.x, y: p.y, dragged: false))
            self.dragOutReleasing = nil
        }
    }

    private func dragOutReleaseNow() {
        guard dragOutReleasing != nil else { return }
        dragOutReleasing = nil
        send(pointer.release(bit: 1, x: lastPointer.x, y: lastPointer.y))
    }

    // MARK: Sortie

    /// Quitte la Cohérence : ferme les fenêtres, demande à l'agent de tout restaurer (barre des
    /// tâches, zone de travail, résolution) et rend l'app à la normale. `reason` : cause d'une
    /// sortie non voulue, affichée à l'utilisateur. Sans effet si le mode n'est pas actif.
    func exit(_ reason: String?) {
        guard activeVM != nil else { return }
        // D'abord : quoi qu'il arrive ensuite, l'Écran redevient visible et lit de nouveau.
        let name = activeVM
        let hiddenList = Array(hiddenWindows.values)
        restoreAppWindows()
        task?.cancel()
        task = nil
        for o in observers { NotificationCenter.default.removeObserver(o) }
        observers = []
        for o in keyObservers.values { NotificationCenter.default.removeObserver(o) }
        keyObservers = [:]
        keyboard?.releaseAll()
        keyboard = nil
        dragOutCancel()
        if let promises = dragOutPromises {
            dragOutPromises = nil
            agent?.dragFinish(seq: dragOutSeq, dropped: false)
            promises.discardLater()
        }
        dragOutReleasing = nil
        send(pointer.releaseAll(x: lastPointer.x, y: lastPointer.y))
        drag.reset()
        stopDragRelay()
        mirror?.stop()
        mirror = nil
        proxies?.stop()
        proxies = nil
        for w in windows.values { w.close() }
        windows = [:]
        specs = []
        latest = []
        icons = [:]
        gate = ActivationGate()
        // L'agent restaure aussi seul (bail expiré) : ce message ne fait qu'aller plus vite.
        _ = agent?.setCoherence(enabled: false, workArea: nil, restore: savedSize)
        agent?.onWindowsUpdate = nil
        agent?.onWindowIcon = nil
        agent?.onAppIcon = nil
        agent?.onCoherenceResult = nil
        agent?.onDragFiles = nil
        displayModel?.resizer.setCoherence(nil, restoreSize: savedSize)
        if let w = hiddenList.first(where: { $0.title == name }) ?? hiddenList.first {
            w.makeKeyAndOrderFront(nil)
        }
        activated = false
        progress = nil
        flow.end()
        display = nil
        agent = nil
        displayModel = nil
        activeVM = nil
        if let reason { model?.errorMessage = String(localized: "La Cohérence s'est arrêtée : \(reason).") }
    }

    // MARK: Menu du Dock

    func dockMenu() -> NSMenu? {
        guard activeVM != nil, activated else { return nil }
        let menu = NSMenu()
        for s in specs where s.kind == .normal || s.kind == .dialog {
            let id = s.id
            let item = ClosureMenuItem(title: s.title.isEmpty ? String(localized: "Sans titre") : s.title) { [weak self] in
                self?.agent?.windowActivate(id)
            }
            if let image = icons[id]?.copy() as? NSImage {
                image.size = NSSize(width: 16, height: 16)
                item.image = image
            }
            menu.addItem(item)
        }
        if !menu.items.isEmpty { menu.addItem(.separator()) }
        let isLinux = model?.vms.first { $0.name == activeVM }?.isLinux == true
        let start = isLinux ? String(localized: "Applications Linux") : String(localized: "Menu Démarrer")
        menu.addItem(ClosureMenuItem(title: start) { [weak self] in self?.agent?.startMenu() })
        menu.addItem(ClosureMenuItem(title: String(localized: "Quitter la Cohérence")) { [weak self] in self?.exit(nil) })
        return menu
    }
}

// MARK: Application

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    /// L'icône de la barre des menus reste utile sans fenêtre.
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        Self.model?.menuBar.visible != true
    }

    /// Quitter pendant une opération l'interromprait : demander d'abord.
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        let macOff = MacShutdown.requested(by: NSAppleEventManager.shared().currentAppleEvent)
        guard Self.model?.hasCriticalOperation != true || confirmInterrupt() else { return .terminateCancel }
        guard macOff, let model = Self.model else { return .terminateNow }
        return macShutdown.hold(model)
    }

    private let macShutdown = MacShutdownGuard()

    private func confirmInterrupt() -> Bool {
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = String(localized: "Quitter pendant une opération en cours ?")
        alert.informativeText = String(
            localized: "Quitter maintenant l'interrompt. Les machines virtuelles en marche, elles, continuent sans l'application.")
        alert.addButton(withTitle: String(localized: "Annuler"))
        alert.addButton(withTitle: String(localized: "Quitter quand même"))
        NSApp.activate(ignoringOtherApps: true)
        return alert.runModal() == .alertSecondButtonReturn
    }

    /// Retour sur l'app, ou menu ouvert (barre des menus) : la liste est relue tout de suite.
    func applicationDidBecomeActive(_ notification: Notification) { refreshNow() }
    func applicationDidUnhide(_ notification: Notification) { refreshNow() }

    private func refreshNow() {
        guard let model = Self.model else { return }
        Task { await model.refresh() }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        guard let model = Self.model else { return }
        CaptureLogic.purgeTemporaryCaptures()
        NotificationCenter.default.addObserver(
            forName: NSMenu.didBeginTrackingNotification, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.refreshNow() }
        }
        // À lire maintenant : l'évènement de lancement n'existe que pendant cet appel.
        let atLogin = model.menuBar.isLoginLaunch()
        Task { await model.run(atLogin: atLogin) }
    }

    /// Posé par `FerrovisorApp` avant l'ouverture des fenêtres.
    static var model: AppModel?

    func applicationDockMenu(_ sender: NSApplication) -> NSMenu? {
        Self.model?.coherence.dockMenu()
    }

    /// Fermeture de l'app : la Cohérence est quittée proprement (sinon l'agent restaurerait
    /// seul après la fin du bail, quelques secondes plus tard).
    func applicationWillTerminate(_ notification: Notification) {
        Self.model?.coherence.exit(nil)
    }
}
