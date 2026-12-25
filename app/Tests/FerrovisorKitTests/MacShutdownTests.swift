import Foundation
import Testing

@testable import FerrovisorKit

@Suite struct MacShutdownTests {
    private func quit(_ reason: String?) -> NSAppleEventDescriptor {
        let e = NSAppleEventDescriptor(
            eventClass: MacShutdown.fourCC("aevt"), eventID: MacShutdown.fourCC("quit"),
            targetDescriptor: nil, returnID: -1, transactionID: 0)
        if let reason {
            e.setAttribute(
                NSAppleEventDescriptor(enumCode: MacShutdown.fourCC(reason)), forKeyword: MacShutdown.reasonKey)
        }
        return e
    }

    @Test func seulesLExtinctionEtLeRedemarrageComptent() {
        for r in ["shut", "rsdn", "rest", "rrst"] { #expect(MacShutdown.requested(by: quit(r)), "\(r)") }
        // Fermeture de session (`logo`, `rlgo`) : les VM continuent.
        for r in ["logo", "rlgo"] { #expect(!MacShutdown.requested(by: quit(r)), "\(r)") }
        #expect(!MacShutdown.requested(by: quit(nil)))
        #expect(!MacShutdown.requested(by: nil))
    }

    private struct Refus: Error {}
    private actor Journal {
        var lignes: [String] = []
        func note(_ s: String) { lignes.append(s) }
    }

    @Test func toutesEteintesEnPauseReprisesEtEchecsRendus() async {
        let j = Journal()
        let failed = await MacShutdown.stopAll(
            [.init(name: "a", paused: false), .init(name: "b", paused: true), .init(name: "c", paused: false)],
            resume: { await j.note("reprise \($0)") },
            stop: {
                await j.note("arrêt \($0)")
                if $0 != "b" { throw Refus() }
            })
        #expect(failed.map(\.name) == ["a", "c"])
        let l = await j.lignes
        #expect(l.count == 4)
        #expect(l.firstIndex(of: "reprise b")! < l.firstIndex(of: "arrêt b")!)
        #expect(!l.contains("reprise a"))
    }
}
