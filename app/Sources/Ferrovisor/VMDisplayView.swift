import AppKit
import UniformTypeIdentifiers
import Carbon.HIToolbox
import FerrovisorKit
import IOSurface
import QuartzCore
import SwiftUI

/// Vue de l'écran d'une VM : rendu via un `IOSurface` affecté au `contents` d'un `CALayer`
/// (mise à jour à chaque nouvelle génération, 60 Hz max), clavier/souris envoyés à l'invité.
@MainActor
final class DisplayNSView: NSView {
    private let display: VMDisplay
    private let vmName: String
    /// Écran supplémentaire : le glisser-déposer de fichiers passe par l'écran principal.
    var extra = false
    private let resizer: DisplayResizeController
    /// Lien courant avec l'agent de la VM (glisser-déposer de fichiers).
    private let agent: () -> AgentModel?
    /// Texte provisoire de la barre d'état de la fenêtre (glisser-déposer), prioritaire sur
    /// l'indication de capture tant qu'il est là.
    private var notice: String?
    private var noticeTask: Task<Void, Never>?
    /// Le glisser en cours peut-il être déposé ? Évalué à l'entrée, réutilisé pendant le survol.
    private var dropAllowed = false

    /// Double tampon : Core Animation ne recompose pas si l'on réassigne le même IOSurface à
    /// `layer.contents`. On alterne donc entre deux surfaces à chaque nouvelle image.
    private var surfaces: [IOSurface] = []
    private var backIndex = 0
    /// Zone modifiée à l'image précédente : la surface arrière a deux images de retard,
    /// elle doit recevoir l'union de cette zone et de la zone courante.
    private var previousDirty = (x: 0, y: 0, w: 0, h: 0)
    private var lastGeneration: UInt64 = UInt64.max
    private var displayLink: CADisplayLink?
    /// Cadence haute demandée à l'écran (voir `rate`).
    private var fast = false

    private var frameSize = (width: 0, height: 0)

    /// Lecture directe des images de la carte 3D (étape 29).
    private lazy var direct = DirectRenderer()
    private var directOn = false
    private var directTicks: UInt64 = 0
    /// Fin de la période où l'image est relue à chaque rafraîchissement : l'invité peut finir de dessiner
    /// un peu après avoir prévenu.
    private var directUntil: CFTimeInterval = 0
    /// Rafraîchissements passés à attendre la fin d'un rendu.
    private var directWaits = 0
    /// Lecture reportée d'un demi-rafraîchissement (voir `fv_display::cadence`).
    private var directTimer: (any DispatchSourceTimer)?
    private let keys: KeyboardForwarder
    private var buttons: UInt8 = 0
    /// Glisser Windows → Mac (phase 4b).
    private var dragOut = DragOutState()
    private var dragSeq: UInt64 = 0
    private var lastDragEvent: NSEvent?
    /// Dernier point envoyé à l'invité (pixels de l'écran Windows) : sert à relâcher le bouton
    /// là où l'invité croit le pointeur.
    private var lastPointer = (x: 0, y: 0)
    /// Point de la dernière sonde de glisser Windows → Mac : c'est là que l'agent a posé sa cible,
    /// et donc là que le bouton invité doit être relâché (ailleurs, le glisser de Windows se
    /// terminerait hors de la cible, sur ce qui se trouve sous le pointeur).
    private var dragProbePoint: (x: Int, y: Int)?
    /// Relâchement du bouton invité en cours après un glisser Mac : les événements souris sont
    /// ignorés (jeton : une nouvelle pression annule la fin programmée).
    private var releasingDrag = false
    private var releaseToken = 0
    private var dragPromises: DragPromiseDelegate?
    private var scrollAccumulator = (x: 0.0, y: 0.0)
    private var captured: Bool { window?.firstResponder === self }
    private var observers: [NSObjectProtocol] = []

    private static let blankCursor: NSCursor = {
        let image = NSImage(size: NSSize(width: 1, height: 1))
        return NSCursor(image: image, hotSpot: .zero)
    }()

