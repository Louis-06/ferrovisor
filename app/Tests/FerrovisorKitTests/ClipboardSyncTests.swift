import Testing

@testable import FerrovisorKit

@Suite struct ClipboardSyncTests {
    @Test func contenuInitialNonEnvoye() {
        var s = ClipboardSyncState(initialChangeCount: 5)
        #expect(s.localChange(changeCount: 5, text: "déjà là") == nil)
    }

    @Test func changementLocalEnvoye() {
        var s = ClipboardSyncState(initialChangeCount: 5)
        #expect(s.localChange(changeCount: 6, text: "bonjour") == "bonjour")
        #expect(s.localChange(changeCount: 6, text: "bonjour") == nil)
        #expect(s.localChange(changeCount: 7, text: "salut") == "salut")
    }

    @Test func ecritureVenantDeWindowsIgnoree() {
        var s = ClipboardSyncState(initialChangeCount: 1)
        s.recordOwnWrite(changeCount: 2)
        #expect(s.localChange(changeCount: 2, text: "de windows") == nil)
        // Le changement suivant de l'utilisateur repart normalement.
        #expect(s.localChange(changeCount: 3, text: "du mac") == "du mac")
    }

    @Test func contenuNonTexteOuVide() {
        var s = ClipboardSyncState(initialChangeCount: 1)
        #expect(s.localChange(changeCount: 2, text: nil) == nil)
        #expect(s.localChange(changeCount: 3, text: "") == nil)
    }
}
