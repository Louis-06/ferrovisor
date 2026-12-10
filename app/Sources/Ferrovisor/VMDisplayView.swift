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

    private var frameSize = (width: 0, height: 0)
    private var pressedKeys = Set<UInt16>()
    /// Touches consommées par le mode Traduire (caractère envoyé, touche morte en attente) :
    /// leur relâchement ne produit rien côté invité.
    private var translatedKeys = Set<UInt16>()
    private var translating: Bool { display.keyboardMode == .translate }
    /// Composition des touches mortes (UCKeyTranslate sur la disposition Mac active) : l'état
    /// de touche morte vit ici, entre les frappes.
    private let keyTranslator = KeyTranslator(layout: SystemKeyLayout())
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

    init(
        display: VMDisplay, vmName: String, resizer: DisplayResizeController,
        agent: @escaping () -> AgentModel?
    ) {
        self.display = display
        self.vmName = vmName
        self.resizer = resizer
        self.agent = agent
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
        updateSubtitle()
        layer?.contentsScale = window.backingScaleFactor
        updateFilters()
        reportMetrics()
        let link = displayLink(target: self, selector: #selector(tick(_:)))
        link.preferredFrameRateRange = CAFrameRateRange(minimum: 30, maximum: 60, preferred: 60)
        link.add(to: .main, forMode: .common)
        displayLink = link
        // Perte du focus de la fenêtre : relâcher toutes les touches côté invité.
        observers.append(
            NotificationCenter.default.addObserver(
                forName: NSWindow.didResignKeyNotification, object: window, queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated { self?.releaseAllKeys() }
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
        releaseAllKeys()
    }

    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        layer?.contentsScale = window?.backingScaleFactor ?? 2
        updateFilters()
        reportMetrics()
    }

    @objc private func tick(_ link: CADisplayLink) {
        _ = display.withFrame { f -> Void in
            guard f.width > 0, f.height > 0 else { return }
            let resized = surfaces.count != 2 || frameSize != (f.width, f.height)
            guard resized || f.generation != lastGeneration else { return }
            let full = (x: 0, y: 0, w: f.width, h: f.height)
            if resized {
                surfaces = [0, 1].compactMap { _ in
                    Self.makeSurface(width: f.width, height: f.height)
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

    private static func makeSurface(width: Int, height: Int) -> IOSurface? {
        IOSurface(properties: [
            .width: width,
            .height: height,
            .bytesPerElement: 4,
            .pixelFormat: UInt32(0x4247_5241),  // 'BGRA'
        ])
    }

    // MARK: Focus et libération

    override var acceptsFirstResponder: Bool { true }
    override var mouseDownCanMoveWindow: Bool { false }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func becomeFirstResponder() -> Bool {
        keyTranslator.reloadLayout()  // la disposition a pu changer pendant l'absence de focus
        syncModifiers(NSEvent.modifierFlags, pressMissing: !translating)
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
            ? "Clavier et souris capturés. Ctrl + Option pour les libérer"
            : "Cliquez dans la fenêtre pour capturer le clavier et la souris"
    }

    override func resetCursorRects() {
        if captured { addCursorRect(bounds, cursor: Self.blankCursor) }
    }

    private func releaseAllKeys() {
        for k in pressedKeys { display.sendKey(k, down: false) }
        pressedKeys.removeAll()
        translatedKeys.removeAll()
        keyTranslator.reset()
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

    /// `FV_DEBUG_KEYS=1` : trace chaque touche reçue (code macOS + modificateurs) sur stderr.
    private static let debugKeys = ProcessInfo.processInfo.environment["FV_DEBUG_KEYS"] == "1"

    private func traceKey(_ kind: String, _ event: NSEvent) {
        guard Self.debugKeys else { return }
        let line = String(
            format: "[touches] %@ code=0x%02X flags=0x%08lX\n", kind, event.keyCode,
            event.modifierFlags.rawValue)
        FileHandle.standardError.write(Data(line.utf8))
    }

    /// `FV_DEBUG_KEYS=1` : décision prise (traduit / positionnel / touche morte en attente).
    private func traceDecision(_ text: String) {
        guard Self.debugKeys else { return }
        FileHandle.standardError.write(Data("[touches]   -> \(text)\n".utf8))
    }

    override func keyDown(with event: NSEvent) {
        traceKey("down", event)
        let code = event.keyCode
        if translating {
            // Les caractères sont calculés par UCKeyTranslate (NSEvent.characters ne compose pas
            // de façon fiable les touches mortes) ; `characters` ne sert que de repli.
            let flags = event.modifierFlags
            switch keyTranslator.decide(
                keyCode: code, flags: Self.modifierSet(flags), capsLock: flags.contains(.capsLock),
                isRepeat: event.isARepeat, fallbackCharacters: event.characters)
            {
            case .waitDead:
                traceDecision("touche morte en attente")
                translatedKeys.insert(code)
                return
            case .noOutput:
                traceDecision("aucun caractère")
                translatedKeys.insert(code)
                return
            case .characters(let text):
                // Une répétition renvoie la séquence : l'invité ne peut pas répéter une touche
                // qu'on relâche aussitôt.
                releaseGuestShiftOption()
                var sent = 0
                // Forme composée (NFC) : l'invité attend « é », pas « e » + accent combinant.
                for scalar in text.precomposedStringWithCanonicalMapping.unicodeScalars
                where display.sendChar(String(scalar)) {
                    sent += 1
                }
                if sent > 0 {
                    traceDecision("traduit \(text.debugDescription)")
                    translatedKeys.insert(code)
                    return
                }
                traceDecision("caractère inconnu \(text.debugDescription) : repli positionnel")
            case .positional:
                traceDecision("positionnel")
            }
        } else {
            keyTranslator.reset()
        }
        guard !event.isARepeat else { return }  // la répétition est gérée par l'invité
        syncModifiers(event.modifierFlags)
        press(code)
    }

    override func keyUp(with event: NSEvent) {
        traceKey("up", event)
        // Touche traduite : l'appui et le relâchement ont déjà été envoyés.
        if translatedKeys.remove(event.keyCode) != nil { return }
        syncModifiers(event.modifierFlags, pressMissing: !translating)
        release(event.keyCode)
    }

    /// Maj et Option enfoncés côté invité par une frappe positionnelle : à relâcher avant un
    /// caractère traduit, qui porte lui-même ses modificateurs. Ils seront réappuyés par
    /// `syncModifiers` avant la prochaine frappe positionnelle.
    private func releaseGuestShiftOption() {
        for code: UInt16 in [0x38, 0x3C, 0x3A, 0x3D] where pressedKeys.contains(code) {
            release(code)
        }
    }

    private static func modifierSet(_ flags: NSEvent.ModifierFlags) -> ModifierSet {
        var set: ModifierSet = []
        if flags.contains(.shift) { set.insert(.shift) }
        if flags.contains(.control) { set.insert(.control) }
        if flags.contains(.option) { set.insert(.option) }
        if flags.contains(.command) { set.insert(.command) }
        return set
    }

    /// Réconcilie les modificateurs de l'invité avec ceux de l'événement : un `flagsChanged`
    /// peut manquer (Maj tenue avant la prise du focus, frappes synthétiques).
    /// `pressMissing: false` : ne fait que relâcher (mode Traduire : Maj/Option ne sont appuyés
    /// que juste avant une frappe positionnelle).
    private func syncModifiers(_ flags: NSEvent.ModifierFlags, pressMissing: Bool = true) {
        for e in ModifierSync.reconcile(flags: Self.modifierSet(flags), pressed: pressedKeys) {
            if e.down {
                if pressMissing { press(e.code) }
            } else {
                release(e.code)
            }
        }
    }

    /// Raccourcis ⌘ et autres équivalents de menu : tout va à l'invité quand la vue a le focus.
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard captured, event.type == .keyDown else { return false }
        // Mode Traduire : seuls ⌘ et Ctrl sont des raccourcis ; le reste passe par `keyDown`.
        if translating, !event.modifierFlags.contains(.command),
            !event.modifierFlags.contains(.control)
        {
            return false
        }
        if !event.isARepeat {
            syncModifiers(event.modifierFlags)
            // macOS n'envoie pas de keyUp pour les combinaisons ⌘ : on relâche tout de suite.
            display.sendKey(event.keyCode, down: true)
            display.sendKey(event.keyCode, down: false)
        }
        return true
    }

    private func press(_ code: UInt16) {
        pressedKeys.insert(code)
        display.sendKey(code, down: true)
    }

    private func release(_ code: UInt16) {
        pressedKeys.remove(code)
        display.sendKey(code, down: false)
    }

    /// Bits « dépendants du périphérique » de `modifierFlags` (NX_DEVICE*KEYMASK).
    private static let deviceMasks: [UInt16: UInt] = [
        0x38: 0x0002, 0x3C: 0x0004,  // Maj gauche / droite
        0x3B: 0x0001, 0x3E: 0x2000,  // Ctrl gauche / droite
        0x3A: 0x0020, 0x3D: 0x0040,  // Option gauche / droite
        0x37: 0x0008, 0x36: 0x0010,  // Cmd gauche / droite
    ]

    override func flagsChanged(with event: NSEvent) {
        traceKey("flags", event)
        let code = event.keyCode
        if translating && (code == 0x39 || [0x38, 0x3C, 0x3A, 0x3D].contains(code)) {
            // Mode Traduire : Verr. maj. n'est pas transmis (les majuscules sont envoyées avec
            // Maj explicite) ; Maj/Option ne sont qu'enregistrés localement, sauf relâchement.
            if code != 0x39 { syncModifiers(event.modifierFlags, pressMissing: false) }
        } else if code == 0x39 {  // Verr. maj. : bascule, on envoie un appui bref
            display.sendKey(code, down: true)
            display.sendKey(code, down: false)
        } else if let mask = Self.deviceMasks[code] {
            if event.modifierFlags.rawValue & mask != 0 { press(code) } else { release(code) }
        }
        // Ctrl + Option ensemble : rend le clavier et la souris au Mac.
        let flags = event.modifierFlags
        if flags.contains(.control), flags.contains(.option) {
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
                options: [.mouseMoved, .activeInKeyWindow, .inVisibleRect],
                owner: self, userInfo: nil))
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
        let agent = agent()
        let refusal = DropFlow.refusal(
            agentConnected: agent?.isConnected ?? false, reason: agent?.dropUnavailableReason)
        dropAllowed = refusal == nil
        if let refusal {
            showNotice("Glisser-déposer indisponible : \(refusal)", for: 5)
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
        showNotice(DropFlow.copyingNotice)
        Task { [weak self] in
            let outcome = await agent.dropFiles(urls: urls, x: pt.x, y: pt.y)
            guard let self else { return }
            switch outcome {
            case .dropped: self.showNotice(nil)
            case .fallback, .failed: self.showNotice(outcome.notice, for: 8)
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

    func makeNSView(context: Context) -> DisplayNSView {
        DisplayNSView(display: display, vmName: vmName, resizer: resizer, agent: agent)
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
        let dragItems = items.enumerated().map { i, entry -> NSDraggingItem in
            let provider = NSFilePromiseProvider(
                fileType: FileTransferFlow.fileType(name: entry.name, isDir: entry.isDir),
                delegate: delegate)
            provider.userInfo = i
            let item = NSDraggingItem(pasteboardWriter: provider)
            let icon = NSWorkspace.shared.icon(
                for: UTType(FileTransferFlow.fileType(name: entry.name, isDir: entry.isDir)) ?? .data)
            item.setDraggingFrame(
                NSRect(x: location.x - 16 + CGFloat(i) * 4, y: location.y - 16 - CGFloat(i) * 4, width: 32, height: 32),
                contents: icon)
            return item
        }
        beginDraggingSession(with: dragItems, event: event, source: self)
    }

    func draggingSession(_ session: NSDraggingSession, endedAt screenPoint: NSPoint, operation: NSDragOperation) {
        let dropped = !operation.isEmpty
        // Le verdict part avant le relâchement du bouton côté Windows.
        agent()?.dragFinish(seq: dragSeq, dropped: dropped)
        finishGuestDrag()
        guard let delegate = dragPromises else { return }
        dragPromises = nil
        let coordinator = delegate.coordinator
        Task.detached {
            try? await Task.sleep(for: .seconds(120))
            coordinator.cancelAndDiscard()
        }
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