    /// Curseur montré pendant la capture : celui de l'invité s'il le confie à la carte graphique
    /// (Linux), sinon rien (Windows dessine le sien dans l'image).
    private var guestCursor = DisplayNSView.blankCursor
    private var cursorKey: (changes: UInt64, scale: Double) = (0, 0)

    init(
        display: VMDisplay, vmName: String, resizer: DisplayResizeController,
        agent: @escaping () -> AgentModel?
    ) {
        self.display = display
        self.vmName = vmName
        self.resizer = resizer
        self.agent = agent
        keys = KeyboardForwarder(display: display)
        super.init(frame: .zero)
        registerForDraggedTypes([.fileURL])
        wantsLayer = true
        layer?.backgroundColor = NSColor.black.cgColor
        layer?.isOpaque = true
        layer?.contentsGravity = .resizeAspect
        layer?.magnificationFilter = .linear
        layer?.minificationFilter = .trilinear
        display.setIsoKeyboard(Self.isISOKeyboard())
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("init(coder:) non supporté") }

    /// Clavier de type ISO (le français l'est) : macOS y permute deux touches.
    private static func isISOKeyboard() -> Bool {
        Int(truncatingIfNeeded: KBGetLayoutType(Int16(LMGetKbdType()))) == Int(kKeyboardISO)
    }

    // MARK: Cycle de vie et rendu

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        displayLink?.invalidate()
        displayLink = nil
        for o in observers { NotificationCenter.default.removeObserver(o) }
        observers = []
        guard let window else {
            releaseAllKeys()
            return
        }
        window.title = vmName
        // L'écran de Windows est peut-être éteint (veille) : le rallumer à l'ouverture.
        display.wakeGuest()
        updateSubtitle()
        layer?.contentsScale = window.backingScaleFactor
        updateFilters()
        reportMetrics()
        let link = displayLink(target: self, selector: #selector(tick(_:)))
        fast = false
        link.preferredFrameRateRange = Self.rate(fast: false)
        link.add(to: .main, forMode: .common)
        displayLink = link
        // Perte du focus de la fenêtre : relâcher toutes les touches côté invité.
        observers.append(
            NotificationCenter.default.addObserver(
                forName: NSWindow.didResignKeyNotification, object: window, queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated { self?.releaseAllKeys() }
            })
        // Retour sur la fenêtre : la vue est restée premier répondant, `becomeFirstResponder`
        // ne sera pas rappelé ; disposition et modificateurs sont à relire.
        observers.append(
            NotificationCenter.default.addObserver(
                forName: NSWindow.didBecomeKeyNotification, object: window, queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated {
                    guard let self, self.window?.firstResponder === self else { return }
                    self.keys.focusGained()
                }
            })
        // Plein écran et changement d'écran : la taille voulue est à recalculer (anti-rebond
        // côté contrôleur).
        for name in [
            NSWindow.didEnterFullScreenNotification, NSWindow.didExitFullScreenNotification,
            NSWindow.didChangeScreenNotification,
        ] {
            observers.append(
                NotificationCenter.default.addObserver(
                    forName: name, object: window, queue: .main
                ) { [weak self] _ in
                    MainActor.assumeIsolated {
                        self?.layer?.contentsScale = self?.window?.backingScaleFactor ?? 2
                        self?.updateFilters()
                        self?.reportMetrics()
                    }
                })
        }
    }

