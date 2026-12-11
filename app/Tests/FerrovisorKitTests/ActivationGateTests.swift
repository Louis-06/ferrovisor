import Testing

@testable import FerrovisorKit

@Suite struct ActivationGateTests {
    @Test func rienEnAttenteToutEstRenvoye() {
        var g = ActivationGate()
        #expect(g.shouldForwardKey(window: 5, now: 0))
        #expect(g.resolve(now: 0, windowReady: true, windowKnown: true) == nil)
    }

    @Test func pendantLAttenteAucuneCleNEstRenvoyee() {
        var g = ActivationGate()
        g.begin(window: 7, key: "exe:a", now: 10)
        // Une autre application devient clé (bloc-notes) : jamais renvoyée à Windows.
        #expect(!g.shouldForwardKey(window: 3, now: 10.1))
        #expect(!g.shouldForwardKey(window: 3, now: 11.9))
        // Après le délai, plus de blocage.
        #expect(g.shouldForwardKey(window: 3, now: 12.0))
    }

    @Test func laNSWindowApparaitOnLaMetDevant() {
        var g = ActivationGate()
        g.begin(window: 7, key: "exe:a", now: 0)
        #expect(g.resolve(now: 0.2, windowReady: false, windowKnown: true) == nil)
        #expect(g.pending != nil)
        #expect(
            g.resolve(now: 0.4, windowReady: true, windowKnown: true) == .ready(window: 7, key: "exe:a"))
        #expect(g.pending == nil)
        #expect(g.shouldForwardKey(window: 3, now: 0.5))
        #expect(g.resolve(now: 0.6, windowReady: true, windowKnown: true) == nil)
    }

    @Test func delaiDepasseOuFenetreDisparue() {
        var g = ActivationGate()
        g.begin(window: 7, key: "k", now: 0)
        #expect(g.resolve(now: 1.9, windowReady: false, windowKnown: true) == nil)
        #expect(g.resolve(now: 2.0, windowReady: false, windowKnown: true) == .expired(window: 7))
        #expect(g.pending == nil)
        g.begin(window: 8, key: "k", now: 5)
        #expect(g.resolve(now: 5.1, windowReady: false, windowKnown: false) == .gone(window: 8))
    }

    @Test func uneNouvelleActivationRemplaceLAncienne() {
        var g = ActivationGate()
        g.begin(window: 7, key: "a", now: 0)
        g.begin(window: 9, key: "b", now: 1)
        #expect(g.pending == .init(window: 9, key: "b", deadline: 3))
        g.cancel()
        #expect(g.pending == nil)
    }

    @Test func silenceApresUnChangementProvoqueParNous() {
        var g = ActivationGate()
        g.noteProgrammaticChange(now: 10)
        #expect(!g.shouldForwardKey(window: 1, now: 10.3))
        #expect(g.shouldForwardKey(window: 1, now: 10.5))
    }
}
