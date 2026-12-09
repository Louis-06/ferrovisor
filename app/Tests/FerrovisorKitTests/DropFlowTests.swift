import CoreGraphics
import Foundation
import Testing

@testable import FerrovisorKit

@Suite struct DropFlowTests {
    @Test func issueDuDepot() {
        #expect(DropOutcome.from(ok: true, effect: 1, message: "déposé") == .dropped)
        #expect(DropOutcome.from(ok: true, effect: 0, message: "repli") == .fallback("repli"))
        #expect(DropOutcome.from(ok: false, effect: 0, message: "annulé") == .failed("annulé"))
        // Échec sans message : texte par défaut lisible.
        #expect(DropOutcome.from(ok: false, effect: 0, message: "") == .failed("dépôt refusé par Windows"))
    }

    @Test func textesDeLaBarreDEtat() {
        #expect(DropOutcome.dropped.notice == nil)
        #expect(DropOutcome.fallback("x").notice?.contains("Bureau") == true)
        #expect(DropOutcome.failed("réseau").notice == "Dépôt impossible : réseau")
        #expect(DropFlow.copyingNotice == "Copie vers Windows…")
    }

    @Test func refusAvantLeDepot() {
        #expect(DropFlow.refusal(agentConnected: true, reason: nil) == nil)
        #expect(DropFlow.refusal(agentConnected: true, reason: "redémarrez la VM") == "redémarrez la VM")
        // Agent absent : prioritaire sur toute autre raison.
        #expect(DropFlow.refusal(agentConnected: false, reason: nil) != nil)
        #expect(DropFlow.refusal(agentConnected: false, reason: "autre")?.contains("agent") == true)
    }

    @Test func urlPourLeCoeurRust() {
        let url = URL(fileURLWithPath: "/Users/louis/Mon dossier/été 100%.txt")
        let s = DropFlow.rustURL(url)
        #expect(s.hasPrefix("file:///Users/louis/Mon%20dossier/"))
        #expect(!s.contains(" "))
        // Le chemin d'un dossier garde son sens (barre finale tolérée par le cœur).
        let dir = DropFlow.rustURL(URL(fileURLWithPath: "/tmp", isDirectory: true))
        #expect(dir.hasPrefix("file:///"))
    }

    /// Point de dépôt : même conversion que la souris, y compris les bandes noires de l'image
    /// centrée (aspect préservé) et le plafonnement aux bords.
    @Test func pointDeDepotDansLeFramebuffer() {
        let fb = PixelSize(width: 1920, height: 1080)
        // Vue 1:1 : l'origine en bas à gauche devient (0, 1079) ; haut gauche = (0, 0).
        let one = CGSize(width: 1920, height: 1080)
        #expect(
            DisplayGeometry.framebufferPoint(
                location: CGPoint(x: 0, y: 1080), bounds: one, framebuffer: fb)! == (0, 0))
        #expect(
            DisplayGeometry.framebufferPoint(
                location: CGPoint(x: 960, y: 540), bounds: one, framebuffer: fb)! == (960, 540))
        // Vue carrée 960×960 : image réduite de moitié, centrée avec des bandes en haut et en bas.
        let sq = CGSize(width: 960, height: 960)
        let centre = DisplayGeometry.framebufferPoint(
            location: CGPoint(x: 480, y: 480), bounds: sq, framebuffer: fb)!
        #expect(centre == (960, 540))
        // Dans la bande noire : plafonné au bord de l'image.
        let bande = DisplayGeometry.framebufferPoint(
            location: CGPoint(x: 480, y: 959), bounds: sq, framebuffer: fb)!
        #expect(bande.y == 0)
        // Retina : la vue de 960×540 points affiche 1920×1080 pixels.
        let pts = CGSize(width: 960, height: 540)
        #expect(
            DisplayGeometry.framebufferPoint(
                location: CGPoint(x: 480, y: 270), bounds: pts, framebuffer: fb)! == (960, 540))
        // Hors de la vue : plafonné.
        let hors = DisplayGeometry.framebufferPoint(
            location: CGPoint(x: 5000, y: -5000), bounds: pts, framebuffer: fb)!
        #expect(hors == (1919, 1079))
    }
}