    /// Signale au contrôleur la taille de la vue (points) et le facteur d'échelle de son écran.
    /// Rien pendant un redimensionnement en direct : l'image reste mise à l'échelle, la demande
    /// part à la fin (`viewDidEndLiveResize`).
    private func reportMetrics() {
        guard let window, !inLiveResize, bounds.width > 0, bounds.height > 0 else { return }
        resizer.viewChanged(points: bounds.size, scale: window.backingScaleFactor)
    }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        updateFilters()
        reportMetrics()
    }

    override func viewDidEndLiveResize() {
        super.viewDidEndLiveResize()
        reportMetrics()
    }

    /// Rendu net : quand le framebuffer s'affiche exactement 1:1 (en pixels), filtre « nearest » ;
    /// sinon filtrage linéaire (image mise à l'échelle).
    private func updateFilters() {
        let one = DisplayGeometry.isOneToOne(
            points: bounds.size, backingScale: window?.backingScaleFactor ?? 2,
            framebuffer: PixelSize(width: frameSize.width, height: frameSize.height))
        layer?.magnificationFilter = one ? .nearest : .linear
        layer?.minificationFilter = one ? .nearest : .trilinear
    }

    /// Appelé quand la vue disparaît : arrête le rendu et libère la session.
    func shutdown() {
        displayLink?.invalidate()
        displayLink = nil
        directTimer?.cancel()
        directTimer = nil
        releaseAllKeys()
    }

    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        layer?.contentsScale = window?.backingScaleFactor ?? 2
        updateFilters()
        reportMetrics()
    }

    @objc private func tick(_ link: CADisplayLink) {
        if display.readerSuspended {
            // Mode Cohérence : le miroir lit à ma place ; reprise par une copie complète.
            leaveDirect()
            if !surfaces.isEmpty { surfaces = [] }
            return
        }
        if display.needsFullRefresh {
            // Reprise après la Cohérence (aboutie ou non) : copie complète, sans attendre une
            // modification de l'image.
            display.needsFullRefresh = false
            surfaces = []
        }
        updateGuestCursor()
        if drawDirect(period: link.targetTimestamp - link.timestamp) { return }
        _ = display.withFrame { f -> Void in
            guard f.width > 0, f.height > 0 else { return }
            let resized = surfaces.count != 2 || frameSize != (f.width, f.height)
            guard resized || f.generation != lastGeneration else { return }
            let full = (x: 0, y: 0, w: f.width, h: f.height)
            if resized {
                surfaces = [0, 1].compactMap { _ in
                    DirectRenderer.makeSurface(width: f.width, height: f.height)
                }
                guard surfaces.count == 2 else { return }
                frameSize = (f.width, f.height)
                updateFilters()
                // Les deux surfaces sont neuves : la prochaine copie doit être complète.
                previousDirty = full
            }
            lastGeneration = f.generation
            let surface = surfaces[backIndex]
            backIndex = 1 - backIndex

            let current =
                resized ? full : (x: f.dirtyX, y: f.dirtyY, w: f.dirtyWidth, h: f.dirtyHeight)
            let (x, y, w, h) = Self.union(current, previousDirty)
            previousDirty = current
            guard w > 0, h > 0 else { return }
            surface.lock(options: [], seed: nil)
            let dst = surface.baseAddress
            let dstStride = surface.bytesPerRow
            for row in y..<min(y + h, f.height) {
                memcpy(
                    dst + row * dstStride + x * 4,
                    f.pixels + row * f.stride + x * 4,
                    min(w, f.width - x) * 4)
            }
            surface.unlock(options: [], seed: nil)
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            layer?.contents = surface
            CATransaction.commit()
        }
    }

    /// Cadence voulue : celle de l'écran (120 Hz au plus) quand la carte 3D dessine, 60 sinon.
    private static func rate(fast: Bool) -> CAFrameRateRange {
        fast
            ? CAFrameRateRange(minimum: 60, maximum: 120, preferred: 120)
            : CAFrameRateRange(minimum: 30, maximum: 60, preferred: 60)
    }

    private func setFast(_ value: Bool) {
        guard value != fast else { return }
        fast = value
        displayLink?.preferredFrameRateRange = Self.rate(fast: value)
    }

    /// Affiche l'image de la carte 3D sans passer par le processeur ; `false` : à faire par le chemin
    /// ordinaire.
    private func drawDirect(period: CFTimeInterval) -> Bool {
        guard let state = display.directState, let direct else {
            leaveDirect()
            return false
        }
        // L'écran n'est plus une image de la carte 3D (démarrage, texte) : le moteur renvoie ses pixels.
        guard state.image != 0 else { return false }
        if !directOn {
            directOn = true
            directTicks = state.ticks &- 1
            display.setDirect(true)
        }
        let now = CACurrentMediaTime()
        if state.ticks != directTicks {
            directTicks = state.ticks
            directUntil = now + 0.3
        }
        setFast(now < directUntil)
        guard now < directUntil else { return true }
        let wait = display.directWait(period: period)
        directTimer?.cancel()
        directTimer = nil
        guard wait > 0 else { return readDirect() }
        // Minuterie stricte : en retard, l'image manquerait le rafraîchissement suivant.
        let timer = DispatchSource.makeTimerSource(flags: .strict, queue: .main)
        timer.schedule(deadline: .now() + wait, leeway: .nanoseconds(0))
        timer.setEventHandler { [weak self] in
            MainActor.assumeIsolated {
                guard let self, self.directOn else { return }
                self.directTimer = nil
                _ = self.readDirect()
            }
        }
        timer.resume()
        directTimer = timer
        return true
    }

    /// Lit et affiche l'image courante ; `false` : à faire par le chemin ordinaire.
    private func readDirect() -> Bool {
        guard let direct else { return false }
        // Pas encore reçue : la précédente reste à l'écran.
        guard let frame = display.directFrame else { return true }
        if !frame.settled(), directWaits < 3 {
            directWaits += 1
            return true
        }
        directWaits = 0
        let outcome = direct.draw(frame.layout(), owner: frame) { [weak self] surface in
            guard let self, self.directOn else { return }
            // Le prochain passage par le chemin ordinaire repart d'une copie complète.
            self.surfaces = []
            let size = (width: surface.width, height: surface.height)
            if self.frameSize != size {
                self.frameSize = size
                self.updateFilters()
            }
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            self.layer?.contents = surface
            CATransaction.commit()
        }
        if outcome == .failed {
            leaveDirect()
            self.direct = nil
            return false
        }
        return true
    }

    private func leaveDirect() {
        guard directOn else { return }
        directOn = false
        directTimer?.cancel()
        directTimer = nil
        setFast(false)
        direct?.reset()
        display.setDirect(false)
        surfaces = []
    }

    /// Union de deux rectangles (un rectangle vide est ignoré).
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

    // MARK: Focus et libération

    override var acceptsFirstResponder: Bool { true }
    override var mouseDownCanMoveWindow: Bool { false }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func becomeFirstResponder() -> Bool {
        keys.focusGained()
        updateSubtitle(captured: true)
        window?.invalidateCursorRects(for: self)
        return true
    }

    override func resignFirstResponder() -> Bool {
        releaseAllKeys()
        updateSubtitle(captured: false)
        window?.invalidateCursorRects(for: self)
        return true
    }

    private func updateSubtitle(captured: Bool? = nil) {
        if let notice {
            window?.subtitle = notice
            return
        }
        window?.subtitle =
            (captured ?? self.captured)
            ? String(localized: "Clavier et souris capturés. Ctrl + Option pour les libérer")
            : String(localized: "Cliquez dans la fenêtre pour capturer le clavier et la souris")
    }

    override func resetCursorRects() {
        if captured { addCursorRect(bounds, cursor: guestCursor) }
    }

    /// Suit la forme du curseur de l'invité et l'échelle de l'image affichée.
    private func updateGuestCursor() {
        let changes = display.cursorChanges
        guard changes != 0, frameSize.width > 0, frameSize.height > 0 else { return }
        let scale = min(
            bounds.width / Double(frameSize.width), bounds.height / Double(frameSize.height))
        guard scale > 0, cursorKey != (changes, scale) else { return }
        cursorKey = (changes, scale)
        guestCursor =
            display.guestCursor.flatMap { GuestCursorImage.make($0, scale: scale) }
            .map { NSCursor(image: $0.image, hotSpot: $0.hotSpot) } ?? Self.blankCursor
        guard let window else { return }
        window.invalidateCursorRects(for: self)
        // Sans attendre le prochain mouvement de la souris.
        if captured, window.isKeyWindow,
            bounds.contains(convert(window.mouseLocationOutsideOfEventStream, from: nil))
        {
            guestCursor.set()
        }
    }

    private func releaseAllKeys() {
        keys.releaseAll()
        releaseGuestButtons()
    }

    /// Relâche côté invité tout bouton encore enfoncé (perte du focus, fin de capture, fenêtre
    /// qui se ferme) : sans cela, Windows garderait le bouton enfoncé et suivrait la souris comme
    /// un glisser ou une sélection sans fin.
    private func releaseGuestButtons() {
        guard buttons != 0 else { return }
        buttons = 0
        display.sendPointer(x: lastPointer.x, y: lastPointer.y, buttons: 0)
    }

    // MARK: Clavier

    override func keyDown(with event: NSEvent) { keys.keyDown(event) }

    override func keyUp(with event: NSEvent) { keys.keyUp(event) }

    /// Raccourcis ⌘ et autres équivalents de menu : tout va à l'invité quand la vue a le focus.
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard captured else { return false }
        return keys.performKeyEquivalent(event)
    }

    override func flagsChanged(with event: NSEvent) {
        // Ctrl + Option ensemble : rend le clavier et la souris au Mac.
        if keys.flagsChanged(event) {
            releaseAllKeys()
            window?.makeFirstResponder(nil)
        }
    }

    // MARK: Souris

    private func framebufferPoint(_ event: NSEvent) -> (x: Int, y: Int)? {
        let size = display.size
        return DisplayGeometry.framebufferPoint(
            location: convert(event.locationInWindow, from: nil), bounds: bounds.size,
            framebuffer: PixelSize(width: size.width, height: size.height))
    }

    private func sendPointer(_ event: NSEvent) {
        guard captured, !releasingDrag, let pt = framebufferPoint(event) else { return }
        lastPointer = pt
        display.sendPointer(x: pt.x, y: pt.y, buttons: buttons)
    }

    private func setButton(_ bit: UInt8, _ down: Bool, _ event: NSEvent) {
        if down { buttons |= bit } else { buttons &= ~bit }
        sendPointer(event)
    }

    override func mouseDown(with event: NSEvent) {
        if !captured { window?.makeFirstResponder(self) }
        releasingDrag = false
        releaseToken += 1
        dragOut.mouseDown()
        agent()?.onDragFiles = { [weak self] seq, items, total in
            self?.dragFilesAnnounced(seq: seq, items: items)
        }
        setButton(1, true, event)
    }
    override func mouseUp(with event: NSEvent) {
        dragProbePoint = nil
        if let seq = dragOut.mouseUp() { agent()?.dragFinish(seq: seq, dropped: false) }
        setButton(1, false, event)
    }
    override func rightMouseDown(with event: NSEvent) {
        if !captured { window?.makeFirstResponder(self) }
        setButton(4, true, event)
    }
    override func rightMouseUp(with event: NSEvent) { setButton(4, false, event) }
    override func otherMouseDown(with event: NSEvent) {
        if !captured { window?.makeFirstResponder(self) }
        setButton(2, true, event)
    }
    override func otherMouseUp(with event: NSEvent) { setButton(2, false, event) }
    override func mouseMoved(with event: NSEvent) { sendPointer(event) }
    override func mouseDragged(with event: NSEvent) {
        sendPointer(event)
        lastDragEvent = event
        let p = convert(event.locationInWindow, from: nil)
        if dragOut.mouseDragged(inside: bounds.contains(p)), let model = agent() {
            // Point du bord de l'image sous la sortie du pointeur.
            let edge = CGPoint(
                x: min(max(p.x, 1), bounds.width - 1), y: min(max(p.y, 1), bounds.height - 1))
            let size = display.size
            if let pt = DisplayGeometry.framebufferPoint(
                location: edge, bounds: bounds.size,
                framebuffer: PixelSize(width: size.width, height: size.height))
            {
                dragSeq = model.nextDragSeq()
                if model.dragProbe(seq: dragSeq, x: pt.x, y: pt.y) {
                    dragOut.probeSent(seq: dragSeq)
                    dragProbePoint = pt
                }
            }
        }
    }
    override func rightMouseDragged(with event: NSEvent) { sendPointer(event) }
    override func otherMouseDragged(with event: NSEvent) { sendPointer(event) }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        for a in trackingAreas { removeTrackingArea(a) }
        addTrackingArea(
            NSTrackingArea(
                rect: .zero,
                options: [.mouseMoved, .mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
                owner: self, userInfo: nil))
    }

    /// Survol sans capture : le pointeur de Windows ne suit pas (deux pointeurs à l'écran), mais
    /// l'écran de l'invité est réveillé s'il dormait (au plus une fois toutes les 10 s).
    override func mouseEntered(with event: NSEvent) {
        if !captured { display.wakeGuest() }
    }

    override func scrollWheel(with event: NSEvent) {
        guard captured else { return }
        // Molette : crans entiers (les trackpads sont accumulés par pas de 10 points).
        let step = event.hasPreciseScrollingDeltas ? 10.0 : 1.0
        scrollAccumulator.y += event.scrollingDeltaY / step
        scrollAccumulator.x += event.scrollingDeltaX / step
        let dy = Int(scrollAccumulator.y)
        let dx = Int(scrollAccumulator.x)
        guard dx != 0 || dy != 0 else { return }
        scrollAccumulator.y -= Double(dy)
        scrollAccumulator.x -= Double(dx)
        sendPointer(event)
        // deltaX positif = défilement vers la gauche ; l'API attend dx > 0 vers la droite.
        display.sendScroll(dx: -dx, dy: dy)
    }
}

