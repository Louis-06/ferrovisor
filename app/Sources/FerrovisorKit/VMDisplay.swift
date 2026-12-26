import fv_ffiFFI
import Foundation

/// Image courante de la VM, valide uniquement dans la fermeture de `VMDisplay.withFrame`.
public struct DisplayFrame {
    /// Pixels BGRA (octets B, G, R, X), `height * stride` octets, en lecture seule.
    public let pixels: UnsafeRawPointer
    public let width: Int
    public let height: Int
    public let stride: Int
    public let generation: UInt64
    /// Zone modifiée depuis la lecture précédente (largeur ou hauteur nulle : rien).
    public let dirtyX: Int
    public let dirtyY: Int
    public let dirtyWidth: Int
    public let dirtyHeight: Int
    /// La session d'affichage est terminée (VM arrêtée).
    public let closed: Bool
}

/// Écran d'une VM : entrées clavier/souris et accès direct aux pixels (ABI C `fv_display.h`).
public final class VMDisplay: @unchecked Sendable {
    private let session: DisplaySession
    private let handle: UInt64

    /// Mode clavier courant (lu à chaque frappe, thread principal uniquement).
    public nonisolated(unsafe) var keyboardMode: KeyboardMode = .translate

    /// Lecteur des images suspendu (thread principal uniquement) : en mode Cohérence, c'est le
    /// miroir du framebuffer qui lit les images (la zone modifiée est « depuis la lecture
    /// précédente » : deux lecteurs se voleraient leurs zones). La vue Écran fait alors une
    /// copie complète à sa reprise.
    public nonisolated(unsafe) var readerSuspended = false

    /// La vue Écran doit refaire une copie complète à sa prochaine lecture (reprise après la
    /// Cohérence, ou toute autre suspension).
    public nonisolated(unsafe) var needsFullRefresh = false

    /// Dernier pointeur envoyé (pixels, boutons) : le réveil de l'écran de l'invité le rejoue.
    private nonisolated(unsafe) var lastPointer: (x: Int, y: Int, buttons: UInt8)?
    private let wakeThrottle = WakeThrottle()

    /// Rend la lecture des images à la vue Écran et lui fait refaire une copie complète. À appeler
    /// à toute sortie de la Cohérence, même si elle n'a pas abouti.
    public func resumeReader() {
        readerSuspended = false
        needsFullRefresh = true
    }

    private init(session: DisplaySession) {
        self.session = session
        self.handle = session.displayHandle()
    }

    /// Se connecte à l'écran de la VM (bloquant : à appeler hors du thread principal).
    /// `screen` : 0 pour l'écran principal, 1 et 2 pour les écrans supplémentaires.
    public static func open(_ vmName: String, screen: Int = 0) throws -> VMDisplay {
        VMDisplay(session: try DisplaySession.open(vmName: vmName, screen: UInt32(screen)))
    }

    public var isClosed: Bool { session.isClosed() }

    public var size: (width: Int, height: Int) {
        let s = session.size()
        return (Int(s.width), Int(s.height))
    }

    /// Taille du framebuffer et compteur de redimensionnements (changement = l'invité a changé
    /// de résolution).
    public var frameState: FrameSize { session.frameSize() }

    /// Compteur de changements du curseur de l'invité (0 : aucun reçu).
    public var cursorChanges: UInt64 { session.cursorChanges() }
    /// Curseur de l'invité à afficher ; `nil` s'il le dessine lui-même dans l'image.
    public var guestCursor: GuestCursor? { session.cursor() }

    /// Ce qu'affiche la carte 3D ; `nil` si l'app ne peut pas lire ses images elle-même.
    public var directState: DirectState? { session.directState() }
    /// Image de la carte 3D affichée en ce moment.
    public var directFrame: DirectFrame? { session.directFrame() }
    /// Attente avant de lire cette image, à un rafraîchissement de l'écran de période `period` (secondes).
    public func directWait(period: Double) -> Double { session.directWait(period: period) }
    /// Suspend ou reprend l'envoi des images de la carte 3D par le chemin ordinaire.
    public func setDirect(_ on: Bool) { session.setDirect(on: on) }

    /// Demande au moteur (VNC `SetDesktopSize`) une nouvelle résolution ; renvoie la taille
    /// réellement demandée (arrondie et bornée). Lève une erreur si le serveur ne l'accepte pas.
    @discardableResult
    public func requestSize(_ size: PixelSize) throws -> PixelSize {
        let s = try session.requestSize(
            width: UInt32(clamping: size.width), height: UInt32(clamping: size.height))
        return PixelSize(width: Int(s.width), height: Int(s.height))
    }

