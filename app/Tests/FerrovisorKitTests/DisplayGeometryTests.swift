import CoreGraphics
import Testing

@testable import FerrovisorKit

@Suite struct DisplayGeometryTests {
    @Test func taillePixelsRetinaEtNormale() {
        let pts = CGSize(width: 1280, height: 800)
        #expect(
            DisplayGeometry.targetPixelSize(points: pts, backingScale: 2, retina: true)
                == PixelSize(width: 2560, height: 1600))
        #expect(
            DisplayGeometry.targetPixelSize(points: pts, backingScale: 2, retina: false)
                == PixelSize(width: 1280, height: 800))
        #expect(
            DisplayGeometry.targetPixelSize(
                points: CGSize(width: 999.5, height: 600), backingScale: 2, retina: true)
                == PixelSize(width: 1999, height: 1200))
        #expect(
            DisplayGeometry.targetPixelSize(points: .zero, backingScale: 2, retina: true)
                == PixelSize(width: 0, height: 0))
    }

    @Test func arrondiEtBornesCoteRust() {
        #expect(clampedDisplaySize(PixelSize(width: 1283, height: 700)) == PixelSize(width: 1280, height: 700))
        #expect(clampedDisplaySize(PixelSize(width: 100, height: 100)) == PixelSize(width: 640, height: 480))
        // Plafond de surface (3840×2400 px) du commit « taille de démarrage virtio-gpu » : la
        // largeur est réduite pour rester sous le plafond, la hauteur est bornée à 2880.
        #expect(clampedDisplaySize(PixelSize(width: 9000, height: 9000)) == PixelSize(width: 3032, height: 2880))
    }

    @Test func unPourUn() {
        let fb = PixelSize(width: 2560, height: 1600)
        #expect(
            DisplayGeometry.isOneToOne(
                points: CGSize(width: 1280, height: 800), backingScale: 2, framebuffer: fb))
        #expect(
            !DisplayGeometry.isOneToOne(
                points: CGSize(width: 1280, height: 801), backingScale: 2, framebuffer: fb))
        #expect(
            !DisplayGeometry.isOneToOne(
                points: CGSize(width: 1280, height: 800), backingScale: 1, framebuffer: fb))
        #expect(
            !DisplayGeometry.isOneToOne(
                points: CGSize(width: 10, height: 10), backingScale: 1,
                framebuffer: PixelSize(width: 0, height: 0)))
    }

    @Test func sourisRetina() {
        // Vue 1000×500 pt, framebuffer 2000×1000 px (Retina 2×) : échelle 0.5, sans bandes.
        let b = CGSize(width: 1000, height: 500)
        let fb = PixelSize(width: 2000, height: 1000)
        // Coin haut gauche (y vers le haut : y = 500).
        #expect(DisplayGeometry.framebufferPoint(location: CGPoint(x: 0, y: 500), bounds: b, framebuffer: fb)! == (0, 0))
        // Centre.
        #expect(DisplayGeometry.framebufferPoint(location: CGPoint(x: 500, y: 250), bounds: b, framebuffer: fb)! == (1000, 500))
        // Point 10 pt à droite, 5 pt sous le haut -> 20, 10 pixels.
        #expect(DisplayGeometry.framebufferPoint(location: CGPoint(x: 10, y: 495), bounds: b, framebuffer: fb)! == (20, 10))
        // Bord bas droit : borné au dernier pixel.
        #expect(DisplayGeometry.framebufferPoint(location: CGPoint(x: 1000, y: 0), bounds: b, framebuffer: fb)! == (1999, 999))
        #expect(DisplayGeometry.framebufferPoint(location: CGPoint(x: -50, y: 900), bounds: b, framebuffer: fb)! == (0, 0))
    }

    @Test func sourisAvecBandes() {
        // Vue 1000×500 pt, framebuffer 500×500 : image 500 pt de large centrée (bandes de 250).
        let b = CGSize(width: 1000, height: 500)
        let fb = PixelSize(width: 500, height: 500)
        #expect(DisplayGeometry.framebufferPoint(location: CGPoint(x: 250, y: 500), bounds: b, framebuffer: fb)! == (0, 0))
        #expect(DisplayGeometry.framebufferPoint(location: CGPoint(x: 500, y: 250), bounds: b, framebuffer: fb)! == (250, 250))
        #expect(DisplayGeometry.framebufferPoint(location: CGPoint(x: 100, y: 250), bounds: b, framebuffer: fb)! == (0, 250))
        #expect(DisplayGeometry.framebufferPoint(location: .zero, bounds: .zero, framebuffer: fb) == nil)
        #expect(DisplayGeometry.framebufferPoint(location: .zero, bounds: b, framebuffer: PixelSize(width: 0, height: 0)) == nil)
    }

    @Test func echelleWindows() {
        #expect(DisplayGeometry.displayScalePercent(auto: true, retina: true, backingScale: 2) == 200)
        #expect(DisplayGeometry.displayScalePercent(auto: true, retina: true, backingScale: 1) == 100)
        #expect(DisplayGeometry.displayScalePercent(auto: true, retina: false, backingScale: 2) == 100)
        #expect(DisplayGeometry.displayScalePercent(auto: false, retina: true, backingScale: 2) == 100)
    }

    @Test func texteAffichage() {
        let s = PixelSize(width: 2560, height: 1600)
        #expect(DisplayGeometry.summary(size: s, auto: true, retina: true) == "2560×1600 (Retina, ajusté à la fenêtre)")
        #expect(DisplayGeometry.summary(size: s, auto: true, retina: false) == "2560×1600 (ajusté à la fenêtre)")
        #expect(DisplayGeometry.summary(size: s, auto: false, retina: true) == "2560×1600 (taille fixe)")
        #expect(DisplayGeometry.summary(size: nil, auto: true, retina: true) == "Retina, ajusté à la fenêtre")
        #expect(DisplayGeometry.summary(size: nil, auto: false, retina: false) == "Taille fixe")
    }
}