// MARK: Glisser-déposer Mac → Windows

extension DisplayNSView {
    /// Affiche `text` dans la barre d'état ; `seconds` : efface après ce délai (`nil` : jusqu'à
    /// ce qu'on l'efface).
    fileprivate func showNotice(_ text: String?, for seconds: Double? = nil) {
        noticeTask?.cancel()
        noticeTask = nil
        notice = text
        updateSubtitle()
        guard text != nil, let seconds else { return }
        noticeTask = Task { [weak self] in
            try? await Task.sleep(for: .seconds(seconds))
            guard !Task.isCancelled else { return }
            self?.showNotice(nil)
        }
    }

    private func droppedFileURLs(_ info: NSDraggingInfo) -> [URL] {
        let options: [NSPasteboard.ReadingOptionKey: Any] = [.urlReadingFileURLsOnly: true]
        return info.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: options)
            as? [URL] ?? []
    }

    /// Point du pointeur du glisser dans le framebuffer (pixels de l'écran Windows).
    private func framebufferPoint(_ info: NSDraggingInfo) -> (x: Int, y: Int)? {
        let size = display.size
        return DisplayGeometry.framebufferPoint(
            location: convert(info.draggingLocation, from: nil), bounds: bounds.size,
            framebuffer: PixelSize(width: size.width, height: size.height))
    }

    /// Le pointeur de Windows suit le glisser : l'utilisateur voit où il déposera. Pas de capture
    /// du clavier ni de la souris (aucun changement de premier répondeur).
    private func followDrag(_ info: NSDraggingInfo) {
        guard let pt = framebufferPoint(info) else { return }
        display.sendPointer(x: pt.x, y: pt.y, buttons: 0)
    }

    override func draggingEntered(_ sender: any NSDraggingInfo) -> NSDragOperation {
        guard !droppedFileURLs(sender).isEmpty else { return [] }
        if extra {
            showNotice(String(localized: "Déposez les fichiers sur l'écran principal de la VM"), for: 5)
            dropAllowed = false
            return []
        }
        let agent = agent()
        let refusal = DropFlow.refusal(
            agentConnected: agent?.isConnected ?? false, reason: agent?.dropUnavailableReason)
        dropAllowed = refusal == nil
        if let refusal {
            showNotice(String(localized: "Glisser-déposer indisponible : \(refusal)"), for: 5)
            return []
        }
        showNotice(nil)
        followDrag(sender)
        return .copy
    }

    override func draggingUpdated(_ sender: any NSDraggingInfo) -> NSDragOperation {
        guard dropAllowed else { return [] }
        followDrag(sender)
        return .copy
    }

    override func draggingExited(_ sender: (any NSDraggingInfo)?) {
        dropAllowed = false
    }

    override func prepareForDragOperation(_ sender: any NSDraggingInfo) -> Bool { dropAllowed }

    override func performDragOperation(_ sender: any NSDraggingInfo) -> Bool {
        let urls = droppedFileURLs(sender)
        guard dropAllowed, !urls.isEmpty, let agent = agent(), let pt = framebufferPoint(sender)
        else { return false }
        dropAllowed = false
        showNotice(DropFlow.copyingNotice(linux: agent.isLinux))
        Task { [weak self] in
            let outcome = await agent.dropFiles(urls: urls, x: pt.x, y: pt.y)
            guard let self else { return }
            switch outcome {
            case .dropped: self.showNotice(nil)
            case .arrived, .fallback, .failed: self.showNotice(outcome.notice, for: 8)
            }
        }
        return true
    }
}