    public func setIsoKeyboard(_ iso: Bool) { session.setIsoKeyboard(iso: iso) }
    public func sendKey(_ keyCode: UInt16, down: Bool) { session.sendKey(keycode: keyCode, down: down) }
    /// Tape un caractère par traduction vers la disposition de l'invité ; `false` si inconnu.
    public func sendChar(_ character: String) -> Bool { session.sendChar(ch: character) }
    public func sendPointer(x: Int, y: Int, buttons: UInt8) {
        lastPointer = (x, y, buttons)
        let send: @Sendable () -> Void = { [session] in
            session.sendPointer(x: UInt32(max(0, x)), y: UInt32(max(0, y)), buttons: buttons)
        }
        guard placesPointer?(x, y) == true else { return send() }
        afterPointer(send)
    }
    public func sendScroll(dx: Int, dy: Int) {
        let send: @Sendable () -> Void = { [session] in
            session.sendScroll(dx: Int32(clamping: dx), dy: Int32(clamping: dy))
        }
        if placesPointer == nil { send() } else { afterPointer(send) }
    }

    /// Écran supplémentaire d'une VM Windows : fait placer le curseur par l'agent (`false` : impossible). Les boutons
    /// passent par une souris virtuelle, un instant plus tard pour que le clic tombe après le déplacement. Thread principal.
    public nonisolated(unsafe) var placesPointer: ((Int, Int) -> Bool)?

    private func afterPointer(_ send: @escaping @Sendable () -> Void) {
        DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(15), execute: send)
    }
    public func close() { session.close() }

    /// Réveille l'écran de l'invité : Windows l'éteint après quelques minutes sans entrée et, écran
    /// éteint, n'applique pas les changements de résolution (image noire, souris sans effet).
    /// Appui-relâchement de Maj (sans effet dans Windows), et pointeur rejoué à son dernier point
    /// (même position, mêmes boutons). `force` : sans limite de fréquence. Renvoie `false` si la
    /// limite l'a refusé. Thread principal.
    @discardableResult
    public func wakeGuest(force: Bool = false, minInterval: Double = 10) -> Bool {
        let now = ProcessInfo.processInfo.systemUptime
        if !force {
            guard wakeThrottle.allow(now: now, minInterval: minInterval) else { return false }
        } else {
            _ = wakeThrottle.allow(now: now, minInterval: 0)
        }
        // Maj gauche (code macOS 56).
        session.sendKey(keycode: 56, down: true)
        if let p = lastPointer {
            session.sendPointer(x: UInt32(max(0, p.x)), y: UInt32(max(0, p.y)), buttons: p.buttons)
        }
        let session = session
        DispatchQueue.global().asyncAfter(deadline: .now() + 0.08) {
            session.sendKey(keycode: 56, down: false)
        }
        return true
    }

    /// Verrouille le framebuffer le temps de `body` (le thread de lecture RFB est suspendu) et
    /// y donne un accès direct aux pixels, sans copie. À appeler depuis un seul thread à la
    /// fois (le thread principal) ; ne rien conserver du pointeur après `body`.
    public func withFrame<T>(_ body: (DisplayFrame) -> T) -> T? {
        var f = FvFrame()
        guard fv_display_acquire(handle, &f) else { return nil }
        defer { fv_display_release(handle) }
        guard let base = f.pixels else { return nil }
        return body(
            DisplayFrame(
                pixels: UnsafeRawPointer(base),
                width: Int(f.width), height: Int(f.height), stride: Int(f.stride),
                generation: f.generation,
                dirtyX: Int(f.dirty_x), dirtyY: Int(f.dirty_y),
                dirtyWidth: Int(f.dirty_w), dirtyHeight: Int(f.dirty_h),
                closed: f.closed
            )
        )
    }
}

/// Taille réellement demandée au serveur pour `size` : largeur arrondie à un multiple de 8,
/// réduite au-delà de 3840×2400 pixels de surface, bornée à [640×480, 5120×2880] (même règle que le cœur Rust).
public func clampedDisplaySize(_ size: PixelSize) -> PixelSize {
    let s = clampDisplaySize(
        width: UInt32(clamping: max(0, size.width)), height: UInt32(clamping: max(0, size.height)))
    return PixelSize(width: Int(s.width), height: Int(s.height))
}
