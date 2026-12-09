import Testing

@testable import FerrovisorKit

@Suite struct ModifierSyncTests {
    @Test func rienASynchroniser() {
        #expect(ModifierSync.reconcile(flags: [], pressed: []).isEmpty)
        #expect(ModifierSync.reconcile(flags: [.shift], pressed: [0x38]).isEmpty)
        #expect(ModifierSync.reconcile(flags: [.shift], pressed: [0x3C]).isEmpty)
    }

    @Test func majManquante() {
        #expect(
            ModifierSync.reconcile(flags: [.shift], pressed: [])
                == [KeyEvent(code: 0x38, down: true)])
    }

    @Test func modificateurRestantEnfonce() {
        #expect(
            ModifierSync.reconcile(flags: [], pressed: [0x3B, 0x3E, 0x00])
                == [KeyEvent(code: 0x3B, down: false), KeyEvent(code: 0x3E, down: false)])
    }

    @Test func melangeRelachementsAvantAppuis() {
        let ev = ModifierSync.reconcile(flags: [.command, .option], pressed: [0x38])
        #expect(
            ev == [
                KeyEvent(code: 0x38, down: false),
                KeyEvent(code: 0x3A, down: true),
                KeyEvent(code: 0x37, down: true),
            ])
    }

    @Test func touchesOrdinairesIgnorees() {
        #expect(ModifierSync.reconcile(flags: [], pressed: [0x00, 0x24]).isEmpty)
    }
}