/// Pont SwiftUI : la vue est créée une seule fois par session d'affichage.
struct VMDisplayView: NSViewRepresentable {
    let display: VMDisplay
    let vmName: String
    let resizer: DisplayResizeController
    let agent: () -> AgentModel?
    var extra = false

    func makeNSView(context: Context) -> DisplayNSView {
        let view = DisplayNSView(display: display, vmName: vmName, resizer: resizer, agent: agent)
        view.extra = extra
        return view
    }

    func updateNSView(_ nsView: DisplayNSView, context: Context) {}

    static func dismantleNSView(_ nsView: DisplayNSView, coordinator: ()) {
        MainActor.assumeIsolated { nsView.shutdown() }
    }
}

// MARK: Glisser Windows → Mac

extension DisplayNSView: NSDraggingSource {
    func draggingSession(_ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext)
        -> NSDragOperation
    {
        .copy
    }

    fileprivate func dragFilesAnnounced(seq: UInt64, items: [FileEntry]) {
        guard dragOut.answered(seq: seq, hasFiles: !items.isEmpty) == .beginSession,
            let model = agent(), let event = lastDragEvent,
            let coordinator = model.dragCoordinator(seq: seq, items: items)
        else { return }
        dragOut.sessionStarted()
        lastDragEvent = nil
        let delegate = DragPromiseDelegate(coordinator: coordinator)
        dragPromises = delegate
        let location = convert(event.locationInWindow, from: nil)
        beginDraggingSession(with: delegate.draggingItems(at: location), event: event, source: self)
    }

