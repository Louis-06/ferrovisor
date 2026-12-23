import Foundation
import Testing

@testable import FerrovisorKit

@Suite struct LoginStartTests {
    private let login = Date(timeIntervalSince1970: 1_000_000)

    @Test func demarreUneFoisParSession() {
        let now = login.addingTimeInterval(20)
        #expect(LoginStart.shouldStart(asLoginItem: true, login: login, handled: nil, now: now))
        #expect(LoginStart.shouldStart(asLoginItem: false, login: login, handled: nil, now: now))
        #expect(!LoginStart.shouldStart(asLoginItem: true, login: login, handled: login, now: now))
        let previous = login.addingTimeInterval(-86_400)
        #expect(LoginStart.shouldStart(asLoginItem: true, login: login, handled: previous, now: now))
    }

    @Test func ouvrirLAppPlusTardNeDemarreRien() {
        let later = login.addingTimeInterval(3600)
        #expect(!LoginStart.shouldStart(asLoginItem: false, login: login, handled: nil, now: later))
        #expect(!LoginStart.shouldStart(asLoginItem: false, login: nil, handled: nil, now: later))
        #expect(LoginStart.shouldStart(asLoginItem: true, login: nil, handled: nil, now: later))
    }
}
