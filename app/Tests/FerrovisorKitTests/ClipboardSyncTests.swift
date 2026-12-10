import Foundation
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

    @Test func fichiersCopiesDansLeFinder() {
        let f = [URL(fileURLWithPath: "/Users/louis/a.txt")]
        var s = ClipboardSyncState(initialChangeCount: 1)
        // Les fichiers l'emportent sur leur nom placé aussi en texte.
        do { let r = s.localChange(changeCount: 2, text: "a.txt", files: f); #expect(r == .files(f)) }
        do { let r = s.localChange(changeCount: 2, text: "a.txt", files: f); #expect(r == nil) }
        do { let r = s.localChange(changeCount: 3, text: "texte", files: []); #expect(r == .text("texte")) }
        do { let r = s.localChange(changeCount: 4, text: nil, files: []); #expect(r == nil) }
        do { let r = s.localChange(changeCount: 5, text: "", files: []); #expect(r == nil) }
    }

    @Test func fichiersVenantDeWindowsIgnores() {
        // L'élément paresseux que l'app place elle-même (fichiers de Windows) ne repart pas.
        let f = [URL(fileURLWithPath: "/tmp/x")]
        var s = ClipboardSyncState(initialChangeCount: 1)
        s.recordOwnWrite(changeCount: 2)
        do { let r = s.localChange(changeCount: 2, text: nil, files: f); #expect(r == nil) }
        do { let r = s.localChange(changeCount: 3, text: nil, files: f); #expect(r == .files(f)) }
    }
}
