import CoreGraphics
import Foundation

// Les règles du mode Cohérence sont en Rust (`fv_core::logic::coherence`, étape 19h lot 3) ;
// ce fichier ne fait que passer des `CGRect`/`CGPoint`/`PixelSize` de l'app aux enregistrements
// UniFFI et inversement. Aucune règle ici.

extension MacRect {
    public init(_ r: CGRect) {
        self.init(x: r.origin.x, y: r.origin.y, width: r.size.width, height: r.size.height)
    }
    public var cg: CGRect { CGRect(x: x, y: y, width: width, height: height) }
}

extension MacPoint {
    public init(_ p: CGPoint) { self.init(x: p.x, y: p.y) }
    public var cg: CGPoint { CGPoint(x: x, y: y) }
}

extension GrabInsetsInfo {
    public static let zero = GrabInsetsInfo(left: 0, top: 0, right: 0, bottom: 0)
    public var isZero: Bool { grabInsetsIsZero(insets: self) }
    public func visible(in bounds: CGRect) -> CGRect { grabVisibleIn(insets: self, bounds: MacRect(bounds)).cg }
}

extension PixelSize {
    public var display: DisplaySize {
        DisplaySize(width: UInt32(clamping: max(0, width)), height: UInt32(clamping: max(0, height)))
    }
    public init(_ d: DisplaySize) { self.init(width: Int(d.width), height: Int(d.height)) }
}

extension FrameSize {
    public var size: PixelSize { PixelSize(width: Int(width), height: Int(height)) }
    public var display: DisplaySize { DisplaySize(width: width, height: height) }
}

extension ScreenMetricsInfo {
    public init(
        frame: CGRect, visibleFrame: CGRect, safeAreaTop: CGFloat = 0, menuBarHeight: CGFloat = 0,
        dockAutoHide: Bool = false
    ) {
        self.init(
            frame: MacRect(frame), visibleFrame: MacRect(visibleFrame), safeAreaTop: safeAreaTop,
            menuBarHeight: menuBarHeight, dockAutoHide: dockAutoHide)
    }
}

extension WindowSpecInfo {
    public var cgFrame: CGRect { frame.cg }
}

/// Correspondance 1:1 entre le bureau de Windows (`framebuffer`, en pixels, origine en haut à
/// gauche) et l'écran principal du Mac (`screenFrame`, en points, origine en bas à gauche).
public struct CoherenceLayout: Equatable, Sendable {
    public var screenFrame: CGRect
    public var framebuffer: PixelSize

    public init(screenFrame: CGRect, framebuffer: PixelSize) {
        self.screenFrame = screenFrame
        self.framebuffer = framebuffer
    }

    public var info: LayoutInfo {
        LayoutInfo(screenFrame: MacRect(screenFrame), framebuffer: framebuffer.display)
    }

    public var isValid: Bool { layoutIsValid(layout: info) }

    /// Taille du bureau Windows à demander pour un écran de `frame` points : pixels réels de
    /// l'écran (points × facteur), arrondis et plafonnés comme partout (`clampedDisplaySize`).
    public static func desktopSize(screenFrame: CGRect, backingScale: CGFloat) -> PixelSize {
        clampedDisplaySize(
            DisplayGeometry.targetPixelSize(
                points: screenFrame.size, backingScale: backingScale, retina: true))
    }

    /// Cadre Mac (points, y vers le haut) de la fenêtre Windows `rect`.
    public func macFrame(for rect: PixelRect) -> CGRect {
        layoutMacFrame(layout: info, rect: rect).cg
    }

    /// Cadre Mac de `rect` élargi de ses bordures de saisie invisibles `grab` : le cadre de la
    /// NSWindow, et les marges (points) à y laisser transparentes.
    public func macFrame(for rect: PixelRect, grab: PixelMargins) -> (frame: CGRect, insets: GrabInsetsInfo) {
        let r = layoutMacFrameGrab(layout: info, rect: rect, grab: grab)
        return (r.frame.cg, r.insets)
    }

    /// Point de l'écran Windows (pixels) sous un point global du Mac (`NSEvent.mouseLocation`).
    public func windowsPoint(forMac p: CGPoint) -> WinPoint {
        layoutWindowsPoint(layout: info, point: MacPoint(p))
    }

    /// Zone de travail de Windows (pixels) pour l'écran du Mac.
    public func workArea(metrics: ScreenMetricsInfo) -> PixelRect {
        layoutWorkArea(layout: info, metrics: metrics)
    }

    /// Échelle d'affichage de Windows (%) pour que l'interface ait la même taille que sur le Mac.
    public var displayScalePercent: Int { Int(layoutScalePercent(layout: info)) }

    /// Position (en points, dans une vue dont le cadre est `windowFrame`) du coin bas-gauche du
    /// framebuffer entier.
    public func framebufferOrigin(inWindow windowFrame: CGRect) -> CGPoint {
        layoutFramebufferOrigin(layout: info, windowFrame: MacRect(windowFrame)).cg
    }

    /// Taille (points) du framebuffer entier une fois posé sur l'écran.
    public var framebufferPoints: CGSize { screenFrame.size }
}
