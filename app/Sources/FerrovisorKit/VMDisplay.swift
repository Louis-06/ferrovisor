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

    private init(session: DisplaySession) {
        self.session = session
        self.handle = session.displayHandle()
    }

    /// Se connecte à l'écran de la VM (bloquant : à appeler hors du thread principal).
    public static func open(_ vmName: String) throws -> VMDisplay {
        VMDisplay(session: try DisplaySession.open(vmName: vmName))
    }

    public var isClosed: Bool { session.isClosed() }

    public var size: (width: Int, height: Int) {
        let s = session.size()
        return (Int(s.width), Int(s.height))
    }

    /// Taille du framebuffer et compteur de redimensionnements (changement = l'invité a changé
    /// de résolution).
    public var frameState: FrameState {
        let f = session.frameSize()
        return FrameState(
            size: PixelSize(width: Int(f.width), height: Int(f.height)), resizeCount: f.resizeCount)
    }

    /// Demande à QEMU (VNC `SetDesktopSize`) une nouvelle résolution ; renvoie la taille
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
        session.sendPointer(x: UInt32(max(0, x)), y: UInt32(max(0, y)), buttons: buttons)
    }
    public func sendScroll(dx: Int, dy: Int) {
        session.sendScroll(dx: Int32(clamping: dx), dy: Int32(clamping: dy))
    }
    public func close() { session.close() }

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
