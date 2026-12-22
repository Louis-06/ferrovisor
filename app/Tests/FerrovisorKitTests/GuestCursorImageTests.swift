import AppKit
import Testing

@testable import FerrovisorKit

@Suite struct GuestCursorImageTests {
    @Test func echelleEtPointActif() throws {
        let c = GuestCursor(
            width: 2, height: 1, hotX: 1, hotY: 0, pixels: Data([255, 0, 0, 255, 0, 0, 0, 0]))
        let r = try #require(GuestCursorImage.make(c, scale: 0.5))
        #expect(r.image.size == NSSize(width: 1, height: 0.5))
        #expect(r.hotSpot == NSPoint(x: 0.5, y: 0))
        let cg = try #require(r.image.cgImage(forProposedRect: nil, context: nil, hints: nil))
        let rep = NSBitmapImageRep(cgImage: cg)
        #expect(rep.colorAt(x: 0, y: 0)?.redComponent ?? 0 > 0.9)
        #expect(rep.colorAt(x: 1, y: 0)?.alphaComponent == 0)
    }

    @Test func masqueOuInvalide() {
        let masque = GuestCursor(width: 0, height: 0, hotX: 0, hotY: 0, pixels: Data())
        #expect(GuestCursorImage.make(masque, scale: 1) == nil)
        let court = GuestCursor(width: 2, height: 2, hotX: 0, hotY: 0, pixels: Data([1, 2, 3]))
        #expect(GuestCursorImage.make(court, scale: 1) == nil)
    }
}