    func draggingSession(_ session: NSDraggingSession, endedAt screenPoint: NSPoint, operation: NSDragOperation) {
        let dropped = !operation.isEmpty
        // Le verdict part avant le relâchement du bouton côté Windows.
        agent()?.dragFinish(seq: dragSeq, dropped: dropped)
        finishGuestDrag()
        guard let delegate = dragPromises else { return }
        dragPromises = nil
        delegate.discardLater()
    }

    /// Fin du glisser côté invité : le pointeur retourne sur la cible de l'agent (là où le glisser
    /// de Windows l'a laissé), bouton encore enfoncé, puis le bouton est relâché un instant plus
    /// tard (l'invité traite le déplacement avant le relâchement). Le relâchement est répété un
    /// peu après, par sécurité : un bouton resté enfoncé dans Windows est pire que superflu.
    private func finishGuestDrag() {
        let target = dragProbePoint ?? lastPointer
        dragProbePoint = nil
        lastPointer = target
        buttons &= ~1
        releasingDrag = true
        releaseToken += 1
        let token = releaseToken
        display.sendPointer(x: target.x, y: target.y, buttons: 1)
        Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(120))
            guard let self, self.releaseToken == token else { return }
            self.display.sendPointer(x: target.x, y: target.y, buttons: self.buttons)
            try? await Task.sleep(for: .milliseconds(500))
            guard self.releaseToken == token else { return }
            self.display.sendPointer(x: target.x, y: target.y, buttons: self.buttons)
            self.releasingDrag = false
        }
    }
}
