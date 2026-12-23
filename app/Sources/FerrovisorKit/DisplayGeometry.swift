import CoreGraphics
import Foundation

/// Taille en pixels.
public struct PixelSize: Hashable, Sendable, CustomStringConvertible {
    public var width: Int
    public var height: Int

    public init(width: Int, height: Int) {
        self.width = width
        self.height = height
    }

    public var description: String { "\(width)×\(height)" }
}

/// Géométrie pure de la fenêtre Écran : taille à demander, échelle d'affichage, souris.
public enum DisplayGeometry {
    /// Taille (en pixels) du framebuffer à demander pour une vue de `points` points :
    /// × `backingScale` en haute résolution, × 1 sinon. Valeur brute : l'arrondi et les bornes
    /// sont appliqués côté Rust (`clampDisplaySize`).
    public static func targetPixelSize(points: CGSize, backingScale: CGFloat, retina: Bool)
        -> PixelSize
    {
        let s = retina ? max(1, backingScale) : 1
        return PixelSize(
            width: max(0, Int((points.width * s).rounded())),
            height: max(0, Int((points.height * s).rounded())))
    }

    /// Le framebuffer s'affiche-t-il exactement 1:1 dans une vue de `points` points
    /// (`backingScale` pixels par point) ? Alors le filtre « nearest » évite tout flou.
    public static func isOneToOne(points: CGSize, backingScale: CGFloat, framebuffer: PixelSize)
        -> Bool
    {
        guard framebuffer.width > 0, framebuffer.height > 0 else { return false }
        let w = points.width * backingScale
        let h = points.height * backingScale
        return abs(w - CGFloat(framebuffer.width)) < 0.5
            && abs(h - CGFloat(framebuffer.height)) < 0.5
    }

    /// Conversion d'un point de la vue (origine en bas à gauche, en points) vers les
    /// coordonnées du framebuffer (pixels, origine en haut à gauche), image centrée avec
    /// aspect préservé. `nil` si la vue ou le framebuffer sont vides.
    public static func framebufferPoint(location p: CGPoint, bounds: CGSize, framebuffer: PixelSize)
        -> (x: Int, y: Int)?
    {
        guard framebuffer.width > 0, framebuffer.height > 0, bounds.width > 0, bounds.height > 0
        else { return nil }
        let scale = min(
            bounds.width / CGFloat(framebuffer.width), bounds.height / CGFloat(framebuffer.height))
        let imageW = CGFloat(framebuffer.width) * scale
        let imageH = CGFloat(framebuffer.height) * scale
        let originX = (bounds.width - imageW) / 2
        let top = (bounds.height + imageH) / 2  // bord haut de l'image (axe y vers le haut)
        let fx = (p.x - originX) / scale
        let fy = (top - p.y) / scale
        return (
            max(0, min(framebuffer.width - 1, Int(fx.rounded(.down)))),
            max(0, min(framebuffer.height - 1, Int(fy.rounded(.down))))
        )
    }

    /// Mise à l'échelle de Windows à demander à l'agent : l'échelle de l'écran en haute
    /// résolution automatique (200 % pour un facteur 2), 100 % sinon.
    public static func displayScalePercent(auto: Bool, retina: Bool, backingScale: CGFloat) -> Int {
        guard auto, retina else { return 100 }
        return max(100, Int((backingScale * 100).rounded()))
    }

    /// Texte de la ligne « Affichage » : « 2560×1600 (Retina, ajusté à la fenêtre) » ; en
    /// résolution fixe (étape 20a), la résolution choisie et l'échelle imposée sont indiquées.
    public static func summary(
        size: PixelSize?, auto: Bool, retina: Bool, fixedSize: PixelSize? = nil,
        scalePercent: Int? = nil
    ) -> String {
        var notes: [String] = []
        if auto && retina { notes.append("Retina") }
        if auto {
            notes.append(String(localized: "ajusté à la fenêtre"))
        } else if let fixedSize {
            notes.append(String(localized: "résolution fixe \(fixedSize.description)"))
        } else {
            notes.append(String(localized: "taille fixe"))
        }
        if let scalePercent { notes.append(String(localized: "échelle \(scalePercent) %")) }
        let detail = notes.joined(separator: ", ")
        guard let size else { return detail.prefix(1).uppercased() + detail.dropFirst() }
        return "\(size) (\(detail))"
    }

    /// Mise à l'échelle à demander à l'agent : l'échelle choisie dans les réglages si elle existe,
    /// sinon celle de l'automatique (`displayScalePercent`).
    public static func effectiveScalePercent(
        override: Int?, auto: Bool, retina: Bool, backingScale: CGFloat
    ) -> Int {
        override ?? displayScalePercent(auto: auto, retina: retina, backingScale: backingScale)
    }
}
